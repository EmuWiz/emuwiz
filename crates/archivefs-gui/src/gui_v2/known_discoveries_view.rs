//! The Cheats Centre's "Known discoveries" section: a private, read-only list
//! of discoveries published by others that nobody here has tested. Shown and
//! searched only: nothing in it is turned on, installed or written anywhere.
//! The list is the person's own file (auto-read from `known-discoveries/
//! index.json` in the EmuWiz data folder, or chosen by hand for the session).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::patch_manager::{
    EXPLORE_MAME, KnownDiscoveries, KnownDiscovery, KnownExploration, KnownFit, KnownGame,
    KnownGap, KnownLoading, KnownProof, KnownRefreshReport, KnownTier, MuseumKind,
    PREVIOUS_LIST_NAME, load_known_discoveries, refresh_known_discoveries, undo_refresh,
};
use eframe::egui;

use super::library::Game;
use super::museum_copies::{
    Copies, Offer, Reach, Standing, checked_thing, confirmed, exhibit_explorable, explorable, reach,
};
use super::museum_explore::Explore;

mod apply_code;
mod gallery;
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

mod restoration;
mod working_notes;

/// The most rows listed for one game or one search.
const MAX_ROWS: usize = 30;

type Loaded = Result<Arc<KnownDiscoveries>, String>;

enum Load {
    NotAsked,
    Loading(Receiver<Option<(PathBuf, Loaded)>>),
    Ready(Arc<KnownDiscoveries>),
    Failed(String),
    /// Nothing was found in the data folder; waiting for a chosen file.
    Absent,
}

pub(super) struct KnownView {
    load: Load,
    query: String,
    /// Search results, recomputed only when the query or the list changes.
    found: Vec<KnownDiscovery>,
    found_for: Option<Searched>,
    /// Only verified or only experimental entries are searched.
    proof: Option<KnownProof>,
    /// The verified cheats for the player's own games are listed.
    mine_shown: bool,
    /// Those cheats, for the list and the library look they were counted from.
    mine: Option<((usize, usize), Mine)>,
    /// One exact system being browsed (`None` = every system).
    system: Option<String>,
    /// Playable discoveries shown first when nothing is searched.
    featured: Option<Vec<KnownDiscovery>>,
    refresh: Refresh,
    /// The Museum group being browsed; `None` shows nothing until a search.
    kind: Option<MuseumKind>,
    /// Entries for the picked game, recomputed only when the game changes.
    for_game: Vec<(KnownDiscovery, KnownFit, Option<KnownGap>)>,
    /// What was known about the game then: an identification made since
    /// matches again.
    for_game_key: Option<KnownGame>,
    /// How many entries matched, also those not listed.
    for_game_total: usize,
    pub(super) in_library: super::museum_library::InLibrary,
    /// The game whose exhibits the Museum page shows first.
    museum_game: Option<Box<Game>>,
    /// Whether the installed public cheat list has codes for the shown game.
    leads: super::untested_leads_view::UntestedLeads,
    /// Set while the Museum page draws one game, so the leads card shows there only.
    leads_here: bool,
    /// Where the loaded list lives; its `evidence` folder holds screenshots.
    list_folder: Option<PathBuf>,
    thumbs: Thumbs,
    explore: Explore,
    pub(super) code: apply_code::CodeApply,
    gallery: gallery::Gallery,
    /// The width the Museum page had before it drew anything, so a widget that
    /// runs past the edge cannot make later cards and tiles wider than the
    /// window. 0 until the page has measured it.
    pub(super) measured_width: f32,
}

impl Default for KnownView {
    fn default() -> Self {
        Self {
            load: Load::NotAsked,
            query: String::new(),
            found: Vec::new(),
            found_for: None,
            proof: None,
            mine_shown: false,
            mine: None,
            system: None,
            featured: None,
            refresh: Refresh::default(),
            kind: None,
            for_game: Vec::new(),
            for_game_key: None,
            for_game_total: 0,
            in_library: Default::default(),
            museum_game: None,
            leads: Default::default(),
            leads_here: false,
            list_folder: None,
            thumbs: Thumbs::default(),
            explore: Explore::default(),
            code: Default::default(),
            gallery: gallery::Gallery::default(),
            measured_width: 0.0,
        }
    }
}

impl std::fmt::Debug for KnownView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("KnownView")
    }
}

fn start_load(ctx: &egui::Context, chosen: Option<PathBuf>) -> Load {
    let (sender, receiver) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let path = chosen.or_else(|| {
            archivefs_core::app_dirs::data_path("known-discoveries")
                .ok()
                .map(|folder| folder.join("index.json"))
                .filter(|path| std::fs::symlink_metadata(path).is_ok())
        });
        let answer = path.map(|path| {
            let loaded = load_known_discoveries(&path)
                .map(Arc::new)
                .map_err(|error| error.to_string());
            (path, loaded)
        });
        let _ = sender.send(answer);
        ctx.request_repaint();
    });
    Load::Loading(receiver)
}

/// The list ROSETTA keeps ready for a refresh.
fn refresh_source() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    Some(home.join("rosetta-collection/discoveries/export/known-discoveries-index.json"))
}

fn list_path() -> Option<PathBuf> {
    archivefs_core::app_dirs::data_path("known-discoveries")
        .ok()
        .map(|folder| folder.join("index.json"))
}

/// A refresh or an Undo in progress, and what the last one did.
#[derive(Default)]
struct Refresh {
    running: Option<Receiver<Result<Option<KnownRefreshReport>, String>>>,
    note: String,
    failed: bool,
    undo_ready: bool,
    /// Where EmuWiz looked, for Technical details; never in the main line.
    place: String,
}

/// Marks the refresh result "there is no list to read yet", which is not a
/// failure: the rest of the text is where EmuWiz looked.
const NO_LIST_YET_MARK: &str = "\u{1}no-list-yet:";

/// The calm line for a refresh with no list to read.
const NO_LIST_YET: &str = "There is no new list to read yet, so nothing was changed. \
     When one is available, press Refresh discoveries again.";

fn count_line(total: usize, counts: [usize; 4]) -> String {
    let groups: Vec<String> = MuseumKind::ALL
        .into_iter()
        .zip(counts)
        .map(|(kind, n)| format!("{} {n}", kind.label().to_lowercase()))
        .collect();
    format!("{total} entries ({})", groups.join(", "))
}

