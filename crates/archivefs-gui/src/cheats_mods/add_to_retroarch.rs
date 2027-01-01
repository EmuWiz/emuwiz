//! Adding chosen cheats to a game's RetroArch cheat file, for Cheats & Mods
//! and the "Your cheat files" page: checked first, shown, written on a yes,
//! with Undo. What is in the file already stays. The checking, writing and Undo
//! are `archivefs_core::cheat_finder::{cht_add, native_undo}`, off the UI
//! thread; the page decides whether its confirmation still holds.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::cheat_finder::cht_add::{self, AddPlan, ChtPlace, Numbered};
use archivefs_core::cheat_finder::native_undo;
use archivefs_core::patch_manager::{CheatDestinationRequest, ChtInstallEntry};
use eframe::egui;

use crate::ui::components as widgets;

/// Which RetroArch, core and game the cheats are for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) request: CheatDestinationRequest,
    /// The game's file, whose contents the written cheats are tied to.
    pub(crate) game_file: Option<PathBuf>,
    /// The core's file, which is asked for the name of its cheat folder.
    pub(crate) core_file: Option<PathBuf>,
    /// RetroArch's settings file, only read.
    pub(crate) configuration: Option<PathBuf>,
    pub(crate) settings_folder: Option<PathBuf>,
    /// What Play starts this game in.
    pub(crate) plays: super::play_pick::PlayPick,
}

impl Target {
    /// The RetroArch and core Play starts `game` in, among the ones found.
    /// `None` when Play does not use RetroArch or that copy has no cheat
    /// folder EmuWiz can name.
    pub(crate) fn for_play(
        game: &Path,
        platform: Option<String>,
        title: &str,
        plays: &super::play_pick::PlayPick,
        found: &archivefs_core::patch_manager::RetroArchCheatSetupDiscovery,
    ) -> Option<Self> {
        let core = plays.core()?.to_owned();
        let id = plays.profile_id(found)?;
        let profile = found.profiles.iter().find(|p| p.profile_id == id)?;
        let root = profile.cheat_destination_root.as_ref()?;
        if root.lossy {
            return None;
        }
        Some(Self {
            game_file: Some(game.to_path_buf()),
            core_file: found.core_file(&id, &core),
            settings_folder: found.settings_folder(&id),
            configuration: (!profile.configuration_path.lossy)
                .then(|| PathBuf::from(&profile.configuration_path.display)),
            plays: plays.clone(),
            request: CheatDestinationRequest {
                profile_cheat_root: PathBuf::from(&root.display),
                retroarch_core: Some(core),
                retroarch_core_required: true,
                platform,
                content_basename: game.file_stem()?.to_str().map(str::to_owned),
                playlist_name: None,
                catalogue_name: title.to_owned(),
            },
        })
    }

    /// The same cheat file, whatever Play has settled on meanwhile.
    fn same_file(&self, other: &Self) -> bool {
        self.request == other.request
            && self.core_file == other.core_file
            && self.configuration == other.configuration
    }

    /// Whether RetroArch switches on enabled cheats by itself when a game
    /// starts; `None` when its settings do not say.
    fn by_itself(&self) -> Option<bool> {
        archivefs_core::patch_manager::read_config_bool(
            self.configuration.as_deref()?,
            None,
            "apply_cheats_after_load",
        )
    }
}

/// Where EmuWiz keeps its records, and what it asks RetroArch.
#[derive(Clone)]
pub(crate) struct Place {
    pub(crate) data_dir: PathBuf,
    pub(crate) own_name: fn(&Path) -> Result<String, String>,
    pub(crate) idle: fn(&Path) -> Result<(), String>,
    /// Refuses a RetroArch or core that is not the one Play uses now.
    pub(crate) plays: fn(&Target) -> Result<(), String>,
}

/// The person's own (never in tests).
#[cfg(not(test))]
fn real_place() -> Option<Place> {
    use archivefs_core::cheat_finder::{cheat_store::CheatStore, native_export, running_guard};
    use archivefs_core::launch::libretro_probe::CurrentExecutableLauncher;
    Some(Place {
        data_dir: CheatStore::default_root().ok()?.parent()?.to_path_buf(),
        own_name: |core| native_export::core_own_name(core, &CurrentExecutableLauncher),
        idle: running_guard::retroarch_idle,
        plays: super::play_pick::plays_here,
    })
}

/// One checked addition and what decides how the player uses it.
pub(crate) struct Checked {
    plan: AddPlan,
    /// RetroArch switches on enabled cheats by itself when a game starts.
    by_itself: Option<bool>,
}

