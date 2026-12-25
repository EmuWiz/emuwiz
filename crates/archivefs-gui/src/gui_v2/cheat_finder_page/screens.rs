//! The Cheat Finder screens (design note section 2): one big button per
//! screen, the rounds table always under it, the candidates near the end,
//! advanced details collapsed. Drawing only: every click becomes an
//! [`Action`] for the page, and the finder slot does the rest.

use eframe::egui::{self, RichText};

use super::launch::{finder_args, game_head, start_choices};
use super::ps3::Ps3Standalone;
use super::xemu::XemuStandalone;
use super::{
    Action, Answer, Availability, CANDIDATES_AT, CHECK_VERSION, CHT_NOTE, FREEZE_NOTE, FinderPage,
    GAME_FOCUS_HINT, GameState, LEAVE_QUESTION, LIKELY_MATCH, LookingFor, NONE_LEFT, NumberOrder,
    SETUP_STEPS, STATE_NOTE, Scratch, Screen, Standalone, UNDO_NOTE, WORKSHOP_NOTE, thousands,
};
use crate::gui_v2::App;
use crate::gui_v2::pages::primary;
use crate::gui_v2::routes::Route;
use crate::ui::page_kit::{self, Chip};
use archivefs_core::cheat_finder::finder::{StartFailure, default_scratch_parent, scratch_parent};
use archivefs_core::cheat_finder::lane::FinderLane;
use archivefs_core::cheat_finder::profiles;
use archivefs_core::cheat_finder::progress::{self, StartPick, StateTrust};
use archivefs_core::cheat_finder::script::Seen;

/// The app-wide "Cheat Finder is running" line (see [`App::finder_banner`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::gui_v2) struct FinderBanner {
    pub game: i64,
    pub text: String,
    /// Stop was asked: only Open is offered while it closes.
    pub stopping: bool,
}

impl App {
    /// What the banner says, or `None` when no session is open or its own
    /// page is shown (that page has its own Stop).
    pub(in crate::gui_v2) fn finder_banner(&self) -> Option<FinderBanner> {
        let game = self.mods.finder_game()?;
        if self.router.current == Route::CheatFinder(game) {
            return None;
        }
        let name = self
            .library
            .game(game)
            .map(|g| g.title.clone())
            .unwrap_or_else(|| "a game".into());
        let stopping = self.mods.finder_stopping();
        let text = if stopping {
            format!("Cheat Finder is closing the game window for {name}…")
        } else {
            format!("Cheat Finder is running for {name}")
        };
        Some(FinderBanner {
            game,
            text,
            stopping,
        })
    }