impl KnownView {
    /// Refresh from ROSETTA's list, or undo the last refresh, on a worker.
    fn start_refresh(&mut self, ctx: &egui::Context, undo: bool) {
        let (sender, receiver) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let answer = (|| {
                let dest = list_path().ok_or("the EmuWiz data folder is not available")?;
                if undo {
                    undo_refresh(&dest).map_err(|e| e.to_string())?;
                    return Ok(None);
                }
                let source = refresh_source().ok_or("no home folder")?;
                if std::fs::symlink_metadata(&source).is_err() {
                    return Err(format!("{NO_LIST_YET_MARK}{}", source.display()));
                }
                refresh_known_discoveries(&source, &dest)
                    .map(Some)
                    .map_err(|e| e.to_string())
            })();
            let _ = sender.send(answer);
            ctx.request_repaint();
        });
        self.refresh.running = Some(receiver);
        self.refresh.note.clear();
        self.refresh.place.clear();
    }

    fn poll_refresh(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.refresh.running else {
            return;
        };
        match receiver.try_recv() {
            Ok(Ok(report)) => {
                self.refresh.failed = false;
                match report {
                    Some(r) => {
                        let before = r.before.map(|(n, c)| count_line(n, c)).unwrap_or_else(|| {
                            if r.previous_kept {
                                "a list this version could not read".to_string()
                            } else {
                                "no list".to_string()
                            }
                        });
                        self.refresh.note = format!(
                            "Refreshed: {before} to {}. {}",
                            count_line(r.after.0, r.after.1),
                            if r.previous_kept {
                                "The old list is kept; you can undo this."
                            } else {
                                "There was no earlier list to keep."
                            }
                        );
                        self.refresh.undo_ready = r.previous_kept;
                    }
                    None => {
                        self.refresh.note = "Undone: your previous list is back.".to_string();
                        self.refresh.undo_ready = false;
                    }
                }
                self.refresh.running = None;
                self.load = start_load(ctx, None);
            }
            Ok(Err(message)) => {
                if let Some(place) = message.strip_prefix(NO_LIST_YET_MARK) {
                    self.refresh.failed = false;
                    self.refresh.note = NO_LIST_YET.to_string();
                    self.refresh.place = place.to_string();
                } else {
                    self.refresh.failed = true;
                    self.refresh.note = format!("Nothing was changed: {message}");
                    self.refresh.place.clear();
                }
                self.refresh.running = None;
            }
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100))
            }
            Err(TryRecvError::Disconnected) => {
                self.refresh.failed = true;
                self.refresh.note = "Nothing was changed: the refresh was interrupted.".to_string();
                self.refresh.running = None;
            }
        }
    }

    /// The Refresh button, its result and Undo. Only a click starts a refresh.
    fn refresh_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let idle = self.refresh.running.is_none();
            if ui
                .add_enabled(
                    idle,
                    egui::Button::new(egui::RichText::new("Refresh discoveries").size(kit::BODY)),
                )
                .on_hover_text(
                    "Reads ROSETTA's latest list, checks it, then replaces yours. \
                     Your current list is kept so you can undo.",
                )
                .clicked()
            {
                self.start_refresh(ui.ctx(), false);
            }
            if self.refresh.undo_ready
                && ui
                    .add_enabled(
                        idle,
                        egui::Button::new(egui::RichText::new("Undo refresh").size(kit::BODY)),
                    )
                    .on_hover_text(format!("Puts back {PREVIOUS_LIST_NAME}"))
                    .clicked()
            {
                self.start_refresh(ui.ctx(), true);
            }
            if !idle {
                ui.label(egui::RichText::new("Checking the new list…").size(kit::SMALL));
            }
        });
        if !self.refresh.note.is_empty() {
            let colour = if self.refresh.failed {
                ui.visuals().error_fg_color
            } else {
                blue::SECONDARY_TEXT
            };
            ui.label(
                egui::RichText::new(&self.refresh.note)
                    .size(kit::SMALL)
                    .color(colour),
            );
            if !self.refresh.place.is_empty() {
                let place = self.refresh.place.clone();
                crate::ui::components::technical_details(ui, "museum_refresh_place", |ui| {
                    ui.label(format!("EmuWiz looked for the list at {place}"));
                });
            }
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if matches!(self.load, Load::NotAsked) {
            self.load = start_load(ctx, None);
        }
        let Load::Loading(receiver) = &self.load else {
            return;
        };
        match receiver.try_recv() {
            Ok(Some((path, Ok(list)))) => {
                self.list_folder = path.parent().map(Path::to_path_buf);
                self.thumbs = Thumbs::default();
                self.load = Load::Ready(list);
                self.found_for = None;
                self.featured = None;
                self.system = None;
                self.for_game_key = None;
                self.gallery = gallery::Gallery::default();
            }
            Ok(Some((_, Err(message)))) => self.load = Load::Failed(message),
            Ok(None) => self.load = Load::Absent,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100))
            }
            Err(TryRecvError::Disconnected) => {
                self.load = Load::Failed("reading was interrupted".to_string())
            }
        }
    }

    /// The list, once it has been read.
    pub(super) fn list(&self) -> Option<&Arc<KnownDiscoveries>> {
        match &self.load {
            Load::Ready(list) => Some(list),
            _ => None,
        }
    }

    /// Fills `for_game` with the list's entries for `game`, once for what is
    /// known about it. A few table lookups: nothing is read or hashed.
    fn match_game(&mut self, list: &KnownDiscoveries, game: &Game) {
        let key = super::museum_library::known_game(game);
        if self.for_game_key.as_ref() == Some(&key) {
            return;
        }
        let found = list.for_game(&key);
        self.for_game_total = found.len();
        self.for_game = found
            .into_iter()
            .take(MAX_ROWS)
            .map(|found| (found.entry.clone(), found.fit(), found.gap))
            .collect();
        self.for_game_key = Some(key);
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, game: Option<&Game>) {
        self.show_with(ui, game, true);
    }

    /// The Museum page: its own header already names the page, so the
    /// repeated heading and blurb are left out and the list starts higher.
    /// One chosen game's exhibits come first; otherwise the rooms, with the
    /// whole list one tab away.
    /// Starts reading the list if nobody has yet, for pages that summarise it without showing the Museum.
    pub(super) fn ensure_loaded(&mut self, ctx: &egui::Context) {
        self.poll(ctx);
    }

    pub(super) fn show_in_museum(
        &mut self,
        ui: &mut egui::Ui,
        artwork: Option<&mut super::artwork::Artwork>,
    ) {
        self.poll(ui.ctx());
        self.explore.poll(ui.ctx());
        self.code.poll();
        self.poll_refresh(ui.ctx());
        let Some(game) = self.museum_game.take() else {
            if !self.show_gallery(ui, artwork) {
                self.show_with(ui, None, false);
            }
            return;
        };
        let mut whole = false;
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!("Exhibits for {}", game.shown_title()))
                    .size(kit::H3)
                    .strong(),
            );
            if kit::primary_button(ui, "Play this game").clicked() {
                self.code.play_file(&game.archive.absolute_path);
            }
            whole = kit::secondary_button(ui, "Show the whole Museum").clicked();
        });
        self.code.say_gone(ui, &game.archive.absolute_path);
        self.leads_here = true;
        self.show_with(ui, Some(&game), false);
        self.leads_here = false;
        if !whole {
            self.museum_game = Some(game);
        }
    }

    fn show_with(&mut self, ui: &mut egui::Ui, game: Option<&Game>, heading: bool) {
        self.poll(ui.ctx());
        self.explore.poll(ui.ctx());
        self.code.poll();
        self.poll_refresh(ui.ctx());
        if heading {
            kit::section_title(ui, "Known discoveries");
        }
        if heading {
            ui.label(
            egui::RichText::new(
                "Hidden developer features, menus, passwords and codes. Each entry says how far it is \
                 established: Verified (tested), Research finding, Unresolved lead, or Known, not \
                 tested. Nothing in your emulators is changed until you agree to it, and EmuWiz shows \
                 you the change first. Back up your saves before you try one in your own game.",
            )
            .size(kit::BODY)
            .color(blue::SECONDARY_TEXT),
        );
        }
        ui.add_space(6.0);
        let mut choose = false;
        // With nothing loaded yet the explanation comes first and the Refresh
        // button sits under it; otherwise the button leads.
        if !matches!(self.load, Load::Absent) {
            self.refresh_controls(ui);
            ui.add_space(4.0);
        }
        match &self.load {
            Load::NotAsked | Load::Loading(_) => {
                ui.label(egui::RichText::new("Reading your discoveries list…").size(kit::BODY));
            }
            Load::Absent => {
                ui.label(
                    egui::RichText::new(
                        "The Museum is empty for now. Press Refresh discoveries to fill it with \
                         hidden menus, level selects, unused content and other gaming secrets. \
                         Your games and saves are never changed.",
                    )
                    .size(kit::BODY),
                );
                self.refresh_controls(ui);
                crate::ui::components::technical_details(ui, "discoveries_list_place", |ui| {
                    ui.label(
                        "Already have a list file? Choose it below, or save it as \
                         known-discoveries/index.json in the EmuWiz data folder.",
                    );
                    choose = kit::secondary_button(ui, "Choose discoveries file…").clicked();
                });
            }
            Load::Failed(message) => {
                ui.label(
                    egui::RichText::new(format!("That file could not be used: {message}"))
                        .size(kit::BODY)
                        .color(ui.visuals().error_fg_color),
                );
                choose = kit::secondary_button(ui, "Choose another file…").clicked();
            }
            Load::Ready(list) => {
                let list = list.clone();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new(format!("{} entries in your list", list.len()))
                            .size(kit::SMALL),
                    );
                    choose = kit::secondary_button(ui, "Choose another file…").clicked();
                });
                self.show_list(ui, &list, game);
            }
        }
        self.thumbs.show_enlarged(ui.ctx());
        if let Some(path) = crate::ui::picker::Dialog::new()
            .add_filter("Discoveries list", &["json"])
            .pick_file_if(ui.ctx(), choose)
        {
            self.load = start_load(ui.ctx(), Some(path));
        }
    }

    /// The verified exhibits for `game`, best fit first, from the same list
    /// and matching as the Museum page. Another version's exhibits are left
    /// out. Empty while the list is being read.
    pub(super) fn verified_for(
        &mut self,
        context: &egui::Context,
        game: &Game,
    ) -> Vec<(&KnownDiscovery, KnownFit)> {
        self.poll(context);
        let Load::Ready(list) = &self.load else {
            return Vec::new();
        };
        let list = list.clone();
        self.match_game(&list, game);
        self.for_game
            .iter()
            .filter(|(entry, fit, _)| {
                entry.tier() == Some(KnownTier::Verified) && *fit != KnownFit::Other
            })
            .map(|(entry, fit, _)| (entry, *fit))
            .collect()
    }

    pub(super) fn is_loaded(&self) -> bool {
        matches!(self.load, Load::Ready(_))
    }

    #[cfg(test)]
    pub(super) fn load_for_test(&mut self, list: &str) {
        self.load = Load::Ready(
            archivefs_core::patch_manager::parse_known_discoveries(list.as_bytes())
                .unwrap()
                .into(),
        );
    }

    pub(super) fn museum_game(&self) -> Option<i64> {
        self.museum_game.as_ref().map(|game| game.archive.id)
    }

    #[cfg(test)]
    pub(super) fn museum_facts(&self) -> Option<KnownGame> {
        (self.museum_game.as_deref()).map(super::museum_library::known_game)
    }

    /// Takes in what the library has learned about that game since.
    pub(super) fn update_museum_game(&mut self, library: &super::library::Library) {
        use super::museum_library::known_game;
        if let Some(shown) = &mut self.museum_game
            && let Some(now) = library.game(shown.archive.id)
            && (known_game(now) != known_game(shown)
                || now.archive.absolute_path != shown.archive.absolute_path)
        {
            **shown = now.clone();
        }
    }

    /// Opens the Museum page on this game's exhibits, or on all (`None`).
    /// Takes the game the Museum is open on, leaving the whole Museum.
    pub(super) fn take_museum_game(&mut self) -> Option<Box<Game>> {
        self.museum_game.take()
    }

    pub(super) fn set_museum_game(&mut self, game: Option<&Game>) {
        self.museum_game = game.map(|game| Box::new(game.clone()));
        self.leads.forget();
    }

    /// The game whose "Open in Cheats" was pressed on the Museum page, once.
    pub(super) fn take_open_cheats(
        &mut self,
    ) -> Option<(i64, super::untested_leads_view::Destination)> {
        self.leads.take_open_cheats()
    }

    fn show_list(&mut self, ui: &mut egui::Ui, list: &Arc<KnownDiscoveries>, game: Option<&Game>) {
        let copies = self.in_library.copies();
        if let Some(game) = game {
            self.match_game(list, game);
            kit::section_title(ui, "Known for this game");
            if self.for_game.is_empty() {
                ui.label(
                    egui::RichText::new(
                        "Nothing in your list matches this game's checksum, catalogue name, \
                         serial or title.",
                    )
                    .size(kit::BODY),
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Verified for your version means the game's complete checksum is the one \
                         the entry was made for. A possible match shares the title or serial only. \
                         Nothing is changed in your games or saves: an exhibit with an Explore \
                         button opens in a disposable session after checking your copy.",
                    )
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
                );
                let mut want = None;
                let mut env = RowEnv {
                    thumbs: &mut self.thumbs,
                    folder: self.list_folder.as_deref(),
                    explore: &mut self.explore,
                    copies: copies.as_deref(),
                    want: &mut want,
                    code: &mut self.code,
                    page_game: Some(&game.archive.absolute_path),
                };
                // Verified and experimental entries are never mixed; a
                // verified one made for another version is neither for this copy.
                for group in ForGame::ALL {
                    let rows: Vec<_> = (self.for_game.iter())
                        .filter(|(entry, fit, _)| ForGame::of(entry, *fit) == group)
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    let ready = rows
                        .iter()
                        .filter(|(entry, ..)| group.adds() && addable(entry))
                        .count();
                    ui.add_space(kit::GAP);
                    ui.label(
                        egui::RichText::new(group.heading(rows.len(), ready))
                            .size(kit::BODY)
                            .strong()
                            .color(blue::PRIMARY_TEXT),
                    );
                    ui.label(
                        egui::RichText::new(group.says())
                            .size(kit::SMALL)
                            .color(blue::SECONDARY_TEXT),
                    );
                    for (entry, fit, gap) in rows {
                        row(ui, entry, Some(*fit), gap.as_ref(), &mut env);
                    }
                }
                if self.for_game_total > self.for_game.len() {
                    ui.label(
                        egui::RichText::new(format!(
                            "The nearest {} of {} are shown. Search below for the rest.",
                            self.for_game.len(),
                            self.for_game_total
                        ))
                        .size(kit::SMALL),
                    );
                }
                let own = game.archive.absolute_path.as_path();
                self.code.name_copy(Some(own));
                if let Some((entry, _)) = want {
                    let rom = game.archive.absolute_path.clone();
                    self.explore
                        .start(ui.ctx(), &entry, rom, self.list_folder.clone());
                }
            }
        }
        if self.leads_here
            && let Some(game) = game
        {
            self.leads.show(ui, game);
        }
        kit::section_title(ui, "Search all discoveries");
        self.proof_summary(ui, list, copies.as_deref());
        if self.mine_shown
            && let Some((_, mine)) = &self.mine
        {
            let entries = mine.entries.clone();
            let mut want = None;
            let mut env = RowEnv {
                thumbs: &mut self.thumbs,
                folder: self.list_folder.as_deref(),
                explore: &mut self.explore,
                copies: copies.as_deref(),
                want: &mut want,
                code: &mut self.code,
                page_game: None,
            };
            for entry in &entries {
                row(ui, entry, None, None, &mut env);
            }
            self.start_wanted(ui.ctx(), want);
            ui.add_space(kit::GAP);
        }
        let counts = list.kind_counts();
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(self.kind.is_none(), "All").clicked() {
                self.kind = None;
            }
            for (kind, count) in MuseumKind::ALL.into_iter().zip(counts) {
                let label = format!("{} ({count})", kind.label());
                if ui
                    .selectable_label(self.kind == Some(kind), label)
                    .clicked()
                {
                    self.kind = Some(kind);
                }
            }
        });
        ui.label(
            egui::RichText::new(match self.kind {
                None => "Search, or pick a group to browse it.",
                Some(MuseumKind::Playable) => {
                    "Verified discoveries with a complete recipe, to open in a disposable session with Explore. A discovery can also be unsolved: it shows in both."
                }
                Some(MuseumKind::Documented) => {
                    "Findings and published codes to read; nobody here has made them playable."
                }
                Some(MuseumKind::Mystery) => {
                    "Unfinished discoveries and leads: what is known, what was tried and where to look next. Some are also playable."
                }
                Some(MuseumKind::Limited) => {
                    "Discoveries the emulator cannot show yet: Explore is not offered."
                }
            })
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
        let systems = list.systems();
        egui::ComboBox::from_id_salt("museum_system")
            .selected_text(match &self.system {
                None => "All systems".to_string(),
                Some(name) => name.clone(),
            })
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(self.system.is_none(), "All systems")
                    .clicked()
                {
                    self.system = None;
                }
                for (name, count) in &systems {
                    let chosen = self.system.as_deref() == Some(name.as_str());
                    if ui
                        .selectable_label(chosen, format!("{name} ({count})"))
                        .clicked()
                    {
                        self.system = Some(name.clone());
                    }
                }
            });
        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Game, system or kind (for example: ristar debug)…")
                .font(egui::FontId::proportional(kit::BODY))
                .desired_width(f32::INFINITY),
        );
        ui.add_space(kit::GAP);
        let query = self.query.trim().to_string();
        if query.is_empty() && self.kind.is_none() && self.system.is_none() && self.proof.is_none()
        {
            self.found.clear();
            self.found_for = None;
            let featured = self
                .featured
                .get_or_insert_with(|| list.featured(6).into_iter().cloned().collect())
                .clone();
            if !featured.is_empty() {
                kit::section_title(ui, "Featured: verified discoveries you can open");
                let mut want = None;
                let mut env = RowEnv {
                    thumbs: &mut self.thumbs,
                    folder: self.list_folder.as_deref(),
                    explore: &mut self.explore,
                    copies: copies.as_deref(),
                    want: &mut want,
                    code: &mut self.code,
                    page_game: None,
                };
                for entry in &featured {
                    row(ui, entry, None, None, &mut env);
                }
                self.start_wanted(ui.ctx(), want);
            }
            return;
        }
        let key = (query.clone(), self.kind, self.system.clone(), self.proof);
        if self.found_for.as_ref() != Some(&key) {
            self.found = list
                .browse_proved(
                    &query,
                    self.kind,
                    self.system.as_deref(),
                    self.proof,
                    MAX_ROWS,
                )
                .into_iter()
                .cloned()
                .collect();
            self.found_for = Some(key);
        }
        if self.found.is_empty() {
            ui.label(egui::RichText::new("No known discovery matches.").size(kit::BODY));
        }
        let mut want = None;
        let mut env = RowEnv {
            thumbs: &mut self.thumbs,
            folder: self.list_folder.as_deref(),
            explore: &mut self.explore,
            copies: copies.as_deref(),
            want: &mut want,
            code: &mut self.code,
            page_game: None,
        };
        for entry in &self.found {
            row(ui, entry, None, None, &mut env);
        }
        self.start_wanted(ui.ctx(), want);
    }

    /// How much of the whole list is verified, how many verified cheats can be
    /// added, and how many of those are for games the player has. Counted from
    /// the list and the library's saved records: nothing is read or hashed.
    fn proof_summary(
        &mut self,
        ui: &mut egui::Ui,
        list: &Arc<KnownDiscoveries>,
        copies: Option<&Copies>,
    ) {
        let (verified, experimental) = list.proof_counts();
        let about = (
            Arc::as_ptr(list) as usize,
            copies.map_or(0, |copies| std::ptr::from_ref(copies) as usize),
        );
        if self.mine.as_ref().map(|(was, _)| *was) != Some(about) {
            self.mine = Some((about, Mine::count(list, copies)));
        }
        let Some((_, mine)) = &self.mine else {
            return;
        };
        ui.label(
            egui::RichText::new(format!(
                "{verified} verified and {experimental} experimental (not verified) discoveries. \
                 {} of the verified ones have a cheat that EmuWiz can add to RetroArch for you.",
                mine.ready
            ))
            .size(kit::BODY),
        );
        match copies {
            None => {
                ui.label(
                    egui::RichText::new("Looking through your library for the games they fit…")
                        .size(kit::SMALL)
                        .color(blue::SECONDARY_TEXT),
                );
            }
            Some(_) => {
                ui.label(egui::RichText::new(mine.words()).size(kit::BODY));
                if !mine.entries.is_empty() {
                    let label = if self.mine_shown {
                        "Hide the cheats for my games"
                    } else {
                        "Show the cheats for my games"
                    };
                    if kit::secondary_button(ui, label).clicked() {
                        self.mine_shown = !self.mine_shown;
                    }
                    if self.mine_shown && mine.exact + mine.possible > mine.entries.len() {
                        ui.label(
                            egui::RichText::new(format!(
                                "The first {} are shown, exact files first. Pick a game in \
                                 Cheats Centre, or search below, for the rest.",
                                mine.entries.len()
                            ))
                            .size(kit::SMALL),
                        );
                    }
                }
            }
        }
        ui.horizontal_wrapped(|ui| {
            for (proof, label) in [
                (None, "Verified and experimental".to_string()),
                (
                    Some(KnownProof::Verified),
                    format!("{} ({verified})", KnownProof::Verified.heading()),
                ),
                (
                    Some(KnownProof::Experimental),
                    format!("{} ({experimental})", KnownProof::Experimental.heading()),
                ),
            ] {
                if ui.selectable_label(self.proof == proof, label).clicked() {
                    self.proof = proof;
                }
            }
        });
    }

    /// Starts the exhibit whose button was pressed, with the copy it named.
    fn start_wanted(&mut self, ctx: &egui::Context, want: Want) {
        self.code.name_copy(None);
        if let Some((entry, Some(rom))) = want {
            self.explore
                .start(ctx, &entry, rom, self.list_folder.clone());
        }
    }
}