type Answer<T> = Receiver<Result<T, String>>;
/// A finished change, or what went wrong although the file was changed; the
/// outer error means that the file is as it was.
type Changed<T> = Result<T, String>;

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Checking(Answer<Checked>),
    /// Shown to the player, waiting for a yes.
    Ready(Box<Checked>),
    Writing(Box<Checked>, Answer<Changed<String>>),
    /// Written by this run, which Undo needs, and why the last Undo was refused.
    Added(Box<Checked>, String, Option<String>),
    Undoing(Box<Checked>, String, Answer<Changed<String>>),
    /// A title that says what happened, and the details.
    Said(&'static str, Result<String, String>),
}

const NOT_ADDED: &str = "Nothing was added";
const ADDED_WITH_TROUBLE: &str = "Added, but something went wrong";
const UNDONE_WITH_TROUBLE: &str = "The file was changed, but Undo did not finish";

/// The one addition a page is making.
#[derive(Default)]
pub(crate) struct AddToRetroArch {
    step: Step,
    target: Option<Target>,
    /// Something new is to be read or answered: bring it into view once.
    reveal: bool,
    /// Set only by tests, which never touch the person's own.
    pub(crate) test_place: Option<Place>,
}

fn stopped() -> String {
    "It stopped unexpectedly. Check History before trying again.".into()
}

/// Runs `work` off the UI thread.
fn off_thread<T: Send + 'static>(
    given: Option<Place>,
    ctx: &egui::Context,
    work: impl FnOnce(&Place) -> Result<T, String> + Send + 'static,
) -> Answer<T> {
    let (sender, receiver) = channel();
    let repaint = ctx.clone();
    std::thread::spawn(move || {
        #[cfg(not(test))]
        let given = given.or_else(real_place);
        let done = given
            .ok_or_else(|| "EmuWiz's data folder could not be found.".to_string())
            .and_then(|place| work(&place));
        let _ = sender.send(done);
        repaint.request_repaint();
    });
    receiver
}

/// `None` while the worker is still busy.
fn answer<T>(from: &Answer<T>) -> Option<Result<T, String>> {
    match from.try_recv() {
        Ok(said) => Some(said),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(stopped())),
    }
}

/// The file `target`'s core reads; the core is asked for its folder's name.
/// Showing and switching off what is there needs nothing more: it is the
/// player's own file. Whatever ADDS or switches ON asks [`Place::plays`] too.
fn place_of(target: &Target, place: &Place) -> Result<ChtPlace, String> {
    let core = target.core_file.as_deref().ok_or(
        "The RetroArch core that plays this game was not found, so EmuWiz cannot tell which \
         cheat folder it reads. Nothing was changed.",
    )?;
    cht_add::place_for(&target.request, &(place.own_name)(core)?)
}

/// Asks again just before a change: the core may have been replaced since.
/// `adding`: the change adds or switches on a cheat, which only goes to the
/// RetroArch and core Play starts the game in.
fn still_there(
    target: Option<&Target>,
    shown: &ChtPlace,
    place: &Place,
    adding: bool,
) -> Result<(), String> {
    let target = target.ok_or("No game is selected.")?;
    if adding {
        (place.plays)(target)?;
    }
    let now = place_of(target, place)?;
    if now == *shown {
        return Ok(());
    }
    Err(
        "RetroArch's core changed while this was shown and now reads another cheat folder. \
         Nothing was changed. Check again to see the new place."
            .into(),
    )
}

