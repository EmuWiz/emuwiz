//! Homebrew: find games in EmuWiz's built-in list, the Homebrew Hub catalogue
//! or a catalogue file; download the ones checked against their developer's
//! own site; add them to the library and play them. Everything else links to
//! its official page. The network is used only after a click.
use archivefs_core::{
    homebrew_acquire::{CatalogueOrigin, Decision, HomebrewKind},
    homebrew_artifact::ProjectDiscoveryProvider,
    homebrew_catalogue::LocalCatalogueProvider,
    homebrew_hub::{HubCatalogue, UreqHubTransport},
    homebrew_library::{HomebrewPaths, Receipt, installed},
};
use eframe::egui;
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{
        Arc, Weak,
        mpsc::{self, Receiver, TryRecvError},
    },
};

mod github;
mod library;
mod view;

use crate::ui::{
    components::{self as widgets, StatusTone},
    theme,
};
use library::{Change, Job, Pictures};
use view::{Availability, Entry, FileOffer, Filter};

const BUILTIN_SOURCE: &str = "Built into EmuWiz";
const ABOUT: &str = "Free games made by independent developers. EmuWiz downloads the ones it has checked against their developer's own site. For anything else it links to the official page.";
const CLAIMS: &str = "Titles, platforms, licences and links are the catalogue's claims, not verified game identity. A download is checked to be a real game for its system before it is added.";
const NETWORK_NOTE: &str =
    "Contacts api.github.com only when you press the button, and reads release details only.";
const HUB_NOTE: &str = "Contacts hh3.gbdev.io once and saves the list for offline browsing.";
const PICTURES_NOTE: &str =
    "Fetches the pictures of the games on screen from hh3.gbdev.io and keeps them.";
const ROW_HEIGHT: f32 = 62.0;
const TWO_COLUMNS: f32 = 860.0;

type Loading<T> = Option<Receiver<Result<T, String>>>;
type InLibrary = (Weak<super::library::Library>, PathBuf, Option<usize>);
type HubLoad = (Vec<Entry>, u64, usize);

#[derive(Default)]
pub(super) struct State {
    builtin: Option<Result<Vec<Entry>, String>>,
    hub: Vec<Entry>,
    /// When the Hub list was fetched, and entries it holds that are not shown.
    hub_info: Option<(u64, usize)>,
    hub_loading: Loading<Option<HubLoad>>,
    hub_error: Option<String>,
    hub_started: bool,
    path: Option<PathBuf>,
    local: Vec<Entry>,
    loading: Loading<Vec<Entry>>,
    github: Vec<Entry>,
    github_pending: Option<github::Pending>,
    github_input: String,
    github_error: Option<String>,
    /// Developers' files found for a catalogue entry, by its key.
    releases: HashMap<String, Vec<FileOffer>>,
    feedback: Option<String>,
    entries: Vec<Entry>,
    platforms: Vec<String>,
    shown: Option<(Filter, Vec<usize>)>,
    filter: Filter,
    selected: Option<String>,
    installed: Vec<Receipt>,
    installed_keys: BTreeSet<String>,
    /// Waiting for the person to confirm.
    confirm: Option<(String, Change)>,
    /// The question has been scrolled into view.
    confirm_shown: bool,
    job: Option<Job>,
    result: Option<(bool, String)>,
    library_changed: bool,
    /// Where the selected download is in the library, for one library and path.
    in_library: Option<InLibrary>,
    pictures: Pictures,
}

fn builtin_entries() -> Result<Vec<Entry>, String> {
    entries_of(
        &LocalCatalogueProvider::bundled_starter(),
        BUILTIN_SOURCE,
        CatalogueOrigin::BuiltIn,
    )
}

fn entries_of(
    provider: &Result<
        LocalCatalogueProvider,
        archivefs_core::homebrew_catalogue::LocalCatalogueError,
    >,
    source: &str,
    origin: CatalogueOrigin,
) -> Result<Vec<Entry>, String> {
    let provider = provider.as_ref().map_err(|e| e.to_string())?;
    let projects = provider.discover_projects("").map_err(|e| e.to_string())?;
    projects
        .iter()
        .map(|p| {
            provider
                .record(&p.id)
                .map(|record| view::from_catalogue(record, source, origin))
                .map_err(|e| e.to_string())
        })
        .collect()
}

/// A finished worker's answer, or `None` while it is still running.
fn finished<T>(slot: &mut Loading<T>, stopped: &str) -> Option<Result<T, String>> {
    let result = match slot.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => Err(stopped.into()),
    };
    *slot = None;
    Some(result)
}