/// The discovery to explore, and the copy when an exhibit chose it (`None`:
/// the game whose page this is).
type Want = Option<(KnownDiscovery, Option<PathBuf>)>;

/// A status chip that moves to the next line when it would not fit. Without
/// this a chip at the end of a full line is squeezed to a sliver and wraps
/// one letter per line, making the card enormously tall and blank.
fn wrap_chip(ui: &mut egui::Ui, text: &str, tone: Chip) {
    let wanted = ui
        .painter()
        .layout_no_wrap(
            text.to_string(),
            egui::FontId::proportional(kit::SMALL),
            egui::Color32::WHITE,
        )
        .size()
        .x
        + 40.0;
    // Before the wrap: `available_width` says a full line once nothing is left.
    if ui.available_size_before_wrap().x < wanted.min(ui.max_rect().width()) {
        ui.end_row();
    }
    kit::status_chip(ui, text, tone);
}

/// Text that fits is shown whole; a long note shows its start and the rest
/// opens on request, so a page of verified entries stays readable.
fn long_text(
    ui: &mut egui::Ui,
    id: &str,
    part: &str,
    title: &str,
    text: &str,
    size: f32,
    subdued: bool,
) {
    const SHOWN: usize = 260;
    let colour = if subdued {
        blue::SECONDARY_TEXT
    } else {
        blue::PRIMARY_TEXT
    };
    if text.chars().count() <= SHOWN + 60 {
        let line = if subdued {
            format!("{title}: {text}")
        } else {
            text.to_string()
        };
        ui.label(egui::RichText::new(line).size(size).color(colour));
        return;
    }
    let start: String = text.chars().take(SHOWN).collect();
    let start = start.trim_end();
    ui.label(
        egui::RichText::new(format!("{start}…"))
            .size(size)
            .color(colour),
    );
    egui::CollapsingHeader::new(
        egui::RichText::new(format!(
            "{title}: show all ({} characters)",
            text.chars().count()
        ))
        .size(kit::SMALL),
    )
    .id_salt((id, part))
    .show(ui, |ui| {
        ui.label(egui::RichText::new(text).size(size).color(colour));
    });
}