/// After every EmuWiz write or Undo of a game's cheat file: ties the file as it
/// is now to the game's contents, so a plain Play can use it (and only it). A
/// failure only means Play will ask once; it never undoes the change.
fn tie_after_write(target: Option<&Target>, data_dir: &Path, file: &Path) {
    if let Some(game) = target.and_then(|t| t.game_file.as_deref()) {
        let _ = archivefs_core::patch_manager::record_tie(data_dir, game, file);
    }
    // After the tie: a page that reads again now sees the new state.
    crate::launch_readiness_page::installed_cheats::CHEAT_FILE_WRITES
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// The cheats RetroArch has for a game now, each with a switch.
#[derive(Default)]
pub(crate) struct GameCheats {
    target: Option<Target>,
    working: Option<Answer<Listed>>,
    shown: Option<Result<Listed, String>>,
    /// Set only by tests, which never touch the person's own.
    pub(crate) test_place: Option<Place>,
}

struct Listed {
    place: ChtPlace,
    cheats: Numbered,
    by_itself: Option<bool>,
    /// The file has the last switch.
    switched: bool,
    /// What the last switch did, or what went wrong.
    said: Option<Result<String, String>>,
}

impl GameCheats {
    fn start(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(&Place) -> Result<Listed, String> + Send + 'static,
    ) {
        self.working = Some(off_thread(self.test_place.clone(), ctx, work));
    }

    pub(crate) fn look(&mut self, ctx: &egui::Context, target: Target) {
        let to = target.clone();
        self.target = Some(target);
        self.shown = None;
        self.start(ctx, move |here| {
            let place = place_of(&to, here)?;
            Ok(Listed {
                cheats: cht_add::cheats_of(&place)?,
                by_itself: to.by_itself(),
                place,
                switched: false,
                said: None,
            })
        });
    }

    fn switch(&mut self, ctx: &egui::Context, listed: Listed, index: u32, on: bool) {
        let target = self.target.clone();
        self.start(ctx, move |here| {
            let Listed {
                place,
                cheats,
                by_itself,
                ..
            } = listed;
            let said = still_there(target.as_ref(), &place, here, on)
                .and_then(|()| {
                    cht_add::switch(&place, &cheats, index, on, &here.data_dir, &here.idle)
                })
                .inspect(|_| tie_after_write(target.as_ref(), &here.data_dir, &place.path()))
                .map(|_| {
                    let word = if on { "on" } else { "off" };
                    format!("Switched {word}. Undo is in History.")
                });
            let cheats = cht_add::cheats_of(&place)?;
            let done = cheats.iter().any(|(i, c)| *i == index && c.enabled == on);
            Ok(Listed {
                cheats,
                place,
                by_itself,
                switched: done,
                said: Some(said),
            })
        });
    }

    pub(crate) fn poll(&mut self) {
        if let Some(said) = self.working.as_ref().and_then(answer) {
            self.shown = Some(said);
            self.working = None;
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.working.is_some()
    }

    /// The game's cheats are looked up as soon as its RetroArch and core are
    /// known, so a player who already has some sees them without asking.
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, target: Option<Target>) {
        self.poll();
        widgets::section_header(
            ui,
            "Cheats RetroArch has for this game",
            Some("Your own and the ones EmuWiz added. A switch changes only that one cheat."),
        );
        let Some(target) = target else {
            if !self.busy() {
                self.shown = None;
                self.target = None;
            }
            ui.label(
                "To see this game's RetroArch cheats and switch them on or off, first choose \
                 which RetroArch to use, above.",
            );
            return;
        };
        let ctx = ui.ctx().clone();
        if !self.busy() {
            if (self.target.as_ref()).is_some_and(|was| was.same_file(&target)) {
                // A list stays when only Play's answer has changed.
                self.target = Some(target.clone());
            } else {
                self.shown = None;
                // A test without a place of its own reads nothing.
                let may_look = cfg!(not(test)) || self.test_place.is_some();
                if may_look && target.core_file.is_some() {
                    self.look(&ctx, target.clone());
                }
            }
        }
        let word = if self.shown.is_some() {
            "Look again"
        } else {
            "Show the cheats RetroArch has for this game"
        };
        let look = ui.add_enabled(!self.busy(), egui::Button::new(word));
        if look.clicked() {
            self.look(&ctx, target);
        }
        if self.busy() {
            ui.spinner();
        }
        let mut change = None;
        match &self.shown {
            None => {}
            Some(Err(why)) => widgets::banner(
                ui,
                "The cheats could not be shown",
                why,
                widgets::StatusTone::Warning,
            ),
            Some(Ok(listed)) => widgets::card(ui, |ui| {
                if listed.cheats.is_empty() {
                    ui.label("RetroArch has no cheats for this game yet.");
                } else {
                    ui.label(starts_by_itself(listed.by_itself));
                }
                for (index, cheat) in &listed.cheats {
                    ui.push_id(index, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let word = if cheat.enabled {
                                "Switch off"
                            } else {
                                "Switch on"
                            };
                            if ui.button(word).clicked() {
                                change = Some((*index, !cheat.enabled));
                            }
                            ui.label(cht_add::named(cheat));
                        });
                    });
                }
                match &listed.said {
                    Some(Ok(said)) => {
                        ui.label(said);
                    }
                    Some(Err(why)) => {
                        let title = if listed.switched {
                            "Switched, but something went wrong"
                        } else {
                            "Not switched"
                        };
                        widgets::banner(ui, title, why, widgets::StatusTone::Warning)
                    }
                    None => {}
                }
                ui.label(format!("File: {}", listed.place.path().display()));
            }),
        }
        if let Some((index, on)) = change
            && let Some(Ok(listed)) = self.shown.take()
        {
            self.switch(&ctx, listed, index, on);
        }
    }
}

