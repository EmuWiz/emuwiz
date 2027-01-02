//! Gives games their real titles by itself, once the library is complete
//! (owner, 2027-01-02: "I am not going to approve thousands of titles
//! individually."). Arcade sets take the title their list gives the set;
//! Amiga installs the one their own file gives. Only titles that are still
//! the file's name are replaced, only where nothing speaks against it, and
//! only the title shown: no file is renamed, nothing counts as verified.
//!
//! It saves to the library unasked, so it keeps to what every such save
//! does: not beside the person's own work or a game, not while another
//! EmuWiz could write, and a library backup before the first time.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use archivefs_core::automatic_titles::{
    self as rules, InsideOffer, Listed, Sorted, TitleDoubt, TitleFacts, Untitled,
};
use archivefs_core::dat::arcade_titles::ArcadeTitles;
use archivefs_core::dat::rename_policy::system_keeps_file_names;
use archivefs_core::library_titles::{TitleOrigin, clean_new_title};

use super::browse_play::thousands;
use super::library::{Game, Library, SharedLibrary};

/// After a pass that could not save: when to ask again.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// After a library backup that could not be made: what stopped it, such as a
/// full disk, is seldom gone a minute later, and trying reads the library.
const BACK_UP_AGAIN: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Default)]
pub(super) struct AutomaticTitles {
    /// A library has arrived that was not gone through yet.
    due: bool,
    /// A background check found something; gone through once, when it ends.
    after_check: bool,
    not_before: Option<Instant>,
    running: Option<(u64, Receiver<Result<Done, Left>>)>,
    /// The person began something: nothing more is saved by this pass.
    give_way: Arc<AtomicBool>,
    reload: bool,
}

/// What a pass did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Done {
    /// Titles set, by system.
    pub set: BTreeMap<String, usize>,
    pub for_review: usize,
    /// Old titles saved for an Undo that was cut off; the pass ends there.
    pub put_back: usize,
}

/// Why the library is read again after titles were set.
pub(super) const RELOAD_REASON: &str = "games got their real titles";

/// Why a pass saved nothing, or nothing more.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Left {
    /// Other work goes first: asked again after a while.
    Later(String),
    Failed(String),
    /// The library backup could not be made: again much later.
    NoBackup(String),
}

type TitlesBySystem = HashMap<String, Arc<ArcadeTitles>>;

/// What a pass needs from outside; its own in a test.
pub(super) struct Around<'a> {
    pub database: &'a Path,
    pub receipts: &'a Path,
    /// The titles each of these systems' list gives its sets.
    pub arcade: &'a dyn Fn(&BTreeSet<String>) -> TitlesBySystem,
    /// The lists in use, as one text.
    pub lists: &'a dyn Fn() -> String,
    pub may_save: &'a dyn Fn() -> Result<(), String>,
    pub backup: &'a dyn Fn(&Path) -> Result<(), String>,
    pub give_way: &'a AtomicBool,
    /// Why somebody seems to be playing, if so.
    pub playing: &'a dyn Fn() -> Option<String>,
}

/// Marks the titles files give from inside that are not to be used by
/// themselves. All of them together: whether two files claim one title can
/// only be seen that way.
pub(super) fn judge(library: &mut Library, facts: Arc<TitleFacts>) {
    let doubts = {
        let offers: Vec<InsideOffer<'_>> = library
            .games
            .iter()
            .filter_map(|game| {
                let known = game.title_without_read.as_deref()?;
                known.stands_beside_no_match().then_some(InsideOffer {
                    id: game.archive.id,
                    path: &game.archive.absolute_path,
                    title: &known.title,
                })
            })
            .collect();
        rules::inside_title_doubts(&offers, &facts)
    };
    for game in &mut library.games {
        game.title_doubt = doubts.get(&game.archive.id).copied();
    }
    library.title_facts = facts;
}

fn untitled(game: &Game) -> Untitled {
    Untitled {
        id: game.archive.id,
        path: game.archive.absolute_path.clone(),
        title: game.title.clone(),
        system: game.system_name().to_owned(),
    }
}

/// The set a check found in this file, when it is not the one it is named for.
fn another_set(game: &Game, set: &str) -> bool {
    game.verified_content
        .as_ref()
        .is_some_and(|found| !found.names.is_empty() && !found.names.iter().any(|n| n == set))
}