/// The unfinished-discovery card: what is known, what was tried, where to
/// look next. Credit fields appear only when they have content.
fn mystery_card(ui: &mut egui::Ui, mystery: &archivefs_core::patch_manager::KnownMystery) {
    let part = |ui: &mut egui::Ui, title: &str, lines: &[String]| {
        if lines.is_empty() {
            return;
        }
        ui.label(
            egui::RichText::new(title)
                .size(kit::SMALL)
                .strong()
                .color(blue::SECONDARY_TEXT),
        );
        for line in lines {
            ui.label(egui::RichText::new(line).size(kit::BODY));
        }
    };
    part(ui, "What we know", &mystery.what_we_know);
    part(ui, "What was tried", &mystery.attempted);
    part(ui, "Where to look next", &mystery.next_leads);
    part(ui, "Solved by", &mystery.solved_by);
    part(ui, "Contributions", &mystery.contributions);
}

/// The Explore part of a row: the button on a confirmed game, the reason
/// otherwise, and what the disposable session is doing.
fn explore_section(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    fit: Option<KnownFit>,
    env: &mut RowEnv<'_>,
) {
    if !explorable(entry) {
        if entry.tier() == Some(KnownTier::Verified) {
            ui.label(
                egui::RichText::new(entry.access().label())
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
        return;
    }
    let quiet = |ui: &mut egui::Ui, text: String| {
        ui.label(
            egui::RichText::new(text)
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    };
    // Where each button starts: this page's own game, or the copies that fit
    // an exhibit shown without one.
    let mut copies = Vec::new();
    let checked_first = match fit {
        Some(fit) => match reach(entry, fit) {
            Reach::Exact => false,
            Reach::CheckFirst => true,
            Reach::No => {
                let why =
                    "Explore needs your game file to be the exact version this was verified on.";
                return quiet(ui, why.into());
            }
        },
        None if !exhibit_explorable(entry) => {
            let why = "Only tested in an emulator core so far. Its game's own page can try it.";
            return quiet(ui, why.into());
        }
        None => match env.copies.map(|copies| copies.offer(entry)) {
            None => return quiet(ui, "Looking for this in your library…".into()),
            Some(Offer::No(why)) => return quiet(ui, why),
            Some(Offer::Copies {
                copies: found,
                checked_first,
            }) => {
                copies = found;
                checked_first
            }
        },
    };
    if entry.loading_level() == KnownLoading::Headless {
        ui.label(
            egui::RichText::new(
                "Verified in the emulator core only, so it may behave differently in RetroArch.",
            )
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
    }
    if entry.exploration_level() != KnownExploration::Verified
        && entry.verification != "emulator_verified"
    {
        ui.label(
            egui::RichText::new("Only part of this has been explored, or none of it yet.")
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    }
    let mine = env.explore.entry() == Some(entry.id.as_str());
    // Said before the start, not only after: a controller cannot be passed
    // into the protected session by an older Flatpak.
    match super::museum_explore::plan_before_start(entry) {
        Some(line) => quiet(ui, line),
        None if entry.launch.is_some() => ui
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(300)),
        None => {}
    }
    if let Some(note) = super::museum_explore::controller_note_before_start(entry) {
        quiet(ui, note.to_string());
    }
    // Only when the tested build is not here but another build of the core is:
    // one explicit, once-only way, never automatic.
    let other = super::museum_explore::other_build_offer(entry);
    if let Some(other) = &other {
        quiet(ui, other.line.clone());
        if other.from_the_beginning {
            quiet(
                ui,
                "This exhibit's saved starting point only loads in the tested build, so with \
                 this one the game starts from the beginning and the steps say how."
                    .to_string(),
            );
        }
    }
    const OTHER_BUTTON: &str =
        "Explore once with the core installed here (not the build this was tested with)";
    let thing = checked_thing(entry);
    let button = if checked_first {
        quiet(
            ui,
            format!(
                "Your {thing}'s checksum is not known yet. It is checked first, and nothing \
                 starts unless it is the exact version this was verified on."
            ),
        );
        format!("Check my {thing}, then explore")
    } else {
        if entry.restoration.is_some() {
            "Try it"
        } else {
            "Explore this in a disposable session"
        }
        .to_string()
    };
    if let [first, _, ..] = copies.as_slice() {
        let first = first.title.clone();
        let count = copies.len();
        quiet(
            ui,
            format!("You have {count} copies of {first}. Choose one:"),
        );
        for copy in &copies {
            let folder = copy.path.parent().unwrap_or(&copy.path).display();
            if kit::primary_button(ui, &format!("Explore {}", copy.title)).clicked()
                && !env.explore.busy()
            {
                *env.want = Some((entry.clone(), Some(copy.path.clone())));
            }
            if other.is_some()
                && kit::secondary_button(ui, OTHER_BUTTON).clicked()
                && !env.explore.busy()
            {
                super::museum_explore::allow_other_build_once(&entry.id);
                *env.want = Some((entry.clone(), Some(copy.path.clone())));
            }
            quiet(ui, format!("In {folder}"));
        }
    } else {
        let only = copies.first();
        if let Some(copy) = only {
            quiet(ui, format!("In your library: {}", copy.title));
        }
        if kit::primary_button(ui, &button).clicked() && !env.explore.busy() {
            *env.want = Some((entry.clone(), only.map(|copy| copy.path.clone())));
        }
        if other.is_some()
            && kit::secondary_button(ui, OTHER_BUTTON).clicked()
            && !env.explore.busy()
        {
            super::museum_explore::allow_other_build_once(&entry.id);
            *env.want = Some((entry.clone(), only.map(|copy| copy.path.clone())));
        }
    }
    if env.explore.busy() && !mine {
        ui.label(
            egui::RichText::new("Another exploration is running; close it first.").size(kit::SMALL),
        );
    }
    if mine {
        match &*env.explore {
            Explore::Preparing { .. } => {
                ui.label(
                    egui::RichText::new(
                        "Checking your game and emulator, then starting it… A disc can take a \
                         minute or two.",
                    )
                    .size(kit::BODY),
                );
            }
            Explore::Running { instructions, .. } => {
                for line in instructions {
                    ui.label(egui::RichText::new(format!("• {line}")).size(kit::BODY));
                }
            }
            Explore::Failed { message, .. } => {
                ui.label(
                    egui::RichText::new(message)
                        .size(kit::BODY)
                        .color(ui.visuals().error_fg_color),
                );
            }
            Explore::Idle => {}
        }
    }
}

/// How far the entry was tested, closed until asked for: the chip above it
/// already gives the plain answer.
fn how_tested(ui: &mut egui::Ui, entry: &KnownDiscovery) {
    let tier = entry.tier().unwrap_or(KnownTier::KnownUntested);
    egui::CollapsingHeader::new(egui::RichText::new("How this was tested").size(kit::SMALL))
        .id_salt((&entry.id, "how-tested"))
        .show(ui, |ui| {
            let gap = entry.playable_gap().filter(|_| tier == KnownTier::Verified);
            ui.label(
                egui::RichText::new(match gap {
                    Some(gap) => format!("{}. {gap}.", tier.label()),
                    None => format!("{}.", tier.label()),
                })
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
            );
            if entry.has_kind(MuseumKind::Playable) {
                // A complete recipe is not proof that activation worked in EmuWiz.
                let core = entry.launch.as_ref().map_or("", |l| l.core.as_str());
                let checked = if core == EXPLORE_MAME {
                    "Checked with the emulator version named below. Your copy is checked when you \
                 press Explore."
                } else if entry.recipe_verified_in_retroarch() {
                    "Recipe checked in RetroArch. Not yet shown working through EmuWiz."
                } else if core == "scummvm" {
                    "Recipe checked in ScummVM itself."
                } else {
                    "Recipe checked in the test host only. Not yet shown working through EmuWiz."
                };
                ui.label(
                    egui::RichText::new(checked)
                        .size(kit::SMALL)
                        .color(blue::SECONDARY_TEXT),
                );
            }
            let loading = entry.loading_level();
            if loading != KnownLoading::NotStated {
                ui.horizontal_wrapped(|ui| {
                    match loading {
                        KnownLoading::RetroArch => {
                            wrap_chip(ui, "Loading verified in RetroArch", Chip::Good)
                        }
                        _ => wrap_chip(
                            ui,
                            "Verified in the emulator core only, not yet in RetroArch",
                            Chip::Attention,
                        ),
                    };
                    match entry.exploration_level() {
                        KnownExploration::Verified => {
                            wrap_chip(ui, "Playable exploration verified", Chip::Good)
                        }
                        KnownExploration::Partly => {
                            wrap_chip(ui, "Exploration partly verified", Chip::Attention)
                        }
                        KnownExploration::NotReproduced => {
                            wrap_chip(ui, "Exploration not reproduced", Chip::Problem)
                        }
                        KnownExploration::Untested => {
                            wrap_chip(ui, "Exploration not tested", Chip::Neutral)
                        }
                    };
                });
            }
            if !entry.tested.is_empty() {
                long_text(
                    ui,
                    &entry.id,
                    "tested",
                    "Tested",
                    &entry.tested,
                    kit::SMALL,
                    true,
                );
            }
        });
}

fn row(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    fit: Option<KnownFit>,
    gap: Option<&KnownGap>,
    env: &mut RowEnv<'_>,
) {
    kit::card_frame(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&entry.title)
                    .size(kit::H3)
                    .strong()
                    .color(blue::PRIMARY_TEXT),
            );
            if let Some(it) = &entry.restoration {
                restoration::origin_chip(ui, it);
            }
            match fit {
                // The checksum fits; only a verified entry may say "verified".
                Some(KnownFit::Exact) if entry.proof() == KnownProof::Verified => {
                    wrap_chip(ui, "Verified for your version", Chip::Good);
                }
                Some(KnownFit::Exact) => {
                    wrap_chip(ui, "Made for your exact file", Chip::Neutral);
                }
                Some(_) => {
                    wrap_chip(ui, "Possible match", Chip::Attention);
                }
                None => {}
            }
            let standing = Standing::of(entry);
            wrap_chip(ui, standing.label(), standing.tone());
            let here = crate::gui_v2::museum_starts::of(entry);
            wrap_chip(ui, &here.label(), here.tone());
            if entry.has_kind(MuseumKind::Mystery) {
                wrap_chip(ui, "Unsolved mystery", Chip::Attention);
            }
            if let Some(provenance) = &entry.provenance {
                match provenance.class.as_str() {
                    "rosetta_finding" => wrap_chip(ui, "Our finding", Chip::Neutral),
                    "publicly_documented" => wrap_chip(ui, "Public reference", Chip::Neutral),
                    _ => wrap_chip(ui, "Source not classified", Chip::Neutral),
                };
            }
        });
        ui.label(
            egui::RichText::new(format!(
                "{} · {}{}",
                entry.game,
                entry.system,
                if entry.category.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", entry.category.replace('_', " "))
                }
            ))
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
        if !entry.revision.is_empty() || !entry.sha1.is_empty() {
            let short: String = entry.sha1.chars().take(8).collect();
            ui.label(
                egui::RichText::new(format!(
                    "Made for: {}{}{}. Check your copy is that exact version.",
                    entry.revision,
                    if entry.revision.is_empty() || short.is_empty() {
                        ""
                    } else {
                        " · "
                    },
                    if short.is_empty() {
                        String::new()
                    } else {
                        format!("sha1 {short}…")
                    },
                ))
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
            );
        }
        if let Some(gap) = gap {
            ui.label(
                egui::RichText::new(gap.explain())
                    .size(kit::BODY)
                    .color(ui.visuals().warn_fg_color),
            );
        }
        restoration::facts(ui, entry);
        ui.label(
            egui::RichText::new(confirmed(entry))
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
        if let Some(why) = crate::gui_v2::museum_starts::of(entry).reason() {
            // A "no" is never a dead end: the reason, then what can be done.
            ui.label(
                egui::RichText::new(format!(
                    "It did not start on this computer: {why} You can press Explore again \
                     once that is put right, or follow the steps below by hand."
                ))
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
            );
        }
        how_tested(ui, entry);
        let steps: &[String] = entry.launch.as_ref().map_or(&[], |l| l.steps.as_slice());
        // A tester's log is not a recipe: one plain sentence and a next step on
        // the card, everything raw behind "Technical details".
        let working_log = working_notes::has_working_log(&entry.text, steps);
        if working_log {
            working_notes::show(
                ui,
                &entry.id,
                entry.compat_limit(),
                fit != Some(KnownFit::Other) && entry.code().is_some(),
                entry.compat_limit().is_none() && entry.launch.is_some(),
                &entry.text,
                steps,
            );
        } else {
            if !entry.text.is_empty() {
                long_text(
                    ui,
                    &entry.id,
                    "text",
                    "Details",
                    &entry.text,
                    kit::BODY,
                    false,
                );
                super::copy_button::copy_button(ui, "Copy steps", &entry.text);
            }
            if let Some(launch) = entry.launch.as_ref().filter(|l| !l.steps.is_empty()) {
                ui.label(
                    egui::RichText::new(if launch.activation().is_some() {
                        "Once Explore has opened it"
                    } else {
                        "Do it yourself, step by step"
                    })
                    .size(kit::SMALL)
                    .strong()
                    .color(blue::SECONDARY_TEXT),
                );
                for step in &launch.steps {
                    ui.label(egui::RichText::new(format!("• {step}")).size(kit::BODY));
                }
                super::copy_button::copy_button(ui, "Copy these steps", &launch.steps.join("\n"));
            }
        }
        let code = if fit == Some(KnownFit::Other) {
            // A code for another revision is described, never offered to copy.
            None
        } else {
            entry.code()
        };
        match code {
            Some(code) => {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(code).monospace().size(kit::BODY));
                    super::copy_button::copy_button(ui, "Copy code", code);
                });
                if let Some(where_to) = entry.where_it_goes_here() {
                    // ZX, WHDLoad and VICE codes have their own place.
                    ui.label(
                        egui::RichText::new(format!("Where it goes: {where_to}")).size(kit::SMALL),
                    );
                } else {
                    let facts = archivefs_core::cheat_placement::CodeFacts {
                        format: entry.native.as_ref().map_or("", |n| n.format.as_str()),
                        tested_core: archivefs_core::cheat_finder::code_export::tested_core(entry),
                    };
                    where_it_goes(ui, &entry.id, facts, code, true);
                }
                apply_code::section(ui, entry, fit, env);
            }
            None if fit == Some(KnownFit::Other) && entry.code().is_some() => {
                ui.label(
                    egui::RichText::new(
                        "Its code is for another version, so it is not offered to copy.",
                    )
                    .size(kit::SMALL),
                );
            }
            None if entry.text.is_empty() => {
                ui.label(egui::RichText::new("A note only: no code to copy.").size(kit::SMALL));
            }
            None => {}
        }
        if let Some(provenance) = entry.provenance.as_ref().filter(|p| !p.reuse.is_empty()) {
            ui.label(
                egui::RichText::new(format!(
                    "Source and licence: {}",
                    provenance.reuse.join(" · ")
                ))
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
            );
        }
        if let Some(limit) = entry.compat_limit().filter(|_| !working_log) {
            let limit = limit.trim_end_matches('.');
            ui.label(
                egui::RichText::new(format!("Emulator limit: {limit}. Explore is not offered."))
                    .size(kit::BODY)
                    .color(ui.visuals().warn_fg_color),
            );
        }
        if let Some(mystery) = &entry.mystery {
            mystery_card(ui, mystery);
        }
        apply_code::play_section(ui, entry, fit, env);
        explore_section(ui, entry, fit, env);
        let names = entry.evidence_files();
        if !names.is_empty() {
            ui.horizontal_wrapped(|ui| {
                for name in names {
                    match env.thumbs.texture(ui.ctx(), env.folder, &entry.id, name) {
                        Some(texture) => {
                            let size = texture.size_vec2();
                            let scale = (160.0 / size.x).min(120.0 / size.y).min(1.0);
                            let response = ui
                                .add(egui::ImageButton::new((texture.id(), size * scale)))
                                .on_hover_text(format!("{name}: click to enlarge"));
                            if response.clicked() {
                                env.thumbs.enlarged = Some(format!("{}/{name}", entry.id));
                            }
                        }
                        None => {
                            ui.label(egui::RichText::new("Screenshot…").size(kit::SMALL));
                        }
                    }
                }
            });
        }
    });
    ui.add_space(6.0);
}

