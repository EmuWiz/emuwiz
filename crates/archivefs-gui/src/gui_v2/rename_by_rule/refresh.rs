//! The list follows the saved checks by itself. When a check has ended, here
//! or on any other page, only the games whose saved checks changed get their
//! rows made again, in place: the list, its place, the filter, the ticks and
//! the typed names stay, no game is read and the library is not loaded again.
//!
//! A game an earlier check already settled (also before EmuWiz was started)
//! says so on its row, and is not offered the same check a second time.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use archivefs_core::dat::bulk_verify::GameVerdict;
use archivefs_core::dat::rom_organisation::name_sources::{
    CHECKED_NO_ANSWER, NO_VERIFIED_NAME, NameSource, PreviewControl, RuleGame, RuleRow,
    SAME_NAME_IN_LIST, preview_rows_again,
};

use super::RuleState;
use super::check_games::{GameOutcome, outcome_for};

/// The list is looked over for changed checks at most this often, however
/// often a background check saves.
const LOOK_EVERY: Duration = Duration::from_secs(3);
/// The same while a check on this page runs: it is saving to the library.
const LOOK_EVERY_WHILE_CHECKING: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Refresh {
    /// Rows to make again whatever their marks say, and whether the check on
    /// this page has just said what it found for that game.
    wanted: HashMap<PathBuf, bool>,
    /// Games the person just answered for: their rows are made again once the
    /// library has the answer.
    being_saved: Vec<(PathBuf, Receiver<()>)>,
    /// Some check saved something: look which games of the list it touched.
    look: bool,
    /// A catalogue changed: what was said of the games without a name may no
    /// longer hold, though nothing saved about them changed.
    look_at_unnamed: bool,
    looked_at: Option<Instant>,
    running: Option<Running>,
    /// What was saved about each game's checks when its row was made.
    marks: HashMap<PathBuf, u64>,
    /// The choices the rows on show were made with.
    made_with: Option<(NameSource, HashMap<PathBuf, NameSource>, bool)>,
    /// The rows are new: ask what earlier checks already settled.
    answers_due: bool,
    answers: Option<(Answers, Arc<AtomicBool>)>,
    /// Games whose answer comes from an earlier check.
    from_saved: Vec<PathBuf>,
}

type Answers = Receiver<Vec<(PathBuf, GameOutcome)>>;

struct Running {
    /// Rows the person waits for (their check has just ended).
    asked: HashMap<PathBuf, bool>,
    receiver: Receiver<Msg>,
    control: Arc<PreviewControl>,
}

enum Msg {
    /// Rows made so far.
    Rows(Vec<RuleRow>),
    Done(Result<Found, String>),
}

#[derive(Default)]
struct Found {
    /// The games whose saved checks, or whose catalogues, had changed.
    changed: HashSet<PathBuf>,
    marks: HashMap<PathBuf, u64>,
}

impl Refresh {
    /// Rows are being brought up to date after something the person did.
    pub fn asked(&self) -> bool {
        !self.wanted.is_empty() || self.running.as_ref().is_some_and(|r| !r.asked.is_empty())
    }

    /// Something is under way or due, so the window must look again.
    pub fn pending(&self) -> bool {
        self.asked()
            || !self.being_saved.is_empty()
            || self.look
            || self.running.is_some()
            || self.answers.is_some()
    }

    pub(super) fn hold(&self, hold: bool) {
        if let Some(running) = &self.running {
            running.control.paused.store(hold, Ordering::Relaxed);
        }
    }