/// Goes through the library once and sets what may be set. Reads no game.
pub(super) fn pass(library: &Library, around: &Around<'_>) -> Result<Done, Left> {
    let give_way = || {
        if around.give_way.load(Ordering::Relaxed) {
            return Err(Left::Later("other work goes first".into()));
        }
        if let Some(game) = (around.playing)() {
            return Err(Left::Later(format!("a game is running: {game}")));
        }
        (around.may_save)().map_err(Left::Later)
    };
    let failed = |error: archivefs_core::ArchiveFsError| Left::Failed(error.to_string());
    // Before anything large is read beside a game.
    if let Some(game) = (around.playing)() {
        return Err(Left::Later(format!("a game is running: {game}")));
    }
    let mut facts = TitleFacts::read(around.receipts);
    if facts.unsettled() {
        // EmuWiz was closed in the middle: History lists the change, with its
        // Undo, if it reached the library.
        give_way()?;
        let settled = archivefs_core::Database::open_existing(around.database)
            .map_err(failed)?
            .settle_title_changes(around.receipts);
        if settled != Default::default() {
            // `library` still shows the other titles: it is read again first.
            let mut done = Done {
                put_back: settled.put_back,
                ..Done::default()
            };
            for (system, count) in settled.set {
                *done
                    .set
                    .entry(system.unwrap_or("other".into()))
                    .or_default() += count;
            }
            return Ok(done);
        }
        facts = TitleFacts::read(around.receipts);
    }
    if facts.unread() {
        return Err(Left::Failed(
            "a record of earlier title changes cannot be read".into(),
        ));
    }
    let open: Vec<&Game> = library
        .games
        .iter()
        .filter(|game| game.titled_by_its_file() && !game.known_missing())
        .collect();
    let inside: Vec<(&Game, &str)> = open
        .iter()
        .filter_map(|game| Some((*game, game.title_from_inside()?)))
        .collect();
    // What a check proved, by the whole contents of the file. An arcade set's
    // listed name is its file name, so its title comes from the list below.
    // A checksum saved without its date names a game the same way, unproved.
    let listed: Vec<(&Game, Vec<String>, TitleOrigin)> = open
        .iter()
        .filter(|game| !system_keeps_file_names(Some(&game.platform)))
        .filter_map(|game| {
            if let Some((title, list)) = game.title_from_saved_checksum() {
                let from = format!("a saved checksum in {list}");
                let from = TitleOrigin::SuggestedCatalogue(from);
                return Some((*game, vec![title.to_owned()], from));
            }
            let list = game.dat_exact.filter(|_| !game.dat_proof_invalidated)?;
            let names = game.verified_content.as_ref()?.names.clone();
            let from = format!(
                "its verified match in {}",
                list.unwrap_or("the lists in use")
            );
            Some((*game, names, TitleOrigin::VerifiedCatalogue(from)))
        })
        .collect();
    let mut arcade: Vec<&Game> = open
        .iter()
        .copied()
        .filter(|game| system_keeps_file_names(Some(&game.platform)))
        .collect();
    // Nothing new since nothing better was found: the list is not read.
    let lists = (!arcade.is_empty()).then(|| (around.lists)());
    let ids = |games: &[&Game]| games.iter().map(|game| game.archive.id).collect::<Vec<_>>();
    if let Some(lists) = &lists
        && rules::was_asked(
            around.receipts,
            &rules::asked_key(ids(&arcade).into_iter(), lists),
        )
    {
        arcade.clear();
    }
    if inside.is_empty() && listed.is_empty() && arcade.is_empty() {
        return Ok(Done::default());
    }
    let paths: HashSet<PathBuf> = (inside.iter().map(|(game, _)| *game))
        .chain(listed.iter().map(|(game, _, _)| *game))
        .chain(arcade.iter().copied())
        .map(|game| game.archive.absolute_path.clone())
        .collect();
    // An answer about a game's name stands. When they cannot be read, none
    // can be respected: nothing is set.
    let decided: HashSet<PathBuf> = archivefs_core::Database::open_read_only(around.database)
        .and_then(|database| database.name_candidates_at(&paths))
        .map_err(failed)?
        .into_iter()
        .filter(|saved| saved.decision.is_some())
        .map(|saved| saved.path)
        .collect();
    let mut sorted = Sorted::default();
    for (game, title) in inside {
        let offer = clean_new_title(title).ok().map(|title| {
            let from = TitleOrigin::DetectedFromFile("the game's own file".into());
            (title, from)
        });
        let decided = decided.contains(&game.archive.absolute_path);
        sorted.take(untitled(game), offer, game.title_doubt, &facts, decided);
    }
    for (game, names, from) in listed {
        let path = &game.archive.absolute_path;
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let (title, doubt) = match rules::listed_title(&stem, &names) {
            Listed::Same => continue,
            Listed::Set(title) => (title, None),
            Listed::Review(title, doubt) => (title, Some(doubt)),
        };
        let offer = clean_new_title(title).ok().map(|title| (title, from));
        let decided = decided.contains(path);
        sorted.take(untitled(game), offer, doubt, &facts, decided);
    }
    let mut all_read = true;
    if !arcade.is_empty() {
        let systems = arcade.iter().map(|game| game.platform.clone()).collect();
        let titles = (around.arcade)(&systems);
        // One bad moment is no answer: these games are asked about again.
        all_read = systems
            .iter()
            .all(|system: &String| titles.get(system).is_some_and(|lists| lists.all_read()));
        for game in &arcade {
            let set = game.archive.absolute_path.file_stem();
            let set = set.and_then(|stem| stem.to_str()).unwrap_or_default();
            let said = titles
                .get(&game.platform)
                .and_then(|lists| lists.said_of(set));
            let offer = said.and_then(|(title, list, _)| {
                let title = clean_new_title(title).ok()?;
                let from = format!("catalogue {list}, by the set's name");
                Some((title, TitleOrigin::SuggestedCatalogue(from)))
            });
            let doubt = if another_set(game, set) {
                Some(TitleDoubt::OtherSet)
            } else {
                said.and_then(|(_, _, differ)| differ.then_some(TitleDoubt::Several))
            };
            let decided = decided.contains(&game.archive.absolute_path);
            sorted.take(untitled(game), offer, doubt, &facts, decided);
        }
    }
    // For the log only: numbers and the program's own words.
    for ((system, doubt), count) in &sorted.for_review {
        log::info!("automatic titles: {system}: {count} for review: {doubt:?}");
    }
    for (why, counts) in [
        ("an own title or decision", &sorted.own),
        ("no better title known", &sorted.none),
    ] {
        for (system, count) in counts {
            log::info!("automatic titles: {system}: {count} left: {why}");
        }
    }
    let mut done = Done {
        for_review: sorted.for_review.values().sum(),
        ..Done::default()
    };
    let mut changed: HashSet<PathBuf> = HashSet::new();
    if sorted.to_set() > 0 {
        give_way()?;
        if !facts.any_automatic() {
            (around.backup)(around.database).map_err(|why| {
                // Given up for other work, not failed.
                if around.give_way.load(Ordering::Relaxed) {
                    Left::Later(why)
                } else {
                    Left::NoBackup(why)
                }
            })?;
        }
        let mut database =
            archivefs_core::Database::open_existing(around.database).map_err(failed)?;
        // One change, one Undo, for each system. One that is cut off is
        // finished at the next look.
        for (system, requests) in &sorted.set {
            if let Err(held) = give_way() {
                if done.set.is_empty() {
                    return Err(held);
                }
                return Ok(done);
            }
            let began = Instant::now();
            let applied = match database.apply_automatic_titles(around.receipts, system, requests) {
                Ok(applied) => applied,
                Err(why) if done.set.is_empty() => return Err(Left::Later(why)),
                Err(why) => {
                    log::warn!("automatic titles: {system}: {why}");
                    return Ok(done);
                }
            };
            log::info!(
                "automatic titles: {system}: {} set, {} skipped, {} ms",
                applied.changed,
                applied.skipped.len(),
                began.elapsed().as_millis()
            );
            let skipped: HashSet<&PathBuf> = applied.skipped.iter().map(|(path, _)| path).collect();
            changed.extend(
                requests
                    .iter()
                    .filter(|request| !skipped.contains(&request.path))
                    .map(|request| request.path.clone()),
            );
            if applied.changed > 0 {
                done.set.insert(system.clone(), applied.changed);
            }
        }
    }
    if let Some(lists) = lists.filter(|_| all_read && !arcade.is_empty()) {
        arcade.retain(|game| !changed.contains(&game.archive.absolute_path));
        let key = rules::asked_key(ids(&arcade).into_iter(), &lists);
        rules::note_asked(around.receipts, &key);
    }
    Ok(done)
}