impl State {
    fn load_local(&mut self, path: PathBuf, context: &egui::Context) {
        // Dropping the old receiver prevents a late result replacing this selection.
        self.local.clear();
        self.rebuild();
        self.feedback = None;
        self.path = Some(path.clone());
        let (tx, rx) = mpsc::channel();
        self.loading = Some(rx);
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let source = format!("Catalogue file {}", path.display());
            let result = entries_of(
                &LocalCatalogueProvider::from_path(&path),
                &source,
                CatalogueOrigin::OpenedFile,
            );
            let _ = tx.send(result);
            context.request_repaint();
        });
    }

    /// The saved Hub list, or a fresh one when the person asked for it.
    fn load_hub(&mut self, fetch: bool, context: &egui::Context) {
        if self.hub_loading.is_some() {
            return;
        }
        self.hub_error = None;
        let (tx, rx) = mpsc::channel();
        self.hub_loading = Some(rx);
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let result = HomebrewPaths::default_location().and_then(|paths| {
                let saved = paths.hub_catalogue();
                let hub = if fetch {
                    HubCatalogue::refresh(&UreqHubTransport::new(), &saved, library::now_unix())
                        .map(Some)
                } else {
                    HubCatalogue::load_saved(&saved)
                };
                hub.map(|hub| {
                    hub.map(|hub| {
                        (
                            hub.entries().map(view::from_hub).collect(),
                            hub.fetched_at_unix,
                            hub.not_shown,
                        )
                    })
                })
                .map_err(|e| e.to_string())
            });
            let _ = tx.send(result);
            context.request_repaint();
        });
    }

    fn start_github(&mut self, repository: String, from: Option<Entry>, context: &egui::Context) {
        if self.github_pending.is_some() {
            self.github_error =
                Some("A GitHub lookup is already running; wait or stop it first.".into());
            return;
        }
        self.github_error = None;
        self.github_pending = Some(github::start(repository, from, context));
    }

    /// Runs on every frame, whatever page is open.
    pub(super) fn poll(&mut self) {
        if let Some(result) = finished(
            &mut self.loading,
            "Catalogue reader stopped. Choose the file again.",
        ) {
            match result {
                Ok(entries) => {
                    self.local = entries;
                    self.rebuild();
                }
                Err(error) => self.feedback = Some(view::clean(&error)),
            }
        }
        if let Some(result) = finished(&mut self.hub_loading, "The catalogue reader stopped.") {
            match result {
                Ok(Some((entries, fetched, not_shown))) => {
                    self.hub = entries;
                    self.hub_info = Some((fetched, not_shown));
                    // Decided from the old list.
                    self.releases.clear();
                    self.confirm = None;
                    self.github_pending = None;
                    self.rebuild();
                }
                Ok(None) => {}
                // A list already on screen stays.
                Err(error) => self.hub_error = Some(view::clean(&error)),
            }
        }
        if let Some(pending) = &self.github_pending {
            let result = match pending.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("The lookup stopped unexpectedly.".into()))
                }
            };
            if let Some(result) = result {
                let name = pending.repository.clone();
                self.github_pending = None;
                self.apply_github(&name, result);
            }
        }
        if let Some(job) = &self.job {
            let result = match job.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("It stopped before finishing. Try again.".into()))
                }
            };
            if let Some(result) = result {
                let title = job.change.title().to_string();
                self.job = None;
                // Even a failure may have added the file: show what is true now.
                self.library_changed = true;
                self.reload_installed();
                self.result = Some(match result {
                    Ok(done) => {
                        let mut text = done.text;
                        if let Some(Err(error)) = done.folders.map(library::register_artwork) {
                            text.push_str(&format!(" {error}"));
                        }
                        (true, text)
                    }
                    Err(error) => (false, view::clean_long(&format!("{title}: {error}"))),
                });
            }
        }
    }

    fn apply_github(&mut self, repository: &str, result: Result<github::Found, String>) {
        match result {
            Ok(found) => {
                self.github_error = None;
                match found.developer {
                    Some((key, files)) => {
                        self.releases.insert(key, files);
                    }
                    None => {
                        self.selected = Some(found.entry.key.clone());
                        self.github.retain(|e| e.key != found.entry.key);
                        self.github.insert(0, found.entry);
                        self.rebuild();
                    }
                }
            }
            Err(error) => self.github_error = Some(view::clean(&format!("{repository}: {error}"))),
        }
    }

    fn rebuild(&mut self) {
        let mut all = Vec::new();
        if let Some(Ok(builtin)) = &self.builtin {
            all.extend(builtin.iter().cloned());
        }
        all.extend(self.hub.iter().cloned());
        all.extend(self.local.iter().cloned());
        all.extend(self.github.iter().cloned());
        all.sort_by_cached_key(|e| e.title.to_lowercase());
        let platforms: BTreeSet<String> = all.iter().flat_map(|e| e.platforms.clone()).collect();
        self.platforms = platforms.into_iter().collect();
        self.entries = all;
        self.match_installed();
    }

    fn reload_installed(&mut self) {
        match HomebrewPaths::default_location().and_then(|paths| installed(&paths)) {
            Ok(receipts) => self.installed = receipts,
            Err(error) => self.result = Some((false, error)),
        }
        self.match_installed();
    }

    fn match_installed(&mut self) {
        self.installed_keys = self
            .entries
            .iter()
            .filter(|e| self.receipt(e).is_some())
            .map(|e| e.key.clone())
            .collect();
        self.shown = None;
    }

    fn receipt(&self, entry: &Entry) -> Option<&Receipt> {
        let (origin, project) = entry.project.as_ref()?;
        // A file may call itself anything, including another catalogue's game.
        if *origin == CatalogueOrigin::OpenedFile {
            return None;
        }
        self.installed.iter().rfind(|r| r.project == project.id)
    }

    /// A download or removal is running: no other library writer may start.
    pub(super) fn changing_library(&self) -> bool {
        self.job.is_some()
    }

    pub(super) fn take_library_changed(&mut self) -> bool {
        std::mem::take(&mut self.library_changed)
    }

    fn open(&mut self, context: &egui::Context) {
        if self.builtin.is_none() {
            self.builtin = Some(builtin_entries());
            self.reload_installed();
            self.rebuild();
        }
        if !self.hub_started {
            self.hub_started = true;
            self.load_hub(false, context);
        }
    }
}

impl super::App {
    pub(super) fn homebrew_page(&mut self, ui: &mut egui::Ui) {
        // The page's own state is taken out so Play can use the whole app.
        let mut state = std::mem::take(&mut self.tools.homebrew_browser);
        state.poll();
        state.open(ui.ctx());
        state.pictures.poll(ui.ctx());
        let busy = self.homebrew_busy();
        let mut cache = state.in_library.take();
        show(ui, &mut state, &mut |ui, what| match what {
            Ask::Busy => busy,
            Ask::Play(receipt) => {
                self.homebrew_play(ui, receipt, &mut cache);
                None
            }
        });
        state.in_library = cache;
        self.tools.homebrew_browser = state;
    }