impl AddToRetroArch {
    fn spawn<T: Send + 'static>(
        &self,
        ctx: &egui::Context,
        work: impl FnOnce(&Place) -> Result<T, String> + Send + 'static,
    ) -> Answer<T> {
        off_thread(self.test_place.clone(), ctx, work)
    }

    /// Reads the cheats and checks where they go. Writes nothing.
    pub(crate) fn check(
        &mut self,
        ctx: &egui::Context,
        target: Target,
        cheats: impl FnOnce() -> Result<Vec<ChtInstallEntry>, String> + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        let to = target.clone();
        self.step = Step::Checking(self.spawn(ctx, move |place| {
            let cheats = cheats()?;
            (place.plays)(&to)?;
            let plan = cht_add::plan(&cheats, &place_of(&to, place)?)?;
            Ok(Checked {
                plan,
                by_itself: to.by_itself(),
            })
        }));
        self.target = Some(target);
        self.reveal = true;
    }

    /// Takes in what the worker has said so far.
    pub(crate) fn poll(&mut self) {
        let waited = self.busy();
        self.step = match std::mem::take(&mut self.step) {
            Step::Checking(from) => match answer(&from) {
                None => Step::Checking(from),
                Some(Ok(checked)) => Step::Ready(Box::new(checked)),
                Some(Err(why)) => Step::Said(NOT_ADDED, Err(why)),
            },
            Step::Writing(checked, from) => match answer(&from) {
                None => Step::Writing(checked, from),
                Some(Ok(Ok(run))) => Step::Added(checked, run, None),
                Some(Ok(Err(why))) => Step::Said(ADDED_WITH_TROUBLE, Err(why)),
                Some(Err(why)) => Step::Said(NOT_ADDED, Err(why)),
            },
            Step::Undoing(checked, run, from) => match answer(&from) {
                None => Step::Undoing(checked, run, from),
                Some(Ok(Ok(said))) => Step::Said("Undone", Ok(said)),
                Some(Ok(Err(why))) => Step::Said(UNDONE_WITH_TROUBLE, Err(why)),
                // Undo stays there, for when RetroArch has been closed.
                Some(Err(why)) => Step::Added(checked, run, Some(why)),
            },
            other => other,
        };
        self.reveal |= waited && !self.busy();
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(
            self.step,
            Step::Checking(_) | Step::Writing(..) | Step::Undoing(..)
        )
    }

    /// Nothing to show.
    pub(crate) fn is_idle(&self) -> bool {
        matches!(self.step, Step::Idle)
    }

    /// A change is shown and can be written.
    pub(crate) fn is_ready(&self) -> bool {
        matches!(&self.step, Step::Ready(checked) if !checked.plan.added.is_empty())
    }

    /// A shown or running check for another RetroArch, core or game is dropped
    /// with `why`; a finished change stays, with its Undo.
    pub(crate) fn drop_unless(&mut self, current: Option<&Target>, why: &str) {
        if matches!(self.step, Step::Checking(_) | Step::Ready(_))
            && self.target.as_ref() != current
        {
            self.refuse(why);
        }
    }

    /// Drops a change that is not written yet.
    pub(crate) fn forget_preview(&mut self) {
        if !matches!(
            self.step,
            Step::Writing(..) | Step::Added(..) | Step::Undoing(..)
        ) {
            self.step = Step::Idle;
        }
    }

    pub(crate) fn refuse(&mut self, why: &str) {
        self.step = Step::Said(NOT_ADDED, Err(why.into()));
    }

    /// The page's confirmation holds: writes the change that was shown.
    pub(crate) fn write(&mut self, ctx: &egui::Context) {
        self.step = match std::mem::take(&mut self.step) {
            Step::Ready(checked) if !checked.plan.added.is_empty() => {
                let (plan, target) = (checked.plan.clone(), self.target.clone());
                let answer = self.spawn(ctx, move |place| {
                    still_there(target.as_ref(), &plan.place, place, true)?;
                    let done = cht_add::apply(&plan, "cheat page", &place.data_dir, &place.idle);
                    if done.is_ok() {
                        tie_after_write(target.as_ref(), &place.data_dir, &plan.place.path());
                    }
                    match done {
                        Err(why) if plan.is_written() => Ok(Err(why)),
                        done => done.map(Ok),
                    }
                });
                Step::Writing(checked, answer)
            }
            other => other,
        };
    }

    fn undo(&mut self, ctx: &egui::Context, checked: Box<Checked>, run: String) {
        let (id, file) = (run.clone(), checked.plan.place.path());
        let target = self.target.clone();
        let answer = self.spawn(ctx, move |place| {
            let before = std::fs::read(&file).ok();
            let undone = native_undo::undo(&place.data_dir, &id, &place.idle);
            if std::fs::read(&file).ok() != before {
                tie_after_write(target.as_ref(), &place.data_dir, &file);
            }
            match undone {
                Err(why) if std::fs::read(&file).ok() != before => Ok(Err(why)),
                done => done.map(Ok),
            }
        });
        self.step = Step::Undoing(checked, run, answer);
    }

    /// Shows the step; `true` when the player confirmed the change. `checking`:
    /// the page is still making sure that the confirmation holds.
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, checking: bool, notice: Option<&str>) -> bool {
        self.poll();
        let shown = ui.vertical(|ui| self.show_step(ui, checking, notice));
        // The button is further up a long page: without this, the question it
        // leads to can appear out of sight, as if nothing had happened.
        if std::mem::take(&mut self.reveal) {
            shown.response.scroll_to_me(None);
        }
        shown.inner
    }

    fn show_step(&mut self, ui: &mut egui::Ui, checking: bool, notice: Option<&str>) -> bool {
        let mut confirmed = false;
        let ctx = ui.ctx().clone();
        let mut next = None;
        match std::mem::take(&mut self.step) {
            Step::Idle => return false,
            step @ (Step::Checking(_) | Step::Writing(..) | Step::Undoing(..)) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(match &step {
                        Step::Checking(_) => "Checking RetroArch and its cheat file for this game…",
                        Step::Writing(..) => "Saving the cheat file…",
                        _ => "Undoing…",
                    });
                });
                // Checking writes nothing, so it can simply be left.
                let left = matches!(step, Step::Checking(_)) && ui.button("Cancel").clicked();
                next = Some(if left { Step::Idle } else { step });
            }
            Step::Ready(checked) => {
                let mut cancel = false;
                widgets::card(ui, |ui| {
                    show_plan(ui, &checked.plan);
                    if let Some(notice) = notice {
                        widgets::banner(
                            ui,
                            "Nothing was added",
                            notice,
                            widgets::StatusTone::Warning,
                        );
                    }
                    let adds = !checked.plan.added.is_empty();
                    ui.horizontal(|ui| {
                        if adds {
                            confirmed = widgets::action_button(
                                ui,
                                if checking {
                                    "Checking your emulator setup..."
                                } else {
                                    "Yes, add to my cheats"
                                },
                                widgets::ActionStyle::Primary,
                                !checking,
                            )
                            .clicked();
                        }
                        cancel = ui.button(if adds { "Cancel" } else { "Close" }).clicked();
                    });
                });
                if !cancel {
                    next = Some(Step::Ready(checked));
                }
            }
            Step::Added(checked, run, refused) => {
                let (mut undo, mut done) = (false, false);
                widgets::card(ui, |ui| {
                    widgets::status_badge(ui, "Added", widgets::StatusTone::Success);
                    ui.label(format!(
                        "Added to this game's cheats: {}.",
                        checked.plan.added.join(", ")
                    ));
                    ui.label(format!("File: {}", checked.plan.place.path().display()));
                    ui.label(how_to_use(&checked));
                    ui.label(
                        "Undo also works after you have played: it takes out only these cheats \
                         and keeps everything else. It is in History too.",
                    );
                    if let Some(why) = &refused {
                        widgets::banner(ui, "Not undone", why, widgets::StatusTone::Warning);
                    }
                    ui.horizontal(|ui| {
                        undo = ui.button("Undo").clicked();
                        done = ui.button("Done").clicked();
                    });
                });
                if undo {
                    self.undo(&ctx, checked, run);
                    return false;
                }
                if !done {
                    next = Some(Step::Added(checked, run, refused));
                }
            }
            Step::Said(title, said) => {
                let (text, tone) = match &said {
                    Ok(text) => (text, widgets::StatusTone::Info),
                    Err(why) => (why, widgets::StatusTone::Blocked),
                };
                widgets::banner(ui, title, text, tone);
                if !ui.button("Close").clicked() {
                    next = Some(Step::Said(title, said));
                }
            }
        }
        self.step = next.unwrap_or_default();
        confirmed
    }

    #[cfg(test)]
    pub(crate) fn settle(&mut self) {
        for _ in 0..600 {
            self.poll();
            if !self.busy() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the worker did not finish");
    }

    /// Presses Undo.
    #[cfg(test)]
    pub(crate) fn undo_now(&mut self, ctx: &egui::Context) {
        match std::mem::take(&mut self.step) {
            Step::Added(checked, run, _) => self.undo(ctx, checked, run),
            _ => panic!("nothing was added"),
        }
    }

    #[cfg(test)]
    pub(crate) fn said(&self) -> Option<&Result<String, String>> {
        match &self.step {
            Step::Said(_, said) => Some(said),
            _ => None,
        }
    }

    /// Written, with its Undo still shown.
    pub(crate) fn is_added(&self) -> bool {
        matches!(self.step, Step::Added(..))
    }
}

