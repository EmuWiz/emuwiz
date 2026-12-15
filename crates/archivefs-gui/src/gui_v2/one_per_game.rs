//! One per Game: the view switch, the projected list, choosing a version,
//! the Editions panel and the per-system counts.
//!
//! The grouping is core's (`archivefs_core::editions`). This module runs it in
//! the background and draws it. All Games is the default and is never changed
//! by anything here; every file of a game stays one click away.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::ArchiveKind;
use archivefs_core::dat::configured_catalogues::ConfiguredCatalogue;
use archivefs_core::editions::preferences::{self, EditionRef, Pin, Saved};
use archivefs_core::editions::{
    Edition, EditionIndex, Evidence, FileEvidence, GameInput, Options, VerifiedEntry, Work,
    WorkKind, WorkRef, build_index, language_text, load,
};
use archivefs_core::playing_library::one_per_game::{ElectionPreferences, Playability};
use archivefs_core::repair::duplicate_storage::{StorageClass, StorageMap};
use eframe::egui::{self, RichText};

use super::browse_play::thousands;
use super::library::{Game, Library, UNKNOWN_PLATFORM};
use super::{App, Route};
use crate::theme;

#[path = "one_per_game_systems.rs"]
mod systems;

/// What a library load already knows that grouping needs. One per load.
#[derive(Clone, Debug, Default)]
pub(super) struct Sources {
    pub database: PathBuf,
    pub verified: HashMap<i64, Vec<VerifiedEntry>>,
    pub catalogues: HashMap<String, ConfiguredCatalogue>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct ViewPreferences {
    pub enabled: bool,
    pub suggested: bool,
    pub prefer_english_translations: bool,
    /// Also one row for the same game on several systems (confirmed groups).
    pub across_systems: bool,
}

impl Default for ViewPreferences {
    /// One per Game, from verified files only.
    fn default() -> Self {
        Self {
            enabled: true,
            suggested: false,
            prefer_english_translations: false,
            across_systems: false,
        }
    }
}

impl ViewPreferences {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    fn options(self) -> Options {
        Options {
            suggested: self.suggested,
            election: ElectionPreferences {
                prefer_english_translations: self.prefer_english_translations,
            },
        }
    }
}

type SavedResult = Result<Saved, String>;

struct Built {
    sources: Arc<Sources>,
    evidence: Arc<Evidence>,
    options: Options,
    saved: SavedResult,
    index: Arc<EditionIndex>,
    /// Worked out with grouping across systems on.
    across: bool,
    systems: Option<systems::Systems>,
}

enum Outcome {
    Built(Box<Result<Built, String>>),
    /// A choice was saved or forgotten, and the index with it applied.
    Saved(Result<(Saved, Arc<EditionIndex>, Option<systems::Systems>), String>),
    /// A choice for this session, applied.
    Chosen(Arc<EditionIndex>, Option<systems::Systems>),
    /// How games are grouped across systems was saved, and the groups now.
    SystemsSaved(Box<Result<(Saved, systems::Systems), String>>),
}

struct Job {
    receiver: Receiver<Outcome>,
    cancel: Arc<AtomicBool>,
    /// What is being worked out; `None` while saving a choice.
    sources: Option<Arc<Sources>>,
}

#[derive(Clone)]
struct Projection {
    base: Arc<Vec<usize>>,
    version: u64,
    rows: Arc<Vec<usize>>,
    leads: Arc<HashSet<i64>>,
    /// Lead rows of games grouped across systems: the group each leads.
    group_leads: Arc<HashMap<i64, usize>>,
    /// Other systems' rows shown under their group: (group, member).
    group_rows: Arc<HashMap<i64, (usize, usize)>>,
}

#[derive(Default)]
pub(super) struct State {
    pub view: ViewPreferences,
    built: Option<Built>,
    /// The library's sources now. An index made from others is not shown.
    current: Option<Arc<Sources>>,
    job: Option<Job>,
    failed: Option<(Arc<Sources>, String)>,
    /// Session-only choices in suggested groups: the chosen game.
    session: HashSet<i64>,
    expanded: HashSet<i64>,
    /// Games across systems whose other systems are shown, by group id.
    expanded_groups: HashSet<String>,
    review_open: bool,
    /// The review includes likely matches (off until asked).
    review_likely: bool,
    /// Moves when the index or what is expanded changes.
    version: u64,
    projection: Option<Projection>,
    message: Option<String>,
    counts_open: bool,
    settings: Option<Result<PathBuf, String>>,
    mounts: Option<(std::time::Instant, Arc<StorageMap>)>,
    /// The versions button the keyboard is on.
    pub badge_focus: Option<egui::Id>,
}

impl State {
    fn index(&self) -> Option<&Arc<EditionIndex>> {
        self.built
            .as_ref()
            .filter(|built| {
                self.current
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &built.sources))
            })
            .map(|built| &built.index)
    }

    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn settings_path(&mut self) -> Result<PathBuf, String> {
        self.settings
            .get_or_insert_with(preferences::default_path)
            .clone()
    }

    /// Starts the background work when what it would be made from changed.
    fn ensure(&mut self, library: &Arc<Library>, context: &egui::Context) {
        let Some(sources) = library.edition_sources.clone() else {
            return;
        };
        self.current = Some(sources.clone());
        // Work for a library that has been replaced is stopped, then redone.
        if self
            .job
            .as_ref()
            .and_then(|job| job.sources.as_ref())
            .is_some_and(|working| !Arc::ptr_eq(working, &sources))
        {
            self.stop_building();
        }
        let options = self.view.options();
        if self.job.is_some()
            || self
                .failed
                .as_ref()
                .is_some_and(|(failed, _)| Arc::ptr_eq(failed, &sources))
            || self.built.as_ref().is_some_and(|built| {
                Arc::ptr_eq(&built.sources, &sources)
                    && built.options == options
                    && built.across == self.view.across_systems
            })
        {
            return;
        }
        let evidence = self
            .built
            .as_ref()
            .filter(|built| Arc::ptr_eq(&built.sources, &sources))
            .map(|built| built.evidence.clone());
        let path = self.settings_path();
        let session = self.session.clone();
        let library = library.clone();
        let wake = context.clone();
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let working = sources.clone();
        let across = self.view.across_systems;
        super::backend::spawn_worker(move || {
            let built = build(
                &library, sources, evidence, options, across, path, &session, &stop,
            );
            let _ = sender.send(Outcome::Built(Box::new(built)));
            wake.request_repaint();
        });
        self.job = Some(Job {
            receiver,
            cancel,
            sources: Some(working),
        });
    }

    /// Asks work on an index to end; a save is never interrupted.
    fn stop_building(&self) {
        if let Some(job) = self.job.as_ref().filter(|job| job.sources.is_some()) {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn poll(&mut self, library: &Arc<Library>) {
        self.current = library.edition_sources.clone();
        let Some(job) = &self.job else { return };
        let working = job.sources.clone();
        let cancelled = job.cancel.load(Ordering::Relaxed);
        let outcome = match job.receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.job = None;
                self.message = Some("Working out editions stopped unexpectedly.".into());
                if let Some(sources) = working {
                    self.failed = Some((sources, "stopped".into()));
                }
                return;
            }
        };
        self.job = None;
        self.version += 1;
        match outcome {
            Outcome::Built(built) => match *built {
                Ok(built) => {
                    self.failed = None;
                    self.built = Some(built);
                }
                // Stopped on purpose is not a failure.
                Err(_) if cancelled => {}
                Err(error) => self.failed = working.map(|sources| (sources, error)),
            },
            // The groups are worked out again from the new index, so a
            // member's row and Open follow the version now shown.
            Outcome::Saved(Ok((saved, index, systems))) => {
                if let Some(built) = &mut self.built {
                    built.saved = Ok(saved);
                    built.index = index;
                    built.systems = systems;
                }
                self.message = None;
            }
            Outcome::Chosen(index, systems) => {
                if let Some(built) = &mut self.built {
                    built.index = index;
                    built.systems = systems;
                }
            }
            Outcome::Saved(Err(error)) => {
                self.message = Some(format!("Your choice was not saved. {error}"));
            }
            Outcome::SystemsSaved(outcome) => match *outcome {
                Ok((saved, systems)) => {
                    if let Some(built) = &mut self.built {
                        built.saved = Ok(saved);
                        built.systems = Some(systems);
                    }
                    self.message = None;
                }
                Err(error) => {
                    self.message = Some(format!("Your grouping was not saved. {error}"));
                }
            },
        }
    }

    /// Saves or forgets one game's choice, off the UI thread.
    fn change_pin(&mut self, work: WorkRef, edition: Option<EditionRef>, context: &egui::Context) {
        let (Some(built), None) = (&self.built, &self.job) else {
            return;
        };
        let index = built.index.clone();
        let current = built.systems.clone();
        let session = self.session.clone();
        let path = self.settings_path();
        let wake = context.clone();
        let (sender, receiver) = channel();
        super::backend::spawn_worker(move || {
            let saved = path.and_then(|path| match &edition {
                Some(edition) => preferences::set_at(&path, &work, edition),
                None => preferences::clear_at(&path, &work),
            });
            let outcome = saved.map(|saved| {
                let index = with_choices(&index, &saved.pins, &session);
                let systems = current.map(|current| current.rebuilt(&index, &saved.systems));
                (saved, index, systems)
            });
            let _ = sender.send(Outcome::Saved(outcome));
            wake.request_repaint();
        });
        self.job = Some(Job {
            receiver,
            cancel: Arc::new(AtomicBool::new(false)),
            sources: None,
        });
    }

    /// A suggested group's choice: this session only.
    fn change_session(&mut self, work: usize, game: Option<i64>, context: &egui::Context) {
        let (Some(built), None) = (&self.built, &self.job) else {
            return;
        };
        for file in built.index.works[work]
            .editions
            .iter()
            .flat_map(|edition| &edition.files)
        {
            self.session.remove(&file.game);
        }
        self.session.extend(game);
        let pins = built
            .saved
            .as_ref()
            .map(|saved| saved.pins.clone())
            .unwrap_or_default();
        let decisions = built
            .saved
            .as_ref()
            .map(|saved| saved.systems.clone())
            .unwrap_or_default();
        let current = built.systems.clone();
        let index = built.index.clone();
        let session = self.session.clone();
        let wake = context.clone();
        let (sender, receiver) = channel();
        super::backend::spawn_worker(move || {
            let index = with_choices(&index, &pins, &session);
            let systems = current.map(|current| current.rebuilt(&index, &decisions));
            let _ = sender.send(Outcome::Chosen(index, systems));
            wake.request_repaint();
        });
        self.job = Some(Job {
            receiver,
            cancel: Arc::new(AtomicBool::new(false)),
            sources: None,
        });
    }

    /// The mount table, read once a second at most.
    fn storage(&mut self) -> Arc<StorageMap> {
        match &self.mounts {
            Some((read, map)) if read.elapsed().as_secs() < 1 => map.clone(),
            _ => {
                let map = Arc::new(StorageMap::load());
                self.mounts = Some((std::time::Instant::now(), map.clone()));
                map
            }
        }
    }

    fn toggle_expanded(&mut self, work: &Work) {
        let key = work_key(work);
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.version += 1;
    }

    /// `base` with one row per game. `None` while the view is off or not
    /// worked out yet: the caller shows every game.
    pub(super) fn project(
        &mut self,
        base: &Arc<Vec<usize>>,
        library: &Library,
    ) -> Option<Arc<Vec<usize>>> {
        if !self.view.enabled {
            self.projection = None;
            return None;
        }
        let built = self.built.as_ref()?;
        if !library
            .edition_sources
            .as_ref()
            .is_some_and(|sources| Arc::ptr_eq(sources, &built.sources))
        {
            return None;
        }
        if let Some(projection) = &self.projection
            && Arc::ptr_eq(&projection.base, base)
            && projection.version == self.version
        {
            return Some(projection.rows.clone());
        }
        let (rows, leads) = project(base, library, &built.index, &self.expanded);
        let (rows, group_leads, group_rows) = match &built.systems {
            Some(systems) if self.view.across_systems => systems::regroup(
                rows,
                library,
                &built.index,
                &systems.view,
                &self.expanded_groups,
            ),
            _ => (rows, HashMap::new(), HashMap::new()),
        };
        let rows = Arc::new(rows);
        self.projection = Some(Projection {
            base: base.clone(),
            version: self.version,
            rows: rows.clone(),
            leads: Arc::new(leads),
            group_leads: Arc::new(group_leads),
            group_rows: Arc::new(group_rows),
        });
        Some(rows)
    }

    fn is_lead(&self, game: i64) -> bool {
        self.projection
            .as_ref()
            .is_some_and(|projection| projection.leads.contains(&game))
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn work_key(work: &Work) -> i64 {
    work.editions
        .iter()
        .flat_map(|edition| &edition.files)
        .map(|file| file.game)
        .min()
        .unwrap_or_default()
}

fn in_mounted_archive(class: StorageClass) -> bool {
    class == StorageClass::Virtual
}

/// The games One per Game may group as versions of one another. An
/// installed game is never one of them: it is not a file EmuWiz may set
/// aside.
pub(super) fn version_candidates(library: &Library) -> impl Iterator<Item = &Game> {
    library
        .games
        .iter()
        .filter(|game| !game.is_installed_game())
}

fn inputs(library: &Library, sources: &Sources) -> Vec<GameInput> {
    let storage = StorageMap::load();
    version_candidates(library)
        .map(|game| {
            use archivefs_core::game_identity_view::{GameIdentityView, RELEASE_SERIAL_KINDS};
            // Finished-scan report only: the same rule as Save Manager.
            let view = GameIdentityView::build(
                game.archive.identity_report.as_ref(),
                !game.inspection_incomplete,
                &[],
                &[],
            );
            GameInput {
                id: game.archive.id,
                file_stem: game
                    .archive
                    .absolute_path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                path: game.archive.absolute_path.clone(),
                platform: (game.platform != UNKNOWN_PLATFORM).then(|| game.platform.clone()),
                missing: game.not_here().is_some(),
                unavailable: game.unavailable(),
                size: game.archive.size_bytes,
                virtual_path: in_mounted_archive(storage.class_of(&game.archive.absolute_path)),
                verified: sources
                    .verified
                    .get(&game.archive.id)
                    .cloned()
                    .unwrap_or_default(),
                verified_serials: view.verified_values(RELEASE_SERIAL_KINDS),
                release_qualifiers: view.release_qualifiers(),
            }
        })
        .collect()
}

/// The MAME EmuWiz launches, or the one on the search path.
fn mame_program() -> Option<PathBuf> {
    use crate::emulator_setup_overrides::{EmulatorPathOverrides, OverridableEmulator};
    EmulatorPathOverrides::load()
        .executable(OverridableEmulator::Mame)
        .map(std::path::Path::to_path_buf)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .filter(|folder| folder.is_absolute())
                .map(|folder| folder.join("mame"))
                .find(|file| file.is_file())
        })
}

