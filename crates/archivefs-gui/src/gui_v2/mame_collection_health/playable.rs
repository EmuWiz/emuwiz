//! "Which arcade games can I play?": every set in the library's arcade
//! folders against the installed MAME, at the top of the MAME page.
//!
//! The list is made without running MAME on any game: it says what the files
//! amount to. "Check with MAME" then asks MAME about each game shown, one
//! after another, through the same check Play uses, so a game checked here
//! also starts without waiting. All of it runs on background workers, and the
//! last result is kept in the cache folder.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use archivefs_core::arcade_set_correction::ArcadeSetCondition as Condition;
use archivefs_core::arcade_set_correction::overview::{
    Overview, OverviewRequest, OverviewRow, SetFiles, WantedFile, overview,
};
use archivefs_core::save_continuity::play_history::{PlayHistory, PlayOutcome};
use eframe::egui;

use crate::ui::{components as widgets, theme};

const PAGE_SIZE: usize = 50;
const KEPT: &str = "overview.json";
/// How often a running check with MAME is written down.
const KEEP_EVERY: Duration = Duration::from_secs(30);
/// A game open for less was started, not played.
const PLAYED_SECONDS: i64 = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Filter {
    Files(SetFiles),
    /// MAME marks the emulation as unfinished.
    Unfinished,
    /// MAME was asked and can start it.
    CheckedPlayable,
    /// MAME was asked and cannot.
    CheckedNot,
    Played,
    /// The sets that lack only this one of the most wanted files.
    Wanted(usize),
}

/// How many of the most wanted files are named.
const WANTED_SHOWN: usize = 20;

struct Shown {
    list: Overview,
    played: HashSet<PathBuf>,
}

enum Message {
    Kept(Option<Shown>),
    Doing(String),
    Done(Result<Shown, String>),
}

/// Where the arcade games are and which MAME plays them.
#[derive(Clone, Debug, Default)]
pub(in crate::gui_v2) struct Setup {
    pub(in crate::gui_v2) executable: Option<PathBuf>,
    pub(in crate::gui_v2) collections: Vec<PathBuf>,
    /// The library's arcade games, for what the play history says of them.
    pub(in crate::gui_v2) games: HashMap<i64, PathBuf>,
}

enum Answer {
    Of(PathBuf, Condition, String),
    Ended,
}

/// A running check with MAME.
struct Check {
    receive: Receiver<Answer>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    done: usize,
    total: usize,
    kept: Instant,
}

#[derive(Default)]
pub(in crate::gui_v2) struct Playable {
    job: Option<(Receiver<Message>, Arc<AtomicBool>)>,
    check: Option<Check>,
    asked_for_kept: bool,
    doing: Option<String>,
    problem: Option<String>,
    result: Option<Arc<Overview>>,
    by_path: HashMap<PathBuf, usize>,
    played: HashSet<PathBuf>,
    counts: Counts,
    filter: Option<Filter>,
    query: String,
    offset: usize,
    /// The rows the filter and the search leave, found again only when one of
    /// them or the list changed: there can be thirty thousand.
    view: Option<Vec<usize>>,
}

/// Counted when the list changes, not for every frame.
#[derive(Default)]
struct Counts {
    /// Sets in this state, and how many of them have unfinished emulation.
    files: BTreeMap<SetFiles, (usize, usize)>,
    ready: usize,
    unfinished: usize,
    checked_playable: usize,
    checked_not: usize,
    played: usize,
}

impl Counts {
    fn of(list: &Overview, played: &HashSet<PathBuf>) -> Self {
        let mut counts = Self::default();
        for row in &list.rows {
            let files = counts.files.entry(row.files).or_default();
            files.0 += 1;
            files.1 += usize::from(row.preliminary);
            counts.ready += usize::from(row.ready());
            counts.unfinished += usize::from(row.preliminary);
            counts.checked_playable += usize::from(row.verified_playable());
            counts.checked_not += usize::from(row.verified.is_some() && !row.verified_playable());
            counts.played += usize::from(played.contains(&row.path));
        }
        counts
    }
}