    /// The banner, on every page but the finder's own: Open, and Stop (the
    /// normal quit path) unless it is already closing.
    pub(in crate::gui_v2) fn cheat_finder_banner(&mut self, context: &egui::Context) {
        let Some(banner) = self.finder_banner() else {
            return;
        };
        egui::TopBottomPanel::bottom("v2_cheat_finder_banner").show(context, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(&banner.text);
                if ui.button("Open").clicked() {
                    self.go(Route::CheatFinder(banner.game));
                }
                if !banner.stopping && ui.button("Stop").clicked() {
                    self.mods.stop_finder();
                }
            });
        });
    }

    /// `Route::CheatFinder(game)`.
    pub(in crate::gui_v2) fn cheat_finder(&mut self, ui: &mut egui::Ui, game_id: i64) {
        // First, so a pending "Close the game window?" is always shown and
        // leaving can never be locked.
        self.finder_leave_dialog(ui);
        let game = self.library.game(game_id).map(|g| {
            (
                g.title.clone(),
                g.platform.clone(),
                g.archive.absolute_path.clone(),
            )
        });
        let Some((title, platform, content)) = game else {
            ui.label("This game is no longer in the current library.");
            if self.mods.finder_game() == Some(game_id) && !self.mods.finder_stopping() {
                ui.label("Its Cheat Finder game window is still open.");
                if primary(ui, "Close the game") {
                    self.mods.stop_finder();
                }
            }
            return;
        };
        if let Some(other) = self.mods.finder_game().filter(|g| *g != game_id) {
            self.finder_running_elsewhere(ui, other);
            return;
        }
        let kept = self.mods.finder_page().is_some_and(|p| p.game == game_id);
        if !kept {
            // Once per opening, read only.
            let launch = self.finder_launch(ui.ctx(), game_id);
            let availability = match &launch {
                Ok(paths) => {
                    Availability::for_game(&paths.core, &paths.content, &game_head(&paths.content))
                }
                Err(why) => Availability::CannotLaunch(why.clone()),
            };
            // The player's progress to start from, listed once, read only.
            let start = match (&launch, &availability) {
                (Ok(paths), Availability::Search { profile, .. }) => {
                    Some(start_choices(paths, profile))
                }
                _ => None,
            };
            // A PlayStation 2 game no RetroArch core profile covers runs on
            // the player's own PCSX2 (read-only look at what is installed).
            let standalone = (!matches!(availability, Availability::Search { .. })
                && is_playstation_2(&platform))
            .then(|| Standalone::look_at_players(content.clone(), None));
            let availability = match (&standalone, profiles::by_id(profiles::PCSX2_PROFILE_ID)) {
                (Some(_), Some(profile)) => Availability::for_standalone(profile),
                _ => availability,
            };
            // An original Xbox game runs on the player's own xemu (read-only
            // look at what is installed, on its own thread).
            let xemu = (standalone.is_none()
                && !matches!(availability, Availability::Search { .. })
                && is_xbox(&platform))
            .then(|| XemuStandalone::look_at_players(content.clone(), None));
            let availability = match (&xemu, profiles::by_id(profiles::XEMU_PROFILE_ID)) {
                (Some(_), Some(profile)) => Availability::for_standalone(profile),
                _ => availability,
            };
            // A PlayStation 3 game runs on the player's own RPCS3 (a read-only
            // look at the firmware and this game's saves).
            let ps3 = (standalone.is_none()
                && xemu.is_none()
                && !matches!(availability, Availability::Search { .. })
                && is_playstation_3(&platform))
            .then(|| Ps3Standalone::look_at_players(content.clone()));
            let availability = match (&ps3, profiles::by_id(profiles::RPCS3_PROFILE_ID)) {
                (Some(_), Some(profile)) => Availability::for_standalone(profile),
                _ => availability,
            };
            if let Err(other) = self.mods.open_finder_page(game_id, || availability) {
                self.finder_running_elsewhere(ui, other);
                return;
            }
            if let (Some(standalone), Some(page)) = (standalone, self.mods.finder_page_mut()) {
                page.standalone = Some(standalone);
            }
            if let (Some(xemu), Some(page)) = (xemu, self.mods.finder_page_mut()) {
                page.xemu = Some(xemu);
            }
            if let (Some(ps3), Some(page)) = (ps3, self.mods.finder_page_mut()) {
                page.ps3 = Some(ps3);
            }
            if let (Some(start), Some(page)) = (start, self.mods.finder_page_mut()) {
                page.pick = match (start.saves.is_empty(), start.states.is_empty()) {
                    (false, _) => StartPick::Save(0),
                    _ => StartPick::NewGame,
                };
                page.start = start;
            }
        }
        ui.heading(format!("Find a value: {title}"));
        // The look at the player's PCSX2 answers from its own thread.
        if let Some(standalone) = self
            .mods
            .finder_page_mut()
            .and_then(|page| page.standalone.as_mut())
        {
            standalone.poll();
        }
        if let Some(xemu) = self
            .mods
            .finder_page_mut()
            .and_then(|page| page.xemu.as_mut())
        {
            xemu.poll();
        }
        if let Some(ps3) = self
            .mods
            .finder_page_mut()
            .and_then(|page| page.ps3.as_mut())
        {
            ps3.poll();
        }
        let Some(page) = self.mods.finder_page() else {
            return;
        };
        let action = page_ui(ui, page);
        if let Some(action) = action {
            self.finder_act(ui.ctx(), game_id, action);
        }
    }

    fn finder_act(&mut self, ctx: &egui::Context, game_id: i64, action: Action) {
        if let Action::ChooseStart(pick) = action {
            if !self.mods.finder_running()
                && let Some(page) = self.mods.finder_page_mut()
            {
                page.pick = pick;
            }
            return;
        }
        if action == Action::StartAgain && !self.mods.finder_running() {
            // Check the launch again: the person may have fixed something.
            self.mods.forget_finder_page();
            return;
        }
        // A session on the player's own xemu: its own start, on the lane's
        // thread (it waits for the emulator; never on this one).
        if let Some((content, xemu)) = self
            .mods
            .finder_page()
            .and_then(|page| page.xemu.as_ref())
            .map(|xemu| (xemu.content.clone(), xemu.clone()))
        {
            // A session on a test display (acceptance runs): keyboard
            // controls, software rendering, no devices.
            let mut options = xemu.start(
                std::env::var_os("EMUWIZ_CHEAT_FINDER_TEST_DISPLAY").is_some_and(|v| v == "1"),
            );
            // The same xemu decision as Play: older program setting, and
            // EmuWiz-managed copies as candidates.
            options.program_setting = self.native_workflows.as_ref().and_then(|workflows| {
                workflows
                    .app
                    .emulator_readiness
                    .emulator_setup_overrides
                    .executable(crate::emulator_setup_overrides::OverridableEmulator::Xemu)
                    .map(std::path::Path::to_path_buf)
            });
            options.managed = crate::emulator_setup::managed_appimage_explicit_executables(
                &archivefs_core::diagnostics::profiles::discover_managed_appimage_installations(),
                "xemu",
            );
            // Not loaded is not "nothing chosen": the start refuses.
            options.saved_choices = self.native_workflows.as_ref().map(|workflows| {
                workflows
                    .app
                    .emulator_readiness
                    .launch_choices
                    .preferences
                    .clone()
            });
            options.remembered = self.native_workflows.as_ref().and_then(|workflows| {
                workflows
                    .app
                    .emulator_readiness
                    .remembered_emulator_profiles
                    .iter()
                    .find(|profile| profile.adapter == "xemu")
                    .map(|profile| profile.profile_id.clone())
            });
            let repaint = ctx.clone();
            self.mods.finder_act_standalone(action, move |session| {
                FinderLane::start_with(
                    session,
                    move || {
                        let parent =
                            scratch_parent(None, default_scratch_parent).map_err(|reason| {
                                StartFailure {
                                    reason,
                                    closing: None,
                                    diagnostics: None,
                                    kept_log: None,
                                }
                            })?;
                        archivefs_core::cheat_finder::xemu_session::player::start_for_player(
                            content, parent, &options,
                        )
                    },
                    move || repaint.request_repaint(),
                )
            });
            return;
        }
        // A session on the player's own RPCS3: its own start, on the lane's
        // thread (it waits for the emulator; never on this one).
        if let Some((content, ps3)) = self
            .mods
            .finder_page()
            .and_then(|page| page.ps3.as_ref())
            .map(|ps3| (ps3.content.clone(), ps3.clone()))
        {
            let options = ps3.start(
                std::env::var_os("EMUWIZ_CHEAT_FINDER_TEST_DISPLAY").is_some_and(|v| v == "1"),
            );
            let repaint = ctx.clone();
            self.mods.finder_act_standalone(action, move |session| {
                FinderLane::start_with(
                    session,
                    move || {
                        let parent =
                            scratch_parent(None, default_scratch_parent).map_err(|reason| {
                                StartFailure {
                                    reason,
                                    closing: None,
                                    diagnostics: None,
                                    kept_log: None,
                                }
                            })?;
                        archivefs_core::cheat_finder::rpcs3_session::player::start_for_player(
                            content, parent, &options,
                        )
                    },
                    move || repaint.request_repaint(),
                )
            });
            return;
        }
        // A standalone emulator's session: its own start, on the lane's
        // thread (it waits for the emulator; never on this one).
        if let Some(start) = self
            .mods
            .finder_page()
            .and_then(|page| page.standalone.as_ref())
            .map(|standalone| (standalone.content.clone(), standalone.clone()))
        {
            let (content, mut standalone) = start;
            standalone.checking = action == Action::CheckVersion;
            let mut options = standalone.start();
            // A session on a test display (acceptance runs): keyboard
            // controls, software rendering, no devices.
            options.test_display =
                std::env::var_os("EMUWIZ_CHEAT_FINDER_TEST_DISPLAY").is_some_and(|v| v == "1");
            let repaint = ctx.clone();
            self.mods.finder_act_standalone(action, move |session| {
                FinderLane::start_with(
                    session,
                    move || {
                        let parent =
                            scratch_parent(None, default_scratch_parent).map_err(|reason| {
                                StartFailure {
                                    reason,
                                    closing: None,
                                    diagnostics: None,
                                    kept_log: None,
                                }
                            })?;
                        archivefs_core::cheat_finder::pine::player::start_for_player(
                            content, parent, &options,
                        )
                    },
                    move || repaint.request_repaint(),
                )
            });
            return;
        }
        // Only a start needs the launch paths; read them fresh then.
        let paths = matches!(action, Action::Start | Action::PlayWithCheats)
            .then(|| self.finder_launch(ctx, game_id));
        // Where the session starts: the person's pick, read from the page.
        let progress = self
            .mods
            .finder_page()
            .and_then(|page| progress::chosen(&page.start, &page.pick));
        let repaint = ctx.clone();
        self.mods.finder_act(
            action,
            move |profile, mode| match paths {
                Some(Ok(paths)) => finder_args(&paths, profile, mode, progress),
                Some(Err(why)) => Err(why),
                None => Err("EmuWiz has not checked how this game launches.".into()),
            },
            move || repaint.request_repaint(),
        );
    }

    fn finder_running_elsewhere(&mut self, ui: &mut egui::Ui, other: i64) {
        let name = self
            .library
            .game(other)
            .map(|g| g.title.clone())
            .unwrap_or_else(|| "another game".into());
        ui.label(format!(
            "Cheat Finder is running for {name}. Only one game can be searched at a time."
        ));
        ui.horizontal(|ui| {
            if primary(ui, "Open it") {
                self.go(Route::CheatFinder(other));
            }
            if ui.button("Stop it").clicked() {
                self.mods.stop_finder();
            }
        });
    }

    /// "Close the game window?" while leaving the page with the game open.
    fn finder_leave_dialog(&mut self, ui: &mut egui::Ui) {
        if self.finder_leave.is_none() {
            return;
        }
        let mut answer = None;
        egui::Modal::new(egui::Id::new("cheat_finder_leave")).show(ui.ctx(), |ui| {
            ui.label(LEAVE_QUESTION);
            ui.horizontal(|ui| {
                if primary(ui, "Close the game") {
                    answer = Some(true);
                }
                if ui.button("Stay").clicked() {
                    answer = Some(false);
                }
            });
        });
        if let Some(close) = answer {
            self.answer_finder_leave(close);
        }
    }
}