/// The folders that hold the library's arcade sets, and the MAME to ask.
/// No game folder is looked at here.
pub(super) fn arcade_folders(library: &Library) -> super::mame_collection_health::PlayableSetup {
    let games: HashMap<i64, PathBuf> = library
        .games
        .iter()
        .filter(|game| game.platform.eq_ignore_ascii_case("arcade"))
        .map(|game| (game.archive.id, game.archive.absolute_path.clone()))
        .collect();
    let collections: std::collections::BTreeSet<PathBuf> = games
        .values()
        .filter_map(|path| Some(path.parent()?.to_path_buf()))
        .collect();
    super::mame_collection_health::PlayableSetup {
        executable: mame_program(),
        collections: collections.into_iter().collect(),
        games,
    }
}

/// What decides where MAME would look for a set. No game folder is looked at
/// here.
fn mame_setup(library: &Library) -> Option<load::MameSetup> {
    let executable = mame_program()?;
    let files = library
        .games
        .iter()
        .filter(|game| game.platform.eq_ignore_ascii_case("arcade"))
        .map(|game| {
            let file = load::MameFile {
                path: game.archive.absolute_path.clone(),
                is_folder: ArchiveKind::from_storage(&game.archive.archive_kind)
                    == Some(ArchiveKind::ArcadeSetDirectory),
            };
            (game.archive.id, file)
        })
        .collect();
    Some(load::MameSetup {
        executable,
        extras: crate::arcade_mame_probe::extra_rompath_lines(),
        files,
    })
}