/// The biggest screenshot file read, and the biggest side kept in memory.
const MAX_EVIDENCE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_EVIDENCE_SIDE: usize = 1280;

enum Thumb {
    Loading(Receiver<Option<egui::ColorImage>>),
    Ready(egui::TextureHandle),
    Missing,
}

/// Screenshots shown with discoveries: read only from the `evidence` folder
/// beside the list, on a worker thread, one plain image file each.
#[derive(Default)]
struct Thumbs {
    map: HashMap<String, Thumb>,
    enlarged: Option<String>,
}

/// What a search was made for: the words, the group, the system and the proof.
type Searched = (
    String,
    Option<MuseumKind>,
    Option<String>,
    Option<KnownProof>,
);

/// The lists one game's discoveries are shown in, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForGame {
    Verified,
    Experimental,
    OtherVersion,
}

impl ForGame {
    const ALL: [Self; 3] = [Self::Verified, Self::Experimental, Self::OtherVersion];

    /// How far the entry is proved and whether it is for this copy are two
    /// facts: one proved for another version is not experimental.
    fn of(entry: &KnownDiscovery, fit: KnownFit) -> Self {
        match (entry.proof(), fit) {
            (KnownProof::Verified, KnownFit::Other) => Self::OtherVersion,
            (KnownProof::Verified, _) => Self::Verified,
            (KnownProof::Experimental, _) => Self::Experimental,
        }
    }