/// The page body. Returns the click, if any.
fn page_ui(ui: &mut egui::Ui, page: &FinderPage) -> Option<Action> {
    let mut action = None;
    let mut click = |a: Action| action = Some(a);
    if let Some(error) = &page.error {
        ui.colored_label(ui.visuals().warn_fg_color, error);
    }
    match &page.screen {
        Screen::Before => before(ui, page, &mut click),
        Screen::Starting if page.closing => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if page.ps3.is_some() {
                    "Stopping RPCS3…"
                } else {
                    "Stopping as soon as the game has started…"
                });
            });
        }
        Screen::Starting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(if page.ps3.is_some() {
                    "Starting the game in RPCS3. This takes several minutes with a window: the \
                     search can begin once the game is running and its memory is in place."
                } else {
                    "Starting the game and checking that frames can be counted…"
                });
            });
            if page.ps3.is_some() {
                ui.label(archivefs_core::cheat_finder::rpcs3_session::OFFLINE_NOTE);
                // What the start is waiting for, with the time so far.
                if let Some(status) = archivefs_core::cheat_finder::standalone::start_status() {
                    ui.label(format!(
                        "{} ({} s so far)",
                        status.text,
                        status.waited.as_secs()
                    ));
                }
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs(1));
            }
            stop_link(ui, page, &mut click);
        }
        Screen::Setup => setup(ui, page, &mut click),
        Screen::Play => {
            ui.strong("Play with your saved cheats");
            game_controls(ui, page, &mut click);
            ui.label(PLAY_NOTE);
            focus_hint(ui, page);
            stop_link(ui, page, &mut click);
        }
        Screen::Playing => {
            ui.strong("Keep playing");
            game_controls(ui, page, &mut click);
            ui.label(
                "When something happens (or doesn't), wait until the game is back to normal \
                 (for example, your new ship is on screen), then press the button.",
            );
            focus_hint(ui, page);
            if !page.waiting && primary(ui, "Pause and answer") {
                click(Action::PauseAndAnswer);
            }
            stop_link(ui, page, &mut click);
        }
        Screen::Answer => {
            ui.strong("What happened since the last check?");
            ui.label(page.game_line());
            focus_hint(ui, page);
            if !page.waiting {
                ui.horizontal_wrapped(|ui| {
                    for (text, answer) in [
                        ("It went down", Answer::WentDown),
                        ("It went down by exactly 1", Answer::WentDownByOne),
                        ("Nothing changed", Answer::NothingChanged),
                        ("It went up", Answer::WentUp),
                    ] {
                        if primary(ui, text) {
                            click(Action::Answer(answer));
                        }
                    }
                });
                if ui.button("I'm not sure: skip this one").clicked() {
                    click(Action::Skip);
                }
            }
            stop_link(ui, page, &mut click);
        }
        Screen::Result => {
            if !page.workshop_open() {
                // With the panel open, its Pause/Resume row shows this line.
                ui.label(page.game_line());
            }
            if page.undone {
                ui.label(UNDO_NOTE);
            } else if let Some(line) = &page.result_line {
                ui.strong(line);
            }
            if page.places == Some(0) {
                ui.label(NONE_LEFT);
            }
            if page.workshop_open() {
                // Pause and resume here, to look at a change.
                game_controls(ui, page, &mut click);
            }
            focus_hint(ui, page);
            if !page.waiting && primary(ui, "Keep playing") {
                click(Action::KeepPlaying);
            }
            stop_link(ui, page, &mut click);
        }
        Screen::Probed(report) => {
            ui.label(report);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Closing the game…");
            });
        }
        Screen::Closed {
            notice,
            scratch,
            probe,
        } => {
            if let Some(report) = probe {
                ui.label(report);
            }
            // Only the engine's own words say whether the game stopped.
            let kept_progress = page
                .standalone
                .as_ref()
                .is_some_and(|s| s.keep_progress && !s.fresh && !s.checking);
            ui.strong(match scratch {
                // What Keep Progress did with the session's saves is in the
                // notice below (the engine's own words).
                Scratch::Removed if kept_progress => {
                    "The game is closed and the temporary copy was removed. What happened to \
                     this session's saves is below."
                }
                // Whether the window was closed, or RetroArch crashed, is in
                // the notice below (the engine's own words).
                Scratch::Removed => {
                    "The temporary copy was removed. Your real saves were not touched."
                }
                Scratch::Kept => "The temporary folder was kept (see below).",
                Scratch::NothingStarted => "The game did not start.",
            });
            ui.label(notice);
            if kept_progress {
                ui.label(KEPT_PROGRESS_NEXT);
            }
            if primary(ui, "Start again") {
                click(Action::StartAgain);
            }
        }
    }
    if page.closing && !matches!(page.screen, Screen::Probed(_)) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(if page.standalone.is_some() {
                CLOSING_PCSX2
            } else if page.xemu.is_some() {
                CLOSING_XEMU
            } else if page.ps3.is_some() {
                "Asking RPCS3 to close… Please do not close EmuWiz."
            } else {
                "Closing the game…"
            });
        });
    } else if page.waiting && !matches!(page.screen, Screen::Starting | Screen::Probed(_)) {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Working…");
        });
    }
    rounds(ui, page, &mut click);
    candidates(ui, page, &mut click);
    if page.screen == Screen::Play {
        workshop(ui, page, &mut click);
        if page.running() && !page.waiting && primary(ui, "Finish and close the game") {
            click(Action::Close);
        }
    }
    advanced(ui, page);
    action
}

/// W6: said before and during play with saved cheats.
const PLAY_NOTE: &str = "Tick the cheats to use, pause the game, then press Apply cheats now. \
    Nothing is applied by itself, and freezes need your consent each session. Progress is kept \
    only in the temporary copy and is discarded when the game closes.";