#[allow(clippy::too_many_arguments)]
fn build(
    library: &Library,
    sources: Arc<Sources>,
    evidence: Option<Arc<Evidence>>,
    options: Options,
    across: bool,
    path: Result<PathBuf, String>,
    session: &HashSet<i64>,
    stop: &AtomicBool,
) -> Result<Built, String> {
    let started = std::time::Instant::now();
    let evidence = match evidence {
        Some(evidence) => evidence,
        None => {
            let wanted: HashSet<String> = sources
                .verified
                .values()
                .flatten()
                .map(|entry| entry.source_id.clone())
                .collect();
            let missing: HashSet<i64> = library
                .games
                .iter()
                .filter(|game| game.not_here().is_some())
                .map(|game| game.archive.id)
                .collect();
            let loaded = load::load_evidence(
                &sources.database,
                &sources.catalogues,
                &wanted,
                mame_setup(library).as_ref(),
                &missing,
                &|| stop.load(Ordering::Relaxed),
            )
            .map_err(|error| error.to_string())?;
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            Arc::new(loaded)
        }
    };
    let evidence = match options.suggested && evidence.name_catalogues.is_none() {
        false => evidence,
        true => {
            let mut with_names = Evidence::clone(&evidence);
            let systems: HashSet<String> = library
                .games
                .iter()
                .filter(|game| {
                    game.platform != UNKNOWN_PLATFORM
                        && !archivefs_core::editions::no_suggestions(&game.platform)
                })
                .map(|game| game.platform.clone())
                .collect();
            with_names.name_catalogues = load::load_name_catalogues(
                &sources.catalogues,
                &systems,
                &mut with_names.notes,
                &|| stop.load(Ordering::Relaxed),
            );
            if stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            Arc::new(with_names)
        }
    };
    let loaded_ms = started.elapsed().as_millis();
    let saved = path.and_then(|path| preferences::load_at(&path));
    let pins = saved
        .as_ref()
        .map(|saved| saved.pins.clone())
        .unwrap_or_default();
    let mut index = build_index(&inputs(library, &sources), &evidence, options, &pins);
    apply_session(&mut index, session);
    index.recount();
    log::debug!(
        "gui_v2 one per game: {} games in {} groups; evidence {loaded_ms} ms, total {} ms",
        library.games.len(),
        index.works.len(),
        started.elapsed().as_millis()
    );
    if stop.load(Ordering::Relaxed) {
        return Err("stopped".into());
    }
    let systems = across.then(|| systems::load(library, &sources, &index, &saved));
    Ok(Built {
        sources,
        evidence,
        options,
        saved,
        index: Arc::new(index),
        across,
        systems,
    })
}

fn apply_session(index: &mut EditionIndex, session: &HashSet<i64>) {
    for game in session {
        if let Some(at) = index.work_index(*game)
            && index.works[at].kind.session_choice_only()
        {
            // A version whose files went missing is never the one shown.
            let work = &index.works[at];
            let chosen = work
                .edition_of(*game)
                .filter(|edition| work.editions[*edition].playability != Playability::Unavailable);
            index.works[at].chosen = chosen;
        }
    }
}

fn with_choices(index: &EditionIndex, pins: &[Pin], session: &HashSet<i64>) -> Arc<EditionIndex> {
    let mut index = index.clone();
    preferences::apply_pins(&mut index, pins);
    apply_session(&mut index, session);
    index.recount();
    Arc::new(index)
}