    /// Why a game cannot be added or taken out right now.
    fn homebrew_busy(&self) -> Option<&'static str> {
        if self.load_job.is_some() {
            Some("Your library is being read. Try again when it has finished.")
        } else if self.database_recovery.working() || self.tools.database.upgrading() {
            Some("The library database is being worked on. Try again when it has finished.")
        } else if self.native_catalogue_writer_busy() {
            Some("A Sources action is still running. Try again when it has finished.")
        } else if self.folder_check.organise.busy() {
            Some("Games are being moved. Try again when it has finished.")
        } else {
            None
        }
    }

    /// The Library's own Play controls for a downloaded game.
    fn homebrew_play(
        &mut self,
        ui: &mut egui::Ui,
        receipt: &Receipt,
        cache: &mut Option<InLibrary>,
    ) {
        let library = self.library.clone();
        let found = in_library(cache, &library, &receipt.path);
        match found.and_then(|index| library.games.get(index)) {
            Some(game) => {
                let width = ui.available_width().min(460.0);
                Self::play_row(self, ui, game, width, true);
            }
            None if self.load_job.is_some() => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading your library…");
                });
            }
            None => {
                ui.label("The file was downloaded but is not in the game list yet.");
                if ui.button("Read the library again").clicked() {
                    self.load(false);
                }
            }
        }
    }
}

/// Searched once per library and path, not every frame.
fn in_library(
    cache: &mut Option<InLibrary>,
    library: &Arc<super::library::Library>,
    path: &std::path::Path,
) -> Option<usize> {
    let current = Arc::downgrade(library);
    match cache {
        Some((of, at, found)) if of.ptr_eq(&current) && at == path => *found,
        _ => {
            let found = library
                .games
                .iter()
                .position(|game| game.archive.absolute_path == path);
            *cache = Some((current, path.to_path_buf(), found));
            found
        }
    }
}

/// What the page asks of the app around it.
enum Ask<'a> {
    Busy,
    Play(&'a Receipt),
}

type App<'a> = dyn FnMut(&mut egui::Ui, Ask<'_>) -> Option<&'static str> + 'a;

fn show(ui: &mut egui::Ui, state: &mut State, app: &mut App<'_>) {
    ui.label(egui::RichText::new(ABOUT).color(theme::muted(ui)));
    if let Some(Err(error)) = &state.builtin {
        ui.colored_label(
            theme::danger(ui),
            format!("Built-in catalogue unavailable: {error}"),
        );
    }
    hub_row(ui, state);
    if let Some((ok, text)) = state.result.clone() {
        ui.horizontal_wrapped(|ui| {
            let colour = if ok {
                theme::success(ui)
            } else {
                theme::danger(ui)
            };
            ui.colored_label(colour, text);
            if ui.small_button("Dismiss").clicked() {
                state.result = None;
            }
        });
    }
    if let Some(job) = &state.job {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(match &job.change {
                Change::Add { entry, .. } => format!("Downloading and adding {}…", entry.title),
                Change::TakeOut(receipt) => format!("Taking {} out…", receipt.title),
            });
        });
    }
    filters(ui, state);

    if state.shown.as_ref().map(|(filter, _)| filter) != Some(&state.filter) {
        let found = view::filter(&state.entries, &state.filter, &state.installed_keys);
        state.shown = Some((state.filter.clone(), found));
    }
    let found = state
        .shown
        .as_ref()
        .map(|(_, found)| found.clone())
        .unwrap_or_default();
    ui.label(format!("{} of {} titles", found.len(), state.entries.len()));
    // A choice the filters hide is no longer on the page.
    let visible = |key: &str| found.iter().any(|&i| state.entries[i].key == key);
    if !state.selected.as_deref().is_some_and(visible) {
        state.selected = found.first().map(|&i| state.entries[i].key.clone());
    }
    let height = (ui.ctx().screen_rect().bottom() - ui.cursor().top() - 60.0).max(340.0);
    let width = ui.available_width();
    if width >= TWO_COLUMNS {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(width * 0.42, height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| list(ui, state, &found, height),
            );
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .min_scrolled_height(200.0)
                    .id_salt("homebrew_details")
                    .max_height(height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| selected(ui, state, app));
            });
        });
    } else {
        list(ui, state, &found, (height * 0.5).max(200.0));
        ui.separator();
        selected(ui, state, app);
    }
    ui.add_space(theme::SPACE_SM);
    other_sources(ui, state);
}

fn hub_row(ui: &mut egui::Ui, state: &mut State) {
    ui.horizontal_wrapped(|ui| {
        match state.hub_info {
            Some((fetched, not_shown)) => {
                let days = library::now_unix().saturating_sub(fetched) / 86_400;
                let age = match days {
                    0 => "today".to_string(),
                    1 => "yesterday".to_string(),
                    n => format!("{n} days ago"),
                };
                ui.label(format!(
                    "Homebrew Hub: {} titles, fetched {age}.",
                    state.hub.len()
                ));
                if not_shown > 0 {
                    ui.label(format!("{not_shown} more are not shown."));
                }
            }
            None if state.hub_loading.is_none() => {
                ui.label("Get the Homebrew Hub list: over 1,600 Game Boy, Game Boy Color, Game Boy Advance and NES titles.");
            }
            None => {}
        }
        let label = if state.hub_info.is_some() {
            "Refresh list"
        } else {
            "Get the list"
        };
        if ui
            .add_enabled(state.hub_loading.is_none(), egui::Button::new(label))
            .on_hover_text(HUB_NOTE)
            .clicked()
        {
            state.load_hub(true, ui.ctx());
        }
        if state.hub_loading.is_some() {
            ui.spinner();
        }
        ui.checkbox(&mut state.pictures.enabled, "Show pictures")
            .on_hover_text(PICTURES_NOTE);
    });
    if let Some(error) = &state.hub_error {
        ui.colored_label(theme::warning(ui), error);
    }
}

