//! Native GUI-v2 presentation for the existing mod and cheat backends.
//!
//! This module deliberately owns only navigation, presentation, and cached
//! history. Package inspection, compatibility decisions, transactions, and
//! rollback remain in the established mod pages and archivefs-core.

use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use archivefs_core::cheat_finder::finder::{FinderArgs, Mode};
use archivefs_core::cheat_finder::lane::{self, FinderLane, Refused};
use archivefs_core::cheat_finder::profiles::Profile;
use archivefs_core::mod_history::{ModHistory, ModReceiptSummary};
use eframe::egui;

use super::{
    activity::Activity,
    native_workflows::NativeWorkflows,
    routes::{Route, Section},
};
use crate::cheatbase_page::{CheatBaseGameSeed, CheatBasePageState, show_cheatbase_browse_page};
use crate::local_mod_package_page::{
    LocalModPackagePageState, show_local_mod_package_panel_with_catalogue,
};
use crate::ui::components as widgets;
use crate::ui::theme;

/// One plain sentence for each workshop tab, shown when the pointer rests on it.
fn tab_explanation(tab: Tab) -> &'static str {
    match tab {
        Tab::Installed => {
            "What is already applied to this game, what collides, and what can be added, in one view."
        }
        Tab::Add => {
            "Patches, translations and fixes you can add. Each one is previewed before anything changes."
        }
        Tab::Stack => "Everything EmuWiz has changed for this game, with Undo for each change.",
        Tab::Conflicts => {
            "Changes that touch the same part of a game, so you can see which one wins."
        }
        Tab::Activation => "Switch an installed change on or off without removing it.",
        Tab::TexturePacks => "Replacement pictures (HD textures) for emulators that support them.",
        Tab::Cheats => "Cheat codes for this game, and whether each can be switched on.",
        Tab::Catalogues => "The cheat collections EmuWiz can search, and which are up to date.",
    }
}

#[cfg(test)]
mod tab_explanation_tests {
    use super::*;