/// Games no catalogue placed whose file names say they are discs of one
/// game (`Name (Disc 1)`, `Name (Disc 2)`, with or without `Name.m3u`) in
/// one folder of one system: each maps to the row that stands for the set,
/// the playlist when there is one, else the first disc. A name is only a
/// hint: this folds rows in the list and never makes the discs verified.
fn disc_folds(base: &[usize], library: &Library, index: &EditionIndex) -> HashMap<usize, usize> {
    use archivefs_core::editions::tokens::edition_tokens;
    // (system, folder, game name without its disc) -> (disc number or 0 for a playlist, position)
    let mut sets: HashMap<(String, PathBuf, String), Vec<(u32, usize)>> = HashMap::new();
    let mut placed_sets: HashSet<(String, PathBuf, String)> = HashSet::new();
    for at in base {
        let game = &library.games[*at];
        let placed = index.work_index(game.archive.id).is_some();
        let path = &game.archive.absolute_path;
        let (Some(stem), Some(folder)) = (path.file_stem(), path.parent()) else {
            continue;
        };
        let stem = stem.to_string_lossy();
        let playlist = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8"));
        let lower = stem.to_ascii_lowercase();
        if !playlist
            && !(lower.contains("(disc") || lower.contains("(disk") || lower.contains("(cd"))
        {
            continue;
        }
        let tokens = edition_tokens(&stem);
        let key = (
            game.platform.clone(),
            folder.to_path_buf(),
            tokens.edition_key.to_lowercase(),
        );
        if placed {
            // Catalogue-placed discs already make one row of their own.
            if tokens.disc.is_some() {
                placed_sets.insert(key);
            }
            continue;
        }
        let number = match (&tokens.disc, playlist) {
            (Some(disc), _) => disc.number.max(1),
            (None, true) => 0,
            (None, false) => continue,
        };
        sets.entry(key).or_default().push((number, *at));
    }
    let mut folds = HashMap::new();
    for (key, mut members) in sets {
        // A playlist beside discs a catalogue placed is not a game of its own.
        if placed_sets.contains(&key) {
            for (number, at) in &members {
                if *number == 0 {
                    folds.insert(*at, usize::MAX);
                }
            }
            continue;
        }
        let mut numbers: Vec<u32> = members.iter().map(|(n, _)| *n).filter(|n| *n > 0).collect();
        numbers.sort_unstable();
        let distinct = {
            let mut once = numbers.clone();
            once.dedup();
            once.len()
        };
        // Two files claiming one disc is a question for the person, not a
        // set to fold: every file stays listed.
        if distinct < 2 || distinct != numbers.len() {
            continue;
        }
        // The playlist (0) leads, else the lowest disc.
        members.sort();
        let lead = members[0].1;
        for (_, at) in members {
            folds.insert(at, lead);
        }
    }
    folds
}

/// One row per game from the games that match the view, keeping its order.
/// A game whose shown version does not match, but another version does, is
/// listed by the version that matches. Expanded games list every file.
fn project(
    base: &[usize],
    library: &Library,
    index: &EditionIndex,
    expanded: &HashSet<i64>,
) -> (Vec<usize>, HashSet<i64>) {
    let mut in_base = vec![false; library.games.len()];
    for at in base {
        in_base[*at] = true;
    }
    let mut leads_of: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut rows = Vec::with_capacity(base.len());
    let mut leads = HashSet::new();
    let folded = disc_folds(base, library, index);
    for at in base {
        let id = library.games[*at].archive.id;
        let Some(work_at) = index.work_index(id) else {
            // The discs of one multi-disc game, and its playlist, are one
            // row; every file is still there under All Games.
            if folded.get(at).is_none_or(|lead| lead == at) {
                rows.push(*at);
            }
            continue;
        };
        let work = &index.works[work_at];
        let shown = leads_of.entry(work_at).or_insert_with(|| {
            let position = |game: &i64| library.by_id.get(game).copied();
            let mut shown: Vec<(bool, usize)> = work
                .shown()
                .into_iter()
                .filter_map(|edition| {
                    work.editions[edition]
                        .files
                        .iter()
                        .filter_map(|file| Some((file.missing, position(&file.game)?)))
                        .find(|(_, found)| in_base[*found])
                })
                .collect();
            // Otherwise the first of its versions that matches; a missing file
            // only when none that is there does.
            if shown.iter().all(|(missing, _)| *missing)
                && let Some(other) = work
                    .editions
                    .iter()
                    .flat_map(|edition| &edition.files)
                    .filter_map(|file| Some((file.missing, position(&file.game)?)))
                    .filter(|(_, found)| in_base[*found])
                    .min_by_key(|(missing, _)| *missing)
                && (shown.is_empty() || !other.0)
            {
                shown = vec![other];
            }
            shown
                .into_iter()
                .map(|(_, found)| found)
                .collect::<Vec<_>>()
        });
        if !shown.contains(at) || leads.contains(&id) {
            continue;
        }
        rows.push(*at);
        leads.insert(id);
        let last = shown
            .iter()
            .all(|lead| leads.contains(&library.games[*lead].archive.id));
        if last && expanded.contains(&work_key(work)) {
            rows.extend(
                work.editions
                    .iter()
                    .flat_map(|edition| &edition.files)
                    .filter_map(|file| library.by_id.get(&file.game).copied())
                    .filter(|file| !shown.contains(file)),
            );
        }
    }
    (rows, leads)
}

fn count(value: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        thousands(value),
        if value == 1 { one } else { many }
    )
}

/// What a present edition may claim about its discs. A same-serial group has
/// no catalogue or disc count behind it, so it is playable but never called
/// complete. Play is not refused for this.
fn completeness_note(work: &Work) -> Option<&'static str> {
    (work.kind == WorkKind::SameSerial && work.completeness_unknown)
        .then_some("Playable — disc completeness unknown")
}

/// The button on a game's card: how many versions there are.
fn badge_text(work: &Work, expanded: bool) -> String {
    let (here, missing, unavailable) = (
        work.here_count(),
        work.missing_count(),
        work.unavailable_count(),
    );
    // One game on several discs reads "2 discs", not "2 files".
    let disc_count = match work.editions.as_slice() {
        [only] if only.files.len() > 1 && only.files.iter().all(|file| file.disc.is_some()) => {
            Some(only.files.len())
        }
        _ => None,
    };
    let mut what = match work.available_editions() {
        1 if disc_count.is_some() && here > 0 => count(disc_count.unwrap_or(0), "disc", "discs"),
        0 if unavailable > 0 => "Not available now".to_string(),
        0 => "Missing".to_string(),
        1 => count(here, "file", "files"),
        editions => count(editions, "version", "versions"),
    };
    if here > 0 && missing > 0 {
        what.push_str(&format!(", {} missing", thousands(missing)));
    }
    if here > 0 && unavailable > 0 {
        what.push_str(&format!(", {} not available", thousands(unavailable)));
    }
    // A same-serial group always says so, also when tied or chosen.
    let serial = match (work.kind, work.revision_unverified) {
        (WorkKind::SameSerial, true) => "Same serial — revision not verified · ",
        (WorkKind::SameSerial, false) => "Same serial · ",
        _ => "",
    };
    let prefix = if work.is_tie() {
        "Tie · "
    } else if work.chosen.is_some() {
        "Chosen · "
    } else if work.kind == WorkKind::Suggested && disc_count.is_none() {
        "Suggested · "
    } else if work.kind == WorkKind::SameSerial {
        ""
    } else if work.by_name() > 0 && disc_count.is_none() {
        "Some by name · "
    } else {
        ""
    };
    format!(
        "{prefix}{serial}{what} {}",
        if expanded { "–" } else { "+" }
    )
}

/// What tells one version apart, in a few words.
fn edition_facts(edition: &Edition) -> String {
    let tokens = &edition.tokens;
    let mut facts = Vec::new();
    if !tokens.regions.is_empty() {
        facts.push(tokens.regions.join(", "));
    }
    facts.push(language_text(tokens));
    if let Some(revision) = tokens.revision {
        let mut text = format!("Revision {}", revision.major);
        if revision.minor > 0 {
            text.push_str(&format!(".{}", revision.minor));
        }
        if revision.letter.is_ascii_alphabetic() {
            text.push(revision.letter);
        }
        facts.push(text);
    }
    facts.push(tokens.class.label().into());
    if tokens.rerelease {
        facts.push("Re-release".into());
    }
    if tokens.alternate {
        facts.push("Alternate".into());
    }
    if edition.bad_dump || tokens.bad_dump {
        facts.push("Marked as a bad or uncertain copy".into());
    }
    facts.join(" · ")
}