    /// Only this list can hold a code that EmuWiz adds for the player.
    fn adds(self) -> bool {
        self == Self::Verified
    }

    fn heading(self, count: usize, ready: usize) -> String {
        match self {
            Self::Verified if ready > 0 => format!(
                "{}: {count} ({ready} with a cheat you can add)",
                KnownProof::Verified.heading()
            ),
            Self::Verified => format!("{}: {count}", KnownProof::Verified.heading()),
            Self::Experimental => format!("{}: {count}", KnownProof::Experimental.heading()),
            Self::OtherVersion => format!("Verified for another version: {count}"),
        }
    }

    fn says(self) -> &'static str {
        match self {
            Self::Verified => {
                "Seen working in an emulator. \"Add cheat\" puts a code in RetroArch for this \
                 game, switched off unless you choose otherwise, with a backup and Undo."
            }
            Self::Experimental => {
                "Research findings, leads and published codes that nobody has seen working \
                 here. You can read and copy them. EmuWiz never adds one as a cheat."
            }
            Self::OtherVersion => {
                "Seen working, but in a different version of this game than yours, so nothing \
                 here is added to your copy."
            }
        }
    }
}

/// The verified cheats that can be added, and the player's games they are for.
#[derive(Debug, Default)]
struct Mine {
    /// Verified discoveries with a cheat the "Add cheat" route takes.
    ready: usize,
    /// Of those, for a game in the library whose checksum is the entry's.
    exact: usize,
    /// For a game of the same title whose checksum is not known yet.
    possible: usize,
    /// The first of both, exact ones first.
    entries: Vec<KnownDiscovery>,
}

impl Mine {
    fn count(list: &KnownDiscoveries, copies: Option<&Copies>) -> Self {
        let mut mine = Self::default();
        let mut possible = Vec::new();
        for entry in list.iter().filter(|entry| addable(entry)) {
            mine.ready += 1;
            let own = copies.map_or(&[][..], |copies| copies.own(entry));
            if own.iter().any(|game| game.exact) {
                mine.exact += 1;
                if mine.entries.len() < MAX_ROWS {
                    mine.entries.push(entry.clone());
                }
            } else if !own.is_empty() {
                mine.possible += 1;
                if possible.len() < MAX_ROWS {
                    possible.push(entry.clone());
                }
            }
        }
        let room = MAX_ROWS - mine.entries.len();
        mine.entries.extend(possible.into_iter().take(room));
        mine
    }

    fn words(&self) -> String {
        let cheats = |n: usize| {
            if n == 1 {
                "1 cheat".to_string()
            } else {
                format!("{n} cheats")
            }
        };
        match (self.exact, self.possible) {
            (0, 0) => "None of them is for a game in your library yet.".into(),
            (exact, 0) => format!(
                "{} can be added to games you have: your file is exactly the one it was made for.",
                cheats(exact)
            ),
            (0, possible) => format!(
                "{} may fit games you have. EmuWiz checks your file first and adds nothing \
                 unless it is the right version.",
                cheats(possible)
            ),
            (exact, possible) => format!(
                "{} can be added to games you have: your file is exactly the one it was made \
                 for. {possible} more may fit; EmuWiz checks your file first and adds nothing \
                 unless it is the right version.",
                cheats(exact)
            ),
        }
    }
}

/// A verified discovery whose code the existing "Add cheat" route takes.
fn addable(entry: &KnownDiscovery) -> bool {
    entry.code().is_some()
        && super::museum_copies::explorable(entry)
        && archivefs_core::cheat_finder::code_export::not_offered(entry).is_none()
}

/// What a row needs to draw its screenshots.
struct RowEnv<'a> {
    thumbs: &'a mut Thumbs,
    folder: Option<&'a Path>,
    explore: &'a mut Explore,
    /// The player's copies for exhibits shown without a game; `None` until
    /// the library has been looked through.
    copies: Option<&'a Copies>,
    /// Set when the person pressed Explore on an entry.
    want: &'a mut Want,
    /// The code being added to RetroArch, if one is.
    code: &'a mut apply_code::CodeApply,
    /// The game whose page this is, when it is one game's page.
    page_game: Option<&'a Path>,
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Reads one screenshot: `<folder>/evidence/<id>/<name>` must be a plain file
/// (no link) that stays inside the evidence folder, within the size cap.
fn read_evidence(folder: &Path, id: &str, name: &str) -> Option<egui::ColorImage> {
    if !safe_id(id) {
        return None;
    }
    let root = std::fs::canonicalize(folder.join("evidence")).ok()?;
    let path = root.join(id).join(name);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_EVIDENCE_BYTES {
        return None;
    }
    if !std::fs::canonicalize(&path).ok()?.starts_with(&root) {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    let rgba = image::load_from_memory(&bytes)
        .ok()?
        .thumbnail(MAX_EVIDENCE_SIDE as u32, MAX_EVIDENCE_SIDE as u32)
        .to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

impl Thumbs {
    /// The texture for one screenshot, starting its load the first time.
    fn texture(
        &mut self,
        ctx: &egui::Context,
        folder: Option<&Path>,
        id: &str,
        name: &str,
    ) -> Option<egui::TextureHandle> {
        let key = format!("{id}/{name}");
        let thumb = self.map.entry(key.clone()).or_insert_with(|| {
            let Some(folder) = folder.map(Path::to_path_buf) else {
                return Thumb::Missing;
            };
            let (sender, receiver) = channel();
            let (id, name, repaint) = (id.to_string(), name.to_string(), ctx.clone());
            std::thread::spawn(move || {
                let _ = sender.send(read_evidence(&folder, &id, &name));
                repaint.request_repaint();
            });
            Thumb::Loading(receiver)
        });
        if let Thumb::Loading(receiver) = thumb {
            match receiver.try_recv() {
                Ok(Some(image)) => {
                    *thumb =
                        Thumb::Ready(ctx.load_texture(key, image, egui::TextureOptions::LINEAR))
                }
                Ok(None) | Err(TryRecvError::Disconnected) => *thumb = Thumb::Missing,
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100))
                }
            }
        }
        match thumb {
            Thumb::Ready(texture) => Some(texture.clone()),
            _ => None,
        }
    }

    /// The enlarged view, closed by its button or Escape.
    fn show_enlarged(&mut self, ctx: &egui::Context) {
        let Some(key) = self.enlarged.clone() else {
            return;
        };
        let Some(Thumb::Ready(texture)) = self.map.get(&key) else {
            self.enlarged = None;
            return;
        };
        let mut open = true;
        let limit = ctx.screen_rect().size() * 0.85;
        crate::ui::components::centered_window("Screenshot")
            .open(&mut open)
            .show(ctx, |ui| {
                let size = texture.size_vec2();
                let scale = (limit.x / size.x).min(limit.y / size.y).min(2.0);
                ui.add(egui::Image::new((texture.id(), size * scale)));
                if kit::secondary_button(ui, "Close").clicked() {
                    self.enlarged = None;
                }
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.enlarged = None;
        }
    }
}

