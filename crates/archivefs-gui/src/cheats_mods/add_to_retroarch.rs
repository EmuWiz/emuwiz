//! Adding chosen cheats to a game's RetroArch cheat file, for Cheats & Mods
//! and the "Your cheat files" page: checked first, shown, written on a yes,
//! with Undo. What is in the file already stays. The checking, writing and Undo
//! are `archivefs_core::cheat_finder::{cht_add, native_undo}`, off the UI
//! thread; the page decides whether its confirmation still holds.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::cheat_finder::cht_add::{self, AddPlan};
use archivefs_core::cheat_finder::native_undo;
use archivefs_core::patch_manager::{CheatDestinationRequest, ChtInstallEntry};
use eframe::egui;

use crate::ui::components as widgets;

/// Which RetroArch, core and game the cheats are for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) request: CheatDestinationRequest,
    /// The core's file, which is asked for the name of its cheat folder.
    pub(crate) core_file: Option<PathBuf>,
    /// RetroArch's settings file, only read.
    pub(crate) configuration: Option<PathBuf>,
}

/// Where EmuWiz keeps its records, and what it asks RetroArch.
#[derive(Clone)]
pub(crate) struct Place {
    pub(crate) data_dir: PathBuf,
    pub(crate) own_name: fn(&Path) -> Result<String, String>,
    pub(crate) idle: fn(&Path) -> Result<(), String>,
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
    })
}

/// One checked addition and what decides how the player uses it.
pub(crate) struct Checked {
    plan: AddPlan,
    /// RetroArch switches on enabled cheats by itself when a game starts.
    by_itself: Option<bool>,
}

type Answer<T> = Receiver<Result<T, String>>;

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Checking(Answer<Checked>),
    /// Shown to the player, waiting for a yes.
    Ready(Box<Checked>),
    Writing(Box<Checked>, Answer<String>),
    /// Written by this run, which Undo needs, and why the last Undo was refused.
    Added(Box<Checked>, String, Option<String>),
    Undoing(Box<Checked>, String, Answer<String>),
    Said(Result<String, String>),
}

/// The one addition a page is making.
#[derive(Default)]
pub(crate) struct AddToRetroArch {
    step: Step,
    target: Option<Target>,
    #[cfg(test)]
    pub(crate) test_place: Option<Place>,
}

fn stopped() -> String {
    "It stopped unexpectedly. Check History before trying again.".into()
}

impl AddToRetroArch {
    fn spawn<T: Send + 'static>(
        &self,
        ctx: &egui::Context,
        work: impl FnOnce(&Place) -> Result<T, String> + Send + 'static,
    ) -> Answer<T> {
        #[cfg(test)]
        let place = {
            let given = self.test_place.clone();
            move || given
        };
        #[cfg(not(test))]
        let place = real_place;
        let (sender, receiver) = channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let done = place()
                .ok_or_else(|| "EmuWiz's data folder could not be found.".to_string())
                .and_then(|place| work(&place));
            let _ = sender.send(done);
            repaint.request_repaint();
        });
        receiver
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
            let core = to.core_file.as_deref().ok_or(
                "The RetroArch core that plays this game was not found, so EmuWiz cannot tell \
                 which cheat folder it reads. Nothing was changed.",
            )?;
            let name = (place.own_name)(core)?;
            let plan = cht_add::plan(&cheats, &cht_add::place_for(&to.request, &name)?)?;
            Ok(Checked {
                plan,
                by_itself: to.configuration.as_deref().and_then(|settings| {
                    archivefs_core::patch_manager::read_config_bool(
                        settings,
                        None,
                        "apply_cheats_after_load",
                    )
                }),
            })
        }));
        self.target = Some(target);
    }

    /// Takes in what the worker has said so far.
    pub(crate) fn poll(&mut self) {
        fn answer<T>(from: &Answer<T>) -> Option<Result<T, String>> {
            match from.try_recv() {
                Ok(said) => Some(said),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(stopped())),
            }
        }
        self.step = match std::mem::take(&mut self.step) {
            Step::Checking(from) => match answer(&from) {
                None => Step::Checking(from),
                Some(Ok(checked)) => Step::Ready(Box::new(checked)),
                Some(Err(why)) => Step::Said(Err(why)),
            },
            Step::Writing(checked, from) => match answer(&from) {
                None => Step::Writing(checked, from),
                Some(Ok(run)) => Step::Added(checked, run, None),
                Some(Err(why)) => Step::Said(Err(why)),
            },
            Step::Undoing(checked, run, from) => match answer(&from) {
                None => Step::Undoing(checked, run, from),
                Some(Ok(said)) => Step::Said(Ok(said)),
                // Undo stays there, for when RetroArch has been closed.
                Some(Err(why)) => Step::Added(checked, run, Some(why)),
            },
            other => other,
        };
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
        self.step = Step::Said(Err(why.into()));
    }

    /// The page's confirmation holds: writes the change that was shown.
    pub(crate) fn write(&mut self, ctx: &egui::Context) {
        self.step = match std::mem::take(&mut self.step) {
            Step::Ready(checked) if !checked.plan.added.is_empty() => {
                let plan = checked.plan.clone();
                let answer = self.spawn(ctx, move |place| {
                    cht_add::apply(&plan, "cheat page", &place.data_dir, &place.idle)
                });
                Step::Writing(checked, answer)
            }
            other => other,
        };
    }

    fn undo(&mut self, ctx: &egui::Context, checked: Box<Checked>, run: String) {
        let id = run.clone();
        let answer = self.spawn(ctx, move |place| {
            native_undo::undo(&place.data_dir, &id, &place.idle)
        });
        self.step = Step::Undoing(checked, run, answer);
    }

    /// Shows the step; `true` when the player confirmed the change. `checking`:
    /// the page is still making sure that the confirmation holds.
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, checking: bool, notice: Option<&str>) -> bool {
        self.poll();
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
                next = Some(step);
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
            Step::Said(said) => {
                let (title, text, tone) = match &said {
                    Ok(text) => ("Undone", text, widgets::StatusTone::Info),
                    Err(why) => ("Nothing was added", why, widgets::StatusTone::Blocked),
                };
                widgets::banner(ui, title, text, tone);
                if !ui.button("Close").clicked() {
                    next = Some(Step::Said(said));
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
            Step::Said(said) => Some(said),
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