fn before(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    match &page.availability {
        Availability::Search {
            profile,
            limits,
            other,
        } => {
            ui.label(format!("{} · {}", profile.title, profile.status_label()));
            if let Some(limits) = limits {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("Works, with limits: {limits}"),
                );
            }
            if let Some(other) = other
                && ui.link(format!("Use {} instead", other.title)).clicked()
            {
                click(Action::UseOtherProfile);
            }
            ui.label(if page.standalone.is_some() {
                "A separate PCSX2 window will open, in a temporary folder of its own with \
                 copies of your memory cards and this game's save states. Your own cards, \
                 states and PCSX2 settings are only read. Searching only reads memory; a value \
                 changes only when you choose Set value."
            } else if page.ps3.is_some() {
                "A separate RPCS3 window will open with this game, in a temporary folder of its \
                 own. Your own RPCS3 files and saves are only read, never changed. Searching \
                 only reads memory; a value changes only when you choose Set value."
            } else if page.xemu.is_some() {
                "A separate xemu window will open with this game, in a temporary folder of its \
                 own. Your own hard disk image and xemu settings are only read, never \
                 changed. Searching only reads memory; a value changes only when you choose \
                 Set value."
            } else {
                "A separate game window will open. It uses a temporary copy: your real saves \
                 and settings are not used or changed. Searching only reads memory; a value \
                 changes only when you choose Set value, on machines that allow it (the \
                 line above says whether this one does)."
            });
            if let Some(standalone) = &page.standalone {
                standalone_before(ui, page, standalone, click);
                return;
            }
            if let Some(xemu) = &page.xemu {
                xemu_before(ui, page, xemu, click);
                return;
            }
            if let Some(ps3) = &page.ps3 {
                ps3_before(ui, page, ps3, click);
                return;
            }
            start_from(ui, page, click);
            if !page.waiting && primary(ui, "Start the game") {
                click(Action::Start);
            }
            ui.add_space(6.0);
            ui.label(
                "Or play with your saved cheats for this game (same separate window and \
                 temporary copy; progress is discarded when the game closes).",
            );
            if !page.waiting && ui.button("Play with saved cheats").clicked() {
                click(Action::PlayWithCheats);
            }
        }
        Availability::ProbeOnly { profile } => {
            ui.label(format!(
                "{}: probe only. Searching is not available for this system yet.",
                profile.title
            ));
            if !page.waiting && primary(ui, "Check that EmuWiz can read this game's memory") {
                click(Action::Start);
            }
        }
        Availability::NotWorkingYet {
            profile,
            alternative,
        } => {
            ui.label(format!(
                "{}: not working yet. A real test got no answer from this core, so the finder \
                 offers no search and no memory check for it.",
                profile.title
            ));
            if let Some((alt, _)) = alternative
                && primary(ui, &format!("Use {} instead", alt.title))
            {
                click(Action::UseAlternative);
            }
        }
        Availability::NotSupported { profile, reason } => {
            ui.label(format!("{}: not supported. {reason}", profile.title));
        }
        Availability::NoProfile => {
            ui.label("Cheat Finder can't search this system yet.");
        }
        Availability::CannotLaunch(why) => {
            ui.label(why);
            if ui.button("Check again").clicked() {
                click(Action::StartAgain);
            }
        }
    }
}

/// Shown while PCSX2 is asked to shut down and given time to do it.
const CLOSING_PCSX2: &str = "Asking PCSX2 to close and waiting for it to finish writing its \
    saves… This can take up to half a minute. Please do not close EmuWiz.";

/// Shown while xemu is asked to shut down and given time to do it.
const CLOSING_XEMU: &str = "Asking xemu to close… Please do not close EmuWiz.";

/// Said after a session that kept progress.
const KEPT_PROGRESS_NEXT: &str = "Saves that are waiting for your choice, Undo for the saves \
    that were merged, and the memory card backups are in Save Manager, under Keep Progress.";

pub(in crate::gui_v2) fn is_playstation_2(platform: &str) -> bool {
    let platform = platform.to_ascii_lowercase();
    platform == "ps2" || platform.contains("playstation 2") || platform.contains("playstation2")
}

/// The RetroArch Game Focus hint (Scroll Lock). xemu has no such thing, so a
/// session on xemu does not show it.
pub(super) fn focus_hint(ui: &mut egui::Ui, page: &FinderPage) {
    if page.xemu.is_none() {
        ui.weak(GAME_FOCUS_HINT);
    }
}

/// The original Xbox (xemu). The Xbox 360 is a different console and
/// emulator and is not matched.
pub(in crate::gui_v2) fn is_xbox(platform: &str) -> bool {
    let platform: String = platform
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(platform.as_str(), "xbox" | "microsoftxbox" | "originalxbox")
}

/// The PlayStation 3 (RPCS3).
pub(in crate::gui_v2) fn is_playstation_3(platform: &str) -> bool {
    let platform = platform.to_ascii_lowercase();
    platform == "ps3" || platform.contains("playstation 3") || platform.contains("playstation3")
}

/// "Before you start" for a session on the player's own RPCS3.
fn ps3_before(
    ui: &mut egui::Ui,
    page: &FinderPage,
    ps3: &Ps3Standalone,
    click: &mut impl FnMut(Action),
) {
    if ps3.looking.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Looking at your RPCS3 and this game…");
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    if let Some(why) = &ps3.problem {
        ui.colored_label(ui.visuals().warn_fg_color, why);
        if ui.button("Check again").clicked() {
            click(Action::StartAgain);
        }
        return;
    }
    ui.strong("Start from");
    let mut fresh = ps3.fresh || !ps3.has_saves;
    if ps3.has_saves
        && (ui
            .radio_value(&mut fresh, false, "Copies of my saves of this game")
            .clicked()
            || ui
                .radio_value(&mut fresh, true, "A fresh game (no saves)")
                .clicked())
    {
        click(Action::SetFresh(fresh));
    }
    ui.label(ps3.saves_line());
    ui.label(format!(
        "This uses {}.",
        archivefs_core::cheat_finder::rpcs3_session::player::COPY_NAME
    ));
    if ps3.update_installed {
        ui.label(archivefs_core::cheat_finder::rpcs3_session::UPDATE_NOTE);
    }
    if ps3.long_start {
        ui.label(archivefs_core::cheat_finder::rpcs3_session::player::FIRST_START_NOTE);
    }
    ui.label(archivefs_core::cheat_finder::rpcs3_session::OFFLINE_NOTE);
    if let Some(left) = &ps3.leftover {
        ui.colored_label(egui::Color32::YELLOW, left);
    }
    ui.strong(super::ps3::SESSION_ONLY);
    ui.weak(
        "Values you find can be changed while the game runs, and are checked and read back. \
         They are not saved, and they are not played again.",
    );
    let may_start = !page.waiting && ps3.may_start();
    if may_start && primary(ui, "Start the game") {
        click(Action::Start);
    }
}