/// Under a copyable code: what kind of code it is and exactly where it goes,
/// with one button that copies those steps too.
pub(super) fn where_it_goes(
    ui: &mut egui::Ui,
    id: &str,
    facts: archivefs_core::cheat_placement::CodeFacts<'_>,
    code: &str,
    open: bool,
) {
    let placement = archivefs_core::cheat_placement::placement(facts, code);
    egui::CollapsingHeader::new(
        egui::RichText::new(format!("Where this goes ({})", placement.kind)).size(kit::SMALL),
    )
    .id_salt(("where-it-goes", id))
    .default_open(open)
    .show(ui, |ui| {
        for (i, step) in placement.steps.iter().enumerate() {
            ui.label(egui::RichText::new(format!("{}. {step}", i + 1)).size(kit::BODY));
        }
        for note in &placement.notes {
            ui.label(
                egui::RichText::new(note)
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
        super::copy_button::copy_button(ui, "Copy where it goes", &placement.text());
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_list_to_refresh_from_is_calm_and_keeps_the_path_for_technical_details() {
        let mut view = KnownView::default();
        let (sender, receiver) = channel();
        view.refresh.running = Some(receiver);
        sender
            .send(Err(format!(
                "{NO_LIST_YET_MARK}/home/user/rosetta/list.json"
            )))
            .unwrap();
        view.poll_refresh(&egui::Context::default());
        assert!(!view.refresh.failed, "an absent list is not a failure");
        assert_eq!(view.refresh.note, NO_LIST_YET);
        assert!(!view.refresh.note.contains('/'), "no path in the main line");
        assert_eq!(view.refresh.place, "/home/user/rosetta/list.json");
        // A real failure is still named.
        let (sender, receiver) = channel();
        view.refresh.running = Some(receiver);
        sender.send(Err("the list is damaged".into())).unwrap();
        view.poll_refresh(&egui::Context::default());
        assert!(view.refresh.failed);
        assert!(view.refresh.note.contains("damaged"));
        assert!(view.refresh.place.is_empty());
    }

    use super::*;
    use archivefs_core::patch_manager::parse_known_discoveries;

    const LIST: &str = r#"{"version":2,"entries":[
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"verified","kind":"button_sequence","title":"Warp","text":"Pause, then A+B.","revision":"USA","sha1":"34deb427aaaa","tested":"emulator"},
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"research_note","kind":"note","title":"Note","text":"Found a test string."},
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"lead","kind":"note","title":"Lead","text":"Unresolved."},
      {"system":"Sega - Mega Drive - Genesis","game":"G (USA)","tier":"known_untested","kind":"code","title":"Published","native":{"format":"retroarch_cht","code":"1234"}}
    ]}"#;

    #[test]
    fn every_tier_draws_readably_at_every_scale_without_applying_anything() {
        let list = parse_known_discoveries(LIST.as_bytes()).unwrap();
        for scale in [1.0_f32, 1.5, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(scale);
            for _ in 0..2 {
                let _ = ctx.run(egui::RawInput::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let mut thumbs = Thumbs::default();
                        let mut explore = Explore::default();
                        let mut want = None;
                        let mut env = RowEnv {
                            thumbs: &mut thumbs,
                            folder: None,
                            explore: &mut explore,
                            copies: None,
                            want: &mut want,
                            code: &mut Default::default(),
                            page_game: None,
                        };
                        for entry in list.search("", 10) {
                            row(ui, entry, None, None, &mut env);
                        }
                    });
                });
            }
        }
        // Every entry is a plain, never-enabled record.
        assert_eq!(list.search("", 10).len(), 4);
    }

    pub(super) const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A verified, ready-to-play discovery for a cartridge or a disc.
    fn playable(system: &str, core: &str) -> Arc<KnownDiscoveries> {
        let text = serde_json::json!({"version": 2, "entries": [{
            "id": "warp", "system": system, "game": "Zed (USA)", "title": "Warp room",
            "tier": "verified", "sha1": SHA, "verification": "retroarch_verified",
            "native": {"format": "retroarch_cht", "code": "ABCD-1234"},
            "launch": {"core": core, "rom_sha1": SHA, "verified_with": "RetroArch 1.22.2"},
        }]});
        Arc::new(parse_known_discoveries(text.to_string().as_bytes()).unwrap())
    }

    pub(super) fn game(title: &str, platform: &str) -> Game {
        Game::from_archive(super::super::tests::archive(1, title, Some(platform)))
    }

    pub(super) fn drawn(list: &Arc<KnownDiscoveries>, game: &Game) -> Vec<String> {
        drawn_tall(list, game, 2400.0)
    }

    /// The same on a page long enough for several rows: text below the
    /// bottom edge is not drawn at all.
    fn drawn_tall(list: &Arc<KnownDiscoveries>, game: &Game, height: f32) -> Vec<String> {
        let mut view = KnownView {
            load: Load::Ready(list.clone()),
            ..KnownView::default()
        };
        // Other sections list the same entry without a game; only the rows
        // for this game are of interest.
        view.query = "nothing matches this".into();
        let context = egui::Context::default();
        let output = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, height),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| view.show(ui, Some(game)));
            },
        );
        super::super::tests::text(&output)
    }

    pub(super) fn says(texts: &[String], words: &str) -> bool {
        texts.iter().any(|text| text.contains(words))
    }

    #[test]
    fn a_possible_match_never_offers_explore_and_a_verified_one_does() {
        let system = "Sega - Mega Drive - Genesis";
        let list = playable(system, "genesis_plus_gx_libretro");
        let sha = |sha1: &str| {
            Some(Box::new(super::super::library::VerifiedContent {
                names: Vec::new(),
                sha1: Some(sha1.into()),
                sha256: None,
            }))
        };
        // Not identified, another region, another revision, another checksum,
        // and another checksum under a verified catalogue name.
        let mut other = game("Zed (USA)", "MegaDrive");
        other.verified_content = sha(&"f".repeat(40));
        let mut named = other.clone();
        named.verified_content.as_mut().unwrap().names = vec!["Zed (USA)".into()];
        for possible in [
            game("Zed (USA)", "MegaDrive"),
            game("Zed (Japan)", "MegaDrive"),
            game("Zed (USA) (Rev 1)", "MegaDrive"),
            other.clone(),
            named,
        ] {
            let texts = drawn(&list, &possible);
            assert!(says(&texts, "Possible match"), "{texts:?}");
            assert!(!says(&texts, "then explore"), "{texts:?}");
            assert!(!says(&texts, "Explore this"), "{texts:?}");
        }
        // A code for a version known to be another one is not offered to copy.
        assert!(!says(&drawn(&list, &other), "Copy code"));
        // The same game, identified since, under any name.
        let mut verified = game("renamed", "MegaDrive");
        verified.verified_content = sha(SHA);
        let texts = drawn(&list, &verified);
        assert!(
            says(&texts, "Explore this in a disposable session"),
            "{texts:?}"
        );
        assert!(!says(&texts, "Possible match, "), "{texts:?}");
        // A demo of it is not it.
        let texts = drawn(&list, &game("Zed (USA) (Demo)", "MegaDrive"));
        assert!(says(&texts, "Nothing in your list matches"), "{texts:?}");
    }

    /// One game's list: a lead, a verified code for another version, a
    /// published code, a verified code for this file and a research note.
    fn mixed() -> (Arc<KnownDiscoveries>, Game, Vec<String>) {
        let system = "Sega - Mega Drive - Genesis";
        let other = "f".repeat(40);
        let entry = |id: &str, tier: &str, sha: &str| {
            serde_json::json!({
                "id": id, "system": system, "game": "Zed (USA)", "title": format!("Title {id}"),
                "tier": tier, "sha1": sha, "kind": "code", "verification": "retroarch_verified",
                "native": {"format": "retroarch_cht", "code": "ABCD-1234"},
                "launch": {"core": "genesis_plus_gx_libretro", "rom_sha1": sha,
                           "verified_with": "RetroArch 1.22.2"},
            })
        };
        let text = serde_json::json!({"version": 2, "entries": [
            entry("lead", "lead", SHA),
            entry("elsewhere", "verified", &other),
            entry("published", "known_untested", SHA),
            entry("seen", "verified", SHA),
            entry("note", "research_note", SHA),
        ]});
        let list = Arc::new(parse_known_discoveries(text.to_string().as_bytes()).unwrap());
        let mut own = game("Zed (USA)", "MegaDrive");
        own.verified_content = Some(Box::new(super::super::library::VerifiedContent {
            names: Vec::new(),
            sha1: Some(SHA.into()),
            sha256: None,
        }));
        let texts = drawn_tall(&list, &own, 30_000.0);
        (list, own, texts)
    }

    fn at(texts: &[String], words: &str) -> Option<usize> {
        texts.iter().position(|text| text.contains(words))
    }

    #[test]
    fn the_fixture_entries_are_sorted_into_the_three_lists() {
        let (list, _, _) = mixed();
        let group = |id: &str, fit| {
            let entry = list.iter().find(|entry| entry.id == id).unwrap();
            ForGame::of(entry, fit)
        };
        assert_eq!(group("seen", KnownFit::Exact), ForGame::Verified);
        assert_eq!(group("seen", KnownFit::Unchecked), ForGame::Verified);
        assert_eq!(group("seen", KnownFit::Other), ForGame::OtherVersion);
        for id in ["lead", "published", "note"] {
            assert_eq!(group(id, KnownFit::Exact), ForGame::Experimental);
            assert_eq!(group(id, KnownFit::Other), ForGame::Experimental);
        }
        let seen = list.iter().find(|entry| entry.id == "seen").unwrap();
        assert!(addable(seen));
        assert_eq!(list.iter().filter(|entry| addable(entry)).count(), 2);
        assert_eq!(
            ForGame::Verified.heading(3, 2),
            "Verified: 3 (2 with a cheat you can add)"
        );
        assert_eq!(ForGame::Verified.heading(3, 0), "Verified: 3");
        assert_eq!(
            ForGame::Experimental.heading(4, 0),
            "Experimental (not verified): 4"
        );
    }

    #[test]
    fn the_verified_list_comes_first_with_its_count_of_cheats_to_add() {
        let (_, _, texts) = mixed();
        assert!(at(&texts, "Verified: 1 (1 with a cheat you can add)").is_some());
    }

    #[test]
    fn the_experimental_list_has_its_own_heading_and_count() {
        let (_, _, texts) = mixed();
        assert!(at(&texts, "Experimental (not verified): 3").is_some());
    }

    #[test]
    fn a_verified_code_for_another_version_is_not_called_experimental() {
        let (_, _, texts) = mixed();
        assert!(at(&texts, "Verified for another version: 1").is_some());
    }

    #[test]
    fn each_discovery_is_drawn_under_its_own_heading() {
        let (_, _, texts) = mixed();
        let at = |words: &str| at(&texts, words).unwrap_or(usize::MAX);
        let verified = at("Verified: 1");
        let experimental = at("Experimental (not verified): 3");
        let elsewhere = at("Verified for another version: 1");
        assert!(verified < experimental && experimental < elsewhere);
        assert!((verified..experimental).contains(&at("Title seen")));
        for id in ["lead", "published", "note"] {
            assert!((experimental..elsewhere).contains(&at(&format!("Title {id}"))));
        }
        assert!(at("Title elsewhere") > elsewhere && at("Title elsewhere") < usize::MAX);
    }

    #[test]
    fn only_the_verified_code_for_this_very_file_can_be_added() {
        let (_, _, texts) = mixed();
        let adds: Vec<_> = (texts.iter().enumerate())
            .filter(|(_, text)| *text == "Add cheat")
            .map(|(place, _)| place)
            .collect();
        assert_eq!(adds.len(), 1);
        let experimental = at(&texts, "Experimental (not verified)").unwrap();
        assert!(adds[0] < experimental);
        assert!(says(&texts, "EmuWiz never adds one as a cheat"));
    }

    #[test]
    fn a_game_with_nothing_verified_gets_no_verified_heading() {
        let (list, own, _) = mixed();
        let lead = list.iter().find(|entry| entry.id == "lead").unwrap();
        let only = serde_json::json!({"version": 2, "entries": [{
            "id": "lead", "system": lead.system, "game": lead.game, "title": "Title lead",
            "tier": "lead", "sha1": SHA, "kind": "note", "text": "Unproven.",
        }]});
        let only = Arc::new(parse_known_discoveries(only.to_string().as_bytes()).unwrap());
        let texts = drawn_tall(&only, &own, 30_000.0);
        assert!(says(&texts, "Experimental (not verified): 1"));
        assert!(!texts.iter().any(|text| text.starts_with("Verified:")));
        assert!(!says(&texts, "Add cheat"));
        // Its checksum fits, and it is still not called verified.
        assert!(says(&texts, "Made for your exact file"));
        assert!(!texts.iter().any(|text| text == "Verified for your version"));
    }

    #[test]
    fn the_cheats_that_can_be_added_are_counted_for_the_whole_list_and_for_the_players_games() {
        let system = "Sega - Mega Drive - Genesis";
        let entry = |id: &str, game: &str, tier: &str, code: bool| {
            let mut entry = serde_json::json!({
                "id": id, "system": system, "game": game, "title": format!("Title {id}"),
                "tier": tier, "sha1": SHA, "kind": "code",
                "launch": {"core": "genesis_plus_gx_libretro", "rom_sha1": SHA,
                           "verified_with": "RetroArch 1.22.2"},
            });
            if code {
                entry["native"] = serde_json::json!({"format": "retroarch_cht", "code": "AB-12"});
            }
            entry
        };
        let text = serde_json::json!({"version": 2, "entries": [
            entry("mine", "Zed (USA)", "verified", true),
            entry("maybe", "Yod (USA)", "verified", true),
            entry("absent", "Xi (USA)", "verified", true),
            entry("steps", "Zed (USA)", "verified", false),
            entry("untested", "Zed (USA)", "known_untested", true),
        ]});
        let list = parse_known_discoveries(text.to_string().as_bytes()).unwrap();
        let all: Vec<_> = list.iter().collect();
        assert_eq!(all.iter().filter(|entry| addable(entry)).count(), 3);
        // Before the library has been looked through, nothing is claimed.
        let before = Mine::count(&list, None);
        assert_eq!((before.ready, before.exact, before.possible), (3, 0, 0));
        assert!(before.entries.is_empty());
        let mut copies = Copies::default();
        let by = |id: &str| *all.iter().find(|entry| entry.id == id).unwrap();
        let zed = game("Zed (USA)", "MegaDrive");
        for id in ["mine", "steps", "untested"] {
            copies.add(by(id), &zed, KnownFit::Exact, None);
        }
        copies.add(
            by("maybe"),
            &game("Yod (USA)", "MegaDrive"),
            KnownFit::Unchecked,
            None,
        );
        // A copy known to be another version is never counted.
        copies.add(
            by("absent"),
            &game("Xi (USA)", "MegaDrive"),
            KnownFit::Other,
            None,
        );
        let mine = Mine::count(&list, Some(&copies));
        assert_eq!((mine.ready, mine.exact, mine.possible), (3, 1, 1));
        let ids: Vec<_> = mine.entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, ["mine", "maybe"]);
        let words = mine.words();
        assert!(
            words.starts_with("1 cheat can be added to games you have"),
            "{words}"
        );
        assert!(words.contains("1 more may fit"), "{words}");
        assert!(Mine::default().words().contains("None of them"));
    }

    #[test]
    fn a_disc_without_a_checksum_is_checked_first_and_says_so() {
        let list = playable("Sony - PlayStation", "pcsx_rearmed_libretro");
        let texts = drawn(&list, &game("Zed (USA)", "PSX"));
        assert!(says(&texts, "Check my disc, then explore"), "{texts:?}");
        assert!(says(&texts, "nothing starts unless"), "{texts:?}");
        assert!(!says(&texts, "Explore this in a disposable session"));
        let texts = drawn(&list, &game("Zed (Europe)", "PSX"));
        assert!(!says(&texts, "then explore"), "{texts:?}");
    }

    #[test]
    fn a_full_line_of_chips_never_squeezes_the_next_one() {
        let context = egui::Context::default();
        for width in 300..460 {
            let mut heights = Vec::new();
            let _ = context.run(egui::RawInput::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    ui.set_max_width(width as f32);
                    ui.horizontal_wrapped(|ui| {
                        for text in ["Verified", "Public reference", "Verified for your version"] {
                            wrap_chip(ui, text, Chip::Good);
                            heights.push(ui.min_rect().height());
                        }
                    });
                });
            });
            assert!(heights[2] < 120.0, "{width}: {heights:?}");
        }
    }

    #[test]
    fn an_identification_made_while_the_page_is_open_is_taken_in() {
        let list = playable("Sega - Mega Drive - Genesis", "genesis_plus_gx_libretro");
        let mut view = KnownView::default();
        let mut game = game("Zed (USA)", "MegaDrive");
        view.match_game(&list, &game);
        assert_eq!(view.for_game[0].1, KnownFit::Unchecked);
        game.verified_content = Some(Box::new(super::super::library::VerifiedContent {
            names: vec!["Zed (USA)".into()],
            sha1: Some(SHA.into()),
            sha256: None,
        }));
        view.match_game(&list, &game);
        assert_eq!(view.for_game[0].1, KnownFit::Exact);
    }
}