    pub(super) fn held(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.control.paused.load(Ordering::Relaxed))
    }

    fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.control.cancel.store(true, Ordering::Relaxed);
        }
        if let Some((_, cancel)) = self.answers.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl RuleState {
    /// Makes the rows of these games again from what is saved now, in place.
    /// For something that changed what is known of them without a check.
    #[cfg_attr(not(test), allow(dead_code))] // for the page's own actions
    pub fn refresh_rows(&mut self, paths: impl IntoIterator<Item = PathBuf>) {
        for path in paths {
            self.refresh.wanted.entry(path).or_insert(false);
        }
    }

    /// [`Self::refresh_rows`] for one game, once `saved` has said that what
    /// was answered for it is in the library.
    pub(super) fn row_due_when_saved(&mut self, path: PathBuf, saved: Receiver<()>) {
        self.refresh.being_saved.push((path, saved));
    }

    /// [`Self::refresh_rows`] after the check on this page: what it found for
    /// each game is kept.
    pub(super) fn refresh_checked(&mut self, paths: Vec<PathBuf>) {
        self.refresh
            .wanted
            .extend(paths.into_iter().map(|path| (path, true)));
        // The check may have settled other games of the list too (a disc of a
        // set, a file that is on it twice).
        self.refresh.look = true;
    }

    /// Some check has saved results: the games of the list it touched get new
    /// rows when the page is next looked at.
    pub fn saved_checks_changed(&mut self) {
        self.refresh.look = true;
    }

    /// The library count has just finished: a preview made before it may hold
    /// games that were "not checked yet" only because the count had not got
    /// there. Those rows are judged again from what is saved now, on their own
    /// (no rebuild of the rest, nothing pressed).
    pub fn count_arrived(&mut self) {
        if self.rows.iter().any(|row| {
            row.preview
                .as_ref()
                .err()
                .is_some_and(|why| why == NO_VERIFIED_NAME)
        }) {
            self.refresh.look_at_unnamed = true;
            self.refresh.look = true;
        }
    }

    #[cfg(test)]
    pub(super) fn will_look_at_unnamed(&self) -> bool {
        self.refresh.look && self.refresh.look_at_unnamed
    }

    /// A catalogue arrived or changed, whatever page is open: the games still
    /// without a name are judged again, and a system whose list arrived is
    /// offered its check.
    pub fn catalogues_changed(&mut self) {
        self.away_for_catalogues = true;
        self.refresh.look_at_unnamed = true;
        self.refresh.look = true;
    }

    /// A whole preview replaces the rows: nothing of the old ones is kept.
    pub(super) fn begin_whole_preview(&mut self) {
        self.refresh.stop();
        let earlier = std::mem::take(&mut self.refresh.from_saved);
        self.check_games.forget(&earlier);
        self.refresh = Refresh {
            made_with: Some((self.source(), self.overrides.clone(), self.with_folder)),
            ..Default::default()
        };
    }

    /// The whole preview has ended; `marks` were read as its rows were made.
    pub(super) fn whole_preview_done(&mut self, marks: HashMap<PathBuf, u64>) {
        self.refresh.marks = marks;
        self.refresh.answers_due = true;
    }

    /// The rows are handed to a rename: none may change any more.
    pub(super) fn forget_refresh(&mut self) {
        self.refresh.stop();
        self.refresh = Refresh::default();
    }

    /// Some rows are handed to a rename and the others stay: what the others
    /// were made with is kept, and they are looked over again afterwards.
    pub(super) fn pause_refresh(&mut self) {
        self.refresh.stop();
        self.refresh.look = true;
    }

    /// Every frame, whatever page is open.
    pub(super) fn poll_refresh(&mut self) {
        self.poll_answers();
        self.take_new_rows();
        // Rows made again after results moved: checks may be offered again.
        if self.check_games.settling() && !self.refresh.pending() {
            self.check_games.set_settling(false);
        }
        let wanted = &mut self.refresh.wanted;
        self.refresh.being_saved.retain(|(path, saved)| {
            let waiting = matches!(saved.try_recv(), Err(TryRecvError::Empty));
            if !waiting {
                wanted.entry(path.clone()).or_insert(false);
            }
            waiting
        });
        if !self.refresh.wanted.is_empty() && !self.busy_with_other_work() {
            // An open "Rename N games?" would count the old rows.
            self.confirming = false;
            self.start_refresh();
        }
    }

    /// Every frame the page is drawn: work nobody waits for.
    pub(super) fn refresh_while_shown(&mut self) {
        if self.rows.is_empty()
            || self.rows_held()
            || self.refresh.asked()
            || self.confirming
            || self.refresh.running.is_some()
        {
            return;
        }
        let checking = self.check_games.busy();
        let every = if checking {
            LOOK_EVERY_WHILE_CHECKING
        } else {
            LOOK_EVERY
        };
        let rested = self
            .refresh
            .looked_at
            .is_none_or(|at| at.elapsed() >= every);
        if self.refresh.look && rested {
            self.start_refresh();
        } else if self.refresh.answers_due && self.refresh.answers.is_none() && !checking {
            self.refresh.answers_due = false;
            self.start_answers();
        }
    }

    fn start_refresh(&mut self) {
        let asked = std::mem::take(&mut self.refresh.wanted);
        self.refresh.look = false;
        let unnamed: Vec<PathBuf> = if std::mem::take(&mut self.refresh.look_at_unnamed) {
            self.rows
                .iter()
                .filter(|row| {
                    let why = row.preview.as_ref().err();
                    why.is_some_and(|why| {
                        why == NO_VERIFIED_NAME || why.starts_with(CHECKED_NO_ANSWER)
                    })
                })
                .map(|row| row.source.clone())
                .collect()
        } else {
            Vec::new()
        };
        self.refresh.looked_at = Some(Instant::now());
        // A refresh nobody waits for is replaced; its games are found again,
        // as the marks are only taken over with its rows.
        if let Some(earlier) = self.refresh.running.take() {
            earlier.control.cancel.store(true, Ordering::Relaxed);
            self.refresh.look = true;
            self.refresh.look_at_unnamed = true;
        }
        let Some((source, overrides, with_folder)) = self.refresh.made_with.clone() else {
            return;
        };
        if self.rows.is_empty() {
            return;
        }
        let (database, _, saves) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let games: Vec<RuleGame> = self
            .rows
            .iter()
            .map(|row| RuleGame {
                path: row.source.clone(),
                title: row.title.clone(),
                platform: self.system_of_row(&row.source),
            })
            .collect();
        // Where the other rows go, and the rows refused only because another
        // game of the list takes their name: that may be over now.
        let places: HashMap<PathBuf, PathBuf> = self
            .rows
            .iter()
            .filter_map(|row| {
                let preview = row.preview.as_ref().ok()?;
                Some((row.source.clone(), preview.destination.clone()))
            })
            .collect();
        let same_name: Vec<PathBuf> = self
            .rows
            .iter()
            .filter(|row| {
                let why = row.preview.as_ref().err();
                why.is_some_and(|why| why.starts_with(SAME_NAME_IN_LIST))
            })
            .map(|row| row.source.clone())
            .collect();
        let before = self.refresh.marks.clone();
        let must: HashSet<PathBuf> = asked.keys().cloned().collect();
        let control = Arc::new(PreviewControl {
            collection_mounts: archivefs_core::dat::archive_mounts::ArchiveMounts::load(),
            ..Default::default()
        });
        let (sender, receiver) = channel();
        let theirs = control.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let rows = sender.clone();
            let work = || -> Result<Found, String> {
                let db = archivefs_core::Database::open_read_only(&database)
                    .map_err(|error| format!("Could not open the library: {error}"))?;
                let paths: Vec<PathBuf> = games.iter().map(|game| game.path.clone()).collect();
                let marks = db
                    .dat_evidence_marks(&paths)
                    .map_err(|error| error.to_string())?;
                let changed: HashSet<PathBuf> = paths
                    .into_iter()
                    .filter(|path| marks.get(path) != before.get(path))
                    .chain(unnamed)
                    .collect();
                let mut wanted: HashSet<PathBuf> = changed.union(&must).cloned().collect();
                if wanted.is_empty() {
                    return Ok(Found {
                        marks,
                        ..Default::default()
                    });
                }
                wanted.extend(same_name);
                let kept = places
                    .into_iter()
                    .filter(|(path, _)| !wanted.contains(path))
                    .map(|(_, place)| place)
                    .collect();
                let lists = (!cfg!(test))
                    .then(archivefs_core::dat::reaudit::ReauditCatalogues::load_default)
                    .and_then(Result::ok);
                let catalogues = lists
                    .as_ref()
                    .map(|loaded| loaded.configured())
                    .unwrap_or_default();
                let systems_of = super::arcade_systems_of(&games);
                preview_rows_again(
                    &db,
                    &games,
                    &wanted,
                    kept,
                    &source,
                    &overrides,
                    &catalogues,
                    1,
                    &saves,
                    with_folder,
                    &theirs,
                    &mut |mut made| {
                        archivefs_core::dat::arcade_titles::name_rows(
                            &mut made,
                            |path| systems_of.get(path).map(String::as_str),
                            lists.as_ref(),
                            &catalogues,
                        );
                        super::titles::read_package_kinds(&made);
                        super::titles::probe_read_only(&made);
                        let _ = rows.send(Msg::Rows(made));
                    },
                );
                Ok(Found { changed, marks })
            };
            let _ = sender.send(Msg::Done(work()));
        });
        self.refresh.running = Some(Running {
            asked,
            receiver,
            control,
        });
    }

    /// The game's system; a playlist that leads its discs has theirs.
    fn system_of_row(&self, path: &std::path::Path) -> String {
        match self.platforms.get(path) {
            Some(platform) => platform.clone(),
            None => self
                .last_games
                .iter()
                .find(|game| game.path.parent() == path.parent())
                .map(|game| game.platform.clone())
                .unwrap_or_default(),
        }
    }

    fn take_new_rows(&mut self) {
        // Rows never change under an open question or a rename.
        if self.confirming || self.rows_held() {
            return;
        }
        let Some(running) = &self.refresh.running else {
            return;
        };
        // Everything that has arrived is put in the list together: a look
        // through a large library for each of a hundred small parts held the
        // window for 17 seconds.
        let mut made: HashMap<PathBuf, RuleRow> = HashMap::new();
        let ended = loop {
            match running.receiver.try_recv() {
                Ok(Msg::Rows(rows)) => {
                    made.extend(rows.into_iter().map(|row| (row.source.clone(), row)));
                }
                Ok(Msg::Done(result)) => break Some(result),
                Err(TryRecvError::Empty) => break None,
                Err(TryRecvError::Disconnected) => {
                    break Some(Err(
                        "The names could not be brought up to date. Choose Preview again.".into(),
                    ));
                }
            }
        };
        self.show_new_rows(made);
        let Some(result) = ended else {
            return;
        };
        let Some(running) = self.refresh.running.take() else {
            return;
        };
        let found = match result {
            Ok(found) => found,
            Err(reason) => {
                // Only said when someone waits for it.
                if !running.asked.is_empty() {
                    self.message = Some(reason);
                }
                return;
            }
        };
        self.refresh.marks = found.marks;
        // What was said of a game before its new check no longer holds.
        let outdated: Vec<PathBuf> = found
            .changed
            .iter()
            .chain(running.asked.keys())
            .filter(|path| running.asked.get(*path) != Some(&true))
            .cloned()
            .collect();
        self.check_games.forget(&outdated);
    }

    /// Rows made again take the place of the old ones, each where it was.
    fn show_new_rows(&mut self, mut made: HashMap<PathBuf, RuleRow>) {
        let mut any = false;
        for old in &mut self.rows {
            if made.is_empty() {
                break;
            }
            if let Some(mut row) = made.remove(&old.source) {
                super::titles::hold_back_file_rename(&mut row);
                *old = row;
                any = true;
            }
        }
        if any {
            self.rows_made_again();
            self.refresh.answers_due = true;
        }
    }

    /// What is being done, and how far it is, never only that something is.
    pub(super) fn working_words(&self) -> String {
        let doing = if self.applying.is_some() {
            "Renaming the games.".into()
        } else if self.undoing.is_some() {
            "Putting the old names back.".into()
        } else if self.check_games.finishing() {
            "Every game is read and the names found are in the list. EmuWiz is putting the discs of multi-disc games in order, which can take a few minutes.".into()
        } else if self.check_games.busy() {
            "Checking the games against the catalogue. The names found appear in the list as it goes.".into()
        } else if self.previewing.is_some() {
            "Working out the new names.".into()
        } else if let Some(running) = self
            .refresh
            .running
            .as_ref()
            .filter(|r| !r.asked.is_empty())
        {
            let done = running.control.done.load(Ordering::Relaxed);
            format!(
                "Putting the new names in the list: {done} of {} games.",
                self.rows.len()
            )
        } else if self.refresh.asked() {
            "Putting the new names in the list.".into()
        } else {
            "Working.".to_string()
        };
        format!("{doing} You can leave this page.")
    }

    /// The rows still said to wait for a check, with nothing known of them.
    fn unanswered(&self) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter(|row| {
                let why = row.preview.as_ref().err();
                why.is_some_and(|why| why == NO_VERIFIED_NAME)
                    && self.check_games.outcome_of(&row.source).is_none()
            })
            .map(|row| row.source.clone())
            .collect()
    }

    fn start_answers(&mut self) {
        let paths = self.unanswered();
        if paths.is_empty() || cfg!(test) {
            return;
        }
        let Ok((database, _, _)) = self.locations() else {
            return;
        };
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let theirs = cancel.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            // Without an answer the check is offered, as for any other game.
            let found = saved_answers(&database, paths, &theirs).unwrap_or_else(|why| {
                log::debug!("rename: earlier checks could not be read: {why}");
                Vec::new()
            });
            let _ = sender.send(found);
        });
        self.refresh.answers = Some((receiver, cancel));
    }

    fn poll_answers(&mut self) {
        let Some((receiver, _)) = &self.refresh.answers else {
            return;
        };
        match receiver.try_recv() {
            Ok(found) => {
                self.refresh.answers = None;
                self.take_answers(found);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.refresh.answers = None,
        }
    }

    pub(super) fn take_answers(&mut self, found: Vec<(PathBuf, GameOutcome)>) {
        let open: HashSet<PathBuf> = self.unanswered().into_iter().collect();
        for (path, outcome) in found {
            if open.contains(&path) {
                self.check_games.set_outcome(path.clone(), outcome);
                self.refresh.from_saved.push(path);
            }
        }
    }
}