    #[test]
    fn every_workshop_tab_explains_itself_in_one_sentence() {
        for tab in [
            Tab::Installed,
            Tab::Add,
            Tab::Stack,
            Tab::Conflicts,
            Tab::Activation,
            Tab::TexturePacks,
            Tab::Cheats,
            Tab::Catalogues,
        ] {
            let text = tab_explanation(tab);
            assert!(text.ends_with('.') && text.len() > 20, "{text}");
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Installed,
    Add,
    Stack,
    Conflicts,
    Activation,
    TexturePacks,
    Cheats,
    Catalogues,
}

#[derive(Default)]
pub(super) struct ModsPageState {
    tab: Tab,
    local: LocalModPackagePageState,
    patch_composition: super::patch_composition::State,
    discovery: super::mod_discovery::State,
    cheatbase: CheatBasePageState,
    cheatbase_game_id: Option<i64>,
    history: Option<ModHistory>,
    history_error: Option<String>,
    history_loaded: bool,
    history_worker: Option<Receiver<Result<ModHistory, String>>>,
    /// The hash of the selected cartridge game's file, worked out here only
    /// for a game the library holds no SHA-256 for.
    file_hash: Option<FileHash>,
    activity_id: Option<u64>,
    /// The Cheat Finder slot: at most one session, running or closing.
    /// Only the slot functions below put a session in or take it out.
    finder: Option<FinderLane>,
    /// The Cheat Finder page, kept with its session so leaving and
    /// reopening the page shows the same search.
    finder_page: Option<super::cheat_finder_page::FinderPage>,
    /// The last session number given; never reused, so an event from an
    /// earlier session can never match the current one.
    finder_sessions: u64,
    /// Stop was asked for the session in the slot (it is closing).
    finder_stopping: bool,
    /// The Activity entry for a session closed by leaving its page; it gets
    /// the closing report.
    finder_close_job: Option<u64>,
    /// Whether "Find a value myself" is offered, per game: its launched
    /// core matches a finder profile. Read only; an answer is kept for the
    /// game, a "could not tell yet" is asked again after a short wait.
    finder_offer: Option<(i64, FinderOffer)>,
    /// The offer check running off the GUI thread, and for which game.
    finder_offer_check: Option<(i64, Receiver<Option<bool>>)>,
    /// The game the offer path last re-checked the RetroArch install for
    /// (once per game, not on every retry).
    finder_offer_revalidated: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinderOffer {
    Yes,
    No,
    /// The launch check could not say yet; ask again from this moment.
    RetryAt(Instant),
}

/// How long a "could not tell yet" offer check waits before it runs again.
pub(super) const FINDER_OFFER_RETRY: Duration = Duration::from_secs(5);

/// How long closing EmuWiz waits for a finder session to close: the
/// finder's own quit and one-SIGTERM waits, plus time for a request that
/// is still being answered.
const FINDER_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl ModsPageState {
    /// The one-view tab of a game is showing (not cheats, not a single list).
    pub(super) fn on_game_view(&self) -> bool {
        self.tab == Tab::Installed
    }

    /// The next Mods page shows a game's one view, whatever was open before.
    pub(super) fn open_game_view(&mut self) {
        self.tab = Tab::Installed;
    }

    /// The next Mods page shows the cheats, with the way to find one.
    pub(super) fn open_cheats(&mut self) {
        self.tab = Tab::Cheats;
    }

    /// Test only: puts a finder session into the slot, as G3's page will.
    #[cfg(test)]
    pub(super) fn set_finder_for_test(&mut self, finder: FinderLane) {
        self.finder = Some(finder);
    }

    #[cfg(test)]
    pub(super) fn has_finder(&self) -> bool {
        self.finder.is_some()
    }

    /// EmuWiz is closing: close the finder session, if any, through its
    /// normal quit path and wait for it, so RetroArch never outlives the
    /// app unreported. Anything kept is logged, never deleted here.
    /// Returns the line it logged (`None` when there was no session).
    pub(super) fn shutdown_finder(&mut self) -> Option<String> {
        let finder = self.finder.take()?;
        if finder.ended() {
            let text = "cheat finder: its session had already closed before EmuWiz exited";
            log::info!("{text}");
            return Some(text.to_string());
        }
        let text = match finder.shutdown(lane::close_wait() + FINDER_EXIT_WAIT) {
            Some(closing) if closing.json["scratch_removed"] == true => {
                let text = format!("cheat finder closed with EmuWiz: {}", closing.text);
                log::info!("{text}");
                text
            }
            Some(closing) => {
                let text = format!("cheat finder closed with EmuWiz: {}", closing.text);
                log::warn!("{text}");
                text
            }
            None => {
                let text = "cheat finder: still closing when EmuWiz exited; its scratch folder \
                            is kept and will be reported as left over"
                    .to_string();
                log::warn!("{text}");
                text
            }
        };
        Some(text)
    }

    // ---- Cheat Finder slot (Tier A) ----
    //
    // The slot never holds two sessions: a start is refused while it holds
    // one (running or closing). A session leaves the slot only after the
    // lane has reported its end, which it sends after the normal quit path
    // (QUIT, at most one SIGTERM, then the scratch folder discarded, or kept
    // and reported). Stop, leaving the page and finishing all ask for that
    // path; closing the window waits for it (`shutdown_finder`); dropping
    // the lane asks for it too.

    /// True while the slot holds a session that has not ended.
    pub(super) fn finder_running(&self) -> bool {
        self.finder.as_ref().is_some_and(|f| !f.ended())
    }

    /// True when the "Find a value myself" check must run for `game`: the
    /// Cheats tab is open and it has not run for this game yet.
    pub(super) fn finder_offer_needed(&self, game: i64, now: Instant) -> bool {
        if self.tab != Tab::Cheats
            || self
                .finder_offer_check
                .as_ref()
                .is_some_and(|(g, _)| *g == game)
        {
            return false;
        }
        match self.finder_offer {
            Some((g, FinderOffer::RetryAt(at))) if g == game => now >= at,
            Some((g, _)) => g != game,
            None => true,
        }
    }

    /// `offered`: the check's answer, or `None` when it could not tell yet
    /// (for example the game's launch check has not finished).
    pub(super) fn set_finder_offer(&mut self, game: i64, offered: Option<bool>, now: Instant) {
        let offer = match offered {
            Some(true) => FinderOffer::Yes,
            Some(false) => FinderOffer::No,
            None => FinderOffer::RetryAt(now + FINDER_OFFER_RETRY),
        };
        self.finder_offer = Some((game, offer));
    }

    /// True once per game: the offer path may re-check the RetroArch
    /// install before its first check for this game.
    pub(super) fn take_finder_offer_revalidate(&mut self, game: i64) -> bool {
        let first = self.finder_offer_revalidated != Some(game);
        self.finder_offer_revalidated = Some(game);
        first
    }

    /// Runs the offer `check` on its own thread; the answer is read by
    /// [`Self::poll_finder_offer`]. Never waits. A check for another game
    /// still running is forgotten (its answer is never used).
    pub(super) fn start_finder_offer_check(
        &mut self,
        game: i64,
        check: impl FnOnce() -> Option<bool> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("cheat-finder-offer".into())
            .spawn(move || {
                let _ = tx.send(check());
            });
        match spawned {
            Ok(_) => self.finder_offer_check = Some((game, rx)),
            Err(e) => {
                log::warn!("cheat finder: could not start the offer check: {e}");
                self.set_finder_offer(game, None, Instant::now());
            }
        }
    }

    /// Reads a finished offer check, if any. Returns true while one is still
    /// running (the caller repaints to look again).
    pub(super) fn poll_finder_offer(&mut self, now: Instant) -> bool {
        let Some((game, rx)) = &self.finder_offer_check else {
            return false;
        };
        let game = *game;
        let answer = match rx.try_recv() {
            Err(TryRecvError::Empty) => return true,
            Ok(answer) => answer,
            // The check ended without an answer: ask again later.
            Err(TryRecvError::Disconnected) => None,
        };
        self.finder_offer_check = None;
        self.set_finder_offer(game, answer, now);
        false
    }

    /// A game searched on the player's own standalone emulator (PS2 on
    /// PCSX2, the original Xbox on xemu) is offered the finder whatever RetroArch can do with it: the
    /// page itself says what is installed and what is missing. Returns
    /// whether `platform` is such a game.
    pub(super) fn offer_finder_on_standalone(
        &mut self,
        game: i64,
        platform: &str,
        now: Instant,
    ) -> bool {
        let standalone = super::cheat_finder_page::screens::is_playstation_2(platform)
            || super::cheat_finder_page::screens::is_xbox(platform);
        if standalone {
            self.set_finder_offer(game, Some(true), now);
        }
        standalone
    }

    fn finder_offered(&self, game: Option<i64>) -> bool {
        matches!((self.finder_offer, game), (Some((g, FinderOffer::Yes)), Some(id)) if g == id)
    }

    /// A library reload renamed games: the running search and the offer
    /// follow the route to the current copy.
    pub(super) fn remap_finder_game(&mut self, resolve: impl Fn(i64) -> i64) {
        if let Some(page) = &mut self.finder_page {
            page.game = resolve(page.game);
        }
        if let Some((game, _)) = &mut self.finder_offer {
            *game = resolve(*game);
        }
    }

    /// True once Stop was asked for the session in the slot.
    pub(super) fn finder_stopping(&self) -> bool {
        self.finder_running() && self.finder_stopping
    }

    /// The game whose session is open, if any.
    pub(super) fn finder_game(&self) -> Option<i64> {
        self.finder_running()
            .then(|| self.finder_page.as_ref().map(|p| p.game))
            .flatten()
    }

    pub(super) fn finder_page(&self) -> Option<&super::cheat_finder_page::FinderPage> {
        self.finder_page.as_ref()
    }

    /// The page, to set what the person picked before a session starts.
    pub(super) fn finder_page_mut(&mut self) -> Option<&mut super::cheat_finder_page::FinderPage> {
        self.finder_page.as_mut()
    }

    /// Opens the page for `game`: the page kept for it, or a new one. Never
    /// replaces the page of a session that is still open for another game.
    pub(super) fn open_finder_page(
        &mut self,
        game: i64,
        availability: impl FnOnce() -> super::cheat_finder_page::Availability,
    ) -> Result<(), i64> {
        match &self.finder_page {
            Some(page) if page.game == game => Ok(()),
            Some(page) if self.finder_running() => Err(page.game),
            _ => {
                self.finder_page = Some(super::cheat_finder_page::FinderPage::new(
                    game,
                    availability(),
                ));
                Ok(())
            }
        }
    }

    /// Drops the page so the next opening checks the launch again. Only
    /// when no session is open.
    pub(super) fn forget_finder_page(&mut self) {
        if !self.finder_running() {
            self.finder_page = None;
        }
    }

    /// Starts a session into the empty slot.
    fn start_finder(
        &mut self,
        args: FinderArgs,
        wake: impl Fn() + Send + 'static,
    ) -> Result<u64, String> {
        self.start_finder_lane(|session| FinderLane::start(session, args, wake))
    }

    /// The one place a session enters the slot: refused while the slot holds
    /// one, so it never holds two and none is dropped without its close.
    fn start_finder_lane(&mut self, lane: impl FnOnce(u64) -> FinderLane) -> Result<u64, String> {
        if self.finder.is_some() {
            return Err("A Cheat Finder session is still open. Stop it first.".into());
        }
        self.finder_sessions += 1;
        let session = self.finder_sessions;
        self.finder = Some(lane(session));
        self.finder_stopping = false;
        Ok(session)
    }

    /// Test only: what a start does, with a lane over a fake session.
    #[cfg(test)]
    pub(super) fn start_finder_for_test(
        &mut self,
        lane: impl FnOnce(u64) -> FinderLane,
    ) -> Result<u64, String> {
        let started = self.start_finder_lane(lane);
        if let (Ok(session), Some(page)) = (&started, &mut self.finder_page) {
            page.started_as(*session);
        }
        started
    }

    /// Stop / leaving the page / finishing: the normal quit path. The
    /// session stays in the slot until it reports its end.
    pub(super) fn stop_finder(&mut self) {
        if let Some(finder) = &mut self.finder {
            finder.close();
            self.finder_stopping = true;
            // Whoever pressed Stop (the page, the leave question, "Stop it"
            // elsewhere), the page now waits for the end.
            if let Some(page) = &mut self.finder_page
                && page.session == Some(finder.session())
            {
                page.stopping();
            }
        }
    }

    /// A click on the Cheat Finder page of a game that runs on a standalone
    /// emulator: `lane` starts that emulator's session (on the lane's own
    /// thread); it is called only when the page asks to start.
    pub(super) fn finder_act_standalone(
        &mut self,
        action: super::cheat_finder_page::Action,
        lane: impl FnOnce(u64) -> FinderLane,
    ) {
        use super::cheat_finder_page::Effect;
        let Some(page) = &mut self.finder_page else {
            return;
        };
        match page.act(action) {
            Some(Effect::Start { .. }) => {
                let started = self.start_finder_lane(lane);
                if let Some(page) = &mut self.finder_page {
                    match started {
                        Ok(session) => page.started_as(session),
                        Err(why) => page.refused(why),
                    }
                }
            }
            Some(effect) => self.apply_finder_effect(
                effect,
                |_, _| Err("This session is already running.".into()),
                || {},
            ),
            None => {}
        }
    }

    /// A click on the Cheat Finder page. `args` builds the start (read-only
    /// launch check); it is called only when the page asks to start.
    pub(super) fn finder_act(
        &mut self,
        action: super::cheat_finder_page::Action,
        args: impl FnOnce(&'static Profile, Mode) -> Result<FinderArgs, String>,
        wake: impl Fn() + Send + 'static,
    ) {
        let Some(page) = &mut self.finder_page else {
            return;
        };
        let Some(effect) = page.act(action) else {
            return;
        };
        self.apply_finder_effect(effect, args, wake);
    }

    fn apply_finder_effect(
        &mut self,
        effect: super::cheat_finder_page::Effect,
        args: impl FnOnce(&'static Profile, Mode) -> Result<FinderArgs, String>,
        wake: impl Fn() + Send + 'static,
    ) {
        use super::cheat_finder_page::Effect;
        match effect {
            Effect::Start { profile, mode } => {
                let started = args(profile, mode).and_then(|args| self.start_finder(args, wake));
                if let Some(page) = &mut self.finder_page {
                    match started {
                        Ok(session) => page.started_as(session),
                        Err(why) => page.refused(why),
                    }
                }
            }
            Effect::Send(cmd) => {
                let sent = match &mut self.finder {
                    Some(finder) => finder.send(cmd),
                    None => Err(Refused::Ended),
                };
                if let (Err(why), Some(page)) = (sent, &mut self.finder_page) {
                    page.refused(match why {
                        Refused::Starting => "The game is still starting.",
                        Refused::Busy => "The last answer is still being worked out.",
                        Refused::Ended | Refused::UseClose => "The game window is closed.",
                        Refused::Closing => "The game is closing.",
                    });
                }
            }
            Effect::Close => self.stop_finder(),
        }
    }

    /// The Activity entry that gets the closing report of the session now
    /// closing (leaving the page with "Close the game").
    pub(super) fn set_finder_close_job(&mut self, job: u64) {
        self.finder_close_job = Some(job);
    }

    /// Hands the session's events to the page, runs the page's follow-up,
    /// and empties the slot once the session has ended (its end event has
    /// been read, so its close has finished). The end is logged (a kept
    /// folder as a warning, with its path) and returned.
    pub(super) fn poll_finder(&mut self) -> Option<FinderEnd> {
        let finder = self.finder.as_mut()?;
        let events = finder.poll();
        let mut end = None;
        for event in events {
            if let Some(e) = FinderEnd::of(&event) {
                if e.kept {
                    log::warn!("cheat finder: {}", e.summary);
                } else {
                    log::info!("cheat finder: {}", e.summary);
                }
                end = Some(FinderEnd {
                    job: self.finder_close_job.take(),
                    game: self.finder_page.as_ref().map(|p| p.game),
                    ..e
                });
            }
            let follow = self
                .finder_page
                .as_mut()
                .and_then(|page| page.on_event(event));
            if let Some(effect) = follow {
                self.apply_finder_effect(effect, |_, _| Err("not a start".into()), || {});
            }
        }
        if self.finder.as_ref().is_some_and(FinderLane::ended) {
            // Ended: the lane's thread has closed the session already, so
            // dropping it here closes nothing twice.
            self.finder = None;
        }
        end
    }

    pub(super) fn poll(&mut self) -> bool {
        let local_changed = self.local.poll() | self.discovery.poll();
        let Some(worker) = &self.history_worker else {
            return local_changed;
        };
        let result = match worker.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return local_changed,
            Err(TryRecvError::Disconnected) => {
                Err("History worker stopped before finishing.".into())
            }
        };
        self.history_worker = None;
        match result {
            Ok(history) => {
                self.history = Some(history);
                self.history_error = None;
            }
            Err(error) => self.history_error = Some(error),
        }
        true
    }

    /// The selected game's scope, with the hash of its file worked out once, off
    /// the GUI thread, when it is needed and the library holds none. Only the
    /// selected game's one file is read, never the library.
    fn scope(
        &mut self,
        context: &egui::Context,
        game: Option<&crate::gui_v2::library::Game>,
    ) -> GameScope {
        let scope = game_scope(game);
        let (Some(game), GameScope::FileHashNeeded { path }) = (game, &scope) else {
            return scope;
        };
        let key = (
            game.archive.id,
            path.clone(),
            game.archive.size_bytes,
            game.archive.modified_time_unix_seconds,
        );
        if self.file_hash.as_ref().is_none_or(|known| known.key != key) {
            self.file_hash = Some(FileHash::start(context, key.clone()));
        }
        let known = self.file_hash.as_mut().expect("just set");
        known.poll();
        match &known.state {
            FileHashState::Working(_) => scope,
            FileHashState::Known(sha256) => GameScope::VerifiedFile {
                path: key.1,
                sha256: sha256.clone(),
            },
            FileHashState::Failed(reason) => GameScope::FileUnavailable {
                path: key.1,
                reason: reason.clone(),
            },
        }
    }

    fn refresh_history(&mut self, context: &egui::Context) {
        if self.history_worker.is_some() {
            return;
        }
        self.history_error = None;
        self.history_loaded = true;
        let (sender, receiver) = mpsc::channel();
        self.history_worker = Some(receiver);
        let context = context.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let history = archivefs_core::patch_manager::default_shared_history_root()
                    .map_err(|e| e.detail)?;
                let backups = archivefs_core::patch_manager::default_shared_backup_root()
                    .map_err(|e| e.detail)?;
                Ok(ModHistory::from_shared_history(&history, &backups))
            })();
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    #[cfg(test)]
    pub(super) fn select_texture_packs(&mut self) {
        self.tab = Tab::TexturePacks;
    }

    pub(super) fn select_catalogues(&mut self) {
        self.tab = Tab::Catalogues;
    }

    pub(super) fn select_cheats(&mut self) {
        self.tab = Tab::Cheats;
    }

    #[cfg(test)]
    pub(super) fn select_activation(&mut self) {
        self.tab = Tab::Activation;
    }

    pub(super) fn activation_open(&self) -> bool {
        self.tab == Tab::Activation
    }
}

/// "Find a value myself": only when the launched core matches a finder
/// profile. Opens the Cheat Finder page; it never starts a game by itself.
fn finder_entry(ui: &mut egui::Ui, state: &ModsPageState, game: Option<i64>) -> Option<Route> {
    let id = game?;
    if !state.finder_offered(game) {
        return None;
    }
    ui.strong("Cheat Finder");
    ui.label(
        "Find the place in memory that holds something you see in the game, like your \
         lives. Searching only reads memory. On a Spectrum 48K, an original Game Boy game, or a \
         plain Mega Drive, SNES, PC Engine, Master System or Game Gear cartridge you can then \
         change one value at a time to prove it. Your game file, saves and settings are never \
         changed.",
    );
    let label = if state.finder_game() == Some(id) {
        "Back to my search"
    } else {
        "Find a value myself"
    };
    let open = super::pages::primary(ui, label);
    ui.separator();
    open.then_some(Route::CheatFinder(id))
}

/// How a session ended, for the log and the Activity list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FinderEnd {
    /// The Activity entry waiting for it, if the page was left.
    pub job: Option<u64>,
    /// The game whose session it was.
    pub game: Option<i64>,
    /// The engine's own closing words (with the kept folder's path).
    pub summary: String,
    /// The folder was kept, or the engine did not say it was removed.
    pub kept: bool,
}

impl FinderEnd {
    fn of(event: &lane::LaneEvent) -> Option<Self> {
        use lane::LaneEvent;
        let (summary, kept) = match event {
            LaneEvent::Ended { closing, .. } => (
                closing.text.clone(),
                closing.json["scratch_removed"] != true,
            ),
            LaneEvent::StartFailed { failure, .. } => match &failure.closing {
                Some(closing) => (
                    format!("{} {}", failure.reason, closing.text),
                    closing.json["scratch_removed"] != true,
                ),
                None => (failure.reason.clone(), false),
            },
            _ => return None,
        };
        Some(Self {
            job: None,
            game: None,
            summary,
            kept,
        })
    }
}

pub(super) fn show_mods_page(
    ui: &mut egui::Ui,
    state: &mut ModsPageState,
    selected_game: Option<&crate::gui_v2::library::Game>,
    workflows: &mut NativeWorkflows,
    activity: &mut Activity,
) -> Option<Route> {
    let game_id = selected_game.map(|game| game.archive.id);
    if state.cheatbase_game_id != game_id {
        state.cheatbase = CheatBasePageState::default();
        state.cheatbase_game_id = game_id;
    }
    state.poll();
    state.cheatbase.poll(ui.ctx());
    if !state.history_loaded {
        state.refresh_history(ui.ctx());
    }

    let mut destination = None;
    // The shared page scroller carries this page, so its title scrolls too.
    ui.vertical(|ui| {
            widgets::workflow_header(
                ui,
                "Cheats & Mods workshop",
                "Choose a game and inspect compatibility before reviewing a change. Browsing this workshop does not change game or emulator files.",
            );

            let tabs = [
                (Tab::Installed, "This game"),
                (Tab::Add, "Available packages"),
                (Tab::Stack, "Recorded changes"),
                (Tab::Conflicts, "Conflicts"),
                (Tab::Activation, "Enable / disable"),
                (Tab::TexturePacks, "Texture packs"),
                (Tab::Cheats, "Cheats"),
                (Tab::Catalogues, "Cheat catalogues"),
            ];
            ui.horizontal_wrapped(|ui| {
                for (tab, label) in tabs {
                    if ui
                        .selectable_label(state.tab == tab, label)
                        .on_hover_text(tab_explanation(tab))
                        .clicked()
                    {
                        state.tab = tab;
                    }
                }
            });
            ui.separator();
            if state.history_worker.is_some() && !(state.tab == Tab::Cheats && selected_game.is_none()) {
                ui.spinner();
                ui.label("Reading change history in the background. You can keep browsing; previous results may be out of date.");
            }
            if let Some(history) = &state.history
                && !history.complete
            {
                ui.colored_label(theme::warning(ui), "Some change records could not be read. This is an incomplete view; refresh history before relying on it for recovery.");
                widgets::technical_details(ui, "incomplete_mod_history", |ui| {
                    for problem in &history.problems { ui.label(problem); }
                });
            }
            ui.horizontal_wrapped(|ui| {
                if selected_game.is_none() && ui.button("Choose a game").clicked() { destination = Some(Route::Section(Section::Games)); }
                if let Some(game) = selected_game
                    && selected_identity(Some(game)).is_none()
                {
                    if game.dat_exact.is_some() {
                        // Verified by its saved exact match, but mod/cheat matching keys on
                        // the game's own identity data, which this file does not provide.
                        ui.label("This game is verified. Changes made to this exact file are listed above; matching other mods and cheats also needs the game's own identity data (such as a title ID), which EmuWiz could not read from this file.");
                        if ui.button("View evidence").clicked() { destination = Some(Route::ReviewIdentity(game.archive.id)); }
                    } else {
                        ui.label("We need to identify this game before cheats or mods can be matched safely.");
                        if ui.button("Review identity").clicked() { destination = Some(Route::ReviewIdentity(game.archive.id)); }
                    }
                }
                if ui.button("Open History & Undo").clicked() { destination = Some(Route::Section(Section::History)); }
            });
            if state.tab == Tab::Cheats && selected_game.is_some() {
                ui.label("Recognised code syntax does not prove a cheat works in-game. Check the game version, region and emulator before previewing any supported change; installing a file is not proof that a cheat is active.");
            }
            if state.tab == Tab::Catalogues {
                destination = workflows.show_cheat_catalogues(ui).or(destination.take());
            } else if state.tab == Tab::Cheats && selected_game.is_none() {
                destination = workflows.show_cheats(ui, selected_game, activity).or(destination.take());
                show_cheatbase(ui, &mut state.cheatbase, selected_game);
            } else {
                selected_game_strip(ui, selected_game);
                let scope = state.scope(ui.ctx(), selected_game);
                glance_card(
                    ui,
                    &glance(
                        state.history.as_ref(),
                        &scope,
                        state.history_worker.is_some(),
                        state.history_error.is_some(),
                    ),
                );
                if matches!(
                    state.file_hash,
                    Some(FileHash { state: FileHashState::Failed(_), .. })
                ) && ui.button("Try again").clicked()
                {
                    state.file_hash = None;
                }
                if let Some(history) = &state.history {
                    let (other, older) = changes_not_attached_here(history, &scope);
                    if older > 0 {
                        ui.label(if older == 1 {
                            "1 older change at this location has no file fingerprint, so it is not attached to this game.".to_string()
                        } else {
                            format!("{older} older changes at this location have no file fingerprint, so they are not attached to this game.")
                        });
                    }
                    if other > 0 {
                        ui.label(format!(
                            "{other} earlier {} at this location {} made for a different file (another version or region, or a replaced ROM), so {} not listed for this game.",
                            if other == 1 { "change" } else { "changes" },
                            if other == 1 { "was" } else { "were" },
                            if other == 1 { "it is" } else { "they are" },
                        ));
                    }
                }
                // A picked game's one view already holds its cheats and mods.
                if selected_game.is_none() || state.tab != Tab::Installed {
                    workshop_lanes(ui, &mut state.tab);
                }
                match state.tab {
                    // One view of the game: what is on it now, any two
                    // changes that collide, and what can be added.
                    Tab::Installed => {
                        installed(ui, state.history.as_ref(), &scope);
                        if let Some(game) = selected_game {
                            ui.horizontal_wrapped(|ui| {
                                if is_ps3(game)
                                    && ui.button("Switch RPCS3 patches on or off").clicked()
                                {
                                    state.tab = Tab::Activation;
                                }
                                if ui.button("Texture packs for this game").clicked() {
                                    state.tab = Tab::TexturePacks;
                                }
                            });
                        }
                        if has_conflicts(state.history.as_ref(), &scope) {
                            ui.add_space(theme::SPACE_SM);
                            conflicts(ui, state.history.as_ref(), &scope);
                        }
                        ui.add_space(theme::SPACE_MD);
                        ui.separator();
                        ui.heading("Available for this game");
                        ui.label("Nothing here is installed until you preview it and confirm. Your game file is only read.");
                        if let Some(route) = available(ui, state, selected_game) {
                            destination = Some(route);
                        }
                    }
                    Tab::Add => {
                        if let Some(route) = available(ui, state, selected_game) {
                            destination = Some(route);
                        }
                    }
                    Tab::Stack => stack(ui, state.history.as_ref(), &scope),
                    Tab::Conflicts => conflicts(ui, state.history.as_ref(), &scope),
                    Tab::Activation => {
                        destination = workflows.show_mod_activation(ui, selected_game, activity).or(destination.take());
                    }
                    Tab::TexturePacks => {
                        destination = workflows.show_texture_packs(ui, selected_game, activity).or(destination.take());
                    }
                    Tab::Cheats => {
                        if let Some(route) = finder_entry(ui, state, game_id) {
                            destination = Some(route);
                        }
                        destination = workflows.show_cheats(ui, selected_game, activity).or(destination.take());
                        show_cheatbase(ui, &mut state.cheatbase, selected_game);
                    }
                    Tab::Catalogues => {}
                }
            }

            if let Some(error) = &state.history_error {
                ui.colored_label(theme::warning(ui), "Change history could not be refreshed. Previous results may be incomplete. Retry Refresh history; no mods were changed by this check.");
                widgets::technical_details(ui, "mod_history_error", |ui| { ui.label(error); });
            }
            ui.add_space(theme::SPACE_SM);
            ui.horizontal_wrapped(|ui| {
                ui.strong("Change history & recovery");
                ui.label("Review what was changed, and use undo only where EmuWiz reports it is safe.");
                if ui.add_enabled(state.history_worker.is_none(), egui::Button::new("Refresh history")).clicked() {
                    state.refresh_history(ui.ctx());
                }
            });
        });

    let busy = state.local.is_busy() || workflows.texture_busy();
    if busy {
        ui.label("The mod operation is running. It cannot be cancelled from Activity; wait for the result before starting another change.");
    }
    if busy && state.activity_id.is_none() {
        let id = activity.queue(
            "Inspecting or applying a mod",
            Route::Section(Section::Mods),
            false,
        );
        activity.start(id);
        state.activity_id = Some(id);
    } else if !busy && let Some(id) = state.activity_id.take() {
        activity.finish(
            id,
            "Mod workflow finished. Review the result and shared receipt above.".into(),
            None,
        );
        state.history_loaded = false;
        state.refresh_history(ui.ctx());
    }
    destination
}

/// The selected game's identity report, only while its saved evidence is
/// currently trustworthy; otherwise ModDB claims are not compared at all.
fn discovery_identity(
    game: Option<&crate::gui_v2::library::Game>,
) -> Option<(&archivefs_core::game_identity::GameIdentityReport, &str)> {
    let game = game?;
    selected_identity(Some(game))?;
    Some((game.archive.identity_report.as_ref()?, game.title.as_str()))
}

fn cheatbase_seed(game: Option<&crate::gui_v2::library::Game>) -> Option<CheatBaseGameSeed> {
    let game = game?;
    // Use current verified game evidence; an incomplete scan makes saved
    // identity historical, so it cannot seed a new catalogue match.
    if game.inspection_incomplete || !(game.identified || game.dat_exact.is_some()) {
        return None;
    }
    let accepted = game.screenscraper.as_ref().map(|entry| &entry.values);
    Some(CheatBaseGameSeed {
        title: accepted
            .and_then(|values| values.title.clone())
            .unwrap_or_else(|| game.title.clone()),
        platform: game.archive.platform.clone(),
        region: accepted.and_then(|values| values.region.clone()),
    })
}

fn show_cheatbase(
    ui: &mut egui::Ui,
    state: &mut CheatBasePageState,
    game: Option<&crate::gui_v2::library::Game>,
) {
    ui.separator();
    ui.label("CheatBase is a read-only catalogue. A title match does not verify the game's revision or activate a cheat.");
    if game.is_some() && cheatbase_seed(game).is_none() {
        ui.label("This game's current identity is not verified. Search CheatBase manually if you want to inspect its catalogue.");
    }
    if let Some(action) = show_cheatbase_browse_page(ui, state, cheatbase_seed(game))
        && matches!(
            action,
            crate::cheatbase_page::CheatBasePageAction::Refresh
                | crate::cheatbase_page::CheatBasePageAction::Search
                | crate::cheatbase_page::CheatBasePageAction::Inspect(_)
        )
    {
        state.handle(action, ui.ctx().clone());
    }
}

/// Which part of the history can be attributed to the selected game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GameScope {
    NoGame,
    IdentityUnavailable,
    /// The catalogue verifies this game's file but it has no serial or game ID,
    /// and the library holds no SHA-256 for it yet: it is worked out for this
    /// one file, off the GUI thread, before any change is matched to it.
    FileHashNeeded {
        path: String,
    },
    /// The game's file is a container (zip, 7z, rar): its own hash can never
    /// equal the hash of the ROM inside, so nothing can be matched to it.
    InsideArchive {
        path: String,
    },
    /// That hash could not be worked out; nothing is matched meanwhile.
    FileUnavailable {
        path: String,
        reason: String,
    },
    /// The catalogue verifies this game's file but it has no serial or game ID:
    /// its recorded changes are the ones made for this file's content, which
    /// survives renames and moves. The path is only where the file is now, and
    /// never decides which changes belong to it.
    VerifiedFile {
        path: String,
        sha256: String,
    },
    Identified(String),
}

pub(super) fn game_scope(game: Option<&crate::gui_v2::library::Game>) -> GameScope {
    match (game, selected_identity(game)) {
        (None, _) => GameScope::NoGame,
        (Some(game), None) if game.dat_exact.is_some() => {
            let path = game.archive.absolute_path.to_string_lossy().into_owned();
            match game
                .dat_exact_hashes
                .as_ref()
                .and_then(|hashes| hashes.sha256.as_deref())
            {
                Some(sha256) => GameScope::VerifiedFile {
                    path,
                    sha256: sha256.to_ascii_lowercase(),
                },
                None if is_container(&path) => GameScope::InsideArchive { path },
                None => GameScope::FileHashNeeded { path },
            }
        }
        (Some(_), None) => GameScope::IdentityUnavailable,
        (Some(_), Some(identity)) => GameScope::Identified(identity),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GlanceCaveat {
    /// Some records could not be read: counts are a lower bound.
    Incomplete,
    /// A refresh is running or failed: counts may be out of date.
    MayBeStale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Glance {
    NeedGame,
    NeedIdentity,
    /// The selected game's file is being hashed, once, to find its changes.
    CheckingFile,
    /// The game sits inside an archive, so its changes cannot be matched.
    InsideArchive,
    /// The selected game's file could not be hashed.
    FileUnavailable(String),
    Loading,
    Unavailable,
    Counts {
        recorded: usize,
        undo_candidates: usize,
        with_conflicts: usize,
        caveat: Option<GlanceCaveat>,
    },
}

/// Summarises existing ModHistory evidence for the selected game. Never turns
/// "unknown" into a zero: without a game, a usable game identity or loaded
/// history there are no counts at all.
fn glance(
    history: Option<&ModHistory>,
    scope: &GameScope,
    loading: bool,
    refresh_failed: bool,
) -> Glance {
    match scope {
        GameScope::NoGame => return Glance::NeedGame,
        GameScope::IdentityUnavailable => return Glance::NeedIdentity,
        GameScope::FileHashNeeded { .. } => return Glance::CheckingFile,
        GameScope::InsideArchive { .. } => return Glance::InsideArchive,
        GameScope::FileUnavailable { reason, .. } => {
            return Glance::FileUnavailable(reason.clone());
        }
        GameScope::VerifiedFile { .. } | GameScope::Identified(_) => {}
    }
    let Some(history) = history else {
        return if loading {
            Glance::Loading
        } else {
            Glance::Unavailable
        };
    };
    let receipts: Vec<&ModReceiptSummary> = history
        .receipts
        .iter()
        .filter(|receipt| receipt_is_for(receipt, scope))
        .collect();
    let caveat = if !history.complete {
        Some(GlanceCaveat::Incomplete)
    } else if loading || refresh_failed {
        Some(GlanceCaveat::MayBeStale)
    } else {
        None
    };
    Glance::Counts {
        recorded: receipts.len(),
        undo_candidates: receipts
            .iter()
            .filter(|r| {
                matches!(
                    r.rollback,
                    archivefs_core::mod_history::ModRollbackStatus::ReadyToUndo
                )
            })
            .count(),
        with_conflicts: receipts
            .iter()
            .filter(|r| !r.conflicts.is_empty() || !r.conflict_kinds.is_empty())
            .count(),
        caveat,
    }
}

/// What a hash is for: the game, the file's path, and the size and time the
/// library recorded for it, so a file that changed since is never hashed as if
/// it were the verified one.
type FileHashKey = (i64, String, Option<u64>, Option<i64>);

struct FileHash {
    key: FileHashKey,
    state: FileHashState,
}

enum FileHashState {
    Working(Receiver<Result<String, String>>),
    Known(String),
    Failed(String),
}

impl FileHash {
    fn start(context: &egui::Context, key: FileHashKey) -> Self {
        let (sender, receiver) = mpsc::channel();
        let (path, size, modified) = (key.1.clone(), key.2, key.3);
        let context = context.clone();
        let started = std::thread::Builder::new()
            .name("emuwiz-game-hash".into())
            .spawn(move || {
                let _ = sender.send(hash_selected_file(Path::new(&path), size, modified));
                context.request_repaint();
            });
        let state = match started {
            Ok(_) => FileHashState::Working(receiver),
            Err(error) => FileHashState::Failed(format!("could not start the check: {error}")),
        };
        Self { key, state }
    }

    fn poll(&mut self) {
        let FileHashState::Working(receiver) = &self.state else {
            return;
        };
        self.state = match receiver.try_recv() {
            Ok(Ok(sha256)) => FileHashState::Known(sha256),
            Ok(Err(reason)) => FileHashState::Failed(reason),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                FileHashState::Failed("the check stopped before finishing".into())
            }
        };
    }
}

/// SHA-256 of one game file, only if it is still the file the library
/// recorded (same size and time) and no larger than a patch can be applied to.
fn hash_selected_file(
    path: &Path,
    size: Option<u64>,
    modified: Option<i64>,
) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|_| "the file is not available".to_string())?;
    if !metadata.is_file() {
        return Err("it is not a single file".into());
    }
    if metadata.len() > archivefs_core::standalone_patch::MAX_APPLY_BYTES {
        return Err("the file is too large to check here".into());
    }
    let seconds = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| age.as_secs() as i64);
    if size.is_some_and(|recorded| recorded != metadata.len())
        || modified
            .zip(seconds)
            .is_some_and(|(recorded, now)| recorded != now)
    {
        return Err("the file has changed since the library last read it; rescan it".into());
    }
    archivefs_core::cheat_finder::play_cheats::file_sha256(path)
}