/// "Before you start" for a session on the player's own xemu (original Xbox).
fn xemu_before(
    ui: &mut egui::Ui,
    page: &FinderPage,
    xemu: &XemuStandalone,
    click: &mut impl FnMut(Action),
) {
    if xemu.looking.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Looking at your xemu…");
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    if let Some(why) = &xemu.problem {
        ui.colored_label(ui.visuals().warn_fg_color, why);
        if ui.button("Check again").clicked() {
            click(Action::StartAgain);
        }
        return;
    }
    if !xemu.any_usable() {
        ui.strong("xemu is needed for Xbox Cheat Finder");
        ui.label(
            "EmuWiz found no xemu it can use. Install xemu and start it once so that it makes \
             its settings, then name its boot ROM (MCPX), BIOS, EEPROM and hard disk in xemu's \
             own Settings, under System. EmuWiz never changes your xemu settings.",
        );
        for install in &xemu.installs {
            ui.weak(format!("{}: {}.", install.label, install.why_not));
        }
        if ui.button("Check again").clicked() {
            click(Action::StartAgain);
        }
        return;
    }
    let usable = xemu.installs.iter().filter(|i| i.usable).count();
    for (index, install) in xemu.installs.iter().enumerate() {
        if !install.usable {
            ui.weak(format!(
                "{} cannot be used: {}.",
                install.label, install.why_not
            ));
        } else if usable == 1 && xemu.install == Some(index) {
            ui.label(format!("Settings and hard disk: {}", install.label));
        } else if ui
            .radio(xemu.install == Some(index), install.label.clone())
            .clicked()
        {
            click(Action::ChooseInstall(index));
        }
    }
    if xemu.gone.is_some() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "The xemu you chose before cannot be used now. EmuWiz did not switch to another \
             one, because its hard disk and saves are different.",
        );
    }
    if xemu.install.is_none() {
        ui.weak(
            "Choose one, the same one you play with. The session uses that installation's settings and hard disk image. \
             Saves are never moved between installations.",
        );
    }
    ui.strong("Start from");
    let mut fresh = xemu.fresh && xemu.fresh_available;
    if ui
        .radio_value(&mut fresh, false, "My Xbox hard disk (it is only read)")
        .clicked()
        || (xemu.fresh_available
            && ui
                .radio_value(&mut fresh, true, "A fresh game (a blank hard disk)")
                .clicked())
    {
        click(Action::SetFresh(fresh));
    }
    ui.weak(
        "Progress made in the session is discarded when the game closes; your own hard disk \
         image is never changed. Keeping a session's progress is not available for Xbox yet.",
    );
    let may_start = !page.waiting && xemu.may_start();
    if may_start && primary(ui, "Start the game") {
        click(Action::Start);
    }
    ui.add_space(6.0);
    ui.label("Or play with your saved cheats for this game (same separate window).");
    if may_start && ui.button("Play with saved cheats").clicked() {
        click(Action::PlayWithCheats);
    }
}