fn filters(ui: &mut egui::Ui, state: &mut State) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Search");
        crate::gui_v2::shortcuts::register_search(
            &ui.add(
                egui::TextEdit::singleline(&mut state.filter.query)
                    .hint_text("Title, developer or tag")
                    .desired_width(220.0),
            ),
        );
        egui::ComboBox::from_id_salt("homebrew_platform")
            .selected_text(
                state
                    .filter
                    .platform
                    .as_deref()
                    .map_or("Any platform", archivefs_core::platform::display_name_for),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.filter.platform, None, "Any platform");
                for platform in &state.platforms {
                    ui.selectable_value(
                        &mut state.filter.platform,
                        Some(platform.clone()),
                        archivefs_core::platform::display_name_for(platform),
                    );
                }
            });
        egui::ComboBox::from_id_salt("homebrew_kind")
            .selected_text(state.filter.kind.map_or("Any kind", HomebrewKind::label))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.filter.kind, None, "Any kind");
                for kind in HomebrewKind::ALL {
                    ui.selectable_value(&mut state.filter.kind, Some(kind), kind.label());
                }
            });
        egui::ComboBox::from_id_salt("homebrew_availability")
            .width(190.0)
            .selected_text(state.filter.availability.label())
            .show_ui(ui, |ui| {
                for choice in Availability::ALL {
                    ui.selectable_value(&mut state.filter.availability, choice, choice.label());
                }
            });
    });
}

fn list(ui: &mut egui::Ui, state: &mut State, found: &[usize], height: f32) {
    if found.is_empty() {
        ui.label("Nothing matches. Clear the search or change the filters.");
        return;
    }
    let spacing = ui.spacing().item_spacing.y;
    egui::ScrollArea::vertical()
        .min_scrolled_height(200.0)
        .id_salt("homebrew_entries")
        .max_height(height)
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT - spacing, found.len(), |ui, rows| {
            for &index in &found[rows] {
                let entry = &state.entries[index];
                let picture = entry
                    .picture_urls
                    .first()
                    .and_then(|url| state.pictures.get(url, ui.ctx()));
                let chosen = state.selected.as_deref() == Some(entry.key.as_str());
                let here = if state.installed_keys.contains(&entry.key) {
                    "Downloaded"
                } else if entry.can_download() {
                    "Download here"
                } else {
                    "Official page"
                };
                if row(ui, entry, here, picture, chosen).clicked() {
                    state.selected = Some(entry.key.clone());
                    state.confirm = None;
                }
            }
        });
}

fn row(
    ui: &mut egui::Ui,
    entry: &Entry,
    here: &str,
    picture: Option<&egui::TextureHandle>,
    chosen: bool,
) -> egui::Response {
    let size = egui::vec2(
        ui.available_width(),
        ROW_HEIGHT - ui.spacing().item_spacing.y,
    );
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let developer = entry.developers.first().map_or("", String::as_str);
    let mut facts: Vec<&str> = entry.platforms.iter().take(2).map(String::as_str).collect();
    facts.push(entry.kind.label());
    facts.push(here);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            chosen,
            format!("{}, {}", entry.title, facts.join(", ")),
        )
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let visuals = ui.style().interact_selectable(&response, chosen);
    if chosen || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 6.0, visuals.bg_fill);
    }
    let thumb = egui::Rect::from_min_size(
        rect.min + egui::vec2(5.0, 5.0),
        egui::Vec2::splat(rect.height() - 10.0),
    );
    ui.painter().rect_filled(thumb, 4.0, theme::deep_fill(ui));
    if let Some(texture) = picture {
        paint(ui, texture, thumb);
    }
    let left = thumb.right() + 10.0;
    let wide = rect.right() - left - 6.0;
    let line = |y: f32, text: &str, size: f32, colour: egui::Color32| {
        let font = egui::FontId::proportional(size);
        let text = crate::gui_v2::title_fit::fit(ui, text, &font, wide);
        ui.painter().text(
            egui::pos2(left, rect.top() + y),
            egui::Align2::LEFT_TOP,
            text,
            font,
            colour,
        );
    };
    let muted = if chosen {
        visuals.text_color()
    } else {
        theme::muted(ui)
    };
    line(4.0, &entry.title, 15.0, visuals.text_color());
    if !developer.is_empty() {
        line(22.0, developer, 12.5, muted);
    }
    line(38.0, &facts.join(" · "), 12.5, muted);
    response
}