fn saved_answers(
    database: &std::path::Path,
    paths: Vec<PathBuf>,
    cancel: &AtomicBool,
) -> Result<Vec<(PathBuf, GameOutcome)>, String> {
    let inventory =
        crate::dat_catalogue_picker::load_inventory_snapshot().map_err(|e| e.to_string())?;
    let ids: Vec<(PathBuf, i64)> = {
        let db = archivefs_core::Database::open_read_only(database).map_err(|e| e.to_string())?;
        let find = || {
            let of = |path: PathBuf| {
                let id = db.find_archive_id_by_absolute_path(&path).ok().flatten()?;
                Some((path, id))
            };
            paths.into_iter().filter_map(of).collect()
        };
        db.with_path_lookup(find).map_err(|e| e.to_string())?
    };
    let games = ids.iter().map(|(_, id)| *id).collect();
    let settled = archivefs_core::dat::bulk_verify::settled_before(
        database,
        &games,
        inventory.inputs(),
        cancel,
    )?;
    Ok(ids
        .into_iter()
        .filter_map(|(path, id)| Some((path, settled_outcome(settled.get(&id)?)?)))
        .collect())
}

/// An answer that holds is never "could not be checked": its reason is one no
/// second check changes.
pub(super) fn settled_outcome(verdict: &GameVerdict) -> Option<GameOutcome> {
    outcome_for(Some(verdict)).map(|outcome| match outcome {
        GameOutcome::Waiting(_) => GameOutcome::NotProvenByLists,
        other => other,
    })
}

