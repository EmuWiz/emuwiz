//! "Add it to RetroArch for me": puts an exhibit's tested code into
//! RetroArch's cheat file for the player's own game. The player's copy is
//! checked first, the change is shown, nothing is written until they agree, and
//! Undo is on the same card (and in History). The checking, writing and Undo are
//! `archivefs_core::cheat_finder::{code_export, native_undo}`, off the UI thread.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use archivefs_core::cheat_finder::code_export::{self, CodePlan, Now, PlaysIn};
use archivefs_core::cheat_finder::native_undo;
use archivefs_core::patch_manager::{KnownDiscovery, KnownFit};
use eframe::egui;

use super::super::history_retroarch_cheats::Source;
use super::super::museum_copies::{Offer, OwnGame, explorable};
use super::super::museum_explore::open_game;
use super::RowEnv;
use crate::ui::page_kit as kit;
use crate::ui::theme::blue;

type Answer<T> = Receiver<Result<T, String>>;

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Checking(Answer<(CodePlan, Option<bool>)>),
    /// Shown to the player, waiting for a yes.
    Ready(Box<CodePlan>),
    Writing(Box<CodePlan>, Answer<Written>, Arc<AtomicU8>),
    /// Written by this run.
    Added(Box<CodePlan>, Written),
    Undoing(Answer<String>),
    Said(Result<String, String>),
}

/// Whether a write may still be left: whoever moves it from `ASKING` first, the
/// worker or Cancel, decides.
const ASKING: u8 = 0;
const SAVING: u8 = 1;
const LEFT: u8 = 2;

fn first(state: &AtomicU8, to: u8) -> bool {
    (state.compare_exchange(ASKING, to, Ordering::SeqCst, Ordering::SeqCst)).is_ok()
}

struct Written {
    /// What Undo needs.
    run: String,
    /// RetroArch may have been started meanwhile.
    warning: Option<String>,
}

struct Pressed {
    entry: KnownDiscovery,
    copy: Option<PathBuf>,
    /// "Add and enable" rather than "Add".
    enable: bool,
    since: Instant,
}

const PLAYS_HERE: &str = "This is the RetroArch I play this game in";

/// The one code being added, and to which exhibit it belongs.
#[derive(Default)]
pub(in crate::gui_v2) struct CodeApply {
    entry: String,
    /// The exhibit the plan was made for.
    checked: Option<KnownDiscovery>,
    step: Step,
    /// An exhibit whose button was pressed, and the copy it named (`None`: the
    /// game whose page this is).
    pressed: Option<Pressed>,
    /// RetroArch switches on enabled cheats by itself when a game starts.
    applies_on_load: Option<bool>,
    /// The game is known to play in the RetroArch whose file is written, or
    /// the player said so.
    plays_here: bool,
    /// The copy that was checked.
    file: PathBuf,
    /// A Play button was pressed: for this file, or for the page's own game.
    play: Option<Option<PathBuf>>,
    /// Play was pressed for this file, but it is not in the library any more.
    gone: Option<PathBuf>,
    #[cfg(test)]
    test_source: Option<Source>,
}

/// What the checksum proves: this file, not that a catalogue verified the game.
const SAME_FILE: &str = "Your game file is exactly the one this code was made for.";

fn stopped<T>() -> Result<T, String> {
    Err("It stopped unexpectedly. Check History before trying again.".into())
}

impl CodeApply {
    fn source(&self) -> impl FnOnce() -> Option<Source> + Send + use<> {
        #[cfg(test)]
        {
            let given = self.test_source.clone();
            move || given
        }
        #[cfg(not(test))]
        super::super::history_retroarch_cheats::real_source
    }

    fn busy(&self) -> bool {
        matches!(
            self.step,
            Step::Checking(_) | Step::Writing(..) | Step::Undoing(_)
        )
    }