/// The whole picture, centred, without stretching.
fn paint(ui: &egui::Ui, texture: &egui::TextureHandle, area: egui::Rect) {
    let size = texture.size_vec2();
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let rect = egui::Rect::from_center_size(area.center(), size * scale);
    ui.painter().image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

fn selected(ui: &mut egui::Ui, state: &mut State, app: &mut App<'_>) {
    let Some(entry) = state
        .selected
        .as_ref()
        .and_then(|key| state.entries.iter().find(|e| &e.key == key))
        .cloned()
    else {
        ui.label("Choose a game to see its details.");
        return;
    };
    ui.push_id(&entry.key, |ui| details(ui, state, &entry, app));
}

fn details(ui: &mut egui::Ui, state: &mut State, entry: &Entry, app: &mut App<'_>) {
    ui.horizontal_top(|ui| {
        let picture = entry
            .picture_urls
            .first()
            .and_then(|url| state.pictures.get(url, ui.ctx()));
        if let Some(texture) = picture {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(180.0, 150.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 6.0, theme::deep_fill(ui));
            paint(ui, texture, rect);
        }
        ui.vertical(|ui| {
            ui.add(egui::Label::new(theme::section_title(&entry.title)).wrap());
            if !entry.developers.is_empty() {
                ui.add(egui::Label::new(format!("By {}", entry.developers.join(", "))).wrap());
            }
            if let Some(released) = &entry.released {
                ui.label(format!("Released {released}"));
            }
            ui.horizontal_wrapped(|ui| {
                let tone = match entry.kind {
                    HomebrewKind::Free => StatusTone::Success,
                    HomebrewKind::Commercial => StatusTone::Warning,
                    _ => StatusTone::Info,
                };
                widgets::status_badge(ui, entry.kind.label(), tone);
            });
            let platforms: Vec<&str> = entry.platforms.iter().map(String::as_str).collect();
            widgets::info_chip_row(ui, &platforms);
            for note in &entry.notes {
                ui.colored_label(theme::warning(ui), *note);
            }
        });
    });
    ui.add_space(theme::SPACE_SM);
    actions(ui, state, entry, app);
    ui.add_space(theme::SPACE_SM);
    if let Some(summary) = &entry.summary {
        ui.add(egui::Label::new(summary).wrap());
    } else {
        ui.label(egui::RichText::new("No description is recorded.").color(theme::muted(ui)));
    }
    if !entry.tags.is_empty() {
        let tags: Vec<&str> = entry.tags.iter().take(10).map(String::as_str).collect();
        widgets::info_chip_row(ui, &tags);
    }
    for url in entry.picture_urls.iter().skip(1).take(4) {
        if let Some(texture) = state.pictures.get(url, ui.ctx()) {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(240.0, 180.0), egui::Sense::hover());
            paint(ui, texture, rect);
        }
    }
    widgets::technical_details(ui, "homebrew_technical", |ui| {
        ui.label(CLAIMS);
        ui.label(format!("Source: {}", entry.source));
        ui.label(format!("Listing: {}", entry.source_page_url));
        ui.strong("Versions and files");
        if entry.releases.is_empty() {
            ui.label("None recorded.");
        }
        for release in &entry.releases {
            ui.label(&release.label);
            for build in &release.builds {
                ui.small(build);
            }
        }
        ui.strong("Licence");
        for line in &entry.licence {
            ui.label(line);
        }
        ui.strong("Platform");
        for line in &entry.compatibility {
            ui.label(line);
        }
        ui.strong("Provenance");
        for line in &entry.provenance {
            ui.small(line);
        }
        if let Some(receipt) = state.receipt(entry) {
            ui.strong("Your download");
            ui.small(format!("File: {}", receipt.path.display()));
            ui.small(format!("From: {}", receipt.source_url));
            ui.small(format!("Offered: {}", receipt.licence_basis));
            ui.small(format!("Shown by: {}", receipt.evidence));
            ui.small(format!(
                "{} bytes, SHA-256 {}",
                receipt.size_bytes, receipt.sha256
            ));
        }
    });
}

fn actions(ui: &mut egui::Ui, state: &mut State, entry: &Entry, app: &mut App<'_>) {
    let receipt = state.receipt(entry).cloned();
    if let Some(receipt) = &receipt {
        ui.colored_label(theme::success(ui), "In your library folder.");
        app(ui, Ask::Play(receipt));
    }
    // A question asked about another game is not answered here.
    if state
        .confirm
        .as_ref()
        .is_some_and(|(key, _)| *key != entry.key)
    {
        state.confirm = None;
    }
    if state.confirm.is_some() {
        confirm(ui, state, app);
        return;
    }
    state.confirm_shown = false;
    let busy = app(ui, Ask::Busy).or(state
        .job
        .is_some()
        .then_some("Another game is in progress."));
    let checked = state.releases.get(&entry.key);
    let mut offered = false;
    for offer in checked
        .into_iter()
        .flatten()
        .filter(|_| entry.can_download())
        .take(24)
    {
        let Decision::Allowed(approved) = &offer.decision else {
            continue;
        };
        let label = match &offer.release {
            Some(release) => format!("Download {} ({release})", offer.filename),
            None => format!("Download {}", offer.filename),
        };
        let button = if offered || receipt.is_some() {
            egui::Button::new(label)
        } else {
            egui::Button::new(label).fill(theme::primary_action_fill(ui))
        };
        offered = true;
        let mut response = ui.add_enabled(busy.is_none(), button);
        if let Some(reason) = busy {
            response = response.on_disabled_hover_text(reason);
        }
        if response.clicked() {
            let change = Change::Add {
                entry: Box::new(entry.clone()),
                approved: approved.clone(),
            };
            state.confirm = Some((entry.key.clone(), change));
        }
    }
    if !offered && let Some(files) = checked {
        let why = files.iter().find_map(|offer| match &offer.decision {
            Decision::OfficialPage(reason) => Some(reason.as_str()),
            Decision::Allowed(_) => None,
        });
        ui.label(why.unwrap_or("The developer's releases hold no game file EmuWiz can add."));
    }
    match entry.trusted.filter(|_| entry.can_download()) {
        Some(source) => {
            let label = if receipt.is_some() {
                "Look for other versions"
            } else {
                "Get it from the developer…"
            };
            ui.horizontal_wrapped(|ui| {
                let button = egui::Button::new(label);
                let button = if offered || receipt.is_some() {
                    button
                } else {
                    button.fill(theme::primary_action_fill(ui))
                };
                if ui
                    .add_enabled(state.github_pending.is_none(), button)
                    .on_hover_text(format!("{}. {NETWORK_NOTE}", source.repository))
                    .clicked()
                {
                    state.start_github(source.repository.into(), Some(entry.clone()), ui.ctx());
                }
                if state.github_pending.is_some() {
                    ui.spinner();
                }
            });
            if let Some(error) = &state.github_error {
                ui.colored_label(theme::warning(ui), error);
            }
            ui.horizontal_wrapped(|ui| {
                ui.small(format!(
                    "{} (checked {}).",
                    source.evidence_says, source.checked_on
                ));
                ui.hyperlink_to("Developer's page", source.evidence);
            });
        }
        None => {
            ui.add(egui::Label::new(entry.refusal()).wrap());
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.hyperlink_to("Open the official page", entry.page());
        if entry.page() != entry.source_page_url {
            ui.hyperlink_to("Open the catalogue page", &entry.source_page_url);
        }
    });
    if let Some(receipt) = receipt
        && ui
            .add_enabled(busy.is_none(), egui::Button::new("Take out of library…"))
            .clicked()
    {
        state.confirm = Some((entry.key.clone(), Change::TakeOut(Box::new(receipt))));
    }
}