#[cfg(test)]
mod joined_tests {
    use super::*;

    fn row(path: &str, why: &str) -> RuleRow {
        RuleRow {
            source: PathBuf::from(path),
            title: "Game".into(),
            current: "Game.bin".into(),
            proposed: None,
            agreed: None,
            candidates: Vec::new(),
            preview: Err(why.into()),
            refusal: None,
        }
    }

    /// Rows made again come in many small parts. A look through the list for
    /// each held the window for 17 seconds on 142,664 games: what has arrived
    /// is put in together, each row in its own place, the newest answer last.
    #[test]
    fn rows_made_again_in_many_parts_are_put_in_the_list_together() {
        let mut state = RuleState {
            rows: (0..300).map(|n| row(&format!("/g/{n}"), "old")).collect(),
            ..Default::default()
        };
        let (sender, receiver) = channel();
        for n in 0..200 {
            let part = vec![row(&format!("/g/{n}"), "new"), row("/g/250", "first")];
            sender.send(Msg::Rows(part)).unwrap();
        }
        sender
            .send(Msg::Rows(vec![
                row("/g/250", "last"),
                row("/g/not here", "new"),
            ]))
            .unwrap();
        state.refresh.running = Some(Running {
            asked: HashMap::new(),
            receiver,
            control: Arc::default(),
        });
        state.take_new_rows();
        assert_eq!(state.times_made_again(), 1, "one look for all the parts");
        assert_eq!(state.rows.len(), 300);
        for (n, row) in state.rows.iter().enumerate() {
            assert_eq!(row.source, PathBuf::from(format!("/g/{n}")));
            let why = row.preview.as_ref().err().unwrap();
            let expected = match n {
                0..200 => "new",
                250 => "last",
                _ => "old",
            };
            assert_eq!(why, expected, "row {n}");
        }
        assert!(state.refresh.running.is_some(), "it goes on");
        drop(sender);
        state.take_new_rows();
        assert!(state.refresh.running.is_none());
    }
}