/// The one sentence after titles were set.
pub(super) fn said(done: &Done) -> Option<String> {
    if done.put_back > 0 {
        return Some(format!(
            "An Undo that was interrupted is now finished. Old titles put back: {}.",
            thousands(done.put_back)
        ));
    }
    let total: usize = done.set.values().sum();
    if total == 0 {
        return None;
    }
    // The largest first; many systems are not all named.
    let mut by_size: Vec<(&String, usize)> = done.set.iter().map(|(s, n)| (s, *n)).collect();
    by_size.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let named = if by_size.len() > 4 { 3 } else { by_size.len() };
    let mut systems: Vec<String> = by_size[..named]
        .iter()
        .map(|(system, count)| format!("{} {system}", thousands(*count)))
        .collect();
    if let rest @ [_, ..] = &by_size[named..] {
        let count: usize = rest.iter().map(|(_, count)| count).sum();
        systems.push(format!("{} other", thousands(count)));
    }
    let systems = match systems.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => systems.join(""),
    };
    Some(if total == 1 {
        format!(
            "{systems} game now shows its real title. Its file name was not changed. Undo is in History."
        )
    } else {
        format!(
            "{systems} games now show their real titles. File names were not changed. Undo is in History."
        )
    })
}

/// The pass for the person's own library, on a worker.
fn run(library: &Library, give_way: &AtomicBool) -> Result<Done, Left> {
    use archivefs_core::dat::arcade_titles;
    super::backend::name_this_worker(c"real-titles");
    let failed = |error: archivefs_core::ArchiveFsError| Left::Failed(error.to_string());
    let sources = library
        .edition_sources
        .as_ref()
        .ok_or_else(|| Left::Failed("the library was not complete".into()))?;
    let receipts = archivefs_core::library_titles::default_title_receipt_dir().map_err(failed)?;
    pass(
        library,
        &Around {
            database: &sources.database,
            receipts: &receipts,
            arcade: &|systems| {
                let Ok(lists) = archivefs_core::dat::reaudit::ReauditCatalogues::load_default()
                else {
                    arcade_titles::lists_not_read(systems);
                    return HashMap::new();
                };
                systems
                    .iter()
                    .map(|system| {
                        let titles = arcade_titles::titles_for(system, &lists, &sources.catalogues);
                        (system.clone(), titles)
                    })
                    .collect()
            },
            lists: &|| {
                // Unreadable settings: nothing will be noted under this.
                archivefs_core::dat::reaudit::ReauditCatalogues::load_default()
                    .map(|lists| arcade_titles::lists_key(&lists, &sources.catalogues))
                    .unwrap_or_default()
            },
            may_save: &archivefs_core::dat::rename_apply::writer_gate::check,
            backup: &|path| {
                // One, also when the titles are put off after it was made.
                let made = archivefs_core::dat::auto_identify::ensure_one_backup(
                    path,
                    "automatic-titles-backup",
                    &|path| {
                        archivefs_core::create_verified_library_backup_unless_stopped(
                            path,
                            rules::AUTOMATIC_TITLES_BACKUP_PURPOSE,
                            give_way,
                        )
                    },
                )?;
                if let Some(backup) = made {
                    log::info!(
                        "automatic titles: library backup of {} bytes made first",
                        backup.size_bytes
                    );
                }
                Ok(())
            },
            give_way,
            playing: &archivefs_core::dat::gaming_guard::gaming_activity,
        },
    )
}