impl Drop for Playable {
    fn drop(&mut self) {
        if let Some((_, cancel)) = &self.job {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(check) = &self.check {
            check.cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn read_kept(folder: &Path) -> Option<Overview> {
    serde_json::from_slice(&std::fs::read(folder.join(KEPT)).ok()?).ok()
}

fn keep(folder: &Path, result: &Overview) {
    let next = folder.join(KEPT).with_extension("json.new");
    if serde_json::to_vec(result).is_ok_and(|bytes| std::fs::write(&next, bytes).is_ok()) {
        let _ = std::fs::rename(&next, folder.join(KEPT));
    }
}

/// Games the play history shows as played to a normal end.
fn played(games: &HashMap<i64, PathBuf>) -> HashSet<PathBuf> {
    let Ok(history) = PlayHistory::open_default() else {
        return HashSet::new();
    };
    history
        .recently_played(usize::MAX)
        .iter()
        .filter(|entry| entry.outcome == PlayOutcome::Exited)
        .filter(|entry| entry.duration_seconds.unwrap_or(0) >= PLAYED_SECONDS)
        .filter_map(|entry| games.get(&entry.library_id?).cloned())
        .collect()
}

fn make_list(
    setup: &Setup,
    cancel: &AtomicBool,
    doing: &mut dyn FnMut(&str),
) -> Result<Overview, String> {
    let folder = archivefs_core::arcade_set_correction::play_folder()?;
    let executable = setup
        .executable
        .as_deref()
        .ok_or("Choose the MAME program in Emulator Setup first.")?;
    let (extras, _) = crate::arcade_mame_probe::configured_extra_rompaths();
    let library = archivefs_core::default_database_path()
        .ok()
        .filter(|path| path.is_file());
    let mut result = overview(
        &OverviewRequest {
            executable,
            folder: &folder,
            library: library.as_deref(),
            collections: &setup.collections,
            extra_rompaths: &extras,
            cancel,
        },
        doing,
    )?;
    if let Some(earlier) = read_kept(&folder) {
        result.keep_answers_of(&earlier);
    }
    keep(&folder, &result);
    Ok(result)
}

impl Playable {
    /// Makes the list anew, or only shows the one kept.
    fn start(&mut self, setup: Setup, anew: bool, context: &egui::Context) {
        let (send, receive) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.job = Some((receive, cancel.clone()));
        self.problem = None;
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let tell = |message| {
                let _ = send.send(message);
                context.request_repaint();
            };
            let shown = |list| Shown {
                list,
                played: played(&setup.games),
            };
            if anew {
                let result = make_list(&setup, &cancel, &mut |doing| {
                    tell(Message::Doing(doing.to_string()));
                });
                tell(Message::Done(result.map(shown)));
            } else {
                let kept = archivefs_core::arcade_set_correction::play_folder()
                    .ok()
                    .and_then(|folder| read_kept(&folder));
                tell(Message::Kept(kept.map(shown)));
            }
        });
    }

    /// Asks MAME about each of these sets, in this order.
    fn check_with_mame(&mut self, executable: PathBuf, sets: Vec<PathBuf>, ctx: &egui::Context) {
        let (send, receive) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(AtomicBool::new(false));
        self.check = Some(Check {
            receive,
            cancel: cancel.clone(),
            pause: pause.clone(),
            done: 0,
            total: sets.len(),
            kept: Instant::now(),
        });
        let ctx = ctx.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let stopped = || cancel.load(Ordering::Relaxed);
            for set in sets {
                while pause.load(Ordering::Relaxed) && !stopped() {
                    std::thread::sleep(Duration::from_millis(200));
                }
                if stopped() {
                    break;
                }
                let answer = crate::arcade_mame_probe::with_blocking(&cancel, || {
                    crate::arcade_mame_probe::lookup(&executable, &set)
                });
                let (condition, said) = match answer {
                    Some(crate::arcade_mame_probe::Lookup::Done(probe)) => {
                        (probe.condition, probe.verdict.blockers.join(" "))
                    }
                    Some(crate::arcade_mame_probe::Lookup::Checking) => continue,
                    None => (Condition::NotChecked, "This is not a plain set.".into()),
                };
                if send.send(Answer::Of(set, condition, said)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
            let _ = send.send(Answer::Ended);
            ctx.request_repaint();
        });
    }

    fn set_result(&mut self, shown: Shown) {
        self.by_path = shown
            .list
            .rows
            .iter()
            .enumerate()
            .map(|(at, row)| (row.path.clone(), at))
            .collect();
        self.counts = Counts::of(&shown.list, &shown.played);
        self.view = None;
        self.played = shown.played;
        self.result = Some(Arc::new(shown.list));
        self.offset = 0;
        // The most wanted files are others now.
        if matches!(self.filter, Some(Filter::Wanted(_))) {
            self.filter = None;
        }
    }

    fn poll(&mut self) {
        while let Some((receive, _)) = &self.job {
            let ended = match receive.try_recv() {
                Ok(Message::Doing(doing)) => {
                    self.doing = Some(doing);
                    continue;
                }
                Ok(Message::Kept(kept)) => kept.map(Ok),
                Ok(Message::Done(result)) => Some(result),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("The check stopped unexpectedly. Try again.".into()))
                }
            };
            match ended {
                Some(Ok(shown)) => self.set_result(shown),
                Some(Err(problem)) => self.problem = Some(problem),
                None => {}
            }
            self.doing = None;
            self.job = None;
        }
        self.poll_check();
    }