fn short_facts(edition: &Edition) -> String {
    edition
        .tokens
        .regions
        .first()
        .cloned()
        .unwrap_or_else(|| "Another version".into())
}

/// The catalogue's answer and the installed MAME's, kept apart.
fn arcade_text(evidence: &Evidence, edition: &Edition) -> String {
    let Some(file) = evidence.arcade_files.get(&edition.first_game()) else {
        return String::new();
    };
    let catalogue = evidence
        .arcade_sets
        .get(&file.set_name)
        .map_or("", |set| set.mame_version.as_str());
    let mut text = format!(
        "MAME {catalogue} catalogue: {}.",
        if file.complete {
            "every file of the set is here"
        } else {
            "files of the set are missing"
        }
    );
    let Some(version) = &evidence.installed_mame else {
        text.push_str(" Installed MAME: not checked.");
        return text;
    };
    text.push_str(&format!(" Installed MAME {version}: "));
    let Some(check) = evidence.arcade_checks.get(&edition.first_game()) else {
        text.push_str("not checked.");
        return text;
    };
    if !check.known {
        text.push_str("does not know this set.");
        return text;
    }
    if !check.runnable {
        text.push_str("not a game it can run.");
    } else if check.not_working {
        text.push_str("says this set does not work.");
    } else if check.seen_failing {
        text.push_str("this set did not start in an earlier check.");
    } else if !check.has_files() {
        let mut missing = Vec::new();
        if check.missing_roms > 0 {
            missing.push(count(check.missing_roms, "ROM", "ROMs"));
        }
        if !check.missing_disks.is_empty() {
            missing.push(format!("disk image {}", check.missing_disks.join(", ")));
        }
        text.push_str(&format!(
            "it needs files that were not found ({}).",
            missing.join("; ")
        ));
    } else {
        let differing = check.differing_roms + check.differing_chips;
        text.push_str(if differing > 0 {
            "nothing it needs is missing, but files differ from the ones it lists, so MAME may warn. EmuWiz has not started it."
        } else if check.unchecked.is_empty() {
            "the files it needs were found. EmuWiz has not started it."
        } else {
            "nothing it needs is known to be missing. EmuWiz has not started it."
        });
        if check.imperfect {
            text.push_str(" MAME marks it as imperfect.");
        }
    }
    let list = |sets: &std::collections::BTreeSet<String>| {
        sets.iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !check.unchecked.is_empty() {
        text.push_str(&format!(
            " There but not checked: {}.",
            list(&check.unchecked)
        ));
    }
    if check.disks_present > 0 {
        text.push_str(" Disk image contents are not checked.");
    }
    if !check.uses.is_empty() {
        text.push_str(&format!(
            " Also needs files from: {}. Keep those sets.",
            list(&check.uses)
        ));
    }
    text
}

fn evidence_text(evidence: FileEvidence) -> &'static str {
    match evidence {
        FileEvidence::Verified => "Verified against its catalogue",
        FileEvidence::ArcadeSet => "Arcade set audit (contents not verified)",
        FileEvidence::SameSerial => {
            "Same serial read from the file itself as another file (contents not compared)"
        }
        FileEvidence::SuggestedName => "Grouped by name only",
        FileEvidence::SuspectedCopy => "Same name as another file (contents not compared)",
        FileEvidence::SameNameAndSize => {
            "Same name and size as another file (contents not compared)"
        }
    }
}

fn group_text(work: &Work, evidence: &Evidence) -> String {
    match (work.kind, &work.work_ref) {
        (WorkKind::Catalogue, Some(linked)) => {
            let mut text = format!(
                "The verified versions are linked as one game by the catalogue {}. Verified means the file's contents match; the link itself is the catalogue's.",
                linked.catalogue
            );
            match work.by_name() {
                0 => {}
                1 => text.push_str(
                    " 1 file is here by its name only: suggested, not linked or checked.",
                ),
                files => text.push_str(&format!(
                    " {} files are here by their names only: suggested, not linked or checked.",
                    thousands(files)
                )),
            }
            text
        }
        (WorkKind::Arcade, _) => {
            let version = evidence
                .arcade_sets
                .values()
                .map(|set| set.mame_version.as_str())
                .next()
                .unwrap_or_default();
            format!(
                "These sets are linked as one game by the MAME {version} catalogue. A complete set there is not proof that it runs in the MAME you have installed, so the two are shown apart."
            )
        }
        (WorkKind::SameSerial, _) => "Same serial: each file here reads the same serial from its own content. A serial alone does not prove one revision, so a file whose revision was not read is shown as its own version. No catalogue lists these files, the contents were not compared, and other discs are not known. This grouping never makes cheats, save states or saves fit another file.".into(),
        _ if work
            .editions
            .iter()
            .any(|edition| edition.evidence == FileEvidence::Verified) =>
        {
            "Suggested group: one version is verified; the others only have names that look alike."
                .into()
        }
        _ => "Suggested group: the names look alike. Nothing here was checked.".into(),
    }
}

impl App {
    /// The list Browse & Play draws: every game, or one row per game.
    /// Favourites and collections list the exact copies they were made of.
    pub(super) fn one_per_game_rows(
        &mut self,
        context: &egui::Context,
        base: Arc<Vec<usize>>,
    ) -> Arc<Vec<usize>> {
        if !self.one_per_game.view.enabled {
            self.one_per_game.stop_building();
            return base;
        }
        if self.collections.scoped().is_some() {
            return base;
        }
        let library = self.library.clone();
        self.one_per_game.ensure(&library, context);
        self.one_per_game.project(&base, &library).unwrap_or(base)
    }

    /// A disproved match stops counting here too: the old index is not shown
    /// again and is made anew without it.
    pub(super) fn forget_edition_match(&mut self, id: i64) {
        let Some(sources) = self
            .library
            .edition_sources
            .as_ref()
            .filter(|sources| sources.verified.contains_key(&id))
        else {
            return;
        };
        let mut sources = Sources::clone(sources);
        sources.verified.remove(&id);
        let sources = Some(Arc::new(sources));
        Arc::make_mut(&mut self.library).edition_sources = sources.clone();
        self.one_per_game.current = sources;
        self.one_per_game.version += 1;
    }

    /// All Games / One per Game, and its options.
    pub(super) fn one_per_game_bar(&mut self, ui: &mut egui::Ui) {
        let before = self.one_per_game.view;
        ui.horizontal_wrapped(|ui| self.one_per_game_controls(ui));
        self.one_per_game_view_changed(before);
    }