fn glance_card(ui: &mut egui::Ui, glance: &Glance) {
    widgets::card(ui, |ui| {
        ui.strong("Mods at a glance");
        match glance {
            Glance::NeedGame => {
                ui.label("Choose a game to see which changes EmuWiz has recorded for it.");
            }
            Glance::NeedIdentity => {
                ui.label("This game's identity is unavailable, so recorded changes cannot be matched to it. No counts are shown.");
            }
            Glance::CheckingFile => {
                ui.label("Checking this game's file once, so its recorded changes can be matched to exactly this game. No counts are shown yet.");
            }
            Glance::InsideArchive => {
                ui.label("This game is inside an archive, so changes made to it cannot be matched to it here. No counts are shown; the History page still lists every change.");
            }
            Glance::FileUnavailable(reason) => {
                ui.label(format!("This game's file could not be checked ({reason}), so recorded changes cannot be matched to it. No counts are shown."));
            }
            Glance::Loading => {
                ui.label("Reading change history… counts will appear when it has loaded.");
            }
            Glance::Unavailable => {
                ui.label("Change history is not available, so counts are unknown. Use Refresh history below.");
            }
            Glance::Counts {
                recorded,
                undo_candidates,
                with_conflicts,
                caveat,
            } => {
                let prefix = if *caveat == Some(GlanceCaveat::Incomplete) {
                    "at least "
                } else {
                    ""
                };
                ui.horizontal_wrapped(|ui| {
                    widgets::info_chip(ui, &format!("Recorded changes: {prefix}{recorded}"));
                    widgets::info_chip(ui, &format!("Undo candidates: {prefix}{undo_candidates}"));
                    widgets::info_chip(
                        ui,
                        &format!("With recorded conflicts: {prefix}{with_conflicts}"),
                    );
                });
                match caveat {
                    Some(GlanceCaveat::Incomplete) => {
                        ui.colored_label(
                            theme::warning(ui),
                            "Some change records could not be read, so these are minimum counts.",
                        );
                    }
                    Some(GlanceCaveat::MayBeStale) => {
                        ui.colored_label(theme::warning(ui), "History is refreshing or could not be refreshed; these counts may be out of date.");
                    }
                    None => {}
                }
                ui.label("These are records of changes EmuWiz made, not proof that a mod is active or loaded by an emulator. An undo candidate still needs review and confirmation.");
            }
        }
    });
}