    /// Runs `work` with RetroArch's setup on its own thread.
    fn spawn<T: Send + 'static>(
        &self,
        ctx: &egui::Context,
        work: impl FnOnce(&Source) -> Result<T, String> + Send + 'static,
    ) -> Answer<T> {
        let (sender, receiver) = channel();
        let (source, repaint) = (self.source(), ctx.clone());
        std::thread::spawn(move || {
            let done = source()
                .ok_or_else(|| "EmuWiz's data folder could not be found.".to_string())
                .and_then(|source| work(&source));
            let _ = sender.send(done);
            repaint.request_repaint();
        });
        receiver
    }

    /// Takes in what the worker has said so far.
    pub(super) fn poll(&mut self) {
        self.step = match std::mem::take(&mut self.step) {
            Step::Checking(answer) => match answer.try_recv() {
                Ok(Ok((plan, applies_on_load))) => {
                    self.applies_on_load = applies_on_load;
                    self.plays_here = plan.core_known;
                    Step::Ready(Box::new(plan))
                }
                Ok(Err(why)) => Step::Said(Err(why)),
                Err(TryRecvError::Empty) => Step::Checking(answer),
                Err(TryRecvError::Disconnected) => Step::Said(stopped()),
            },
            Step::Writing(plan, answer, state) => match answer.try_recv() {
                Ok(Ok(written)) => Step::Added(plan, written),
                Ok(Err(why)) => Step::Said(Err(why)),
                Err(TryRecvError::Empty) => Step::Writing(plan, answer, state),
                Err(TryRecvError::Disconnected) => Step::Said(stopped()),
            },
            Step::Undoing(answer) => match answer.try_recv() {
                Ok(said) => Step::Said(said),
                Err(TryRecvError::Empty) => Step::Undoing(answer),
                Err(TryRecvError::Disconnected) => Step::Said(stopped()),
            },
            other => other,
        };
    }

    /// Fills in the copy for a button on the page of one `game`.
    pub(super) fn name_copy(&mut self, game: Option<&Path>) {
        if let Some(pressed) = &mut self.pressed
            && pressed.copy.is_none()
        {
            pressed.copy = game.map(Path::to_path_buf);
        }
        if self.play == Some(None) {
            self.play = game.map(|game| Some(game.to_path_buf()));
        }
    }

    /// The copy a button was just pressed for.
    pub(in crate::gui_v2) fn pressed_copy(&self) -> Option<PathBuf> {
        self.pressed.as_ref()?.copy.clone()
    }

    pub(super) fn play_file(&mut self, file: &Path) {
        self.play = Some(Some(file.to_path_buf()));
    }

    /// The game a Play button was just pressed for.
    pub(in crate::gui_v2) fn take_play(&mut self) -> Option<PathBuf> {
        let file = self.play.take().flatten();
        if file.is_some() {
            self.gone = None;
        }
        file
    }

    pub(in crate::gui_v2) fn game_gone(&mut self, file: PathBuf) {
        self.gone = Some(file);
    }

    /// Under a Play button for `file`: why pressing it started nothing.
    pub(super) fn say_gone(&self, ui: &mut egui::Ui, file: &Path) {
        if self.gone.as_deref() == Some(file) {
            ui.label(
                egui::RichText::new(
                    "This game is not in your library any more, so it was not started. Check \
                     that its drive is connected, then scan its folder again.",
                )
                .size(kit::BODY)
                .color(ui.visuals().error_fg_color),
            );
        }
    }

    /// Whether what is being done with `entry` belongs on this page: on one
    /// game's page, only when it is that very copy.
    fn shown_on(&self, entry: &KnownDiscovery, page_game: Option<&Path>) -> bool {
        self.entry == entry.id
            && !matches!(self.step, Step::Idle)
            && page_game.is_none_or(|game| game == self.file)
    }

    /// Whether to hold a pressed button while EmuWiz is still looking for the
    /// player's emulators; not for ever.
    pub(in crate::gui_v2) fn may_wait(&self) -> bool {
        self.pressed
            .as_ref()
            .is_some_and(|pressed| pressed.since.elapsed() < Duration::from_secs(20))
    }

    /// Checks the exhibit whose button was pressed. `plays_in` works out, on
    /// the worker, which emulator the player's copy plays in.
    pub(in crate::gui_v2) fn start_pressed(
        &mut self,
        ctx: &egui::Context,
        plays_in: impl FnOnce() -> PlaysIn + Send + 'static,
    ) {
        let Some(Pressed {
            entry,
            copy: Some(file),
            enable,
            ..
        }) = self.pressed.take()
        else {
            return;
        };
        if self.busy() {
            return;
        }
        self.entry = entry.id.clone();
        self.file = file.clone();
        self.checked = Some(entry.clone());
        self.step = Step::Checking(self.spawn(ctx, move |source| {
            let root = source.target_root.as_deref().map_err(String::clone)?;
            let opened = open_game(&entry, &file)?;
            let files = (opened.path(), opened.played_as());
            let plan = code_export::plan(&entry, files, &plays_in(), enable, root)?;
            core_reads(source, &entry, plan.core_folder)?;
            Ok((plan, source.applies_on_load))
        }));
    }

    fn write(&mut self, ctx: &egui::Context, plan: Box<CodePlan>) {
        let (checked, entry) = (plan.clone(), self.checked.clone());
        let state = Arc::new(AtomicU8::new(ASKING));
        let worker = state.clone();
        let answer = self.spawn(ctx, move |source| {
            // Again: the core may have been replaced while the player was reading.
            let entry = entry.ok_or("This code was not checked, so nothing was changed.")?;
            core_reads(source, &entry, checked.core_folder)?;
            if !first(&worker, SAVING) {
                return Err("Cancelled. Nothing was changed.".into());
            }
            let work = match checked.now {
                Now::Already { .. } => code_export::switch,
                _ => code_export::apply,
            };
            let run = work(&checked, &source.data_dir, &source.idle)?;
            let warning = code_export::started_meanwhile(&checked, &source.idle);
            Ok(Written { run, warning })
        });
        self.step = Step::Writing(plan, answer, state);
    }

    fn undo(&mut self, ctx: &egui::Context, run: String) {
        self.step = Step::Undoing(self.spawn(ctx, move |source| {
            native_undo::undo(&source.data_dir, &run, &source.idle)
        }));
    }
}