fn confirm(ui: &mut egui::Ui, state: &mut State, app: &mut App<'_>) {
    let Some((_, change)) = state.confirm.clone() else {
        return;
    };
    let busy = app(ui, Ask::Busy).is_some() || state.job.is_some();
    let mut answer = None;
    widgets::card(ui, |ui| {
        let action = match &change {
            Change::Add { entry, approved } => {
                ui.strong(format!("Download {}?", entry.title));
                let size = approved
                    .size()
                    .map_or("size not stated".into(), |b| format!("{b} bytes"));
                ui.add(egui::Label::new(format!("{} ({size})", approved.filename())).wrap());
                ui.add(egui::Label::new(format!("From {}", approved.url())).wrap());
                ui.add(egui::Label::new(format!("{}.", approved.basis())).wrap());
                if !entry.picture_urls.is_empty() {
                    ui.label("Up to two of its pictures are fetched from hh3.gbdev.io.");
                }
                ui.label("EmuWiz checks the file, saves it in its own Homebrew folder and adds it to your library. Nothing is replaced.");
                "Download and add"
            }
            Change::TakeOut(receipt) => {
                ui.strong(format!("Take {} out of your library?", receipt.title));
                ui.label("Its file is moved to EmuWiz's removed homebrew folder and kept. Saves are not touched.");
                "Take out"
            }
        };
        let buttons = ui.horizontal(|ui| {
            let yes = egui::Button::new(action).fill(theme::primary_action_fill(ui));
            if ui.add_enabled(!busy, yes).clicked() {
                answer = Some(true);
            }
            if ui.button("Cancel").clicked() {
                answer = Some(false);
            }
        });
        // Shown once, so the page can still be scrolled.
        if !std::mem::replace(&mut state.confirm_shown, true) {
            buttons.response.scroll_to_me(Some(egui::Align::Max));
        }
    });
    match answer {
        Some(true) => {
            state.confirm = None;
            state.result = None;
            state.job = Some(library::start(change, ui.ctx()));
        }
        Some(false) => state.confirm = None,
        None => {}
    }
}