fn selected_game_strip(ui: &mut egui::Ui, game: Option<&crate::gui_v2::library::Game>) {
    // Blue shows the game, with its cover, at the top of the page.
    if game.is_some() && theme::blue_profile(ui) {
        ui.label("Changes are scoped to this game and its supported emulator locations.");
        return;
    }
    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            // A painted diamond: the "◈" glyph is missing from egui's default fonts.
            let (mark, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            let c = mark.center();
            ui.painter().add(egui::Shape::closed_line(
                vec![
                    c + egui::vec2(0.0, -10.0),
                    c + egui::vec2(10.0, 0.0),
                    c + egui::vec2(0.0, 10.0),
                    c + egui::vec2(-10.0, 0.0),
                ],
                egui::Stroke::new(2.0_f32, theme::accent(ui)),
            ));
            ui.painter().circle_filled(c, 3.0, theme::accent(ui));
            ui.vertical(|ui| match game {
                Some(game) => {
                    ui.label(
                        egui::RichText::new(game.title_to_read())
                            .size(theme::SECTION_TITLE_SIZE)
                            .strong(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        widgets::info_chip(ui, game.system_name());
                        widgets::status_badge(ui, "Game selected", widgets::StatusTone::Active);
                    });
                    ui.label(
                        "Changes are scoped to this game and its supported emulator locations.",
                    );
                }
                None => {
                    ui.label(
                        egui::RichText::new("No game selected yet")
                            .size(theme::SECTION_TITLE_SIZE)
                            .strong(),
                    );
                    ui.label(
                        "Open a game from Games to inspect its cheats, mods and change history.",
                    );
                }
            });
        });
    });
}