/// Refuses unless the core this code was tested in is there and reads `folder`.
fn core_reads(source: &Source, entry: &KnownDiscovery, folder: &str) -> Result<(), String> {
    let stem = entry
        .launch
        .as_ref()
        .map(|launch| launch.core.trim_end_matches("_libretro"));
    let (_, core) = source
        .cores
        .iter()
        .find(|(name, _)| Some(name.as_str()) == stem)
        .ok_or_else(|| {
            format!(
                "EmuWiz did not find the {folder} core in your RetroArch, and this code was tested \
                 in that core, so nothing was changed. You can get cores in RetroArch under Online \
                 Updater, Core Downloader. You can also copy the code and add it yourself."
            )
        })?;
    (source.reads_folder)(core, folder).map_err(|why| {
        format!("{why} You can still copy the code and add it in RetroArch yourself.")
    })
}

fn small(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(
        egui::RichText::new(text)
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
    );
}

fn body(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(egui::RichText::new(text).size(kit::BODY));
}

/// Play buttons for the player's own copies: a normal game with their own
/// saves, in which they use the steps or a cheat they added.
pub(super) fn play_section(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    fit: Option<KnownFit>,
    env: &mut RowEnv<'_>,
) {
    const SHOWN: usize = 3;
    let own = match (fit, env.copies) {
        (Some(KnownFit::Other), _) | (None, None) => return,
        (Some(_), _) => &[][..],
        (None, Some(copies)) => copies.own(entry),
    };
    if fit.is_none() && own.is_empty() {
        return;
    }
    // The exact version first; copies of one title are told apart by folder.
    let mut own: Vec<_> = own.iter().collect();
    own.sort_by_key(|game| !game.exact);
    let more = own.len().saturating_sub(SHOWN);
    own.truncate(SHOWN);
    let label = |game: &OwnGame| {
        let folder = game.file.parent().and_then(Path::file_name);
        match folder {
            Some(folder) if own.iter().filter(|o| o.title == game.title).count() > 1 => {
                format!("Play {} ({})", game.title, folder.to_string_lossy())
            }
            _ => format!("Play {}", game.title),
        }
    };
    ui.push_id(("play-own", &entry.id), |ui| {
        ui.horizontal_wrapped(|ui| {
            if fit.is_some() && kit::secondary_button(ui, "Play").clicked() {
                env.code.play = Some(None);
            }
            for game in &own {
                let pressed = kit::secondary_button(ui, &label(game))
                    .on_hover_text(game.file.display().to_string())
                    .clicked();
                if pressed {
                    env.code.play = Some(Some(game.file.clone()));
                }
            }
        });
    });
    let exact = match fit {
        Some(fit) => fit == KnownFit::Exact,
        None => own.iter().all(|game| game.exact),
    };
    if more > 0 {
        small(ui, format!("You have {more} more in your library."));
    }
    for file in own.iter().map(|g| g.file.as_path()).chain(env.page_game) {
        env.code.say_gone(ui, file);
    }
    if own.iter().any(|game| game.exact) && !exact {
        // Some are and some are not: say which button starts which.
        for game in &own {
            small(
                ui,
                format!(
                    "{}: {}",
                    label(game),
                    if game.exact {
                        "exactly the version this was made for."
                    } else {
                        "not confirmed to be the version this was made for, so it may not work."
                    }
                ),
            );
        }
    } else if !exact {
        small(
            ui,
            "Your version is not confirmed to be the one this was made for, so it may not work \
             in it.",
        );
    }
    if explorable(entry) {
        small(
            ui,
            "Play starts your own game with your own saves. Explore uses a disposable session \
             and never touches them.",
        );
    }
}