    /// The View choices themselves, drawn into the row they are given (the
    /// Library puts them on the collections row to save a line of height).
    pub(super) fn one_per_game_controls(&mut self, ui: &mut egui::Ui) {
        let scoped = self.collections.scoped().is_some();
        let view = &mut self.one_per_game.view;
        ui.label("View:");
        for (value, text, hint) in [
            (
                false,
                "All Games",
                "Every file in your library, one row each.",
            ),
            (
                true,
                "One per Game",
                "One row per game. Every other version stays available under it.",
            ),
        ] {
            if ui
                .add(egui::Button::new(text).selected(view.enabled == value))
                .on_hover_text(hint)
                .clicked()
            {
                view.enabled = value;
            }
        }
        if !view.enabled {
            return;
        }
        if scoped {
            ui.label("Favourites and collections always list the exact files in them.");
            return;
        }
        ui.menu_button("Options", |ui| {
                ui.set_min_width(330.0);
                ui.checkbox(&mut view.suggested, "Also suggest groups by name");
                ui.small("Off by default. These groups come from file names, installed catalogues' names and file sizes; contents are never compared, so they are not proof of anything. Their choices last until you close EmuWiz. Arcade and ZX Spectrum games are never grouped by name.");
                ui.add_space(theme::SPACE_XS);
                ui.checkbox(
                    &mut view.prefer_english_translations,
                    "Prefer a verified English translation",
                );
                ui.small("Off by default. Only when your library has no official English release of the game and the translation is verified and complete.");
                ui.add_space(theme::SPACE_XS);
                ui.checkbox(
                    &mut view.across_systems,
                    "Group the same game across systems",
                );
                ui.small("Off by default. One row for a game you have on several systems, opening on the system you prefer; every system stays one click away. Only games you confirm are grouped. Suggestions come from RomM's game ids, never from names alone.");
            });
        if view.across_systems && ui.button("Same game on several systems").clicked() {
            self.one_per_game.review_open = true;
        }
        if ui.button("Counts by system").clicked() {
            self.one_per_game.counts_open = true;
        }
        if self.one_per_game.index().is_none() && self.one_per_game.busy() {
            ui.spinner();
            ui.label("Working out which files are the same game…");
        } else if let Some((_, error)) = self.one_per_game.failed.as_ref().filter(|(sources, _)| {
            self.one_per_game
                .current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, sources))
        }) {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Showing all games: editions could not be worked out ({error})."),
            );
        }
    }

    /// Records a change of the View choices made since `before`.
    pub(super) fn one_per_game_view_changed(&mut self, before: ViewPreferences) {
        if self.one_per_game.view != before {
            self.one_per_game.version += 1;
            self.browse_play_reset_scroll();
            // A choice made while settings still load is not undone by them.
            self.interacted = true;
            self.preferences_dirty = Some(std::time::Instant::now());
        }
    }

    pub(super) fn edition_notices_bar(&mut self, ui: &mut egui::Ui) {
        if self.one_per_game.view.enabled && self.collections.scoped().is_none() {
            self.edition_notices(ui);
        }
    }

    /// Saved choices that do not apply, and settings that cannot be read.
    fn edition_notices(&mut self, ui: &mut egui::Ui) {
        let state = &self.one_per_game;
        let warn = ui.visuals().warn_fg_color;
        if let Some(message) = &state.message {
            ui.colored_label(warn, message);
        }
        let Some(built) = state.index().and(state.built.as_ref()) else {
            return;
        };
        match &built.saved {
            Err(error) => {
                ui.colored_label(
                    warn,
                    format!(
                        "Your saved versions could not be read, so the automatic choice is shown. The file was left as it is. ({error})"
                    ),
                );
            }
            Ok(saved) if saved.read_only => {
                ui.label("Your saved versions were made by a newer EmuWiz. They apply, but cannot be changed here.");
            }
            Ok(_) => {}
        }
        let problems = &built.index.pin_problems;
        if !problems.is_empty() {
            let text = match problems.as_slice() {
                [one] => format!(
                    "Your saved version needs attention: {}. {}",
                    one.pin.edition.name, one.reason
                ),
                _ => format!(
                    "{} need attention. See Counts by system.",
                    count(problems.len(), "saved version", "saved versions")
                ),
            };
            ui.colored_label(warn, text);
        }
    }

    /// The card's versions button, or which version an expanded row is.
    /// Returns the button so a focused one counts as focus on its card.
    pub(super) fn edition_badge(&mut self, ui: &mut egui::Ui, game: i64) -> Option<egui::Response> {
        if !self.one_per_game.view.enabled || self.collections.scoped().is_some() {
            return None;
        }
        let index = self.one_per_game.index()?.clone();
        if let Some((group, member)) = self.one_per_game.group_member_row(game) {
            let member = &group.members[member];
            let text = format!("Also on {}", member.platform);
            ui.add(
                egui::Label::new(
                    RichText::new(text)
                        .size(theme::METADATA_SIZE)
                        .background_color(ui.visuals().extreme_bg_color),
                )
                .selectable(false),
            )
            .on_hover_text(format!("{} — the same game, grouped by you", group.title));
            return None;
        }
        let group = self
            .group_badge_prefix(game)
            .map(|(text, hover, expanded)| {
                let id = self
                    .one_per_game
                    .group_lead(game)
                    .map(|(g, _)| g.saved.id.clone());
                (text, hover, expanded, id)
            });
        let Some(work) = index.work(game) else {
            let (text, hover, expanded, id) = group?;
            let response = ui
                .add(
                    egui::Button::new(
                        RichText::new(format!("{text} {}", if expanded { "–" } else { "+" }))
                            .size(theme::METADATA_SIZE),
                    )
                    .small(),
                )
                .on_hover_text(hover);
            if response.has_focus() {
                self.one_per_game.badge_focus = Some(response.id);
            }
            if response.clicked()
                && let Some(id) = id
            {
                self.one_per_game.toggle_group(&id);
            }
            return Some(response);
        };
        if group.is_none() && !self.one_per_game.is_lead(game) {
            let edition = &work.editions[work.edition_of(game)?];
            ui.add(
                egui::Label::new(
                    RichText::new(short_facts(edition))
                        .size(theme::METADATA_SIZE)
                        .background_color(ui.visuals().extreme_bg_color),
                )
                .selectable(false),
            )
            .on_hover_text(edition_facts(edition));
            return None;
        }
        let expanded = self.one_per_game.expanded.contains(&work_key(work));
        let (text, hover) = match &group {
            // One button for both: the systems and their versions open together.
            Some((systems, hover, _, _)) => (
                format!("{systems} · {}", badge_text(work, expanded)),
                format!("{hover}\n{}", work.reason()),
            ),
            None => (
                badge_text(work, expanded),
                format!(
                    "{}\n{}",
                    work.reason(),
                    if expanded {
                        "Hide the other versions"
                    } else {
                        "Show every version"
                    }
                ),
            ),
        };
        let response = ui
            .add(egui::Button::new(RichText::new(text).size(theme::METADATA_SIZE)).small())
            .on_hover_text(hover);
        if response.has_focus() {
            self.one_per_game.badge_focus = Some(response.id);
        }
        if response.clicked() {
            match group {
                Some((_, _, group_expanded, Some(id))) => {
                    self.one_per_game.toggle_group(&id);
                    if expanded == group_expanded {
                        self.one_per_game.toggle_expanded(work);
                    }
                }
                _ => self.one_per_game.toggle_expanded(work),
            }
        }
        Some(response)
    }

    /// Whether the list reserves room for [`Self::edition_badge`].
    pub(super) fn has_edition_badge(&self, game: i64) -> bool {
        self.one_per_game.view.enabled
            && self.collections.scoped().is_none()
            && (self
                .one_per_game
                .index()
                .is_some_and(|index| index.work_index(game).is_some())
                || self.one_per_game.group_lead(game).is_some()
                || self.one_per_game.group_member_row(game).is_some())
    }

    /// Every version of a game, why one is shown first, and choosing another.
    /// The same in All Games and One per Game.
    pub(super) fn editions_panel(&mut self, ui: &mut egui::Ui, game: &Game) {
        let library = self.library.clone();
        if library.edition_sources.is_none() {
            return;
        }
        self.one_per_game.ensure(&library, ui.ctx());
        let Some(built) = self
            .one_per_game
            .index()
            .and(self.one_per_game.built.as_ref())
        else {
            if self.one_per_game.busy() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for other versions of this game…");
                });
            }
            return;
        };
        let (index, evidence) = (built.index.clone(), built.evidence.clone());
        let id = game.archive.id;
        self.systems_panel(ui, game);
        let Some(work_at) = index.work_index(id) else {
            // Nothing to choose between: Blue leaves the empty answer out.
            if !crate::ui::theme::blue_profile(ui)
                && let Some(reason) = index.alone_reason(id)
            {
                ui.label(RichText::new("Versions").strong());
                ui.label(format!("No other versions shown. {}.", reason.label()));
            }
            return;
        };
        let work = &index.works[work_at];
        let mut open = None;
        let mut choose = None;
        let mut reset = false;
        let idle = !self.one_per_game.busy();
        ui.push_id(("v2_editions", id), |ui| {
            ui.label(
                RichText::new(format!(
                    "Versions: {} in {}",
                    work.editions.len(),
                    count(work.here_count(), "file", "files")
                ))
                .strong(),
            );
            if work.missing_count() > 0 {
                ui.label(format!(
                    "Also {} of files that were missing when last checked. They are not versions to play.",
                    count(work.missing_count(), "record", "records")
                ));
            }
            if work.unavailable_count() > 0 {
                ui.label(format!(
                    "Also {} on storage that is not connected, not responding or not confirmed.",
                    count(work.unavailable_count(), "file", "files")
                ));
            }
            ui.add(egui::Label::new(group_text(work, &evidence)).wrap());
            ui.add(egui::Label::new(work.reason()).wrap());
            if let Some(problem) = index
                .pin_problems
                .iter()
                .find(|problem| work.work_ref.as_ref().is_some_and(|w| w.same_work(&problem.pin.work)))
            {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "Your saved version {} is not used: {} It is kept until you choose again or reset.",
                        problem.pin.edition.name, problem.reason
                    ),
                );
                reset |= ui
                    .add_enabled(idle, egui::Button::new("Forget the saved version"))
                    .clicked();
            }
            if work.chosen.is_some()
                && ui
                    .add_enabled(idle, egui::Button::new("Reset to the automatic choice"))
                    .clicked()
            {
                reset = true;
            }
            let storage = self.one_per_game.storage();
            let shown_first = work.shown();
            let order = shown_first
                .iter()
                .copied()
                .chain((0..work.editions.len()).filter(|at| !shown_first.contains(at)));
            for at in order {
                let edition = &work.editions[at];
                ui.push_id(at, |ui| {
                    ui.separator();
                    let shown = work.shown().contains(&at);
                    ui.add(
                        egui::Label::new(RichText::new(&edition.name).strong()).wrap(),
                    );
                    let mut lines = Vec::new();
                    lines.push(edition_facts(edition));
                    lines.push(evidence_text(edition.evidence).to_string());
                    for evidence in [FileEvidence::SameNameAndSize, FileEvidence::SuspectedCopy] {
                        let files = edition
                            .files
                            .iter()
                            .filter(|file| file.evidence == evidence && !file.missing)
                            .count();
                        if files > 0 && edition.evidence != evidence {
                            lines.push(format!("{}: {}", thousands(files), evidence_text(evidence)));
                        }
                    }
                    let copies = edition.checked_copies();
                    if copies > 0 {
                        lines.push(count(copies, "extra copy", "extra copies"));
                    }
                    let missing = edition
                        .files
                        .iter()
                        .filter(|file| file.missing && !file.unavailable)
                        .count();
                    if missing > 0 && missing < edition.files.len() {
                        lines.push(count(missing, "record of a missing file", "records of missing files"));
                    }
                    if edition.duplicate_disc {
                        lines.push("Duplicate disc: two files claim the same disc".into());
                    }
                    match edition.playability {
                        Playability::Present => {
                            if let Some(note) = completeness_note(work) {
                                lines.push(note.into());
                            }
                        }
                        Playability::Uncertain => {
                            lines.push("Files differ from what the installed MAME expects, or were not checked".into());
                        }
                        Playability::Incomplete => lines.push("Files are missing or not available".into()),
                        Playability::DoesNotRun => {
                            lines.push("The installed MAME does not run it".into());
                        }
                        Playability::Unavailable
                            if edition.files.iter().any(|file| file.unavailable) =>
                        {
                            lines.push("Its storage is not connected, not responding or not confirmed".into());
                        }
                        Playability::Unavailable => {
                            lines.push("Its files were missing when last checked".into());
                        }
                    }
                    ui.add(egui::Label::new(RichText::new(lines.join(" · ")).small()).wrap());
                    if work.kind == WorkKind::Arcade {
                        let text = arcade_text(&evidence, edition);
                        ui.add(egui::Label::new(RichText::new(text).small()).wrap());
                    }
                    if shown {
                        ui.small(if work.is_tie() { "Tied" } else { "Shown first" });
                    } else if let Some(why) = work.not_chosen(at) {
                        ui.small(why);
                    }
                    ui.horizontal_wrapped(|ui| {
                        let can = match work.kind {
                            kind if kind.session_choice_only() => Ok(()),
                            _ => preferences::pin_for(work, at).map(|_| ()),
                        };
                        if edition.playability != Playability::Unavailable
                            && work.chosen != Some(at)
                            && work.editions.len() > 1
                        {
                            let button = ui.add_enabled(
                                idle && can.is_ok(),
                                egui::Button::new("Choose this version"),
                            );
                            let button = match can {
                                Err(why) => button.on_disabled_hover_text(why),
                                Ok(()) if work.kind.session_choice_only() => button
                                    .on_hover_text("Until you close EmuWiz: this group's choice is not saved"),
                                Ok(()) => button,
                            };
                            if button.clicked() {
                                choose = Some(at);
                            }
                        }
                        for file in edition.files.iter().take(24) {
                            let Some(other) = library.game(file.game) else {
                                continue;
                            };
                            let mut name = match &file.disc {
                                Some(disc) => format!("Open disc {}", disc.number),
                                None => "Open".into(),
                            };
                            if let Some(why) = other.not_here() {
                                name.push_str(&format!(" ({})", why.to_lowercase()));
                            } else if in_mounted_archive(
                                storage.class_of(&other.archive.absolute_path),
                            ) {
                                name.push_str(" (in a mounted archive or remote folder)");
                            } else if file.evidence == FileEvidence::SameNameAndSize {
                                name.push_str(" (same name and size)");
                            } else if file.evidence == FileEvidence::SuspectedCopy {
                                name.push_str(" (same name)");
                            }
                            if ui
                                .add_enabled(file.game != id, egui::Button::new(name))
                                .on_hover_text(other.archive.absolute_path.display().to_string())
                                .on_disabled_hover_text("This file")
                                .clicked()
                            {
                                open = Some(file.game);
                            }
                        }
                        if edition.files.len() > 24 {
                            let more = &edition.files[24..];
                            ui.menu_button(format!("{} more", more.len()), |ui| {
                                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                                    for file in more {
                                        let Some(other) = library.game(file.game) else {
                                            continue;
                                        };
                                        let path = other.archive.absolute_path.display();
                                        if ui
                                            .add_enabled(
                                                file.game != id,
                                                egui::Button::new(path.to_string()),
                                            )
                                            .clicked()
                                        {
                                            open = Some(file.game);
                                            ui.close();
                                        }
                                    }
                                });
                            });
                        }
                    });
                });
            }
        });
        if let Some(message) = &self.one_per_game.message {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
        if let Some(at) = choose {
            match preferences::pin_for(work, at) {
                Ok((work, edition)) => {
                    self.one_per_game.change_pin(work, Some(edition), ui.ctx());
                }
                Err(_) if work.kind.session_choice_only() => {
                    let game = work.editions[at].first_game();
                    self.one_per_game
                        .change_session(work_at, Some(game), ui.ctx());
                }
                Err(why) => self.one_per_game.message = Some(why.into()),
            }
        } else if reset {
            match &work.work_ref {
                Some(work) => self.one_per_game.change_pin(work.clone(), None, ui.ctx()),
                None => self.one_per_game.change_session(work_at, None, ui.ctx()),
            }
        }
        if let Some(game) = open {
            self.go(Route::Game(game));
        }
    }

    /// The selected game's line in Browse & Play.
    pub(super) fn edition_summary(&mut self, ui: &mut egui::Ui, game: &Game) {
        if !self.one_per_game.view.enabled || self.collections.scoped().is_some() {
            return;
        }
        let Some(index) = self.one_per_game.index().cloned() else {
            return;
        };
        if index.work_index(game.archive.id).is_none() {
            return;
        }
        ui.add_space(theme::SPACE_SM);
        ui.separator();
        self.editions_panel(ui, game);
    }

    pub(super) fn edition_counts_window(&mut self, context: &egui::Context) {
        if !self.one_per_game.counts_open {
            return;
        }
        let index = self.one_per_game.index().cloned();
        let notes = self
            .one_per_game
            .built
            .as_ref()
            .map(|built| built.evidence.notes.clone())
            .unwrap_or_default();
        let mut open = true;
        let mut forget = None;
        let mut close = false;
        let idle = !self.one_per_game.busy();
        egui::Window::new("One per Game by system")
            .id(egui::Id::new("v2_edition_counts"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .vscroll(true)
            .hscroll(true)
            // As wide as the screen allows: the table's last column (By name)
            // is wider now that text is larger, and should not hide behind a
            // horizontal scroll bar when the window has room.
            .default_width((context.content_rect().width() - 80.0).clamp(600.0, 1500.0))
            .max_height((context.content_rect().height() - 120.0).max(200.0))
            .show(context, |ui| {
                close = ui.button("Close").clicked();
                let Some(index) = &index else {
                    ui.label("Not worked out yet.");
                    return;
                };
                ui.label("Families come from catalogue or MAME links. Suggested groups come from names only. Verified files, arcade set audits and suggestions are counted apart. A missing record is a file that was gone when last checked; it is included in Files and Rows. The list hides it unless you show missing games. Files on storage that is not connected, not responding or not confirmed are not counted as missing and stay listed; point at a system to see how many.");
                for note in &notes {
                    ui.colored_label(ui.visuals().warn_fg_color, note);
                }
                for problem in &index.pin_problems {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!("{}: {}", problem.pin.edition.name, problem.reason),
                        );
                        if ui
                            .add_enabled(idle, egui::Button::new("Forget").small())
                            .clicked()
                        {
                            forget = Some(problem.pin.work.clone());
                        }
                    });
                }
                for renamed in &index.renamed_pins {
                    ui.label(format!("Catalogue renamed your chosen version: {renamed}. Its contents are unchanged."));
                }
                counts_table(ui, index);
            });
        if let Some(work) = forget {
            self.one_per_game.change_pin(work, None, context);
        }
        if !open || close {
            self.one_per_game.counts_open = false;
        }
    }
}