fn workshop_lanes(ui: &mut egui::Ui, tab: &mut Tab) {
    ui.label(
        egui::RichText::new("Choose what to work on")
            .size(theme::SECTION_TITLE_SIZE)
            .strong(),
    );
    let available = ui.available_width();
    let width = if available < 600.0 {
        available
    } else {
        (available - ui.spacing().item_spacing.x) / 2.0
    };
    let layout = if available < 600.0 {
        egui::Layout::top_down(egui::Align::Min)
    } else {
        egui::Layout::left_to_right(egui::Align::Min)
    };
    ui.with_layout(layout, |ui| {
        lane_card(
            ui,
            width,
            "Cheats",
            "Gameplay codes for a particular game and emulator. Review compatibility first; a recognised code is not proof it works in-game.",
            *tab == Tab::Cheats,
            || *tab = Tab::Cheats,
        );
        lane_card(
            ui,
            width,
            "Mods",
            "Texture packs, patches and replacement files. Inspect local or provider-supplied packages before they touch an emulator folder.",
            *tab != Tab::Cheats,
            || *tab = Tab::Installed,
        );
    });
}

fn lane_card(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    detail: &str,
    selected: bool,
    choose: impl FnOnce(),
) {
    let response = egui::Frame::new()
        .fill(if selected {
            theme::PRIMARY_ACTION.gamma_multiply(0.24)
        } else {
            theme::card_fill(ui)
        })
        .stroke(egui::Stroke::new(
            if selected { 1.5_f32 } else { 1.0_f32 },
            if selected {
                theme::accent(ui)
            } else {
                theme::border_color(ui)
            },
        ))
        .corner_radius(8)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width((width - 22.0).max(1.0));
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(if title == "Cheats" { "CODE" } else { "PATCH" })
                            .color(theme::accent(ui))
                            .strong(),
                    );
                    ui.label(
                        egui::RichText::new(title)
                            .size(theme::SECTION_TITLE_SIZE)
                            .strong(),
                    );
                });
                ui.label(egui::RichText::new(detail).color(theme::muted(ui)));
                ui.label(
                    egui::RichText::new(if selected { "Selected" } else { "Open" }).color(
                        if selected {
                            theme::accent(ui)
                        } else {
                            theme::muted(ui)
                        },
                    ),
                );
            });
        })
        .response;
    let response = response.interact(egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    theme::paint_focus_ring(ui, &response, response.rect, 8.0);
    if response.clicked() {
        choose();
    }
}