/// The "add it for me" part of an exhibit with a code.
pub(super) fn section(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    fit: Option<KnownFit>,
    env: &mut RowEnv<'_>,
) {
    if let Some(why) = code_export::not_offered(entry) {
        // Said only where a player could expect it: a tested code.
        if explorable(entry) {
            small(ui, why);
        }
        return;
    }
    if !explorable(entry) {
        return;
    }
    if env.code.shown_on(entry, env.page_game) {
        if env.page_game.is_none() {
            small(ui, format!("Your game: {}", env.code.file.display()));
        }
        return progress(ui, env.code);
    }
    if env.code.pressed.as_ref().is_some_and(|p| {
        p.entry.id == entry.id
            && (p.copy.is_none() || env.page_game.is_none() || p.copy.as_deref() == env.page_game)
    }) {
        return body(ui, "Finding out which emulator you play this game in…");
    }
    // The same copies Explore would open, and one not identified yet: its
    // checksum is worked out before anything is written.
    let copies = match fit {
        Some(KnownFit::Exact | KnownFit::Unchecked) => vec![(None, None)],
        Some(_) => return,
        None => match env.copies.map(|copies| copies.offer(entry)) {
            Some(Offer::Copies { copies, .. }) => copies
                .iter()
                .map(|copy| (Some(copy.path.clone()), Some(copy.title.clone())))
                .collect(),
            _ => return,
        },
    };
    let several = copies.len() > 1;
    let off_only = code_export::only_switched_off(entry);
    for (path, title) in copies {
        if several && let (Some(title), Some(path)) = (title, path.as_deref()) {
            let folder = path.parent().unwrap_or(path).display();
            body(ui, format!("{title}, in {folder}"));
        }
        ui.push_id(("add-code", &path), |ui| {
            ui.horizontal_wrapped(|ui| {
                for (label, enable) in [("Add cheat", false), ("Add and enable cheat", true)] {
                    if enable && off_only.is_some() {
                        continue;
                    }
                    let button = ui
                        .add_enabled_ui(!env.code.busy() && env.code.pressed.is_none(), |ui| {
                            kit::secondary_button(ui, label)
                        })
                        .inner;
                    if button.clicked() {
                        env.code.pressed = Some(Pressed {
                            entry: entry.clone(),
                            copy: path.clone(),
                            enable,
                            since: Instant::now(),
                        });
                    }
                }
            });
        });
    }
    if env.code.busy() || env.code.pressed.is_some() {
        small(
            ui,
            "EmuWiz is still busy with another code. These buttons work again when it is done.",
        );
    }
    if let Some(why) = off_only {
        small(ui, why);
    }
    small(
        ui,
        "Puts this code in RetroArch's cheat file for your game. EmuWiz checks your game first \
         and shows what will change. Nothing is written until you agree. A code that is there \
         already can be switched on or off.",
    );
}

fn progress(ui: &mut egui::Ui, code: &mut CodeApply) {
    let ctx = ui.ctx().clone();
    let by_itself = code.applies_on_load;
    match std::mem::take(&mut code.step) {
        Step::Idle => {}
        Step::Checking(answer) => {
            body(
                ui,
                "Checking your game and RetroArch's cheat file… A disc can take a minute or two.",
            );
            // Nothing is written while checking, so it can simply be left.
            if !kit::secondary_button(ui, "Cancel").clicked() {
                code.step = Step::Checking(answer);
            }
        }
        Step::Writing(plan, answer, state) => {
            let asking = state.load(Ordering::SeqCst) == ASKING;
            body(
                ui,
                if asking {
                    "Checking RetroArch's core once more…"
                } else {
                    "Saving the cheat file…"
                },
            );
            // Until saving starts it can be left; nothing is written then.
            let left = asking && kit::secondary_button(ui, "Cancel").clicked();
            code.step = if left && first(&state, LEFT) {
                Step::Said(Ok("Cancelled. Nothing was changed.".into()))
            } else {
                Step::Writing(plan, answer, state)
            };
        }
        Step::Undoing(answer) => {
            body(ui, "Undoing…");
            code.step = Step::Undoing(answer);
        }
        Step::Ready(plan) => {
            let state = if plan.enabled {
                "switched on"
            } else {
                "switched off"
            };
            let name = &plan.name;
            body(
                ui,
                match plan.now {
                    Now::NoFile => format!(
                        "{SAME_FILE} EmuWiz will make a cheat file with \
                         \"{name}\" in it, {state}."
                    ),
                    Now::Kept(0) => format!(
                        "{SAME_FILE} EmuWiz will add \"{name}\", {state}, to the cheat file \
                         already there, which has no cheats in it now. The file is backed up first."
                    ),
                    Now::Kept(n) => format!(
                        "{SAME_FILE} EmuWiz will add \"{name}\", {state}, to \
                         the cheat file already there. {} and the file is backed up first.",
                        if n == 1 {
                            "The cheat already in it stays as it is,".to_string()
                        } else {
                            format!("The {n} cheats already in it stay as they are,")
                        }
                    ),
                    Now::Already { .. } if plan.no_switch.is_some() => format!(
                        "This code is already in RetroArch's cheat file for your game. {}",
                        plan.no_switch.unwrap_or_default()
                    ),
                    Now::Already { on } => format!(
                        "This code is already in RetroArch's cheat file for your game, as \
                         \"{name}\", switched {}.",
                        if on { "on" } else { "off" }
                    ),
                },
            );
            small(ui, format!("File: {}", plan.destination.display()));
            if !plan.core_known {
                small(
                    ui,
                    format!(
                        "EmuWiz could not tell which emulator you play this game in. The code was \
                         tested in RetroArch's {} core and only works there, in the RetroArch \
                         installation this file belongs to.",
                        plan.core_folder
                    ),
                );
            }
            let already = matches!(plan.now, Now::Already { .. });
            let writes = !already || plan.switch_to.is_some();
            if !plan.core_known && writes {
                ui.checkbox(&mut code.plays_here, PLAYS_HERE);
            }
            if let Now::Already { on } = plan.now
                && plan.no_switch.is_none()
            {
                how_to_use(ui, &plan, on, by_itself);
            }
            let (mut yes, mut no) = (false, false);
            ui.horizontal_wrapped(|ui| {
                yes = writes
                    && ui
                        .add_enabled_ui(code.plays_here, |ui| {
                            kit::primary_button(
                                ui,
                                match plan.switch_to {
                                    Some(true) => "Switch it on",
                                    Some(false) => "Switch it off",
                                    None if plan.enabled => "Yes, add and enable it",
                                    None => "Yes, add it",
                                },
                            )
                        })
                        .inner
                        .clicked();
                no = kit::secondary_button(ui, if already { "Close" } else { "Cancel" }).clicked();
            });
            if already && writes {
                small(
                    ui,
                    "Only this cheat is switched. The file is backed up first, and Undo switches \
                     it back.",
                );
            }
            if yes {
                code.write(&ctx, plan);
            } else if !no {
                code.step = Step::Ready(plan);
            }
        }
        Step::Added(plan, written) => {
            let on = plan.switch_to.unwrap_or(plan.enabled);
            let state = if on { "on" } else { "off" };
            body(
                ui,
                if plan.switch_to.is_some() {
                    format!("Switched \"{}\" {state}.", plan.name)
                } else {
                    format!("Added \"{}\", switched {state}.", plan.name)
                },
            );
            small(ui, format!("File: {}", plan.destination.display()));
            if let Some(warning) = &written.warning {
                ui.label(
                    egui::RichText::new(warning)
                        .size(kit::BODY)
                        .color(ui.visuals().warn_fg_color),
                );
            }
            how_to_use(ui, &plan, on, by_itself);
            small(
                ui,
                if plan.switch_to.is_some() {
                    "Undo also works after you have played: it switches only this cheat back and \
                     keeps everything else. If you have switched it yourself since, your own \
                     choice is changed too. It is in History too."
                } else {
                    "Undo also works after you have played: it takes out only this cheat and \
                     keeps everything else. It is in History too."
                },
            );
            let (mut undo, mut done) = (false, false);
            ui.horizontal_wrapped(|ui| {
                if kit::primary_button(ui, "Play").clicked() {
                    code.play = Some(Some(code.file.clone()));
                }
                undo = kit::secondary_button(ui, "Undo").clicked();
                done = kit::secondary_button(ui, "Done").clicked();
            });
            let file = code.file.clone();
            code.say_gone(ui, &file);
            if undo {
                code.undo(&ctx, written.run);
            } else if !done {
                code.step = Step::Added(plan, written);
            }
        }
        Step::Said(said) => {
            match &said {
                Ok(text) => body(ui, text),
                Err(why) => {
                    ui.label(
                        egui::RichText::new(why)
                            .size(kit::BODY)
                            .color(ui.visuals().error_fg_color),
                    );
                }
            }
            if !kit::secondary_button(ui, "Close").clicked() {
                code.step = Step::Said(said);
            }
        }
    }
}