/// "Before you start" for a session on the player's own PCSX2.
fn standalone_before(
    ui: &mut egui::Ui,
    page: &FinderPage,
    standalone: &Standalone,
    click: &mut impl FnMut(Action),
) {
    use archivefs_core::cheat_finder::pine::player::Readiness;
    if standalone.looking.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Looking at your PCSX2…");
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    if standalone.system_wide {
        ui.weak(archivefs_core::cheat_finder::pine::player::SYSTEM_WIDE_NOTE);
    }
    match &standalone.readiness {
        Readiness::NotInstalled(why) => {
            ui.strong("PCSX2 (Flatpak) is needed for PS2 Cheat Finder");
            ui.label(archivefs_core::cheat_finder::pine::player::WHY_FLATPAK);
            if !standalone.installs.is_empty() {
                ui.label(
                    "You have PCSX2 installed, but Cheat Finder needs the Flatpak version as \
                     well. Your existing PCSX2 and its saves are not changed by installing it.",
                );
            }
            ui.weak(format!("What EmuWiz found: {why}."));
            if ui.button("Check again").clicked() {
                click(Action::StartAgain);
            }
            return;
        }
        Readiness::CheckRequired { build } => {
            let short: String = build.chars().take(12).collect();
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Cheat Finder has not been checked with this version of PCSX2 yet (build \
                     {short}); PCSX2 was probably updated. Playing the game normally is not \
                     affected. The check runs in a session of its own that reads none of your \
                     saves, and a pass is remembered for this version."
                ),
            );
            if !page.waiting && primary(ui, CHECK_VERSION) {
                click(Action::CheckVersion);
            }
            return;
        }
        Readiness::Ready { .. } => {}
    }
    if standalone.installs.is_empty() {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "No PCSX2 settings were found. Start PCSX2 once and set it up (BIOS and a memory \
             card), then press Check again.",
        );
        if ui.button("Check again").clicked() {
            click(Action::StartAgain);
        }
        return;
    }
    if standalone.installs.len() > 1 {
        ui.strong("Whose memory cards and settings");
        ui.weak(archivefs_core::cheat_finder::pine::player::WHY_FLATPAK);
    }
    for (index, install) in standalone.installs.iter().enumerate() {
        let cards = match &install.cards {
            Ok(cards) if cards.is_empty() => "no memory card enabled".to_string(),
            Ok(cards) => cards
                .iter()
                .map(|(slot, file)| {
                    format!(
                        "slot {slot}: {}",
                        file.file_name().unwrap_or_default().to_string_lossy()
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
            Err(why) => format!("cannot be used: {why}"),
        };
        let text = format!("{} ({cards})", install.label);
        if standalone.installs.len() == 1 {
            ui.label(format!("Memory cards and settings: {text}"));
        } else if ui
            .add_enabled(
                install.cards.is_ok(),
                egui::RadioButton::new(standalone.install == Some(index), text),
            )
            .clicked()
        {
            click(Action::ChooseInstall(index));
        }
    }
    let chosen = standalone.install.is_some();
    if !chosen {
        ui.weak(
            "Choose one. The session copies that installation's memory cards, and Keep \
             Progress writes back only to those same cards. Saves are never moved between \
             installations.",
        );
    }
    ui.strong("Start from");
    let mut fresh = standalone.fresh;
    if ui
        .radio_value(
            &mut fresh,
            false,
            "Copies of my memory cards and save states",
        )
        .clicked()
        || ui
            .radio_value(&mut fresh, true, "A fresh game (none of my saves are read)")
            .clicked()
    {
        click(Action::SetFresh(fresh));
    }
    let mut keep = standalone.keep_progress && !standalone.fresh;
    if ui
        .add_enabled(
            !standalone.fresh,
            egui::Checkbox::new(&mut keep, "Keep my progress when the game closes"),
        )
        .clicked()
    {
        click(Action::SetKeepProgress(keep));
    }
    ui.weak(if standalone.fresh {
        "A fresh game's progress is discarded when the game closes."
    } else if keep {
        "When you close the game, the saves this game made in the session are merged into \
         your own memory cards as they are then. Each card is backed up and checked first, and \
         each merged save can be undone. Any other save that changed waits for your choice; \
         nothing is thrown away."
    } else {
        "Without this, progress made in the session is discarded when the game closes."
    });
    let may_start = !page.waiting && (chosen || standalone.fresh);
    if may_start && primary(ui, "Start the game") {
        click(Action::Start);
    }
    ui.add_space(6.0);
    ui.label("Or play with your saved cheats for this game (same separate window).");
    if may_start && ui.button("Play with saved cheats").clicked() {
        click(Action::PlayWithCheats);
    }
}

/// The confirmed game state and, when nothing is on its way, Pause game /
/// Resume game (both when the state is not known). Setup and Playing only.
fn game_controls(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    ui.horizontal_wrapped(|ui| {
        ui.label(page.game_line());
        if page.waiting {
            return;
        }
        if page.game_state != GameState::Paused && ui.button("Pause game").clicked() {
            click(Action::PauseGame);
        }
        if page.game_state != GameState::Running && ui.button("Resume game").clicked() {
            click(Action::ResumeGame);
        }
    });
}

fn setup(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    ui.strong("Set up the search.");
    for note in &page.start_notes {
        ui.colored_label(egui::Color32::YELLOW, note);
    }
    game_controls(ui, page, click);
    for step in SETUP_STEPS {
        ui.label(step);
    }
    focus_hint(ui, page);
    ui.label("What are you looking for?");
    let mut looking = page.looking_for;
    ui.radio_value(
        &mut looking,
        LookingFor::Pictures,
        "Pictures (like ships or hearts), or I'm not sure",
    );
    ui.radio_value(&mut looking, LookingFor::Number, "A number I can see");
    if looking != page.looking_for {
        click(Action::LookFor(looking));
    }
    if page.looking_for == LookingFor::Number {
        let mut number = page.number.clone();
        ui.horizontal(|ui| {
            ui.label("The number now:");
            if ui.text_edit_singleline(&mut number).changed() {
                click(Action::SetNumber(number.clone()));
            }
        });
        if page.needs_order() {
            ui.label(
                "How is the number stored? EmuWiz has not measured this for the machine. If one \
                 way finds nothing, close the game, start again and choose the other.",
            );
            for (order, text) in [
                (NumberOrder::Little, "Low byte first (little-endian)"),
                (NumberOrder::Big, "High byte first (big-endian)"),
            ] {
                if ui.radio(page.order == Some(order), text).clicked() {
                    click(Action::SetOrder(order));
                }
            }
        }
    }
    if !page.waiting && primary(ui, "I'm playing. Take the first snapshot.") {
        click(Action::FirstSnapshot);
    }
    stop_link(ui, page, click);
}

/// Hidden once Stop was pressed: the game is closing.
fn stop_link(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    if !page.closing && ui.link("Stop").clicked() {
        click(Action::Close);
    }
}

/// The rounds table, always under the button once a search runs.
fn rounds(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    if page.rounds.is_empty() {
        return;
    }
    ui.separator();
    egui::Grid::new(("cheat_finder_rounds", page.game))
        .striped(true)
        .show(ui, |ui| {
            ui.strong("Round");
            ui.strong("Your answer");
            ui.strong("Places left");
            ui.end_row();
            for row in &page.rounds {
                ui.label(row.round.to_string());
                ui.label(&row.answer);
                ui.label(thousands(row.places));
                ui.end_row();
            }
        });
    if page.undo_available
        && !page.waiting
        && matches!(page.screen, Screen::Result | Screen::Answer)
        && ui.link("Undo my last answer").clicked()
    {
        click(Action::Undo);
    }
}

/// Beside each place found.
pub(super) const CAN_CHANGE: &str = "Can be changed";
pub(super) const READ_ONLY: &str = "Can only be read";
const READ_ONLY_WHY: &str =
    "EmuWiz can find and follow this value, but the emulator gives no way to change it here.";

/// The candidates, at or below [`CANDIDATES_AT`] places.
fn candidates(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    let Some(places) = page.places else {
        return;
    };
    if places == 0 || places > CANDIDATES_AT || page.candidates.is_empty() {
        return;
    }
    ui.separator();
    ui.strong(format!(
        "The last {}",
        if places == 1 {
            "place".to_string()
        } else {
            format!("{places} places")
        }
    ));
    for c in &page.candidates {
        ui.horizontal(|ui| {
            ui.monospace(format!("{}: {}", c.address, c.history.join(" -> ")));
            if c.down_by_one_each_time {
                ui.strong(RichText::new("went down by exactly 1 each time"));
            }
            if !c.bank_known {
                ui.weak("memory bank not known");
            }
            match c.can_change {
                Some(true) => drop(page_kit::status_chip(ui, CAN_CHANGE, Chip::Good)),
                Some(false) => drop(page_kit::status_chip(ui, READ_ONLY, Chip::Attention)),
                None => {}
            }
        });
    }
    ui.label("Games often store pictures as \"what you see + 1\" or \"minus 1\".");
    ui.label(LIKELY_MATCH);
    // Only where its clicks are handled (see FinderPage::workshop_shown).
    if matches!(page.screen, Screen::Result | Screen::Play) {
        workshop(ui, page, click);
    }
    if page.running() && !page.waiting && primary(ui, "Finish and close the game") {
        click(Action::Close);
    }
}

/// Advanced details, collapsed: what the finder said when it started.
fn advanced(ui: &mut egui::Ui, page: &FinderPage) {
    let Some(details) = &page.details else {
        return;
    };
    egui::CollapsingHeader::new("Advanced details")
        .id_salt(("cheat_finder_details", page.game))
        .default_open(false)
        .show(ui, |ui| {
            ui.monospace(details);
        });
}

/// W2: Set value, Read again, Restore original, undo, "Did the game
/// change?", save and saved cheats. Drawn only when the finder said this
/// session can change values (Spectrum 48K); every button is one finder
/// command, and every line shown is the finder's own reply.
/// W4 (§7, §11): one scratch state for this session. Save and Restore need
/// the game paused; Restore asks first. After a restore that was not
/// confirmed, only Restore (once more) and Stop are offered.
fn scratch_state(
    ui: &mut egui::Ui,
    page: &FinderPage,
    idle: bool,
    paused: bool,
    click: &mut impl FnMut(Action),
) {
    ui.separator();
    ui.strong("Scratch state");
    ui.weak(STATE_NOTE);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(
                idle && paused && !page.writing_stopped,
                egui::Button::new("Save scratch state"),
            )
            .clicked()
        {
            click(Action::SaveState);
        }
        let may_restore = page.state_saved.is_some()
            && !page.waiting
            && (page.restore_retry || (idle && paused && !page.writing_stopped));
        if ui
            .add_enabled(may_restore, egui::Button::new("Restore scratch state…"))
            .clicked()
        {
            click(Action::RestoreState);
        }
    });
    if page.confirm_restore {
        ui.label(
            "Go back to the saved state? Everything since the save is undone in the game, and \
             values changed before it are not put back.",
        );
        // Owner 2026-11-28: the W4 limitation is stated before the restore.
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "For now, one restore per session: after it you cannot change values, save or \
             restore again in this session (searching still works). Start the game again to \
             change values.",
        );
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!page.waiting, egui::Button::new("Restore"))
                .clicked()
            {
                click(Action::ConfirmRestore);
            }
            if ui.button("Cancel").clicked() {
                click(Action::CancelRestore);
            }
        });
    }
    if page.restore_retry {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "The game's state is not known. Stop, or try Restore scratch state once more.",
        );
    }
}