pub(super) fn selected_identity(game: Option<&crate::gui_v2::library::Game>) -> Option<String> {
    game.and_then(|game| {
        game.archive
            .identity_report
            .as_ref()
            .map(|report| (game, report))
    })
    .and_then(|(game, report)| {
        // An incomplete inspection makes the saved report history, not proof.
        let freshness = archivefs_core::launch::EvidenceFreshness::from_stored_health(
            &game.archive.last_known_health,
        );
        match archivefs_core::launch::canonical_identity_for_saved_report(report, freshness).0 {
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) => {
                Some(identity.game_key)
            }
            _ => None,
        }
    })
}

/// A file that holds the game rather than being it.
fn is_container(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["zip", "7z", "rar", "gz", "tar"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

/// Why the list of recorded changes is empty: for the whole history, none are
/// recorded; for one game, none was made for that game, and the other games'
/// records are not shown here. Only the game's own scope narrows the list.
fn empty_reason(scope: &GameScope) -> &'static str {
    match scope {
        GameScope::NoGame => "No installation records are kept yet.",
        // Nothing can be matched to this game yet: not "none was made".
        GameScope::IdentityUnavailable
        | GameScope::FileHashNeeded { .. }
        | GameScope::InsideArchive { .. }
        | GameScope::FileUnavailable { .. } => {
            "No matching installation records are available in this view."
        }
        _ => {
            "No recorded change was made for this game. Records made for other games are not shown here."
        }
    }
}

fn for_scope<'a>(history: &'a ModHistory, scope: &GameScope) -> Vec<&'a ModReceiptSummary> {
    match scope {
        GameScope::NoGame => history.receipts.iter().collect(),
        GameScope::IdentityUnavailable
        | GameScope::FileHashNeeded { .. }
        | GameScope::InsideArchive { .. }
        | GameScope::FileUnavailable { .. } => Vec::new(),
        scope => history
            .receipts
            .iter()
            .filter(|receipt| receipt_is_for(receipt, scope))
            .collect(),
    }
}

/// Recorded changes at this game's path that are not attached to it: made for
/// a different file there (another version or region, or a replaced ROM), and
/// older ones with no file fingerprint at all. A path is where a file is, not
/// which game it is.
fn changes_not_attached_here(history: &ModHistory, scope: &GameScope) -> (usize, usize) {
    let GameScope::VerifiedFile { path, sha256 } = scope else {
        return (0, 0);
    };
    let here = history
        .receipts
        .iter()
        .filter(|receipt| receipt.selected_archive.as_deref() == Some(path.as_str()));
    let (mut different, mut unfingerprinted) = (0, 0);
    for receipt in here {
        match receipt.base_sha256.as_deref() {
            Some(made_for) if !made_for.eq_ignore_ascii_case(sha256) => different += 1,
            None => unfingerprinted += 1,
            Some(_) => {}
        }
    }
    (different, unfingerprinted)
}

/// Whether a recorded change was made for this game: by its serial or game ID,
/// or, for a game the catalogue verified without one, for exactly its file.
fn receipt_is_for(receipt: &ModReceiptSummary, scope: &GameScope) -> bool {
    match scope {
        GameScope::Identified(identity) => {
            receipt.verified_identity.as_deref() == Some(identity.as_str())
        }
        // The same content is the same game, wherever the file is now. A path
        // alone never is.
        GameScope::VerifiedFile { sha256, .. } => receipt
            .base_sha256
            .as_deref()
            .is_some_and(|made_for| made_for.eq_ignore_ascii_case(sha256)),
        GameScope::NoGame
        | GameScope::IdentityUnavailable
        | GameScope::FileHashNeeded { .. }
        | GameScope::InsideArchive { .. }
        | GameScope::FileUnavailable { .. } => false,
    }
}

/// What can be added to the game: a patched copy of a disc, packages found
/// for it, a local package, and patches combined. Each previews first.
fn available(
    ui: &mut egui::Ui,
    state: &mut ModsPageState,
    selected_game: Option<&crate::gui_v2::library::Game>,
) -> Option<Route> {
    let mut destination = None;
    patch_disc(ui, selected_game);
    super::mod_discovery::show(ui, &mut state.discovery, discovery_identity(selected_game));
    add_package(ui, &mut state.local, selected_game);
    // The cards above and below refuse a game that is not verified; the way
    // to verify it is offered right here, not on another page to be found.
    if let Some(game) = selected_game
        && needs_identity_check(game)
        && ui.button("Check this game now").clicked()
    {
        destination = Some(Route::ReviewIdentity(game.archive.id));
    }
    if let Some(emulator) = state.local.take_open_setup() {
        super::setup_target::request(ui.ctx(), emulator);
        destination = Some(Route::Section(Section::Emulators));
    }
    super::patch_composition::show(ui, &mut state.patch_composition, selected_game);
    destination
}

/// A game the patch cards will refuse: no identity report, or no saved
/// exact catalogue match.
fn needs_identity_check(game: &crate::gui_v2::library::Game) -> bool {
    game.archive.identity_report.is_none() || game.dat_exact.is_none()
}

/// RPCS3's own patches are the ones that can be switched here.
fn is_ps3(game: &crate::gui_v2::library::Game) -> bool {
    archivefs_core::canonical_platform_for_alias(&game.platform) == Some("PS3")
}

/// Whether two recorded changes to this game write the same place.
fn has_conflicts(history: Option<&ModHistory>, scope: &GameScope) -> bool {
    history.is_some_and(|history| {
        for_scope(history, scope)
            .iter()
            .any(|receipt| !receipt.conflicts.is_empty())
    })
}

fn installed(ui: &mut egui::Ui, history: Option<&ModHistory>, scope: &GameScope) {
    ui.heading("Installed mods");
    ui.label("What EmuWiz installed for this game. A record here does not prove that the emulator uses it.");
    let Some(history) = history else {
        ui.label("Installed mod history is not available yet.");
        return;
    };
    let receipts = for_scope(history, scope);
    if receipts.is_empty() {
        ui.label(empty_reason(scope));
        ui.label("Mods installed outside EmuWiz may not be recorded here.");
        ui.label("What you can add is listed below.");
        return;
    }
    for receipt in receipts {
        ui.push_id(&receipt.transaction_id, |ui| {
            receipt_card(ui, receipt);
        });
    }
}

fn receipt_card(ui: &mut egui::Ui, receipt: &ModReceiptSummary) {
    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.strong(receipt.kind.label());
            widgets::status_badge(
                ui,
                receipt.rollback.label(),
                if matches!(
                    receipt.rollback,
                    archivefs_core::mod_history::ModRollbackStatus::ReadyToUndo
                ) {
                    widgets::StatusTone::Success
                } else {
                    widgets::StatusTone::Info
                },
            );
        });
        ui.label(format!(
            "{} · {} changed · {}",
            receipt.platform.as_deref().unwrap_or("Unknown system"),
            receipt.changed_files(),
            receipt.rollback.label()
        ));
        if let Some(source) = &receipt.source_package {
            ui.label(format!("Source: {source}"));
        }
        if !receipt.conflicts.is_empty() || !receipt.conflict_kinds.is_empty() {
            ui.colored_label(
                egui::Color32::YELLOW,
                "Two recorded changes may affect the same files. Review Conflicts and History before applying another package.",
            );
        }
        ui.label("This record shows what changed and whether you can undo it.");
        ui.collapsing("Details", |ui| {
            ui.label(format!("Transaction: {}", receipt.transaction_id));
            if let Some(identity) = &receipt.verified_identity {
                ui.label(format!("Verified game identity: {identity}"));
            }
            ui.label(format!("Files created: {}", receipt.files_created));
            ui.label(format!("Files replaced: {}", receipt.files_replaced));
            ui.label(format!("Files unchanged: {}", receipt.files_unchanged));
            ui.label(format!("Rollback: {}", receipt.rollback.label()));
            if let Some(reason) = match &receipt.rollback {
                archivefs_core::mod_history::ModRollbackStatus::CannotSafelyUndo { reason }
                | archivefs_core::mod_history::ModRollbackStatus::NeedsReview { reason } => {
                    Some(reason)
                }
                _ => None,
            } {
                ui.label(reason);
            }
            for path in receipt.affected_destinations.iter().take(20) {
                ui.monospace(path);
            }
        });
    });
}