/// What is left for the player to do, which depends on RetroArch's own setting.
fn how_to_use(ui: &mut egui::Ui, plan: &CodePlan, on: bool, by_itself: Option<bool>) {
    let core = plan.core_folder;
    body(
        ui,
        match (on, by_itself) {
            (true, Some(true)) => format!(
                "Play the game in RetroArch with the {core} core. RetroArch is set to switch \
                 enabled cheats on by itself."
            ),
            (true, None) => format!(
                "Play the game in RetroArch with the {core} core. If the cheat does not start by \
                 itself, press F1, choose Quick Menu, then Cheats, then Apply Changes."
            ),
            (true, Some(false)) => format!(
                "Play the game in RetroArch with the {core} core. RetroArch is not set to start \
                 enabled cheats by itself, so press F1, choose Quick Menu, then Cheats, then \
                 Apply Changes. To have it do so every time, switch on Auto-Apply Cheats During \
                 Game Load on that same page."
            ),
            (false, _) => format!(
                "To use it: play the game in RetroArch with the {core} core, press F1, choose \
                 Quick Menu, then Cheats, switch \"{}\" on and choose Apply Changes.",
                plan.name
            ),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::museum_copies::Copies;
    use archivefs_core::patch_manager::parse_known_discoveries;
    use sha1::{Digest as _, Sha1};

    fn draw(entry: &KnownDiscovery, code: &mut CodeApply, press: Option<&str>) -> Vec<String> {
        draw_as(KnownFit::Exact, entry, code, press)
    }

    fn draw_as(
        fit: KnownFit,
        entry: &KnownDiscovery,
        code: &mut CodeApply,
        press: Option<&str>,
    ) -> Vec<String> {
        // The page of the copy it was started for.
        let page = code.file.clone();
        let page = (!page.as_os_str().is_empty()).then_some(page.as_path());
        draw_env((page, None), code, press, |ui, env| {
            section(ui, entry, Some(fit), env)
        })
    }

    fn draw_env(
        (page_game, copies): (Option<&Path>, Option<&Copies>),
        code: &mut CodeApply,
        press: Option<&str>,
        show: impl Fn(&mut egui::Ui, &mut RowEnv<'_>),
    ) -> Vec<String> {
        let context = egui::Context::default();
        let mut texts = Vec::new();
        let mut events = Vec::new();
        // Drawn, then pressed and released where the button was drawn.
        for pass in 0..4 {
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 700.0),
                    )),
                    events: std::mem::take(&mut events),
                    ..Default::default()
                },
                |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        let mut env = RowEnv {
                            thumbs: &mut Default::default(),
                            folder: None,
                            explore: &mut Default::default(),
                            copies,
                            want: &mut None,
                            code,
                            page_game,
                        };
                        show(ui, &mut env);
                    });
                },
            );
            if pass == 0 {
                texts = crate::gui_v2::tests::text(&output);
            }
            if let (Some(label), 0..2) = (press, pass) {
                let at = output
                    .shapes
                    .iter()
                    .find_map(|s| place_of(&s.shape, label))
                    .unwrap_or_else(|| panic!("no {label} in {texts:?}"));
                if pass == 0 {
                    events.push(egui::Event::PointerMoved(at));
                }
                for pressed in [true, false] {
                    if pass == 1 {
                        events.push(egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        });
                    }
                }
            }
        }
        texts
    }

    fn place_of(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.pos + text.galley.size() / 2.0)
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| place_of(s, label)),
            _ => None,
        }
    }

    fn wait(code: &mut CodeApply) {
        let start = Instant::now();
        while code.busy() {
            assert!(start.elapsed() < Duration::from_secs(20), "the worker hung");
            std::thread::sleep(Duration::from_millis(5));
            code.poll();
        }
    }

    fn entry(tier: &str) -> KnownDiscovery {
        let sha1: String = Sha1::digest(b"a game")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let text = serde_json::json!({"version": 2, "entries": [{
            "id": "warp", "system": "Sega - Mega Drive - Genesis", "game": "Zed (USA)",
            "title": "Warp room", "tier": tier, "sha1": sha1,
            "verification": "retroarch_verified",
            "native": {"format": "retroarch_cht", "code": "ATBT-AA5G"},
            "launch": {"core": "genesis_plus_gx_libretro", "rom_sha1": sha1,
                       "core_sha256": "ab".repeat(32)},
        }]});
        let list = parse_known_discoveries(text.to_string().as_bytes()).unwrap();
        list.search("", 1)[0].clone()
    }

    /// A copy of the game, its cheat file and the code card.
    fn rig(dir: &Path) -> (PathBuf, PathBuf, CodeApply) {
        let game = dir.join("Zed (USA).md");
        std::fs::write(&game, b"a game").unwrap();
        let root = dir.join("cheats");
        std::fs::create_dir_all(&root).unwrap();
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let file = root.join("Genesis Plus GX/Zed (USA).cht");
        let code = CodeApply {
            test_source: Some(Source {
                data_dir: data,
                target_root: Ok(root),
                idle: |_| Ok(()),
                applies_on_load: Some(true),
                cores: vec![("genesis_plus_gx".into(), "/c/genesis_plus_gx.so".into())],
                reads_folder: |_, _| Ok(()),
                own_name: |_| Err("not asked".into()),
            }),
            ..Default::default()
        };
        (game, file, code)
    }

    /// Which RetroArch plays the game is not known: the player says so first.
    #[test]
    fn an_unknown_installation_has_to_be_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        code.start_pressed(&egui::Context::default(), || PlaysIn::NotKnown);
        wait(&mut code);
        let texts = draw(&entry, &mut code, Some("Yes, add it"));
        assert!(texts.iter().any(|t| t == PLAYS_HERE), "{texts:?}");
        assert!(!code.busy() && !file.exists(), "not before it is confirmed");
        draw(&entry, &mut code, Some(PLAYS_HERE));
        draw(&entry, &mut code, Some("Yes, add it"));
        wait(&mut code);
        assert!(file.exists());
    }

    #[test]
    fn a_player_adds_a_code_sees_where_it_went_and_undoes_it() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        let entry = entry("verified");
        let ctx = egui::Context::default();

        let texts = draw(&entry, &mut code, Some("Add and enable cheat"));
        assert!(texts.iter().any(|t| t == "Add cheat"), "{texts:?}");
        code.name_copy(Some(&game));
        assert_eq!(code.pressed_copy().as_deref(), Some(game.as_path()));
        let folder = dir.path().join("cheats");
        code.start_pressed(&ctx, || {
            PlaysIn::Core("genesis_plus_gx".into(), Some(folder))
        });
        wait(&mut code);
        assert!(!file.exists(), "nothing is written before a yes");
        let texts = draw(&entry, &mut code, Some("Yes, add and enable it"));
        assert!(
            texts.iter().any(|t| t.contains("Zed (USA).cht")),
            "{texts:?}"
        );
        wait(&mut code);
        let written = std::fs::read_to_string(&file).unwrap();
        assert!(written.contains("ATBT-AA5G") && written.contains("cheat0_enable = true"));
        let texts = draw(&entry, &mut code, Some("Undo"));
        assert!(
            texts.iter().any(|t| t.contains("Genesis Plus GX core")),
            "{texts:?}"
        );
        wait(&mut code);
        assert!(!file.exists(), "Undo takes the new file away again");
        let texts = draw(&entry, &mut code, None);
        assert!(texts.iter().any(|t| t.contains("Undone")), "{texts:?}");
    }

    /// Pressing the button for a code that is there already offers the switch.
    #[test]
    fn a_player_switches_a_cheat_they_have_and_undoes_it() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mine = "cheats = 1\ncheat0_desc = \"Mine\"\ncheat0_code = \"ATBT-AA5G\"\n\
                    cheat0_enable = false\n";
        std::fs::write(&file, mine).unwrap();
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        let folder = dir.path().join("cheats");
        code.start_pressed(&egui::Context::default(), || {
            PlaysIn::Core("genesis_plus_gx".into(), Some(folder))
        });
        wait(&mut code);
        let texts = draw(&entry, &mut code, Some("Switch it on"));
        assert!(texts.iter().any(|t| t.contains("as \"Mine\"")), "{texts:?}");
        wait(&mut code);
        let on = mine.replace("enable = false", "enable = true");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), on);
        draw(&entry, &mut code, Some("Play"));
        assert_eq!(code.take_play(), Some(game));
        draw(&entry, &mut code, Some("Undo"));
        wait(&mut code);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
    }

    /// Some packages install one core under another's file name.
    #[test]
    fn a_core_that_reads_another_folder_gets_no_code() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        code.test_source.as_mut().unwrap().reads_folder = |core, folder| {
            assert_eq!(core, Path::new("/c/genesis_plus_gx.so"));
            Err(format!("really the PicoDrive core, not {folder}"))
        };
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        code.start_pressed(&egui::Context::default(), || PlaysIn::NotKnown);
        wait(&mut code);
        let texts = draw(&entry, &mut code, None);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("really the PicoDrive core, not Genesis Plus GX")),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|t| t == "Yes, add it"), "{texts:?}");
        assert!(!file.exists());
    }

    /// Not in the list is not the same as fine: nothing is offered.
    #[test]
    fn a_core_that_is_not_found_gets_no_code() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        code.test_source.as_mut().unwrap().cores = vec![("picodrive".into(), "/c/p.so".into())];
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        code.start_pressed(&egui::Context::default(), || PlaysIn::NotKnown);
        wait(&mut code);
        let texts = draw(&entry, &mut code, None);
        assert!(
            texts
                .iter()
                .any(|t| t.contains("did not find the Genesis Plus GX core")),
            "{texts:?}"
        );
        assert!(!texts.iter().any(|t| t == "Yes, add it"), "{texts:?}");
        assert!(!file.exists());
    }

    #[test]
    fn a_core_replaced_while_the_change_is_shown_gets_no_code() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        let folder = dir.path().join("cheats");
        code.start_pressed(&egui::Context::default(), || {
            PlaysIn::Core("genesis_plus_gx".into(), Some(folder))
        });
        wait(&mut code);
        code.test_source.as_mut().unwrap().reads_folder =
            |_, _| Err("it calls itself PicoDrive now".into());
        draw(&entry, &mut code, Some("Yes, add it"));
        wait(&mut code);
        let texts = draw(&entry, &mut code, None);
        assert!(
            texts.iter().any(|t| t.contains("PicoDrive now")),
            "{texts:?}"
        );
        assert!(!file.exists());
    }

    #[test]
    fn a_check_that_takes_too_long_can_be_left() {
        let (_never, answer) = channel();
        let mut code = CodeApply {
            entry: "warp".into(),
            step: Step::Checking(answer),
            ..Default::default()
        };
        draw(&entry("verified"), &mut code, Some("Cancel"));
        assert!(!code.busy());
    }

    /// Cancel works until saving starts, and then nothing is written.
    #[test]
    fn adding_can_be_cancelled_until_saving_starts() {
        static GO: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        let folder = dir.path().join("cheats");
        code.start_pressed(&egui::Context::default(), || {
            PlaysIn::Core("genesis_plus_gx".into(), Some(folder))
        });
        wait(&mut code);
        code.test_source.as_mut().unwrap().reads_folder = |_, _| {
            drop(GO.lock());
            Ok(())
        };
        let stuck = GO.lock().unwrap();
        draw(&entry, &mut code, Some("Yes, add it"));
        let Step::Writing(_, _, state) = &code.step else {
            panic!("not adding")
        };
        let state = state.clone();
        draw(&entry, &mut code, Some("Cancel"));
        assert!(!code.busy());
        drop(stuck);
        for _ in 0..400 {
            if Arc::strong_count(&state) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(Arc::strong_count(&state), 1, "the worker has ended");
        assert!(!file.exists());

        state.store(SAVING, Ordering::SeqCst);
        assert!(!first(&state, LEFT), "too late to cancel");
    }

    #[test]
    fn a_code_that_stops_the_game_starting_is_only_added_switched_off() {
        let mut late = entry("verified");
        late.launch.as_mut().unwrap().cheat_after_boot = true;
        let texts = draw(&late, &mut CodeApply::default(), None);
        assert!(texts.iter().any(|t| t == "Add cheat"), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("Add and enable")));
        assert!(
            texts
                .iter()
                .any(|t| t.contains("can only be added switched off"))
        );
    }

    /// A game no catalogue has identified has no checksum yet. The code is still
    /// offered, and another version is refused before anything is written.
    #[test]
    fn a_game_not_identified_yet_is_checked_when_the_button_is_pressed() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        std::fs::write(&game, b"another version").unwrap();
        let entry = entry("verified");
        let other = draw_as(KnownFit::Other, &entry, &mut code, None);
        assert!(!other.iter().any(|t| t == "Add cheat"), "{other:?}");
        draw_as(KnownFit::Unchecked, &entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        code.start_pressed(&egui::Context::default(), || PlaysIn::NotKnown);
        wait(&mut code);
        let texts = draw(&entry, &mut code, None);
        assert!(texts.iter().any(|t| t.contains("not used")), "{texts:?}");
        assert!(!file.exists());
    }

    /// Started for one copy, the same exhibit on another copy's page shows its
    /// own buttons, not the first copy's change.
    #[test]
    fn another_copys_page_never_shows_this_copys_change() {
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        code.start_pressed(&egui::Context::default(), || PlaysIn::NotKnown);
        wait(&mut code);
        let other = dir.path().join("other/Zed (USA).md");
        let on = |page: &Path, code: &mut CodeApply| {
            draw_env((Some(page), None), code, None, |ui, env| {
                section(ui, &entry, Some(KnownFit::Exact), env)
            })
        };
        let texts = on(&other, &mut code);
        assert!(texts.iter().any(|t| t == "Add cheat"), "{texts:?}");
        assert!(!texts.iter().any(|t| t == "Yes, add it"), "{texts:?}");
        let texts = on(&game, &mut code);
        assert!(texts.iter().any(|t| t == "Yes, add it"), "{texts:?}");
        assert!(!file.exists());
    }

    /// RetroArch started just after the change: the player is told.
    #[test]
    fn a_retroarch_started_meanwhile_is_said_after_adding() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let dir = tempfile::tempdir().unwrap();
        let (game, file, mut code) = rig(dir.path());
        code.test_source.as_mut().unwrap().idle = |_| {
            if ASKED.fetch_add(1, Ordering::SeqCst) < 2 {
                Ok(())
            } else {
                Err("RetroArch is running".into())
            }
        };
        let entry = entry("verified");
        draw(&entry, &mut code, Some("Add cheat"));
        code.name_copy(Some(&game));
        let folder = dir.path().join("cheats");
        code.start_pressed(&egui::Context::default(), || {
            PlaysIn::Core("genesis_plus_gx".into(), Some(folder))
        });
        wait(&mut code);
        draw(&entry, &mut code, Some("Yes, add it"));
        wait(&mut code);
        assert!(file.exists());
        let texts = draw(&entry, &mut code, None);
        assert!(
            texts.iter().any(|t| t.contains("may have been started")),
            "{texts:?}"
        );
    }

    /// Play is offered for the player's own version only, says when it is not
    /// confirmed, and says so when the game has left the library.
    #[test]
    fn play_is_honest_about_the_version_and_a_missing_game() {
        let entry = entry("verified");
        let game = Path::new("/games/Zed (USA).md");
        let mut code = CodeApply::default();
        let play = |fit, code: &mut CodeApply, press| {
            draw_env((Some(game), None), code, press, |ui, env| {
                play_section(ui, &entry, Some(fit), env)
            })
        };
        let other = play(KnownFit::Other, &mut code, None);
        assert!(!other.iter().any(|t| t.contains("Play")), "{other:?}");
        let unsure = |texts: &[String]| texts.iter().any(|t| t.contains("not confirmed"));
        assert!(unsure(&play(KnownFit::Unchecked, &mut code, None)));
        assert!(!unsure(&play(KnownFit::Exact, &mut code, Some("Play"))));
        code.name_copy(Some(game));
        let file = code.take_play().unwrap();
        code.game_gone(file);
        let texts = play(KnownFit::Exact, &mut code, None);
        assert!(
            texts.iter().any(|t| t.contains("not in your library")),
            "{texts:?}"
        );
    }

    #[test]
    fn an_untested_code_is_never_added_for_the_player() {
        let mut code = CodeApply::default();
        let texts = draw(&entry("known_untested"), &mut code, None);
        assert!(!texts.iter().any(|t| t.contains("Add")), "{texts:?}");
    }
}