/// What decides whether the count and the checks wait for the titles.
#[derive(Clone, Copy, Debug)]
struct Now {
    wanted: bool,
    other_work: bool,
    game_runs: bool,
    /// It may never end, and the checks go on beside it.
    count_stands_still: bool,
}

fn go_first(now: Now) -> bool {
    now.wanted && !now.other_work && !now.game_runs && !now.count_stands_still
}

impl AutomaticTitles {
    /// Whether there is something to go through, with a background check
    /// running (`checking`) or not. A long check names games again and again:
    /// each look that sets a title has the library read, so they wait for its
    /// end.
    fn wanted(&self, checking: bool) -> bool {
        self.due || (self.after_check && !checking)
    }

    fn take_up(&mut self, checking: bool) {
        if self.wanted(checking) {
            self.due = true;
            self.after_check = false;
        }
    }

    fn may_ask_now(&self) -> bool {
        self.not_before.is_none_or(|at| Instant::now() >= at)
    }

    #[cfg(test)]
    pub(super) fn wanted_for_test(&mut self, checking: bool) -> bool {
        self.take_up(checking);
        std::mem::take(&mut self.due)
    }
}

impl super::App {
    /// A complete library is shown: its titles are gone through when
    /// nothing else is going on.
    pub(super) fn titles_are_due(&mut self) {
        self.automatic_titles.due = true;
    }

    /// Games a background check named were judged again.
    pub(super) fn titles_are_due_after_the_check(&mut self) {
        self.automatic_titles.after_check = true;
    }