/// "Patch this disc", for a game whose stored form can be patched. It needs no
/// verified identity: Core checks the patch against the disc itself.
fn patch_disc(ui: &mut egui::Ui, game: Option<&crate::gui_v2::library::Game>) {
    let Some(game) = game else { return };
    let source = &game.archive.absolute_path;
    let saturn = super::saturn_manifest::applies(game);
    if saturn && super::optical_patch_apply::saturn_applies(source) {
        widgets::card(ui, |ui| {
            ui.heading("Patch this game");
            super::optical_patch_apply::show_saturn(ui, source);
        });
    } else if saturn {
        widgets::card(ui, |ui| {
            ui.heading("Patch this game");
            ui.label("EmuWiz can patch a Saturn game stored as a CUE sheet with its track files, or as a ZIP holding them. This one is stored in another form, so it cannot be patched here yet. Nothing was changed.");
        });
    } else if super::optical_patch_apply::gdi_applies(source) {
        widgets::card(ui, |ui| {
            ui.heading("Patch this game");
            super::optical_patch_apply::show_gdi(ui, source);
        });
    }
}

fn add_package(
    ui: &mut egui::Ui,
    state: &mut LocalModPackagePageState,
    game: Option<&crate::gui_v2::library::Game>,
) {
    let Some(game) = game else {
        widgets::card(ui, |ui| {
            ui.heading("Select a game first");
            ui.label("Open a game from Games, then choose Mods & Patches to inspect a compatible package.");
            ui.label("Browsing is safe: no original files are changed by opening this page.");
        });
        return;
    };
    let Some(identity) = game.archive.identity_report.as_ref() else {
        widgets::card(ui, |ui| {
            ui.heading("This game needs a verified identity");
            ui.label("EmuWiz will not guess which game a mod belongs to. Verify the game before installing a package.");
        });
        return;
    };
    widgets::card(ui, |ui| {
        ui.heading("Inspect a mod package");
        ui.label(format!("Game: {} · {}", game.title, game.system_name()));
        ui.label("Choose a local package or folder. Inspection is read-only and shows every file, conflict and compatibility decision before apply.");
    });
    show_local_mod_package_panel_with_catalogue(
        ui,
        state,
        Path::new(&game.archive.absolute_path),
        Some(identity),
        &[],
    );
}

fn stack(ui: &mut egui::Ui, history: Option<&ModHistory>, scope: &GameScope) {
    ui.heading("Recorded changes");
    ui.label("These are installation and undo records, not a live list of enabled mods or emulator load order. Already-undone changes remain visible in history.");
    ui.label("Changing the order of these records would not change emulator precedence. Load-order editing is unavailable for these adapters.");
    let Some(history) = history else { return };
    let receipts = for_scope(history, scope);
    if receipts.is_empty() {
        ui.label(empty_reason(scope));
    }
    for (index, receipt) in receipts.into_iter().enumerate() {
        ui.label(format!(
            "{}. {} — {}",
            index + 1,
            receipt.kind.label(),
            receipt.rollback.label()
        ));
    }
}