fn workshop(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    match &page.writing {
        Some(Err(why)) if page.running() => {
            ui.weak(format!(
                "Changing values is not available in this session: {why}"
            ));
            return;
        }
        _ if !page.workshop_open() => return,
        _ => {}
    }
    ui.separator();
    if page.play {
        ui.strong("Your saved cheats");
    } else {
        ui.strong("Change a value");
        ui.label(WORKSHOP_NOTE);
    }
    if let Some((line, warn)) = &page.workshop_line {
        if *warn {
            ui.colored_label(ui.visuals().warn_fg_color, line);
        } else {
            ui.label(line);
        }
    }
    if page.writing_stopped {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "Changing values is off for the rest of this session. To change values again, close it \
             and start a new session.",
        );
    }
    let idle = !page.waiting && !page.writing_stopped;
    let paused = page.game_state == GameState::Paused;
    if !page.play {
        ui.horizontal(|ui| {
            ui.label("New value:");
            let mut v = page.set_value.clone();
            if ui
                .add(egui::TextEdit::singleline(&mut v).desired_width(80.0))
                .changed()
            {
                click(Action::SetValueText(v));
            }
            if !paused {
                ui.weak("(pause the game to change a value)");
            }
        });
        for c in &page.candidates {
            ui.horizontal(|ui| {
                ui.monospace(&c.address);
                if c.can_change == Some(false) {
                    ui.weak(READ_ONLY_WHY);
                    return;
                }
                if ui
                    .add_enabled(idle && paused, egui::Button::new("Set value"))
                    .clicked()
                {
                    click(Action::SetAt(c.address.clone()));
                }
                if ui
                    .add_enabled(!page.waiting, egui::Button::new("Read again"))
                    .clicked()
                {
                    click(Action::ReadAt(c.address.clone()));
                }
                let held = page
                    .changed
                    .iter()
                    .any(|r| r.address == c.address && r.held);
                if !held
                    && ui
                        .add_enabled(idle, egui::Button::new("Freeze at this value"))
                        .clicked()
                {
                    click(Action::FreezeAt(c.address.clone()));
                }
            });
        }
        ui.weak(FREEZE_NOTE);
    }
    if !page.changed.is_empty() {
        ui.label("Changed in this session:");
        for row in &page.changed {
            ui.horizontal(|ui| {
                ui.monospace(format!(
                    "{}: original {}, {} {}",
                    row.address,
                    row.original,
                    if row.held { "frozen at" } else { "now" },
                    row.set.map_or("?".into(), |n| n.to_string())
                ));
                if row.held {
                    if ui
                        .add_enabled(!page.waiting, egui::Button::new("Unfreeze"))
                        .clicked()
                    {
                        click(Action::UnfreezeAt(row.address.clone()));
                    }
                } else if ui
                    .add_enabled(idle && paused, egui::Button::new("Restore original"))
                    .clicked()
                {
                    click(Action::RestoreAt(row.address.clone()));
                }
            });
        }
        if ui
            .add_enabled(
                idle && paused && page.undo_ready,
                egui::Button::new("Undo my last change"),
            )
            .clicked()
        {
            click(Action::UndoWrite);
        }
    }
    if let Some(address) = &page.last_set {
        let answers = if page.last_freeze {
            ui.label(format!(
                "Did the value stay fixed when the game tried to change it? (Play until the \
                 game would change {address}, for example lose a life, then answer.)"
            ));
            [
                ("Yes, it stayed fixed", Seen::Yes),
                ("No, it changed", Seen::No),
                ("Not sure", Seen::Unsure),
            ]
        } else {
            ui.label(format!(
                "Did the game change after setting {address}? (Resume the game to look.)"
            ));
            [
                ("Yes, it changed", Seen::Yes),
                ("Nothing changed", Seen::No),
                ("Not sure", Seen::Unsure),
            ]
        };
        ui.horizontal(|ui| {
            for (text, seen) in answers {
                let chosen = page.seen == Some(seen);
                if ui
                    .add_enabled(!page.waiting, egui::SelectableLabel::new(chosen, text))
                    .clicked()
                {
                    click(Action::Seen(seen));
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Name:");
            let mut n = page.cheat_name.clone();
            if ui
                .add(egui::TextEdit::singleline(&mut n).desired_width(200.0))
                .changed()
            {
                click(Action::SetCheatName(n));
            }
            if ui
                .add_enabled(
                    !page.waiting && page.seen == Some(Seen::Yes),
                    egui::Button::new("Save as a cheat"),
                )
                .clicked()
            {
                click(Action::SaveCheat);
            }
        });
        if page.seen != Some(Seen::Yes) {
            ui.weak(if page.last_freeze {
                "Save is offered only after \"Yes, it stayed fixed\", once the game has tried \
                 to change the value."
            } else {
                "Save is offered only after \"Yes, it changed\"."
            });
        }
    }
    if page.states_offered() {
        scratch_state(ui, page, idle, paused, click);
    }
    if ui
        .add_enabled(
            !page.waiting,
            egui::Button::new("Show saved cheats for this game"),
        )
        .clicked()
    {
        click(Action::ShowSaved);
    }
    if let Some(saved) = &page.saved {
        if saved.is_empty() {
            ui.weak("No cheats are saved for this game.");
        }
        let free = !page.waiting;
        for row in saved {
            ui.horizontal(|ui| {
                if page.play && row.playable {
                    let mut on = row.picked;
                    if ui
                        .add_enabled(free, egui::Checkbox::without_text(&mut on))
                        .changed()
                    {
                        click(Action::PickSaved(row.id, on));
                    }
                }
                let words = if row.stage_words.is_empty() {
                    if row.seen_to_work {
                        "seen to change the game"
                    } else {
                        "memory effect only"
                    }
                } else {
                    row.stage_words.as_str()
                };
                if row.imported {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("{}. {} ({}; {words})", row.n, row.name, row.label),
                    );
                } else {
                    ui.label(format!("{}. {} ({}; {words})", row.n, row.name, row.label));
                }
                let apply = if row.imported { "Try it" } else { "Apply now" };
                if ui
                    .add_enabled(idle && paused && row.offered, egui::Button::new(apply))
                    .clicked()
                {
                    click(Action::ApplySaved(row.id));
                }
                if ui.add_enabled(free, egui::Button::new("Rename…")).clicked() {
                    click(Action::RenameSaved(row.id));
                }
                if ui.add_enabled(free, egui::Button::new("Export")).clicked() {
                    click(Action::ExportSaved(Some(row.id)));
                }
                if ui.add_enabled(free, egui::Button::new("Delete…")).clicked() {
                    click(Action::DeleteSaved(row.id));
                }
            });
            if !row.offered {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!(
                            "    {}",
                            archivefs_core::cheat_finder::cheat_store::NOT_OFFERED
                        ),
                    );
                    if row.reverify
                        && ui
                            .add_enabled(
                                idle && paused,
                                egui::Button::new(if row.imported {
                                    "Verify on this version"
                                } else {
                                    "Re-verify on this version"
                                }),
                            )
                            .clicked()
                    {
                        click(Action::ReverifySaved(row.id));
                    }
                });
            }
            if let Some(c) = &row.carried {
                ui.weak(format!("    The file said (not checked here): {c}"));
            }
            if page.renaming.as_ref().is_some_and(|(id, _)| *id == row.id) {
                ui.horizontal(|ui| {
                    ui.label("New name:");
                    let mut t = page
                        .renaming
                        .as_ref()
                        .map(|(_, t)| t.clone())
                        .unwrap_or_default();
                    if ui
                        .add(egui::TextEdit::singleline(&mut t).desired_width(200.0))
                        .changed()
                    {
                        click(Action::SetRenameText(t));
                    }
                    if ui.add_enabled(free, egui::Button::new("Rename")).clicked() {
                        click(Action::ConfirmRename);
                    }
                    if ui.button("Cancel").clicked() {
                        click(Action::CancelRename);
                    }
                });
                ui.weak("Only the name changes: what it does and how it was proved stay.");
            }
            if page.deleting == Some(row.id) {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Delete \"{}\" from this game's saved cheats?", row.name),
                    );
                    if ui.add_enabled(free, egui::Button::new("Delete")).clicked() {
                        click(Action::ConfirmDelete);
                    }
                    if ui.button("Cancel").clicked() {
                        click(Action::CancelDelete);
                    }
                });
            }
        }
        if page.play {
            let any_picked = saved.iter().any(|r| r.picked);
            if saved.iter().any(|r| r.playable && r.freeze) {
                let mut consent = page.freeze_consent;
                if ui
                    .add_enabled(
                        free && !page.freeze_consent,
                        egui::Checkbox::new(
                            &mut consent,
                            "Allow freezes this session (best effort: the game can still change \
                             the value between writes)",
                        ),
                    )
                    .changed()
                    && consent
                {
                    click(Action::AllowFreezes);
                }
            }
            if ui
                .add_enabled(
                    idle && paused && any_picked,
                    egui::Button::new("Apply cheats now"),
                )
                .clicked()
            {
                click(Action::ApplyPicked);
            }
            if !paused {
                ui.weak("Pause the game to apply cheats.");
            }
        }
        if !saved.is_empty() {
            ui.weak(
                "Saved cheats are never applied by themselves. An imported cheat is only a \
                 candidate: Try it, then answer; only a yes verifies it.",
            );
        }
        ui.horizontal(|ui| {
            ui.label("File:");
            let mut f = page.file_text.clone();
            if ui
                .add(egui::TextEdit::singleline(&mut f).desired_width(320.0))
                .changed()
            {
                click(Action::SetFileText(f));
            }
            let clicked = ui.add_enabled(free, egui::Button::new("Choose…")).clicked();
            {
                let mut dialog =
                    crate::ui::picker::Dialog::new().add_filter("EmuWiz cheats", &["json"]);
                if clicked && let Some(dir) = export_folder() {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(p) = dialog.save_file_if(ui.ctx(), clicked) {
                    click(Action::SetFileText(p.display().to_string()));
                }
            }
        });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(free && !saved.is_empty(), egui::Button::new("Export all"))
                .clicked()
            {
                click(Action::ExportSaved(None));
            }
            if ui.add_enabled(free, egui::Button::new("Import")).clicked() {
                click(Action::ImportFile);
            }
        });
        ui.weak(
            "Export writes a new file (an existing one is never replaced), never inside a game \
             library folder; a file name alone goes to EmuWiz's cheat export folder. Imported \
             cheats start as \"imported, not verified here\" and are never applied by \
             themselves.",
        );
        if page.cht_offered() {
            retroarch_file(ui, page, free, click);
        }
    }
}