fn counts_table(ui: &mut egui::Ui, index: &EditionIndex) {
    ui.spacing_mut().interact_size.y = theme::SPACE_LG;
    egui::Grid::new("v2_edition_counts_grid")
        .striped(true)
        .show(ui, |ui| {
            for heading in [
                "System",
                "Files",
                "Missing records",
                "Rows",
                "Catalogue families",
                "MAME families",
                "Suggested",
                "Ties",
                "Verified files",
                "Arcade sets",
                "By name",
                "Copies by name",
                "On their own",
            ] {
                ui.strong(heading);
            }
            ui.end_row();
            let mut systems: Vec<_> = index.systems.iter().collect();
            systems.sort_by_key(|(name, counts)| (std::cmp::Reverse(counts.files), *name));
            for (name, counts) in systems {
                ui.label(name).on_hover_text(format!(
                    "{} not available now: storage not connected, not responding or not confirmed",
                    count(counts.unavailable, "file", "files")
                ));
                let grouped = |evidence| counts.grouped.get(&evidence).copied().unwrap_or(0);
                for value in [
                    counts.files,
                    counts.missing,
                    counts.rows,
                    counts.catalogue_families,
                    counts.arcade_families,
                    counts.suggested_groups,
                    counts.ties,
                    grouped(FileEvidence::Verified),
                    grouped(FileEvidence::ArcadeSet),
                    grouped(FileEvidence::SuggestedName),
                    grouped(FileEvidence::SuspectedCopy) + grouped(FileEvidence::SameNameAndSize),
                ] {
                    ui.label(thousands(value));
                }
                let alone: usize = counts.alone.values().sum();
                ui.label(thousands(alone)).on_hover_text(
                    counts
                        .alone
                        .iter()
                        .map(|(reason, files)| format!("{}: {}", reason.label(), thousands(*files)))
                        .collect::<Vec<_>>()
                        .join("\n"),
                );
                ui.end_row();
            }
        });
}

#[cfg(test)]
#[path = "one_per_game_tests.rs"]
mod tests;