fn show_plan(ui: &mut egui::Ui, plan: &AddPlan) {
    ui.strong(match plan.added.len() {
        0 => "There is nothing new to add".to_string(),
        1 => "Add 1 cheat to RetroArch?".to_string(),
        n => format!("Add {n} cheats to RetroArch?"),
    });
    if !plan.added.is_empty() {
        ui.label(format!("New: {}.", plan.added.join(", ")));
    }
    if !plan.there.is_empty() {
        ui.label(format!(
            "Already there, left as they are: {}.",
            plan.there.join(", ")
        ));
    }
    if !plan.clash.is_empty() {
        ui.label(format!(
            "Left out, because you have a different cheat of that name: {}.",
            plan.clash.join(", ")
        ));
    }
    ui.label(match plan.kept {
        0 => "This game has no cheats in RetroArch yet.".to_string(),
        1 => "The cheat you have now is kept.".to_string(),
        n => format!("The {n} cheats you have now are all kept."),
    });
    ui.label(format!("File: {}", plan.place.path().display()));
}

/// What "on" means when the game starts, for the list of cheats.
fn starts_by_itself(by_itself: Option<bool>) -> &'static str {
    match by_itself {
        Some(true) => "Cheats that are on work as soon as the game starts.",
        Some(false) => {
            "Play in EmuWiz starts the game with the cheats that are on. RetroArch is not set to \
             start cheats by itself: when you start the game there, press F1, choose Quick Menu, \
             then Cheats, then Apply Changes."
        }
        None => {
            "Play in EmuWiz starts the game with the cheats that are on. When you start the game \
             in RetroArch itself, press F1, choose Quick Menu, then Cheats, then Apply Changes."
        }
    }
}