/// W8: RetroArch's own cheat file for this game: why only verified
/// freezes, the finder's plan, and "Write it" only for a plan that can be
/// written.
fn retroarch_file(
    ui: &mut egui::Ui,
    page: &FinderPage,
    free: bool,
    click: &mut impl FnMut(Action),
) {
    ui.separator();
    ui.strong("RetroArch cheat file");
    ui.weak(CHT_NOTE);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(free, egui::Button::new("Prepare RetroArch cheat file…"))
            .clicked()
        {
            click(Action::PrepareCht);
        }
        let can = page.cht.as_ref().is_some_and(|c| c.can_write);
        if ui
            .add_enabled(free && can, egui::Button::new("Write it"))
            .clicked()
        {
            click(Action::WriteCht);
        }
        let can = page.cht.as_ref().is_some_and(|c| c.update.is_some());
        if ui
            .add_enabled(free && can, egui::Button::new("Update the file…"))
            .clicked()
        {
            click(Action::AskUpdateCht);
        }
    });
    if let Some(c) = &page.cht {
        if c.warn {
            ui.colored_label(ui.visuals().warn_fg_color, &c.text);
        } else {
            ui.label(&c.text);
        }
        if c.confirming {
            ui.strong("Add these cheats to the file already there?");
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(free, egui::Button::new("Yes, update the file"))
                    .clicked()
                {
                    click(Action::UpdateCht);
                }
                if ui.button("Leave it as it is").clicked() {
                    click(Action::CancelUpdateCht);
                }
            });
        }
    }
}

/// W5: the dedicated export folder, for the file dialog's starting place.
fn export_folder() -> Option<std::path::PathBuf> {
    let root = archivefs_core::cheat_finder::cheat_store::CheatStore::default_root().ok()?;
    archivefs_core::cheat_finder::cheat_store::default_export_dir(&root).ok()
}

/// "Start from" (owner 2026-12-02): the player's save, a compatible state,
/// or a new game. Each is a copy in the finder's own profile.
fn start_from(ui: &mut egui::Ui, page: &FinderPage, click: &mut impl FnMut(Action)) {
    let start = &page.start;
    ui.strong("Start from");
    let name = |p: &std::path::Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    for (i, save) in start.saves.iter().enumerate() {
        let label = format!("Continue from my save: {}", name(&save.shown));
        if ui.radio(page.pick == StartPick::Save(i), label).clicked() {
            click(Action::ChooseStart(StartPick::Save(i)));
        }
    }
    for (i, state) in start.states.iter().enumerate() {
        let label = format!("Load a save state: {}", name(&state.shown));
        if ui.radio(page.pick == StartPick::State(i), label).clicked() {
            click(Action::ChooseStart(StartPick::State(i)));
        }
        if let Some(StateTrust::Unknown(why)) = &state.trust {
            ui.indent(("state_warning", i), |ui| {
                ui.colored_label(ui.visuals().warn_fg_color, why);
            });
        }
    }
    if ui
        .radio(page.pick == StartPick::NewGame, "Start a new game")
        .clicked()
    {
        click(Action::ChooseStart(StartPick::NewGame));
    }
    if start.saves.is_empty() && start.states.is_empty() {
        ui.small("No save or save state for this game was found in your RetroArch folders.");
    }
    if !start.not_offered.is_empty() {
        ui.collapsing("Not offered", |ui| {
            for why in &start.not_offered {
                ui.small(why);
            }
        });
    }
    ui.small(
        "Your save or state is copied into the finder's own temporary profile. Your files are \
         only read, and the copy is discarded when the game closes.",
    );
}