    fn poll_check(&mut self) {
        let Some(check) = &mut self.check else { return };
        let mut answers = Vec::new();
        let mut ended = false;
        loop {
            match check.receive.try_recv() {
                Ok(Answer::Of(path, condition, said)) => answers.push((path, condition, said)),
                Ok(Answer::Ended) | Err(mpsc::TryRecvError::Disconnected) => {
                    ended = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        check.done += answers.len();
        let write = ended || check.kept.elapsed() >= KEEP_EVERY;
        if write {
            check.kept = Instant::now();
        }
        if let (false, Some(result)) = (answers.is_empty(), &mut self.result) {
            let list = Arc::make_mut(result);
            for (path, condition, said) in answers {
                if let Some(row) = self
                    .by_path
                    .get(&path)
                    .and_then(|at| list.rows.get_mut(*at))
                {
                    // "Could not be asked" is no answer.
                    row.verified =
                        (condition != Condition::NotChecked).then_some((condition, said));
                }
            }
            self.counts = Counts::of(list, &self.played);
            self.view = None;
        }
        if let (true, Some(result)) = (write, &self.result) {
            let result = result.clone();
            crate::gui_v2::backend::spawn_worker(move || {
                if let Ok(folder) = archivefs_core::arcade_set_correction::play_folder() {
                    keep(&folder, &result);
                }
            });
        }
        if ended {
            self.check = None;
        }
    }

    /// `setup` is asked for only when something is started.
    pub(in crate::gui_v2) fn show(&mut self, ui: &mut egui::Ui, setup: impl Fn() -> Setup) {
        self.poll();
        if !self.asked_for_kept {
            self.asked_for_kept = true;
            self.start(setup(), false, ui.ctx());
        }
        widgets::section_header(
            ui,
            "Which arcade games can I play?",
            Some(
                "Compares your arcade folders with what your own MAME needs. Games are never changed.",
            ),
        );
        ui.horizontal_wrapped(|ui| {
            let label = if self.result.is_some() {
                "Look at my arcade folders again"
            } else {
                "Look at my arcade games"
            };
            let idle = self.job.is_none() && self.check.is_none();
            let button = egui::Button::new(label).fill(theme::primary_action_fill(ui));
            if ui.add_enabled(idle, button).clicked() {
                let setup = setup();
                if setup.collections.is_empty() {
                    self.problem = Some(
                        "There are no arcade games in your library yet. Add their folder first."
                            .into(),
                    );
                } else {
                    self.start(setup, true, ui.ctx());
                }
            }
            if let (Some((_, cancel)), Some(doing)) = (&self.job, &self.doing) {
                ui.spinner();
                ui.label(format!("{doing}…"));
                if ui.button("Stop").clicked() {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        });
        if let Some(problem) = &self.problem {
            ui.colored_label(ui.visuals().warn_fg_color, problem);
        }
        if let Some(result) = self.result.clone() {
            self.show_result(ui, &result, &setup);
        }
        ui.separator();
    }

    fn filters(&mut self, ui: &mut egui::Ui, sets: usize) {
        let mut chosen = self.filter;
        let mut choose = |ui: &mut egui::Ui, filter: Option<Filter>, label: String| {
            if ui.selectable_label(chosen == filter, label).clicked() {
                chosen = filter;
            }
        };
        ui.horizontal_wrapped(|ui| {
            ui.label("Files:");
            choose(ui, None, format!("All {sets}"));
            for files in SetFiles::ALL {
                if let Some(count) = self.counts.files.get(&files) {
                    choose(ui, Some(Filter::Files(files)), chip(files.label(), *count));
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Game:");
            for (filter, label, count) in [
                (
                    Filter::CheckedPlayable,
                    "MAME can start it",
                    self.counts.checked_playable,
                ),
                (
                    Filter::CheckedNot,
                    "MAME cannot start it",
                    self.counts.checked_not,
                ),
                (
                    Filter::Unfinished,
                    "Not fully working in this MAME",
                    self.counts.unfinished,
                ),
                (Filter::Played, "Played in EmuWiz", self.counts.played),
            ] {
                choose(ui, Some(filter), format!("{label} {count}"));
            }
        });
        if chosen != self.filter {
            self.filter = chosen;
            self.offset = 0;
            self.view = None;
        }
    }

    fn most_wanted(&mut self, ui: &mut egui::Ui, wanted: &[WantedFile]) {
        if wanted.is_empty() {
            return;
        }
        egui::CollapsingHeader::new("Missing files that hold back the most games")
            .id_salt("arcade-most-wanted")
            .show(ui, |ui| {
                ui.label("Each of these is the only file its games still lack. They are in none of your arcade folders.");
                for (at, file) in wanted.iter().take(WANTED_SHOWN).enumerate() {
                    let chosen = self.filter == Some(Filter::Wanted(at));
                    ui.horizontal_wrapped(|ui| {
                        if ui.selectable_label(chosen, wanted_line(file)).clicked() {
                            self.filter = (!chosen).then_some(Filter::Wanted(at));
                            self.offset = 0;
                            self.view = None;
                        }
                        ui.weak(format!("{} bytes, CRC32 {}", file.size, file.crc32));
                    });
                }
            });
    }

    fn check_controls(
        &mut self,
        ui: &mut egui::Ui,
        result: &Overview,
        matching: &[usize],
        setup: &dyn Fn() -> Setup,
    ) {
        if let Some(check) = &self.check {
            let paused = check.pause.load(Ordering::Relaxed);
            ui.horizontal_wrapped(|ui| {
                let part = check.done as f32 / check.total.max(1) as f32;
                let text = format!("{} of {} checked with MAME", check.done, check.total);
                ui.add(egui::ProgressBar::new(part).desired_width(240.0).text(text));
                if ui
                    .button(if paused { "Continue" } else { "Pause" })
                    .clicked()
                {
                    check.pause.store(!paused, Ordering::Relaxed);
                }
                if ui.button("Cancel").clicked() {
                    check.cancel.store(true, Ordering::Relaxed);
                }
            });
            return;
        }
        let unchecked = matching
            .iter()
            .map(|at| &result.rows[*at])
            .filter(|row| row.verified.is_none());
        let sets = unchecked.clone().count();
        if sets == 0 {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let label = format!("Check these {sets} with MAME");
            if ui
                .add_enabled(self.job.is_none(), egui::Button::new(label))
                .clicked()
            {
                match setup().executable {
                    Some(executable) => {
                        let sets = unchecked.map(|row| row.path.clone()).collect();
                        self.check_with_mame(executable, sets, ui.ctx());
                    }
                    None => {
                        self.problem =
                            Some("Choose the MAME program in Emulator Setup first.".into());
                    }
                }
            }
            ui.weak("Runs in the background. You can pause it, and what was checked is kept.");
        });
    }

    fn show_result(&mut self, ui: &mut egui::Ui, result: &Overview, setup: &dyn Fn() -> Setup) {
        let ready = self.counts.ready;
        let repairable = [SetFiles::Repairable, SetFiles::Recoverable]
            .iter()
            .filter_map(|files| self.counts.files.get(files))
            .map(|(sets, _)| sets)
            .sum::<usize>();
        ui.strong(format!(
            "{ready} of {} games look ready to play with your MAME {}; {repairable} sets should be repairable",
            result.rows.len(),
            result.mame
        ));
        ui.label("A complete set is not always a working game: the first line is about your files, the second about the game. File states come from names, sizes and checksums until MAME has checked the set.");
        if let Some(first) = result.not_searched.first() {
            let more = match result.not_searched.len() - 1 {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            ui.label(format!(
                "Not searched, because it is on network or mounted storage: {}{more}",
                first.display()
            ));
        }
        self.filters(ui, result.rows.len());
        self.most_wanted(ui, &result.wanted);
        let search = ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Find an arcade game")
                .desired_width(ui.available_width().min(280.0)),
        );
        if search.changed() {
            self.offset = 0;
            self.view = None;
        }
        let matching = self
            .view
            .take()
            .unwrap_or_else(|| matching(result, &self.played, self.filter, &self.query));
        self.check_controls(ui, result, &matching, setup);
        self.offset = self
            .offset
            .min(matching.len().saturating_sub(1) / PAGE_SIZE * PAGE_SIZE);
        for at in matching.iter().skip(self.offset).take(PAGE_SIZE) {
            let row = &result.rows[*at];
            ui.horizontal_wrapped(|ui| {
                ui.strong(super::view::text(&row.title));
                ui.weak(&row.set);
                ui.label(explain(row, self.played.contains(&row.path)));
            });
        }
        if matching.len() > PAGE_SIZE {
            self.pages(ui, matching.len());
        }
        self.view = Some(matching);
    }

    fn pages(&mut self, ui: &mut egui::Ui, sets: usize) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(self.offset > 0, egui::Button::new("Previous games"))
                .clicked()
            {
                self.offset = self.offset.saturating_sub(PAGE_SIZE);
            }
            let more = self.offset + PAGE_SIZE < sets;
            if ui
                .add_enabled(more, egui::Button::new("Next games"))
                .clicked()
            {
                self.offset += PAGE_SIZE;
            }
            let last = (self.offset + PAGE_SIZE).min(sets);
            ui.label(format!("{}–{last} of {sets}", self.offset + 1));
        });
    }
}

fn wanted_line(file: &WantedFile) -> String {
    match file.sets.len() {
        1 => format!("{}: 1 game", file.name),
        games => format!("{}: {games} games", file.name),
    }
}

fn matching(
    list: &Overview,
    played: &HashSet<PathBuf>,
    filter: Option<Filter>,
    query: &str,
) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let wanted: HashSet<&str> = match filter {
        Some(Filter::Wanted(at)) => list.wanted.get(at),
        _ => None,
    }
    .into_iter()
    .flat_map(|file| file.sets.iter().map(String::as_str))
    .collect();
    list.rows
        .iter()
        .enumerate()
        .filter(|(_, row)| match filter {
            None => true,
            Some(Filter::Files(files)) => row.files == files,
            Some(Filter::Unfinished) => row.preliminary,
            Some(Filter::CheckedPlayable) => row.verified_playable(),
            Some(Filter::CheckedNot) => row.verified.is_some() && !row.verified_playable(),
            Some(Filter::Played) => played.contains(&row.path),
            Some(Filter::Wanted(_)) => wanted.contains(row.set.as_str()),
        })
        .filter(|(_, row)| {
            query.is_empty()
                || row.set.contains(&query)
                || row.title.to_lowercase().contains(&query)
        })
        .map(|(at, _)| at)
        .collect()
}

fn chip(label: &str, (sets, preliminary): (usize, usize)) -> String {
    match preliminary {
        0 => format!("{label} {sets}"),
        _ => format!("{label} {sets} ({preliminary} not fully working)"),
    }
}

/// The files, then the game: two facts, each in its own sentence.
fn explain(row: &OverviewRow, played: bool) -> String {
    let mut said = vec![match &row.verified {
        Some((Condition::Ready, _)) => "Complete set, checked by MAME".to_string(),
        Some((Condition::Corrected, _)) => "Repaired for MAME; your files are unchanged".into(),
        Some((condition, why)) if why.is_empty() => condition.label().into(),
        Some((_, why)) => why.trim_end_matches('.').into(),
        None => files(row),
    }];
    if row.preliminary {
        said.push("MAME marks this game as not fully working".into());
    }
    if played {
        said.push("Played in EmuWiz".into());
    }
    said.join(". ")
}

fn files(row: &OverviewRow) -> String {
    let label = row.files.label();
    if row.missing.is_empty() {
        return label.to_string();
    }
    let shown = row.missing.iter().take(3).cloned().collect::<Vec<_>>();
    let shown = shown.join(", ");
    match row.missing.len().saturating_sub(3) {
        0 => format!("{label}: {shown}"),
        more => format!("{label}: {shown} and {more} more"),
    }
}

#[cfg(test)]
mod tests;