fn other_sources(ui: &mut egui::Ui, state: &mut State) {
    egui::CollapsingHeader::new("Other sources")
        .id_salt("homebrew_other_sources")
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let pick_clicked = ui
                    .add_enabled(
                        state.loading.is_none(),
                        egui::Button::new("Open a catalogue file…"),
                    )
                    .clicked();
                if let Some(path) = crate::ui::picker::Dialog::new()
                    .add_filter("Catalogue", &["json"])
                    .pick_file_if(ui.ctx(), pick_clicked)
                {
                    state.load_local(path, ui.ctx());
                }
                if ui
                    .add_enabled(
                        state.loading.is_none() && state.path.is_some(),
                        egui::Button::new("Reload file"),
                    )
                    .clicked()
                    && let Some(path) = state.path.clone()
                {
                    state.load_local(path, ui.ctx());
                }
                if state.loading.is_some() {
                    ui.spinner();
                }
            });
            if let Some(error) = &state.feedback {
                ui.colored_label(theme::danger(ui), error);
            }
            ui.horizontal_wrapped(|ui| {
                ui.label("GitHub repository (owner/name)");
                ui.text_edit_singleline(&mut state.github_input);
                let ready = state.github_pending.is_none() && !state.github_input.trim().is_empty();
                if ui
                    .add_enabled(ready, egui::Button::new("Look up releases"))
                    .clicked()
                {
                    let repository = state.github_input.trim().to_string();
                    state.start_github(repository, None, ui.ctx());
                }
                if state.github_pending.is_some() {
                    ui.spinner();
                    if ui.button("Stop waiting").clicked() {
                        // Dropping the receiver discards the late result; the request
                        // already in flight finishes in the background within its timeout.
                        state.github_pending = None;
                    }
                }
            });
            ui.small(NETWORK_NOTE);
            if let Some(error) = &state.github_error {
                ui.colored_label(theme::danger(ui), error);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(state: &mut State) {
        let context = egui::Context::default();
        crate::gui_v2::readable_style(&context);
        let _ = context.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                // The page as a person sees it, with no list saved yet.
                state.hub_started = true;
                state.poll();
                state.open(ui.ctx());
                show(ui, state, &mut |_, _| None)
            });
        });
    }

    #[test]
    fn builtin_catalogue_is_browsable_offline_with_no_file_or_network() {
        archivefs_core::test_environment::isolate_test_data();
        let mut state = State::default();
        render(&mut state);
        let entries = &state.entries;
        assert!(!entries.is_empty());
        assert!(entries.iter().all(|e| e.source == BUILTIN_SOURCE));
        assert!(state.github_pending.is_none() && state.loading.is_none());
        assert!(state.github.is_empty());
    }

    #[test]
    fn a_second_lookup_while_one_runs_is_refused_with_a_message() {
        let (_tx, rx) = mpsc::channel();
        let mut state = State {
            github_pending: Some(github::Pending {
                repository: "a/b".into(),
                receiver: rx,
            }),
            ..Default::default()
        };
        state.start_github("c/d".into(), None, &egui::Context::default());
        assert_eq!(state.github_pending.as_ref().unwrap().repository, "a/b");
        assert!(
            state
                .github_error
                .as_deref()
                .unwrap()
                .contains("already running")
        );
    }

    fn hub_state() -> State {
        archivefs_core::test_environment::isolate_test_data();
        let hub = HubCatalogue::from_response(
            &serde_json::json!({"results": 2, "entries": [
                {"slug": "annalog", "title": "Free Game", "developer": "Ada", "platform": "NES",
                 "typetag": "game", "license": "MIT", "basepath": "database-nes",
                 "files": [{"filename": "f.nes", "default": true}], "screenshots": ["a.png"]},
                {"slug": "sold", "title": "Sold Game", "platform": "GBA", "typetag": "game",
                 "commercial": true, "website": "https://shop.example/", "basepath": "database-gba",
                 "files": [{"filename": "s.gba", "default": true}], "screenshots": []}]}),
            1,
        )
        .unwrap();
        State {
            hub: hub.entries().map(view::from_hub).collect(),
            hub_info: Some((1, 0)),
            ..Default::default()
        }
    }

    fn approved(entry: &Entry) -> Box<archivefs_core::homebrew_acquire::ApprovedDownload> {
        let source = entry.trusted.unwrap();
        let facts = archivefs_core::homebrew_github::GithubRepositoryFacts {
            repository_id: source.repository_id,
            full_name: source.repository.into(),
            html_url: format!("https://github.com/{}", source.repository),
            spdx_id: source.licence.map(str::to_string),
            own_terms: false,
            fork: false,
        };
        let mut listing = archivefs_core::homebrew_artifact::HomebrewArtifactListing {
            project: entry.project.as_ref().unwrap().1.id.clone(),
            release: Some(Default::default()),
            artifacts: Vec::new(),
        };
        listing
            .artifacts
            .push(archivefs_core::homebrew_artifact::HomebrewArtifact {
                provider_asset_id: "1".into(),
                filename: "f.nes".into(),
                size_bytes: Some(1),
                acquisition: archivefs_core::homebrew_artifact::ArtifactAcquisition {
                    source_page_url: facts.html_url.clone(),
                    link_url: Some(format!("{}/releases/download/v1/f.nes", facts.html_url)),
                    mode:
                        archivefs_core::homebrew_artifact::ArtifactAcquisitionMode::BrowserRequired,
                },
                provider_digest: None,
                platform_claims: vec![archivefs_core::homebrew_artifact::PlatformClaim {
                    platform: "NES".into(),
                    evidence: archivefs_core::homebrew_artifact::PlatformClaimEvidence::Extension(
                        "nes".into(),
                    ),
                }],
                rights: Default::default(),
            });
        match view::developer_files(entry, &facts, &[listing])
            .remove(0)
            .decision
        {
            Decision::Allowed(approved) => approved,
            Decision::OfficialPage(reason) => panic!("{reason}"),
        }
    }

    fn texts(state: &mut State, select: &str) -> String {
        state.selected = Some(select.into());
        let context = egui::Context::default();
        crate::gui_v2::readable_style(&context);
        let mut text = String::new();
        for _ in 0..2 {
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 900.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        state.hub_started = true;
                        state.open(ui.ctx());
                        show(ui, state, &mut |_, _| None);
                    });
                },
            );
            text.clear();
            fn collect(shape: &egui::Shape, out: &mut String) {
                match shape {
                    egui::Shape::Text(t) => {
                        out.push_str(t.galley.text());
                        out.push('\n');
                    }
                    egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                    _ => {}
                }
            }
            for shape in &output.shapes {
                collect(&shape.shape, &mut text);
            }
        }
        text
    }

    /// Where each text is painted, after the page has settled.
    fn painted(state: &mut State, height: f32) -> HashMap<String, egui::Pos2> {
        fn collect(shape: &egui::Shape, out: &mut HashMap<String, egui::Pos2>) {
            match shape {
                egui::Shape::Text(t) => {
                    out.entry(t.galley.text().into()).or_insert(t.pos);
                }
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let context = egui::Context::default();
        crate::gui_v2::readable_style(&context);
        let mut at = HashMap::new();
        for frame in 0..60 {
            let output = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, height),
                    )),
                    time: Some(f64::from(frame) / 30.0),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        state.hub_started = true;
                        state.open(ui.ctx());
                        show(ui, state, &mut |_, _| None);
                    });
                },
            );
            at.clear();
            for shape in &output.shapes {
                collect(&shape.shape, &mut at);
            }
        }
        at
    }

    #[test]
    fn the_confirmation_buttons_are_scrolled_into_view() {
        let mut state = hub_state();
        texts(&mut state, "homebrew-hub/annalog");
        let entry = state
            .entries
            .iter()
            .find(|e| e.title == "Free Game")
            .unwrap()
            .clone();
        let approved = approved(&entry);
        let change = Change::Add {
            entry: Box::new(entry.clone()),
            approved,
        };
        state.confirm = Some((entry.key, change));
        let at = painted(&mut state, 620.0);
        let y = at["Download and add"].y;
        assert!(y > 0.0 && y + 20.0 < 620.0, "{y}");
    }

    #[test]
    fn rows_are_stacked_beside_the_details() {
        let mut state = hub_state();
        let at = painted(&mut state, 900.0);
        let rows: Vec<egui::Pos2> = ["Free Game", "Nova the Squirrel", "Sold Game"]
            .iter()
            .map(|title| at[*title])
            .collect();
        for pair in rows.windows(2) {
            assert_eq!(pair[0].x, pair[1].x, "{rows:?}");
            assert!(pair[0].y + 40.0 < pair[1].y, "{rows:?}");
        }
    }

    #[test]
    fn a_free_game_offers_a_download_and_the_question_names_the_file() {
        let mut state = hub_state();
        let text = texts(&mut state, "homebrew-hub/annalog");
        for expected in [
            "Free Game",
            "By Ada",
            "NES",
            "Get it from the developer…",
            "Open the official page",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        let entry = state
            .entries
            .iter()
            .find(|e| e.title == "Free Game")
            .unwrap()
            .clone();
        let approved = approved(&entry);
        state.confirm = Some((
            entry.key.clone(),
            Change::Add {
                entry: Box::new(entry),
                approved,
            },
        ));
        let text = texts(&mut state, "homebrew-hub/annalog");
        assert!(
            text.contains("Download and add")
                && text.contains("https://github.com/mdsteele/annalog/releases/download/")
        );
        assert!(state.job.is_none(), "nothing starts until it is confirmed");
        // Another game's page never shows this question.
        let text = texts(&mut state, "homebrew-hub/sold");
        assert!(!text.contains("Download and add") && state.confirm.is_none());
    }

    #[test]
    fn a_sold_game_links_to_its_page_and_offers_no_download() {
        let mut state = hub_state();
        let text = texts(&mut state, "homebrew-hub/sold");
        assert!(text.contains("sold by its developer") && text.contains("Open the official page"));
        assert!(!text.contains("Download s.gba"));
        assert!(!text.contains("Get it from the developer"));
    }

    #[test]
    fn a_failed_change_is_shown_and_the_library_is_read_again() {
        let mut state = hub_state();
        state.open(&egui::Context::default());
        state.hub_started = true;
        let entry = state
            .entries
            .iter()
            .find(|e| e.title == "Free Game")
            .unwrap()
            .clone();
        let approved = approved(&entry);
        let (tx, receiver) = mpsc::channel();
        state.job = Some(Job {
            change: Change::Add {
                entry: Box::new(entry),
                approved,
            },
            receiver,
        });
        assert!(state.changing_library());
        tx.send(Err("offline".into())).unwrap();
        state.poll();
        assert!(!state.changing_library() && state.take_library_changed());
        assert!(!state.take_library_changed(), "read once");
        assert!(!state.result.as_ref().unwrap().0);
        assert!(texts(&mut state, "homebrew-hub/annalog").contains("offline"));
    }

    #[test]
    fn pictures_are_not_fetched_until_asked_for() {
        let mut state = hub_state();
        texts(&mut state, "homebrew-hub/annalog");
        let url = "https://hh3.gbdev.io/static/database-nes/entries/annalog/a.png";
        assert!(!state.pictures.enabled);
        assert!(state.pictures.get(url, &egui::Context::default()).is_none());
        assert!(!state.pictures.started(url));
    }

    #[test]
    fn rendering_never_starts_a_network_lookup() {
        let mut state = State {
            github_input: "owner/demo".into(),
            ..Default::default()
        };
        render(&mut state);
        render(&mut state);
        assert!(state.github_pending.is_none());
    }

    #[test]
    fn github_success_replaces_same_repository_and_error_is_kept_visible() {
        let mut state = State::default();
        let entry = |title: &str| {
            let mut e = builtin_entries().unwrap().remove(0);
            e.key = "github/1".into();
            e.title = title.into();
            e
        };
        state.apply_github(
            "o/r",
            Ok(github::Found {
                entry: entry("first"),
                developer: None,
            }),
        );
        state.apply_github(
            "o/r",
            Ok(github::Found {
                entry: entry("second"),
                developer: None,
            }),
        );
        assert_eq!(state.github.len(), 1);
        assert_eq!(state.github[0].title, "second");
        state.apply_github("o/r", Err("GitHub could not be reached: offline".into()));
        assert!(state.github_error.as_deref().unwrap().contains("offline"));
        assert_eq!(
            state.github.len(),
            1,
            "a failed lookup keeps earlier results"
        );
        render(&mut state);
    }

    #[test]
    fn replacement_load_clears_old_snapshot_and_ignores_old_receiver() {
        let (tx, rx) = mpsc::channel();
        let mut state = State {
            loading: Some(rx),
            local: builtin_entries().unwrap(),
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        state.load_local(dir.path().join("missing"), &egui::Context::default());
        assert!(tx.send(Err("old result".into())).is_err());
        assert!(state.local.is_empty());
    }

    #[test]
    fn local_file_is_read_only_and_leaves_its_directory_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalogue.json");
        let bytes = br#"{"schema_version":1,"provider":"local","records":[{"project":{"id":{"provider":"local","provider_id":"puzzle"},"title":"Moon Garden","summary":"A puzzle","source_page_url":"https://example.org/project"},"listings":[],"observations":[{"source_url":"https://example.org/project","observed_on":"2026-10-11","note":"Unverified fixture"}]}]}"#;
        std::fs::write(&path, bytes).unwrap();
        let entries = entries_of(
            &LocalCatalogueProvider::from_path(&path),
            "Local",
            CatalogueOrigin::OpenedFile,
        )
        .unwrap();
        assert_eq!(entries[0].title, "Moon Garden");
        assert_eq!(
            entries[0].compatibility,
            ["No platform claim recorded; compatibility is unknown."]
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn invalid_local_catalogue_reports_an_error_instead_of_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(
            entries_of(
                &LocalCatalogueProvider::from_path(&path),
                "Local",
                CatalogueOrigin::OpenedFile
            )
            .is_err()
        );
    }
}