fn conflicts(ui: &mut egui::Ui, history: Option<&ModHistory>, scope: &GameScope) {
    ui.heading("Conflicts");
    let Some(history) = history else { return };
    let mut found = false;
    for receipt in for_scope(history, scope) {
        for conflict in &receipt.conflicts {
            found = true;
            ui.label("Two recorded changes affect the same destination. Review their history before replacing either file.");
            widgets::technical_details(
                ui,
                (
                    &receipt.transaction_id,
                    &conflict.transaction_id,
                    &conflict.destination,
                ),
                |ui| {
                    ui.label(format!(
                        "{} and {}",
                        receipt.transaction_id, conflict.transaction_id
                    ));
                    ui.monospace(&conflict.destination);
                },
            );
        }
        for kind in &receipt.conflict_kinds {
            found = true;
            ui.label(format!("Potential mod conflict: {kind}"));
        }
    }
    if !found {
        ui.label("No conflicts were found in the available mod records.");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_empty_list_says_why_without_blaming_the_game_when_it_cannot_be_matched() {
        assert!(empty_reason(&GameScope::NoGame).contains("kept yet"));
        assert!(
            empty_reason(&GameScope::IdentityUnavailable).starts_with("No matching installation")
        );
        let matched = GameScope::VerifiedFile {
            sha256: "00".repeat(32),
            path: "game.bin".into(),
        };
        assert!(empty_reason(&matched).contains("for this game"));
    }

    use super::*;
    use eframe::egui;

    #[test]
    fn a_ps2_game_is_offered_the_finder_without_a_retroarch_core() {
        let now = Instant::now();
        let mut state = ModsPageState {
            tab: Tab::Cheats,
            ..Default::default()
        };
        assert!(state.finder_offer_needed(7, now));
        assert!(state.offer_finder_on_standalone(7, "Sony PlayStation 2", now));
        assert!(state.finder_offered(Some(7)));
        assert!(!state.finder_offer_needed(7, now));
        // So is an original Xbox game (xemu); an Xbox 360 game is not.
        assert!(state.offer_finder_on_standalone(9, "Xbox", now));
        assert!(state.finder_offered(Some(9)));
        assert!(!state.offer_finder_on_standalone(10, "Xbox360", now));
        assert!(!state.finder_offered(Some(10)));
        // Any other machine still waits for the RetroArch check.
        assert!(!state.offer_finder_on_standalone(8, "Game Boy", now));
        assert!(!state.finder_offered(Some(8)));
        assert!(state.finder_offer_needed(8, now));
    }

    #[test]
    fn verified_game_seeds_cheatbase_without_inventing_region() {
        let fixture = crate::gui_v2::verified_game_fixture::VerifiedGame::new();
        let game = fixture.game().expect("verified game");
        let seed = cheatbase_seed(Some(&game)).expect("verified seed");
        assert_eq!(seed.title, game.title);
        assert_eq!(seed.platform, game.archive.platform);
        assert_eq!(seed.region, None);

        let mut stale = game;
        stale.inspection_incomplete = true;
        assert!(cheatbase_seed(Some(&stale)).is_none());
        stale.inspection_incomplete = false;
        stale.identified = false;
        stale.dat_exact = None;
        assert!(cheatbase_seed(Some(&stale)).is_none());
    }

    #[test]
    fn history_refresh_is_single_flight_and_failure_retains_previous_evidence() {
        let (sender, receiver) = mpsc::channel();
        let previous = ModHistory {
            complete: true,
            ..Default::default()
        };
        let mut state = ModsPageState {
            history: Some(previous.clone()),
            history_loaded: true,
            history_worker: Some(receiver),
            ..Default::default()
        };
        state.refresh_history(&egui::Context::default());
        assert!(!state.poll());
        sender.send(Err("synthetic read failure".into())).unwrap();
        assert!(state.poll());
        assert_eq!(state.history, Some(previous));
        assert_eq!(
            state.history_error.as_deref(),
            Some("synthetic read failure")
        );
        assert!(state.history_worker.is_none());
    }

    #[test]
    fn disconnected_history_worker_becomes_a_retryable_error() {
        let (sender, receiver) = mpsc::channel();
        let mut state = ModsPageState {
            history_worker: Some(receiver),
            ..Default::default()
        };
        drop(sender);
        assert!(state.poll());
        assert!(state.history_error.is_some());
        assert!(state.history_worker.is_none());
    }

    #[test]
    fn workshop_choices_fit_narrow_and_desktop_content_widths() {
        for width in [380.0, 700.0, 1280.0] {
            let context = egui::Context::default();
            let mut tab = Tab::Installed;
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 800.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let right = ui.max_rect().right();
                        workshop_lanes(ui, &mut tab);
                        assert!(
                            ui.min_rect().right() <= right + 1.0,
                            "choices overflow at {width}: {:?} exceeds {right}",
                            ui.min_rect()
                        );
                    });
                },
            );
            assert_eq!(tab, Tab::Installed);
        }
    }

    #[test]
    fn native_mod_page_explains_tabs_without_a_game() {
        let context = egui::Context::default();
        let mut state = ModsPageState::default();
        let mut activity = Activity::default();
        let mut workflows = NativeWorkflows::new(context.clone());
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = show_mods_page(ui, &mut state, None, &mut workflows, &mut activity);
            });
        });
        assert_eq!(state.tab, Tab::Installed);
    }

    #[test]
    fn texture_packs_tab_is_listed_and_needs_a_game_first() {
        let context = egui::Context::default();
        let mut state = ModsPageState {
            history_loaded: true,
            ..Default::default()
        };
        state.select_texture_packs();
        let mut workflows = NativeWorkflows::new(context.clone());
        let output = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_mods_page(
                    ui,
                    &mut state,
                    None,
                    &mut workflows,
                    &mut Activity::default(),
                );
            });
        });
        let text = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Texture packs"), "{text}");
        assert!(
            text.contains("Choose a game before looking at texture packs"),
            "{text}"
        );
        assert!(workflows.app.cheat_workflow.is_none());
    }

    #[test]
    fn activation_tab_requires_a_game_and_does_not_open_a_write_workflow() {
        let context = egui::Context::default();
        let mut state = ModsPageState {
            tab: Tab::Activation,
            history_loaded: true,
            ..Default::default()
        };
        let mut activity = Activity::default();
        let mut workflows = NativeWorkflows::new(context.clone());
        assert!(workflows.app.cheat_workflow.is_none());
        let output = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert_eq!(
                    show_mods_page(ui, &mut state, None, &mut workflows, &mut activity),
                    None
                );
            });
        });
        let text = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Enable / disable supported runtime patches"));
        assert!(text.contains("Choose a game before inspecting"));
        assert!(workflows.app.cheat_workflow.is_none());
        assert!(state.history_worker.is_none());
    }

    fn receipt(
        id: &str,
        identity: &str,
        rollback: archivefs_core::mod_history::ModRollbackStatus,
        conflicted: bool,
    ) -> ModReceiptSummary {
        let mut r: ModReceiptSummary = serde_json::from_value(serde_json::json!({
            "schema_version": 1, "transaction_id": id, "kind": "local_package",
            "platform": null, "emulator": null, "game_title": null,
            "verified_identity": identity, "source_package": null, "source_fingerprint": null,
            "installed_at_unix": 0, "files_created": 0, "files_replaced": 0, "files_unchanged": 0,
            "destination_root": null, "journal_path": null, "backup_root": null,
            "rollback": "ReadyToUndo", "conflicts": [], "notes": []
        }))
        .expect("receipt fixture");
        r.rollback = rollback;
        if conflicted {
            r.conflict_kinds = vec!["same destination".into()];
        }
        r
    }

    fn scope() -> GameScope {
        GameScope::Identified("game-a".into())
    }

    #[test]
    fn glance_never_turns_unknown_into_zero() {
        let empty = ModHistory {
            complete: true,
            ..Default::default()
        };
        assert_eq!(
            glance(Some(&empty), &GameScope::NoGame, false, false),
            Glance::NeedGame
        );
        assert_eq!(
            glance(Some(&empty), &GameScope::IdentityUnavailable, false, false),
            Glance::NeedIdentity
        );
        assert_eq!(glance(None, &scope(), true, false), Glance::Loading);
        assert_eq!(glance(None, &scope(), false, true), Glance::Unavailable);
        assert!(matches!(
            glance(Some(&empty), &scope(), false, false),
            Glance::Counts {
                recorded: 0,
                caveat: None,
                ..
            }
        ));
    }

    #[test]
    fn glance_counts_only_the_selected_games_recorded_evidence() {
        use archivefs_core::mod_history::ModRollbackStatus as R;
        let history = ModHistory {
            complete: true,
            receipts: vec![
                receipt("1", "game-a", R::ReadyToUndo, false),
                receipt("2", "game-a", R::AlreadyUndone, true),
                receipt("3", "game-a", R::NeedsReview { reason: "x".into() }, false),
                receipt("4", "game-b", R::ReadyToUndo, true),
            ],
            problems: vec![],
        };
        assert_eq!(
            glance(Some(&history), &scope(), false, false),
            Glance::Counts {
                recorded: 3,
                undo_candidates: 1,
                with_conflicts: 1,
                caveat: None
            }
        );
    }

    #[test]
    fn a_catalogue_verified_game_counts_the_changes_made_for_its_own_file() {
        use archivefs_core::mod_history::ModRollbackStatus as R;
        let hash = |c: char| c.to_string().repeat(64);
        // Made for this file where it is now, with no hash recorded.
        let mut by_path = receipt("1", "hackhash:x:y", R::ReadyToUndo, false);
        by_path.selected_archive = Some("/roms/Game.sfc".into());
        // Made for the same content when the file lived elsewhere.
        let mut moved = receipt("4", "hackhash:x:y", R::ReadyToUndo, false);
        moved.selected_archive = Some("/old/Game (USA).sfc".into());
        moved.base_sha256 = Some(hash('a').to_uppercase());
        // Made for another region's file at the same path: other content.
        let mut other_region = receipt("2", "hackhash:x:y", R::ReadyToUndo, false);
        other_region.selected_archive = Some("/roms/Game.sfc".into());
        other_region.base_sha256 = Some(hash('b'));
        let mut other_file = receipt("5", "hackhash:x:y", R::ReadyToUndo, false);
        other_file.selected_archive = Some("/roms/Other.sfc".into());
        let older = receipt("3", "hackhash:x:y", R::ReadyToUndo, false);
        let history = ModHistory {
            complete: true,
            receipts: vec![by_path, moved, other_region, other_file, older],
            problems: vec![],
        };
        let scope = GameScope::VerifiedFile {
            path: "/roms/Game.sfc".into(),
            sha256: hash('a'),
        };
        // Only the change made for this content: not the one with no hash
        // that merely sits at this path, nor the other region's at the same path.
        assert_eq!(
            glance(Some(&history), &scope, false, false),
            Glance::Counts {
                recorded: 1,
                undo_candidates: 1,
                with_conflicts: 0,
                caveat: None
            }
        );
        // The other region's change is reported as such, never attached.
        // The unhashed older change at this path is reported too, never attached.
        assert_eq!(changes_not_attached_here(&history, &scope), (1, 1));
        // Until the file is hashed, or if it cannot be, nothing is counted.
        let waiting = GameScope::FileHashNeeded {
            path: "/roms/Game.sfc".into(),
        };
        assert_eq!(
            glance(Some(&history), &waiting, false, false),
            Glance::CheckingFile
        );
        assert!(for_scope(&history, &waiting).is_empty());
        let inside = GameScope::InsideArchive {
            path: "/roms/Game.zip".into(),
        };
        assert_eq!(
            glance(Some(&history), &inside, false, false),
            Glance::InsideArchive
        );
        assert!(is_container("/roms/Game.ZIP") && !is_container("/roms/Game.sfc"));
        // A game with a game ID is never matched by file alone.
        assert_eq!(
            glance(
                Some(&history),
                &GameScope::Identified("hackhash:x:y".into()),
                false,
                false
            ),
            Glance::Counts {
                recorded: 5,
                undo_candidates: 5,
                with_conflicts: 0,
                caveat: None
            }
        );
    }

    #[test]
    fn only_the_selected_file_is_hashed_and_only_if_it_is_the_one_the_library_read() {
        let dir = std::env::temp_dir().join(format!("emuwiz-mods-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("g.sfc");
        std::fs::write(&file, b"abc").unwrap();
        let modified = std::fs::metadata(&file)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(
            hash_selected_file(&file, Some(3), Some(modified)).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // A file that is not the size the library recorded is another file.
        assert!(hash_selected_file(&file, Some(4), Some(modified)).is_err());
        assert!(hash_selected_file(&dir.join("gone.sfc"), None, None).is_err());
        assert!(hash_selected_file(&dir, None, None).is_err());
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn glance_flags_incomplete_and_stale_history() {
        let incomplete = ModHistory {
            complete: false,
            ..Default::default()
        };
        assert!(matches!(
            glance(Some(&incomplete), &scope(), false, false),
            Glance::Counts {
                caveat: Some(GlanceCaveat::Incomplete),
                ..
            }
        ));
        let complete = ModHistory {
            complete: true,
            ..Default::default()
        };
        for (loading, failed) in [(true, false), (false, true)] {
            assert!(matches!(
                glance(Some(&complete), &scope(), loading, failed),
                Glance::Counts {
                    caveat: Some(GlanceCaveat::MayBeStale),
                    ..
                }
            ));
        }
    }

    #[test]
    fn glance_card_fits_1024x600_at_160_percent_and_labels_the_tab() {
        // 1024x600 at 160% scaling is a 640x375 logical viewport.
        let history = ModHistory {
            complete: false,
            ..Default::default()
        };
        for g in [
            glance(Some(&history), &scope(), false, false),
            Glance::NeedIdentity,
            Glance::Loading,
        ] {
            let context = egui::Context::default();
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 375.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    ctx.set_pixels_per_point(1.6);
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let right = ui.max_rect().right();
                        glance_card(ui, &g);
                        assert!(ui.min_rect().right() <= right + 1.0, "{g:?} overflows");
                    });
                },
            );
        }
        let source = include_str!("mods.rs");
        assert!(source.contains("(Tab::Stack, \"Recorded changes\")"));
        assert!(!source.contains(&format!("(Tab::Stack, \"{} {}\")", "Active", "stack")));
    }
}