/// What is left for the player to do, which depends on RetroArch's own setting.
fn how_to_use(checked: &Checked) -> String {
    let core = &checked.plan.place.folder;
    let play = format!("Play the game in RetroArch with the {core} core.");
    match checked.by_itself {
        Some(true) => format!(
            "{play} Cheats that are on start by themselves. To switch one on or off, press F1 \
             and choose Quick Menu, then Cheats, then Apply Changes."
        ),
        Some(false) => format!(
            "{play} RetroArch is not set to start cheats by itself, so press F1, choose Quick \
             Menu, then Cheats, switch on the ones you want and choose Apply Changes. To have it \
             do so every time, switch on Auto-Apply Cheats During Game Load on that same page."
        ),
        None => format!(
            "{play} If a cheat does not start by itself, press F1, choose Quick Menu, then \
             Cheats, switch it on and choose Apply Changes."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_games_cheats_are_listed_and_switched_where_the_core_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let file = root.join("cheats/Real Core/Game.cht");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mine = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"AA\"\n\
                    cheat0_enable = true\n";
        std::fs::write(&file, mine).unwrap();
        let game = root.join("Game.gb");
        std::fs::write(&game, b"game one").unwrap();
        let target = Target {
            game_file: Some(game.clone()),
            request: CheatDestinationRequest {
                profile_cheat_root: root.join("cheats"),
                retroarch_core: None,
                retroarch_core_required: false,
                platform: None,
                content_basename: Some("Game".into()),
                playlist_name: None,
                catalogue_name: "Game".into(),
            },
            core_file: Some("/cores/file_name_libretro.so".into()),
            configuration: None,
            settings_folder: None,
            plays: Default::default(),
        };
        let mut list = GameCheats {
            test_place: Some(Place {
                data_dir: root.join("data"),
                own_name: |_| Ok("Real Core".into()),
                idle: |_| Ok(()),
                plays: |_| Ok(()),
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let settle = |list: &mut GameCheats| {
            for _ in 0..600 {
                list.poll();
                if !list.busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the worker did not finish");
        };
        list.look(&ctx, target);
        settle(&mut list);
        let Some(Ok(listed)) = list.shown.take() else {
            panic!("not listed")
        };
        assert_eq!(cht_add::named(&listed.cheats[0].1), "Mine (on)");
        let index = listed.cheats[0].0;
        list.switch(&ctx, listed, index, false);
        settle(&mut list);
        let Some(Ok(listed)) = &list.shown else {
            panic!("not switched")
        };
        assert!(matches!(&listed.said, Some(Ok(said)) if said.contains("Switched off")));
        assert_eq!(cht_add::named(&listed.cheats[0].1), "Mine (off)");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            mine.replace("true", "false")
        );

        // The button's own write is tied to the game's contents, so that Play
        // uses exactly what is on in the file: nothing now, then the cheat.
        let data = root.join("data");
        let writes = || {
            crate::launch_readiness_page::installed_cheats::CHEAT_FILE_WRITES
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let before = writes();
        let state = crate::launch_readiness_page::installed_cheats::state(&game, &data);
        assert_eq!(
            state.written,
            archivefs_core::patch_manager::WrittenCht::Ours(file.clone())
        );
        assert!(state.on.is_empty());
        let Some(Ok(listed)) = list.shown.take() else {
            unreachable!()
        };
        list.switch(&ctx, listed, index, true);
        settle(&mut list);
        let state = crate::launch_readiness_page::installed_cheats::state(&game, &data);
        assert_eq!(state.on, ["Mine"]);
        assert!(
            writes() > before,
            "a write must tell the pages their answer is old"
        );
        assert!(matches!(
            state.written,
            archivefs_core::patch_manager::WrittenCht::Ours(_)
        ));
        let Some(Ok(listed)) = list.shown.take() else {
            unreachable!()
        };
        list.switch(&ctx, listed, index, false);
        settle(&mut list);

        // The core was replaced while the list was shown.
        list.test_place.as_mut().unwrap().own_name = |_| Ok("Another Core".into());
        let Some(Ok(listed)) = list.shown.take() else {
            unreachable!()
        };
        list.switch(&ctx, listed, index, true);
        settle(&mut list);
        let Some(Ok(listed)) = &list.shown else {
            panic!("not listed")
        };
        assert!(matches!(&listed.said, Some(Err(why)) if why.contains("core changed")));
        assert_eq!(cht_add::named(&listed.cheats[0].1), "Mine (off)");
    }

    /// A player who already uses cheats sees them without asking, with what
    /// "on" means here; Play's answer coming in later does not close the list.
    #[test]
    fn a_games_own_cheats_are_shown_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("cheats/Core")).unwrap();
        let mine = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"AA\"\n\
                    cheat0_enable = true\n";
        let file = root.join("cheats/Core/Game.cht");
        std::fs::write(&file, mine).unwrap();
        let settings = root.join("retroarch.cfg");
        std::fs::write(&settings, "apply_cheats_after_load = \"false\"\n").unwrap();
        let mut target = Target {
            request: CheatDestinationRequest {
                profile_cheat_root: root.join("cheats"),
                retroarch_core: Some("core".into()),
                retroarch_core_required: true,
                platform: None,
                content_basename: Some("Game".into()),
                playlist_name: None,
                catalogue_name: "Game".into(),
            },
            game_file: None,
            core_file: None,
            configuration: Some(settings),
            settings_folder: None,
            plays: Default::default(),
        };
        let mut list = GameCheats {
            test_place: Some(Place {
                data_dir: root.join("data"),
                own_name: |_| Ok("Core".into()),
                idle: |_| Ok(()),
                plays: |_| Ok(()),
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let frame = |list: &mut GameCheats, target: &Target| {
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| list.show(ui, Some(target.clone())));
            });
            let mut text = String::new();
            for shape in &out.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    text += t.galley.text();
                    text.push('\n');
                }
            }
            text
        };
        frame(&mut list, &target);
        assert!(!list.busy(), "the core is not known yet");
        target.core_file = Some("/cores/core_libretro.so".into());
        frame(&mut list, &target);
        assert!(list.busy(), "looked up without a click");
        for _ in 0..600 {
            list.poll();
            if !list.busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let text = frame(&mut list, &target);
        assert!(text.contains("Mine (on)"), "{text}");
        assert!(text.contains("Switch off"), "{text}");
        assert!(text.contains("not set to start cheats"), "{text}");
        target.plays = super::super::play_pick::PlayPick::Tie;
        let text = frame(&mut list, &target);
        assert!(!list.busy() && text.contains("Mine (on)"), "{text}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
    }

    /// On a long page the question appears below the button that asked for it.
    #[test]
    fn the_question_comes_into_view_once_and_then_leaves_scrolling_alone() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
        let ctx = egui::Context::default();
        let frame = std::cell::Cell::new(0);
        // How far down the page is, and where the answer ends in the window.
        let look = |add: &mut AddToRetroArch, back_to_top: bool| {
            let mut seen = (0.0, 0.0);
            for i in 0..40 {
                frame.set(frame.get() + 1);
                let raw = egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(f64::from(frame.get()) * 0.05),
                    predicted_dt: 0.05,
                    ..Default::default()
                };
                let _ = ctx.run(raw, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let mut area = egui::ScrollArea::vertical();
                        if back_to_top && i == 0 {
                            area = area.vertical_scroll_offset(0.0);
                        }
                        let out = area.show(ui, |ui| {
                            ui.add_space(2000.0);
                            add.show(ui, false, None);
                            let end = ui.cursor().top();
                            ui.add_space(2000.0);
                            end
                        });
                        seen = (out.state.offset.y, out.inner);
                    });
                });
            }
            seen
        };
        let (sender, receiver) = channel();
        let mut add = AddToRetroArch {
            step: Step::Checking(receiver),
            ..Default::default()
        };
        assert_eq!(look(&mut add, false).0, 0.0, "nothing new to show yet");
        sender.send(Err("Close RetroArch first".into())).unwrap();
        let (offset, end) = look(&mut add, false);
        assert!(offset > 0.0 && end <= screen.bottom(), "{offset} {end}");
        assert_eq!(look(&mut add, true).0, 0.0, "the player scrolls freely");
    }

    /// The title never says that nothing was added when the file was changed.
    #[test]
    fn a_change_whose_record_failed_is_not_called_nothing() {
        let ended = |answer: Result<Changed<String>, String>, undo: bool| {
            let (sender, receiver) = channel();
            sender.send(answer).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let place = ChtPlace {
                cheat_root: std::fs::canonicalize(dir.path()).unwrap(),
                folder: "Real Core".into(),
                file_name: "Game.cht".into(),
            };
            let cheat = ChtInstallEntry {
                description: "New".into(),
                code: "AA".into(),
                enabled: true,
                extra_fields: Vec::new(),
            };
            let checked = Box::new(Checked {
                plan: cht_add::plan(&[cheat], &place).unwrap(),
                by_itself: None,
            });
            assert!(!checked.plan.is_written());
            let mut add = AddToRetroArch {
                step: if undo {
                    Step::Undoing(checked, "run".into(), receiver)
                } else {
                    Step::Writing(checked, receiver)
                },
                ..Default::default()
            };
            add.poll();
            match add.step {
                Step::Said(title, _) => title,
                Step::Added(_, _, Some(_)) => "still added",
                _ => panic!("not finished"),
            }
        };
        let why = || "the record failed".to_string();
        assert_eq!(ended(Ok(Err(why())), false), ADDED_WITH_TROUBLE);
        assert_eq!(ended(Err(why()), false), NOT_ADDED);
        assert_eq!(ended(Ok(Err(why())), true), UNDONE_WITH_TROUBLE);
        assert_eq!(ended(Err(why()), true), "still added");
    }

    /// Play's choice only matters where a cheat is ADDED or switched ON: the
    /// list and switching off work whatever Play says (dev.10.4 behaviour).
    #[test]
    fn a_play_that_refuses_still_lets_the_list_show_and_switch_off() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("cheats/Core")).unwrap();
        let file = root.join("cheats/Core/ff7.cht");
        let mine = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"AA\"\n\
                    cheat0_enable = true\n";
        std::fs::write(&file, mine).unwrap();
        let target = Target {
            game_file: None,
            request: CheatDestinationRequest {
                profile_cheat_root: root.join("cheats"),
                retroarch_core: Some("core".into()),
                retroarch_core_required: true,
                platform: None,
                content_basename: Some("ff7".into()),
                playlist_name: None,
                catalogue_name: "ff7".into(),
            },
            core_file: Some("/cores/core_libretro.so".into()),
            configuration: None,
            settings_folder: None,
            plays: super::super::play_pick::PlayPick::Tie,
        };
        let place = Place {
            data_dir: root.join("data"),
            own_name: |_| Ok("Core".into()),
            idle: |_| Ok(()),
            plays: |_| Err("Play starts another copy".into()),
        };
        let ctx = egui::Context::default();
        let wait = |cheats: &mut GameCheats| {
            for _ in 0..600 {
                cheats.poll();
                if !cheats.busy() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the worker did not finish");
        };
        let mut cheats = GameCheats {
            test_place: Some(place.clone()),
            ..GameCheats::default()
        };
        // The list is shown.
        cheats.look(&ctx, target.clone());
        wait(&mut cheats);
        let Some(Ok(listed)) = cheats.shown.take() else {
            panic!(
                "the list was not shown: {:?}",
                cheats.shown.as_ref().map(|s| s.is_ok())
            );
        };
        let index = listed.cheats.first().map(|(i, _)| *i).unwrap();
        // Switching off works and says Undo is in History.
        cheats.switch(&ctx, listed, index, false);
        wait(&mut cheats);
        let Some(Ok(listed)) = cheats.shown.take() else {
            panic!("no list after switching off");
        };
        assert!(
            matches!(&listed.said, Some(Ok(said)) if said.contains("Undo is in History")),
            "{:?}",
            listed.said
        );
        let off = std::fs::read(&file).unwrap();
        assert_ne!(off, mine.as_bytes());
        // Switching on is refused with Play's reason; the file is byte-identical.
        cheats.switch(&ctx, listed, index, true);
        wait(&mut cheats);
        let Some(Ok(listed)) = cheats.shown.take() else {
            panic!("no list after switching on");
        };
        assert!(
            matches!(&listed.said, Some(Err(why)) if why.contains("Play starts another copy")),
            "{:?}",
            listed.said
        );
        assert_eq!(std::fs::read(&file).unwrap(), off);
        // Adding is refused too, and writes nothing.
        let mut add = AddToRetroArch {
            test_place: Some(place),
            ..AddToRetroArch::default()
        };
        let new = ChtInstallEntry {
            description: "New".into(),
            code: "BB".into(),
            enabled: true,
            extra_fields: Vec::new(),
        };
        add.check(&ctx, target, move || Ok(vec![new]));
        add.settle();
        assert!(
            matches!(add.said(), Some(Err(why)) if why.contains("Play starts another copy")),
            "{:?}",
            add.said()
        );
        assert_eq!(std::fs::read(&file).unwrap(), off);
    }
}