    /// Titles are about to be set, which takes seconds: the count and the
    /// next check begin after it. A save waits for every long read of the
    /// library, and holds up all others while it does.
    pub(super) fn titles_go_first(&self) -> bool {
        !cfg!(test)
            && self.library.settled()
            && !self.library.results_failed()
            && !self.library.games.is_empty()
            && go_first(Now {
                wanted: self.automatic_titles.wanted(self.auto_identify.busy())
                    && self.automatic_titles.may_ask_now(),
                other_work: self.folder_names_running || self.titles_give_way(),
                game_runs: self.auto_identify.a_game_runs(),
                count_stands_still: self.auto_identify.count_stands_still(),
            })
    }

    fn titles_give_way(&self) -> bool {
        self.person_is_working()
            || self.load_job.is_some()
            || self.catalogue_being_changed()
            || self.title_history.undoing()
            || self.library_upgrade.running()
            || self.library_repair.holds_automatic_changes()
            || self.library_repair.working()
    }

    /// Every frame: begins a pass that is due, and takes what one did.
    pub(super) fn poll_automatic_titles(&mut self, ctx: &eframe::egui::Context) {
        let give_way = self.titles_give_way();
        self.automatic_titles
            .give_way
            .store(give_way, Ordering::Relaxed);
        if let Some((job, receiver)) = &self.automatic_titles.running {
            let job = *job;
            let ended = match receiver.try_recv() {
                Ok(ended) => ended,
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(500));
                    return;
                }
                Err(TryRecvError::Disconnected) => Err(Left::Failed("it stopped".into())),
            };
            self.automatic_titles.running = None;
            self.automatic_titles_ended(job, ended);
            return;
        }
        let checking = self.auto_identify.busy();
        self.automatic_titles.take_up(checking);
        // Not under test: it would read the person's own library.
        if cfg!(test)
            || !self.automatic_titles.due
            || give_way
            || self.folder_names_running
            || self.other_library_work()
            || self.auto_identify.count_goes_on()
            || self.auto_identify.a_game_runs()
            || !self.library.settled()
            || self.library.results_failed()
            || self.library.games.is_empty()
            || !self.automatic_titles.may_ask_now()
        {
            return;
        }
        self.automatic_titles.due = false;
        let job = self.activity.queue_with(
            "Giving games their real titles",
            super::routes::Route::Section(super::routes::Section::History),
            super::activity::CancelPolicy::NotCancellable,
        );
        self.activity.start(job);
        let library: SharedLibrary = Arc::clone(&self.library);
        let give_way = Arc::clone(&self.automatic_titles.give_way);
        let (sender, receiver) = std::sync::mpsc::channel();
        super::backend::spawn_worker(move || {
            let ended = run(&library, &give_way);
            drop(library);
            let _ = sender.send(ended);
        });
        self.automatic_titles.running = Some((job, receiver));
    }

    pub(super) fn automatic_titles_ended(&mut self, job: u64, ended: Result<Done, Left>) {
        use super::activity::Settled;
        let words = match ended {
            Ok(done) => said(&done),
            Err(Left::Later(why)) => {
                log::info!("automatic titles: later: {why}");
                self.automatic_titles.due = true;
                self.automatic_titles.not_before = Some(Instant::now() + ASK_AGAIN);
                None
            }
            Err(Left::NoBackup(why)) => {
                log::warn!("automatic titles: no library backup, so nothing was changed: {why}");
                self.automatic_titles.due = true;
                self.automatic_titles.not_before = Some(Instant::now() + BACK_UP_AGAIN);
                None
            }
            Err(Left::Failed(why)) => {
                log::warn!("automatic titles: nothing was changed: {why}");
                None
            }
        };
        self.activity
            .settle(job, words.clone().unwrap_or_default(), Settled::Done);
        match words {
            Some(message) => {
                self.automatic_titles.reload = true;
                super::add_to_notice(
                    &mut self.notice,
                    super::Notice {
                        message,
                        done: true,
                        technical: String::new(),
                    },
                );
            }
            None => self.activity.forget_quiet(job),
        }
    }

    /// The new titles are in the library: read it again quietly, once, and
    /// not while a review would be lost.
    pub(super) fn take_automatic_titles_reload(&mut self) -> bool {
        if self.automatic_titles.reload
            && self.load_job.is_none()
            && !self.reviewing_library_results()
        {
            self.automatic_titles.reload = false;
            self.quiet_reload = true;
            self.rename_rule.titles.behind = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
#[path = "automatic_titles_tests.rs"]
mod tests;
