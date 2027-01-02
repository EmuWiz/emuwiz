//! The first screen of Home, after the owner's approved design: the hero
//! picture with two main buttons, a row of real figures, Recently Played
//! cards, Quick Actions and Mr Wizzy's line.
//!
//! Every figure, game and sentence comes from state the app already holds. A
//! figure that is not known yet says so instead of showing a zero.

use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, TryRecvError},
};
use std::time::{SystemTime, UNIX_EPOCH};

use archivefs_core::catalogue_health::{FolderFinding, FolderState};
use archivefs_core::dat::workflow_status::VerifiedNow;
use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Sense, Stroke, pos2, vec2};

use super::super::{
    App,
    backend::SpawnWorkerThread as _,
    guidance::GuidanceCategory,
    library::{CHECKING, NOT_READ, UNKNOWN_PLATFORM},
    media_sources::Kind,
    nav_groups::{self, NavIcon, paint_icon},
    played_page::{Filter, did_not_start},
    routes::{Route, Section, ToolPage},
    save_continuity_page::ShownSession,
};
use crate::ui::{components::blue_compact, neon, page_kit, theme, theme::blue};

pub(in crate::gui_v2) const HERO_TITLE: &str = "Play • Organise • Enhance";
const HERO_LINE: &str = "The all-in-one toolkit for your retro and modern game collection.";
pub(in crate::gui_v2) const OPEN_LIBRARY: &str = "Launch Game Library";
pub(in crate::gui_v2) const EXPLORE_TOOLS: &str = "Explore Tools";
pub(in crate::gui_v2) const RECENTLY_PLAYED: &str = "Recently Played";

/// EmuWiz's own picture: an original night scene with the owner's Mr Wizzy.
pub(in crate::gui_v2) const HERO: &[u8] = include_bytes!("../../../assets/emuwiz_home_hero.jpg");
/// The owner's Mr Wizzy, waist up on a clear background.
pub(super) const WIZZY: &[u8] = include_bytes!("../../../assets/emuwiz_home_wizzy.webp");

const GAP: f32 = 14.0;
/// Below this page width the hero's buttons stand under each other.
const HERO_STACKS: f32 = 480.0;
/// The least share of the hero's width the picture covers.
const ART_SHARE: f32 = 0.5;
const CARD_MIN_WIDTH: f32 = 164.0;
const CARD_MAX_WIDTH: f32 = 250.0;
const MAX_CARDS: usize = 8;
const TILE_MIN_WIDTH: f32 = 168.0;
pub(super) const ACTIONS_WIDTH: f32 = 290.0;
/// Page width from which Quick Actions stands beside the games.
pub(super) const TWO_COLUMNS: f32 = 860.0;

/// The Quick Actions, by sidebar entry, so a shortcut opens the same page as
/// its sidebar row. The words are the design's.
pub(in crate::gui_v2) const ACTIONS: [(&str, &str); 4] = [
    ("rename-games", "Rename Games"),
    ("cheats", "Find Cheats"),
    ("rosetta-museum", "ROSETTA Museum"),
    ("save-centre", "Save Centre"),
];

#[derive(Clone)]
enum Art {
    Loading(Arc<Mutex<Receiver<Option<egui::ColorImage>>>>),
    Ready(egui::TextureHandle),
    Unavailable,
}

/// A bundled picture, decoded once on a worker thread. `None` until then; its
/// place is kept and shows the plain surface.
pub(in crate::gui_v2) fn bundled_art(
    context: &egui::Context,
    name: &'static str,
    bytes: &'static [u8],
) -> Option<egui::TextureHandle> {
    let id = egui::Id::new(("v2_home_art", name));
    let art = context
        .data(|data| data.get_temp::<Art>(id))
        .unwrap_or_else(|| {
            let (sender, receiver) = mpsc::channel();
            let repaint = context.clone();
            let started = std::thread::Builder::new()
                .name("emuwiz-home-art".into())
                .spawn_worker_thread(move || {
                    let _ = sender.send(decode_art(bytes));
                    repaint.request_repaint();
                });
            if started.is_ok() {
                Art::Loading(Arc::new(Mutex::new(receiver)))
            } else {
                Art::Unavailable
            }
        });
    let next = match &art {
        Art::Loading(receiver) => {
            let answer = receiver
                .lock()
                .map_or(Err(TryRecvError::Disconnected), |receiver| {
                    receiver.try_recv()
                });
            match answer {
                Ok(Some(image)) => {
                    Art::Ready(context.load_texture(name, image, egui::TextureOptions::LINEAR))
                }
                Err(TryRecvError::Empty) => art,
                Ok(None) | Err(TryRecvError::Disconnected) => Art::Unavailable,
            }
        }
        Art::Ready(_) | Art::Unavailable => art,
    };
    let texture = match &next {
        Art::Ready(texture) => Some(texture.clone()),
        _ => None,
    };
    context.data_mut(|data| data.insert_temp(id, next));
    texture
}

pub(super) fn decode_art(bytes: &[u8]) -> Option<egui::ColorImage> {
    let image = image::load_from_memory(bytes).ok()?.into_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    ))
}

/// The hero's height for a page `width`: the picture keeps its shape, and a
/// small window keeps room for the games below.
pub(super) fn hero_height(width: f32, compact: bool) -> f32 {
    if width < HERO_STACKS {
        300.0
    } else if compact {
        208.0
    } else {
        // A wide page (a small scale) keeps it low, so the games stay in view.
        (width * 0.2).clamp(250.0, 310.0)
    }
}

pub(in crate::gui_v2) fn paint_hero(
    painter: &egui::Painter,
    rect: Rect,
    art: Option<&egui::TextureHandle>,
) {
    let radius = CornerRadius::same(neon::RADIUS);
    let base = blue::DEEP_BACKGROUND;
    painter.rect_filled(rect, radius, base);
    if let Some(texture) = art {
        let size = texture.size_vec2();
        // At least this share of the hero is picture. A wide hero crops the
        // bottom of it, a narrow one the left: Mr Wizzy stays in view.
        let natural = rect.height() * size.x / size.y;
        let shown = natural.max(rect.width() * ART_SHARE).min(rect.width());
        let image = Rect::from_min_max(pos2(rect.right() - shown, rect.top()), rect.max);
        let full = shown.max(natural);
        let uv = Rect::from_min_max(
            pos2(1.0 - shown / full, 0.0),
            pos2(1.0, rect.height() / (full * size.y / size.x)),
        );
        let corners = if shown < rect.width() {
            CornerRadius {
                nw: 0,
                sw: 0,
                ..radius
            }
        } else {
            radius
        };
        painter.add(
            egui::epaint::RectShape::filled(image, corners, Color32::WHITE)
                .with_texture(texture.id(), uv),
        );
        // Fade the picture into the panel so the words stay readable.
        let fade = Rect::from_min_max(
            image.min,
            pos2(image.left() + image.width() * 0.62, image.bottom()),
        );
        page_kit::paint_gradient(
            painter,
            fade,
            &[base, base.gamma_multiply(0.66), Color32::TRANSPARENT],
        );
    }
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.2_f32, blue::VIOLET.gamma_multiply(0.7)),
        egui::StrokeKind::Inside,
    );
}

/// One real figure on Home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) struct Figure {
    pub label: &'static str,
    pub value: String,
    /// A quiet line under the tile that explains the figure (games on a drive
    /// that is not connected), never a different number.
    pub note: Option<String>,
    pub route: Route,
}

/// What the Total and Verified tiles say about games on a drive that is not
/// connected. `away` = such games; `checking` = storage is still being looked
/// at after the start (then nothing is claimed either way).
/// Returns (value to show instead of the figure, note under the tile).
pub(super) fn drive_wording(
    away: usize,
    away_matched: usize,
    verified: usize,
    checking: bool,
    note: Option<String>,
) -> (Option<&'static str>, Option<String>) {
    if checking || note.is_none() {
        return (None, None);
    }
    if verified == 0 && away_matched > 0 && away > 0 {
        // Games that had a saved match cannot be proven while their drive is
        // away: said, never a bare 0. With no saved match among them the 0 is
        // true and shown with the note.
        (
            Some("Waiting"),
            Some(format!("for your drive ({})", grouped(away))),
        )
    } else {
        (None, note)
    }
}

/// The line under the Total and Verified tiles: games on a drive that is not
/// connected "wait for a drive"; games on a drive that is there but does not
/// answer (or cannot be checked) are on "a drive that isn't answering". Both
/// can be said at once. Nothing when neither applies.
pub(super) fn drive_note(disconnected: usize, silent: usize) -> Option<String> {
    let mut parts = Vec::new();
    if disconnected > 0 {
        parts.push(format!("{} waiting for a drive", grouped(disconnected)));
    }
    if silent > 0 {
        parts.push(format!(
            "{} on a drive that isn't answering",
            grouped(silent)
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// 13829 as "13,829".
pub(super) fn grouped(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// "just now", "2h ago", "Yesterday", "5 days ago"; nothing for a time that
/// is not in the past.
pub(in crate::gui_v2) fn played_ago(then: i64, now: i64) -> Option<String> {
    let seconds = now.checked_sub(then).filter(|seconds| *seconds >= 0)?;
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    Some(match (minutes, hours, days) {
        (0, _, _) => "just now".into(),
        (1..=59, _, _) => format!("{minutes}m ago"),
        (_, 1..=23, _) => format!("{hours}h ago"),
        (_, _, 1) => "Yesterday".into(),
        (_, _, 2..=60) => format!("{days} days ago"),
        _ => format!("{} months ago", days / 30),
    })
}

/// A game on the Recently Played row, and when (if EmuWiz recorded it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::gui_v2) struct PlayedGame {
    pub id: i64,
    pub at: Option<i64>,
}

/// Games from EmuWiz's own sessions (which have times), then RetroArch's
/// history (which has none), each game once. Launches that never started and
/// games whose name play history may not show are left out.
pub(in crate::gui_v2) fn played_games(
    sessions: &[ShownSession],
    retroarch: &[i64],
) -> Vec<PlayedGame> {
    let mut games: Vec<PlayedGame> = Vec::new();
    let recorded = sessions
        .iter()
        .filter(|session| session.game_shown && !did_not_start(session))
        .filter_map(|session| {
            Some(PlayedGame {
                id: session.record.game.library_id?,
                at: Some(
                    session
                        .record
                        .started_unix
                        .unwrap_or(session.record.requested_unix),
                ),
            })
        });
    let history = retroarch.iter().map(|id| PlayedGame { id: *id, at: None });
    for game in recorded.chain(history) {
        if games.iter().all(|seen| seen.id != game.id) {
            games.push(game);
        }
    }
    games
}

/// A title without its file extension, for telling files of one game from
/// different editions: every release tag and version stays.
pub(super) fn edition_name(title: &str) -> String {
    let title = title.trim();
    match title.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (2..=4).contains(&extension.len())
                && extension.starts_with(|letter: char| letter.is_ascii_alphabetic())
                && extension
                    .chars()
                    .all(|letter| letter.is_ascii_alphanumeric()) =>
        {
            stem.to_lowercase()
        }
        _ => title.to_lowercase(),
    }
}

/// Mr Wizzy's hello when he has nothing to warn about. Plain and warm.
pub(in crate::gui_v2) fn friendly_greeting(games: usize) -> String {
    if games == 0 {
        "Hello, I'm Mr Wizzy. Add a folder of games and I'll help you sort them out.".to_owned()
    } else {
        format!(
            "All quiet here. You have {}. Pick one and press Play, and I'll speak up if anything needs you.",
            games_word(games)
        )
    }
}

/// What Mr Wizzy says on Home.
pub(in crate::gui_v2) struct WizzyLine {
    pub words: String,
    /// A button, and the page it opens.
    pub action: Option<(&'static str, Route)>,
    /// He is not pictured beside a warning.
    pub pictured: bool,
}

const MAX_STORAGE_LINES: usize = 3;

fn games_word(games: usize) -> String {
    match games {
        1 => "1 game".into(),
        games => format!("{} games", grouped(games)),
    }
}

/// "Unavailable storage" only for storage known to be away.
pub(in crate::gui_v2) fn storage_title(found: &[(FolderFinding, usize)]) -> String {
    let away: usize = found
        .iter()
        .filter(|(finding, _)| finding.state.is_away())
        .map(|(_, games)| games)
        .sum();
    if away > 0 {
        format!("Unavailable storage: {}", games_word(away))
    } else {
        "Some game folders need a look".into()
    }
}

/// The short name of what a game folder's state is NOW, the same words on
/// Setup, the Library toolbar and Home: "answering" is the state of a folder
/// with no finding against it.
pub(in crate::gui_v2) const FOLDER_ANSWERING: &str = "answering";

pub(in crate::gui_v2) fn folder_state_name(state: FolderState) -> &'static str {
    match state {
        FolderState::Away => "not connected",
        FolderState::NotResponding => "not answering",
        FolderState::Busy => "busy",
        FolderState::FolderGone => "folder missing",
        FolderState::FolderEmpty => "folder empty",
        FolderState::NoPermission => "no permission",
        FolderState::Uncertain => "cannot be checked",
        FolderState::NotConfirmed => "not confirmed",
    }
}

/// "2 answering · 1 not connected · 1 folder missing" for `total` game
/// folders of which `findings` are not answering; folders with the same state
/// are said once.
pub(in crate::gui_v2) fn folder_states_line(total: usize, findings: &[FolderState]) -> String {
    let mut parts = Vec::new();
    let answering = total.saturating_sub(findings.len());
    if answering > 0 || findings.is_empty() {
        parts.push(format!("{answering} {FOLDER_ANSWERING}"));
    }
    let mut seen: Vec<FolderState> = Vec::new();
    for state in findings {
        if seen.contains(state) {
            continue;
        }
        seen.push(*state);
        let count = findings.iter().filter(|other| *other == state).count();
        parts.push(format!("{count} {}", folder_state_name(*state)));
    }
    parts.join(" · ")
}

pub(in crate::gui_v2) fn storage_line(finding: &FolderFinding, games: usize) -> String {
    let why = match finding.state {
        FolderState::Away => "the drive or mount is not connected",
        FolderState::NotResponding => "the storage is not responding",
        FolderState::Busy => "the storage is busy with EmuWiz's own reading and is looked at again",
        FolderState::FolderGone => "the storage is connected, but this folder is not there",
        FolderState::FolderEmpty => "the storage is connected, but this folder is empty",
        FolderState::Uncertain => {
            "EmuWiz cannot tell whether the storage is disconnected or the files are gone"
        }
        FolderState::NotConfirmed => "this may not be the storage EmuWiz recorded",
        FolderState::NoPermission => "EmuWiz is not allowed to read this folder",
    };
    format!(
        "{} · {}: {why}",
        finding.folder.display(),
        games_word(games)
    )
}

struct CardRow {
    title: &'static str,
    games: Vec<PlayedGame>,
    see_all: Route,
    played: bool,
}

impl App {
    pub(super) fn home_front_hero(&mut self, ui: &mut egui::Ui, first_run: bool) {
        let compact = blue_compact(ui);
        let width = ui.available_width();
        let (rect, _) =
            ui.allocate_exact_size(vec2(width, hero_height(width, compact)), Sense::hover());
        // Room for the two buttons side by side; below it they stack.
        let stacked = width < HERO_STACKS;
        let art = bundled_art(ui.ctx(), "home-hero", HERO);
        paint_hero(ui.painter(), rect, art.as_ref());
        let margin = if compact { 18.0 } else { 30.0 };
        let title_size = if compact {
            30.0
        } else {
            (width * 0.034).clamp(42.0, 56.0)
        };
        // The words stand in the middle of the hero's height.
        let above = if compact {
            0.0
        } else {
            ((rect.height() - 2.0 * margin - title_size * 1.25 - 150.0) / 2.0).max(0.0)
        };
        let mut words = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink(margin).with_min_y(rect.top() + margin + above))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let ui = &mut words;
        ui.spacing_mut().item_spacing.y = if compact { 6.0 } else { 10.0 };
        egui::Frame::new()
            .fill(blue::VIOLET.gamma_multiply(0.32))
            .stroke(Stroke::new(1.0_f32, blue::VIOLET))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(super::FIRST_RUN_TITLE)
                        .size(page_kit::SMALL)
                        .color(blue::PRIMARY_TEXT),
                );
            });
        let (title, line) = if first_run {
            (
                "Let's find your games",
                "Add a folder you already keep games in. EmuWiz lists the files; it does not move them.",
            )
        } else {
            (HERO_TITLE, HERO_LINE)
        };
        ui.label(
            RichText::new(title)
                .size(title_size)
                .strong()
                .color(Color32::WHITE),
        );
        ui.scope(|ui| {
            // Wrapped before the picture's bright part.
            ui.set_max_width((ui.available_width() * 0.6).max(260.0));
            ui.label(
                RichText::new(line)
                    .size(page_kit::BODY)
                    .color(blue::PRIMARY_TEXT),
            );
        });
        ui.add_space(if compact { 2.0 } else { 8.0 });
        let mut go = None;
        let mut add_folder = false;
        let buttons = if stacked {
            egui::Layout::top_down(egui::Align::Min)
        } else {
            egui::Layout::left_to_right(egui::Align::Center)
        };
        ui.with_layout(buttons, |ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            let controller = |p: &egui::Painter, r: Rect, c: Color32| {
                paint_icon(p, NavIcon::Controller, r, c);
            };
            let plus = |p: &egui::Painter, r: Rect, c: Color32| paint_icon(p, NavIcon::Plus, r, c);
            let tools =
                |p: &egui::Painter, r: Rect, c: Color32| paint_icon(p, NavIcon::Tools, r, c);
            if first_run {
                if neon::primary_button(ui, Some(&plus), "Add game folder").clicked() {
                    // The easy flow: pick a folder, and it is added and scanned.
                    add_folder = true;
                }
                if neon::outline_button(ui, Some(&tools), "Check my setup").clicked() {
                    go = Some(Route::Section(Section::Setup));
                }
            } else {
                if neon::primary_button(ui, Some(&controller), OPEN_LIBRARY).clicked() {
                    go = Some(Route::BrowsePlay);
                }
                if neon::outline_button(ui, Some(&tools), EXPLORE_TOOLS).clicked() {
                    go = Some(Route::Section(Section::Advanced));
                }
            }
        });
        if let Some(route) = go {
            self.go(route);
        }
        if add_folder {
            self.quick_target(super::super::quick_actions::QuickTarget::AddFolder);
        }
    }

    /// The five figures, each with the page that explains it.
    pub(in crate::gui_v2) fn home_figures(&self) -> Vec<Figure> {
        let said = |unknown: &'static str| {
            move |value: Option<usize>| value.map_or_else(|| unknown.to_owned(), grouped)
        };
        let looked_up = said("…");
        // What comes from the library, once that could not be read.
        let known = said(if self.library_read_failed() {
            NOT_READ
        } else {
            "…"
        });
        let library = |value: usize| known(self.loaded.then_some(value));
        let systems = self
            .library
            .platforms
            .keys()
            .filter(|name| name.as_str() != UNKNOWN_PLATFORM)
            .count();
        // Kept sums, worked out where storage is set: only read per frame.
        let away = self.library.verification.away;
        let away_matched = self.library.verification.away_matched;
        let checking = !self.loaded || self.library.checks_pending();
        let note = drive_note(
            self.library.verification.disconnected,
            self.library.verification.silent,
        );
        let (verified_text, verified_note) = drive_wording(
            away,
            away_matched,
            self.library.verification.verified,
            checking,
            note.clone(),
        );
        // Beside the verified games, never among them.
        let titles = self.library.verification.title_known;
        let verified_note = verified_note.or_else(|| {
            (!checking && titles > 0)
                .then(|| format!("{} more known by title only", grouped(titles)))
        });
        let extra = self.library.updates_and_dlc(None, false);
        // A drive that is away is said first; it matters more.
        let total_note = match note {
            _ if checking => None,
            Some(note) => Some(note),
            None => (extra > 0).then(|| {
                archivefs_core::dat::workflow_status::plus_updates_and_dlc(extra)
                    .trim_start_matches(", ")
                    .to_owned()
            }),
        };
        vec![
            Figure {
                label: "Total Games",
                value: library(self.library.total()),
                note: total_note,
                route: Route::BrowsePlay,
            },
            Figure {
                label: "Systems",
                value: library(systems),
                note: None,
                route: Route::Section(Section::Platforms),
            },
            Figure {
                label: "Verified",
                value: match self.verified_now() {
                    VerifiedNow::Reading => CHECKING.to_owned(),
                    VerifiedNow::NotRead => NOT_READ.to_owned(),
                    // Games that were verified and wait for their drive: said,
                    // never a bare 0.
                    VerifiedNow::Waiting { verified: 0, .. } => {
                        verified_text.unwrap_or("Waiting").to_owned()
                    }
                    read => known(read.number()),
                },
                note: verified_note,
                route: Route::Section(Section::Check),
            },
            Figure {
                label: "Emulators",
                value: looked_up(
                    self.environment
                        .as_ref()
                        .map(|environment| environment.installed_emulator_count()),
                ),
                note: None,
                route: Route::Section(Section::EmulatorsFamily),
            },
            Figure {
                label: "Problems",
                value: match &self.problem_summary {
                    _ if self.loaded && self.library.checks_pending() => CHECKING.to_owned(),
                    Some(summary) if summary.checks_pending => CHECKING.to_owned(),
                    summary => known(summary.as_ref().map(|summary| summary.attention_count())),
                },
                note: None,
                route: Route::Section(Section::Problems),
            },
        ]
    }

    pub(in crate::gui_v2) fn home_figure_row(&mut self, ui: &mut egui::Ui) {
        let figures = self.home_figures();
        let width = ui.available_width();
        let columns = page_kit::columns_for(width, TILE_MIN_WIDTH).clamp(1, figures.len());
        let tile = (width - GAP * (columns as f32 - 1.0)) / columns as f32;
        let mut go = None;
        for row in figures.chunks(columns) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for figure in row {
                    let (icon, accent) = figure_look(figure.label);
                    let response = ui
                        .allocate_ui_with_layout(
                            vec2(tile, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_width(tile);
                                let tile_response = neon::stat_tile(
                                    ui,
                                    &|p, r, c| paint_icon(p, icon, r, c),
                                    &figure.value,
                                    figure.label,
                                    accent,
                                );
                                if let Some(note) = &figure.note {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(note)
                                                .size(page_kit::SMALL)
                                                .color(blue::SECONDARY_TEXT),
                                        )
                                        .wrap(),
                                    );
                                }
                                tile_response
                            },
                        )
                        .inner;
                    let button = ui.interact(
                        response.rect,
                        ui.id().with(("home-figure", figure.label)),
                        Sense::click(),
                    );
                    button.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            true,
                            format!("{}: {}", figure.label, figure.value),
                        )
                    });
                    lit_edge(ui, &button, f32::from(neon::CONTROL_RADIUS), accent);
                    if button.clicked() {
                        go = Some(figure.route.clone());
                    }
                }
            });
            ui.add_space(GAP - 4.0);
        }
        match go {
            Some(Route::Section(Section::Problems)) => self.open_problems_from_home(),
            Some(route) => self.go(route),
            None => {}
        }
    }

    /// Game folders that cannot be reached or hold nothing, with how many
    /// games each affects: apart from the Problems figure.
    pub(super) fn home_storage(&mut self, ui: &mut egui::Ui) {
        let mut found = self.library.storage_findings.clone();
        if found.is_empty() {
            return;
        }
        found.sort_by_key(|(_, games)| std::cmp::Reverse(*games));
        let mut open = false;
        let toggle = ui.id().with("home_storage_folders");
        let mut listed = ui.data_mut(|data| data.get_persisted::<bool>(toggle).unwrap_or(false));
        neon::panel(ui, Some(neon::GOLD), |ui| {
            // One line: what is away, the button, and where the folders are.
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(storage_title(&found))
                        .size(page_kit::BODY)
                        .strong()
                        .color(blue::PRIMARY_TEXT),
                );
                open = neon::outline_button(ui, None, "Review game folders").clicked();
                if ui
                    .small_button(if listed {
                        "Hide folders"
                    } else {
                        "Show folders"
                    })
                    .on_hover_text("Nothing has been removed from your library.")
                    .clicked()
                {
                    listed = !listed;
                }
            });
            if listed {
                ui.label(
                    RichText::new("Nothing has been removed from your library.")
                        .size(page_kit::SMALL)
                        .color(blue::SECONDARY_TEXT),
                );
                for (finding, games) in found.iter().take(MAX_STORAGE_LINES) {
                    ui.label(
                        RichText::new(storage_line(finding, *games))
                            .size(page_kit::BODY)
                            .color(blue::BODY_TEXT),
                    );
                }
                let more = found.len().saturating_sub(MAX_STORAGE_LINES);
                if more > 0 {
                    let folders = if more == 1 { "folder" } else { "folders" };
                    ui.label(
                        RichText::new(format!("And {more} more {folders}.")).size(page_kit::BODY),
                    );
                }
            }
        });
        ui.data_mut(|data| data.insert_persisted(toggle, listed));
        ui.add_space(GAP);
        if open {
            self.go(Route::Section(Section::Sources));
        }
    }

    /// What was played; with no play history, games opened this session; else
    /// the newest games with a cover on this computer. The title says which.
    fn home_card_row(&mut self, context: &egui::Context) -> Option<CardRow> {
        let library = self.library.clone();
        self.tools.save_continuity.poll(context);
        let retroarch = self
            .home_play_history(context)
            .map(|history| history.games())
            .unwrap_or_default();
        let sessions = self
            .tools
            .save_continuity
            .loaded
            .as_ref()
            .map_or(&[][..], |loaded| loaded.sessions.as_slice());
        let recorded = sessions.iter().any(|session| Filter::Played.shows(session));
        let mut games = played_games(sessions, &retroarch);
        // One card for files of one name (`Name.hdf` beside `Name.lha`). A
        // different region, version or edition keeps its own card.
        let mut names = std::collections::HashSet::new();
        games.retain(|played| {
            library
                .game(played.id)
                .is_some_and(|game| names.insert((edition_name(&game.title), &game.platform)))
        });
        drop(names);
        if !games.is_empty() {
            return Some(CardRow {
                title: RECENTLY_PLAYED,
                games,
                // The history page lists EmuWiz's own sessions only.
                see_all: if recorded {
                    Route::Tool(ToolPage::RecentlyPlayed)
                } else {
                    Route::BrowsePlay
                },
                played: true,
            });
        }
        let opened = self.imagery.recently_opened().to_vec();
        let (title, ids) = if opened.is_empty() {
            (
                "Newest in your library",
                self.imagery
                    .showcase(&library, self.artwork.index.as_ref())
                    .to_vec(),
            )
        } else {
            ("Recently opened", opened)
        };
        let games: Vec<_> = ids
            .into_iter()
            .filter(|id| library.game(*id).is_some())
            .map(|id| PlayedGame { id, at: None })
            .collect();
        (!games.is_empty()).then_some(CardRow {
            title,
            games,
            see_all: Route::BrowsePlay,
            played: false,
        })
    }

    pub(super) fn home_recent(&mut self, ui: &mut egui::Ui) {
        if self.library_read_failed() {
            // Said at the top of the page, with what helps.
            return;
        }
        if !self.loaded {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading your game list. You can already use everything else.");
            });
            return;
        }
        let mut go = None;
        let row = self.home_card_row(ui.ctx());
        let controller =
            |p: &egui::Painter, r: Rect, c: Color32| paint_icon(p, NavIcon::Controller, r, c);
        let Some(row) = row else {
            // Artwork discovery is what finds the newest covers.
            self.ensure_artwork_index();
            neon::section_heading(ui, Some(&controller), RECENTLY_PLAYED, false);
            ui.add_space(6.0);
            neon::panel(ui, None, |ui| {
                ui.label(
                    RichText::new("Games you play will appear here.")
                        .size(page_kit::BODY)
                        .color(blue::BODY_TEXT),
                );
            });
            return;
        };
        if neon::section_heading(ui, Some(&controller), row.title, true) {
            go = Some(row.see_all.clone());
        }
        ui.add_space(6.0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        let library = self.library.clone();
        let width = ui.available_width();
        let fit = page_kit::columns_for(width, CARD_MIN_WIDTH).clamp(1, MAX_CARDS);
        // A few games fill the row with larger cards, up to a sensible size.
        let fit = fit.min(row.games.len());
        let card = ((width - GAP * (fit as f32 - 1.0)) / fit as f32).min(CARD_MAX_WIDTH);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for (index, played) in row.games.iter().take(fit).enumerate() {
                let Some(game) = library.game(played.id) else {
                    continue;
                };
                let when = match played.at.and_then(|at| played_ago(at, now)) {
                    Some(ago) => format!("{} • {ago}", game.system_name()),
                    None => game.system_name().to_owned(),
                };
                let featured = index == 0 && row.played;
                // Two editions of one game say which is which.
                let shown = game.shown_title();
                let repeated = row.games.iter().take(fit).any(|other| {
                    other.id != played.id
                        && library
                            .game(other.id)
                            .is_some_and(|other| other.shown_title() == shown)
                });
                let title = if repeated { game.title.clone() } else { shown };
                if self.home_game_card(ui, game, (&title, &when), card, featured) {
                    go = Some(Route::Game(game.archive.id));
                }
            }
        });
        if let Some(route) = go {
            self.go(route);
        }
    }

    /// One cover card. The whole card is one button that opens the game's
    /// page; it never starts the game.
    pub(in crate::gui_v2) fn home_game_card(
        &mut self,
        ui: &mut egui::Ui,
        game: &super::super::library::Game,
        (title, detail): (&str, &str),
        width: f32,
        featured: bool,
    ) -> bool {
        const PAD: f32 = 7.0;
        const WORDS: f32 = 56.0;
        let cover = vec2(width - 2.0 * PAD, ((width - 2.0 * PAD) * 1.12).min(250.0));
        let (rect, response) =
            ui.allocate_exact_size(vec2(width, cover.y + WORDS + PAD), Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{title}, {detail}"))
        });
        if !ui.is_rect_visible(rect) {
            return response.clicked();
        }
        let accent = if featured { neon::GOLD } else { blue::VIOLET };
        let painter = ui.painter();
        if featured {
            painter.add(page_kit::glow(neon::GOLD).as_shape(rect, neon::RADIUS));
        }
        painter.rect(
            rect,
            f32::from(neon::RADIUS),
            blue::CARD_SURFACE_TOP,
            Stroke::new(
                if featured { 2.0_f32 } else { 1.0 },
                accent.gamma_multiply(if featured { 1.0 } else { 0.5 }),
            ),
            egui::StrokeKind::Inside,
        );
        let mut picture = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("home-card", game.archive.id))
                .layout(egui::Layout::top_down(egui::Align::Min))
                .max_rect(Rect::from_min_size(rect.min + vec2(PAD, PAD), cover)),
        );
        self.picture_tile(&mut picture, game, Kind::Cover, cover);
        let mut words = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("home-card-words", game.archive.id))
                .layout(egui::Layout::top_down(egui::Align::Min))
                .max_rect(Rect::from_min_max(
                    pos2(rect.left() + 10.0, rect.top() + PAD + cover.y + 5.0),
                    rect.max - vec2(10.0, 4.0),
                )),
        );
        words.spacing_mut().item_spacing.y = 1.0;
        words.add(
            egui::Label::new(RichText::new(title).size(17.0).strong())
                .truncate()
                .selectable(false),
        );
        words.add(
            egui::Label::new(RichText::new(detail).size(14.0).color(blue::SECONDARY_TEXT))
                .truncate()
                .selectable(false),
        );
        lit_edge(ui, &response, f32::from(neon::RADIUS), accent);
        response.on_hover_text(&game.title).clicked()
    }

    pub(super) fn home_quick_actions(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        let mut chosen = None;
        neon::panel(ui, None, |ui| {
            let spark = |p: &egui::Painter, r: Rect, _: Color32| {
                paint_icon(p, NavIcon::Sparkle, r, neon::GOLD)
            };
            neon::section_heading(ui, Some(&spark), "Quick Actions", false);
            ui.add_space(6.0);
            for (index, (id, label)) in ACTIONS.iter().enumerate() {
                let Some(entry) = nav_groups::entry(id) else {
                    continue;
                };
                let button = action_row(ui, entry.icon, label, index == 0);
                if button.on_hover_text(entry.purpose).clicked() {
                    go = entry.route();
                }
            }
            ui.add_space(4.0);
            // Rescan, Add Folder and the other everyday jobs.
            chosen = super::super::quick_actions::quick_actions_menu(ui, "More actions");
        });
        if let Some(route) = go {
            self.go(route);
        }
        if let Some(target) = chosen {
            self.quick_target(target);
        }
    }

    /// Mr Wizzy's line and where its button leads: games with no system yet,
    /// when there are some, else the guidance engine's tip for Home.
    pub(in crate::gui_v2) fn home_wizzy_line(&mut self) -> Option<WizzyLine> {
        if self.library_read_failed() {
            return Some(WizzyLine {
                words: "I couldn't read your library. The top of this page says what helps."
                    .to_owned(),
                action: None,
                pictured: true,
            });
        }
        // The library is still being read: claiming "no games" would be wrong.
        if !self.loaded {
            return Some(WizzyLine {
                words: "Loading your games\u{2026} you can already use everything else.".to_owned(),
                action: None,
                pictured: true,
            });
        }
        // The one count of the collection, the same as on Identify Games:
        // folders that wait for a system, without records whose file is gone.
        // No number is said before the games were counted.
        let (folders, unsorted) = self.auto_identify.counts.as_ref().map_or((0, 0), |counts| {
            let decisions = &counts.decisions;
            (decisions.folders_to_ask().count(), decisions.games_to_ask())
        });
        if unsorted > 0 {
            let words = if unsorted == 1 {
                "One game has no system yet. Detect Systems can help sort it.".to_owned()
            } else {
                format!(
                    "{} games in {} have no system yet. Detect Systems can help sort them.",
                    grouped(unsorted),
                    if folders == 1 {
                        "one folder".to_owned()
                    } else {
                        format!("{} folders", grouped(folders))
                    }
                )
            };
            let action = nav_groups::entry("detect-systems")
                .and_then(|entry| entry.route())
                .map(|route| ("Detect Systems", route));
            return Some(WizzyLine {
                words,
                action,
                pictured: true,
            });
        }
        let Some(tip) = self
            .guidance_context(&Route::Home)
            .and_then(|context| self.guidance.select(&context))
        else {
            // No tip applies: Mr Wizzy still says hello, so Home always has him.
            return self.loaded.then(|| WizzyLine {
                words: match self.library.total() {
                    0 if !self.library.games.is_empty() => "The files of all your games are missing from their folders. \
                         Nothing was removed from your library. In Games, \u{201c}Show missing games\u{201d} lists them."
                        .to_owned(),
                    games => friendly_greeting(games),
                },
                action: (!self.library.games.is_empty())
                    .then_some(("Open my games", Route::BrowsePlay)),
                pictured: true,
            });
        };
        let pictured = matches!(
            tip.category,
            GuidanceCategory::Tip
                | GuidanceCategory::Explain
                | GuidanceCategory::Success
                | GuidanceCategory::EmptyState
        );
        Some(WizzyLine {
            words: tip.message,
            action: None,
            pictured,
        })
    }

    pub(super) fn home_wizzy(&mut self, ui: &mut egui::Ui) {
        let Some(WizzyLine {
            words,
            action,
            pictured,
        }) = self.home_wizzy_line()
        else {
            return;
        };
        let label = action.as_ref().map(|(label, _)| *label);
        if wizzy_strip(ui, pictured, &words, label)
            && let Some((_, route)) = action
        {
            self.go(route);
        }
    }
}

/// Mr Wizzy standing out above his speech strip, his name, his words and an
/// optional action. True when the action was clicked.
pub(in crate::gui_v2) fn wizzy_strip(
    ui: &mut egui::Ui,
    pictured: bool,
    words: &str,
    action: Option<&str>,
) -> bool {
    const FIGURE: f32 = 176.0;
    const STRIP: f32 = 112.0;
    const PAD: f32 = 16.0;
    let art = pictured.then(|| bundled_art(ui.ctx(), "home-wizzy", WIZZY));
    let width = ui.available_width();
    // A narrow page keeps the words and gives up the figure.
    let figure = match &art {
        Some(_) if width >= 560.0 => FIGURE,
        _ => 0.0,
    };
    let figure_width = figure * 543.0 / 400.0;
    let left = if figure > 0.0 {
        figure_width + PAD
    } else {
        PAD
    };
    let words_width = (width - left - PAD).max(120.0);
    let galley = ui.painter().layout(
        words.to_owned(),
        egui::FontId::proportional(page_kit::BODY),
        blue::PRIMARY_TEXT,
        words_width,
    );
    let name = ui.painter().layout_no_wrap(
        "Mr Wizzy".to_owned(),
        egui::FontId::proportional(page_kit::SMALL),
        Color32::WHITE,
    );
    let badge = name.size() + vec2(22.0, 8.0);
    let button = action.map_or(0.0, |_| page_kit::TARGET + 8.0);
    let content = badge.y + 6.0 + galley.size().y + button;
    let strip = (content + 2.0 * 12.0).max(STRIP);
    let above = (figure - strip).max(0.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, strip + above), Sense::hover());
    let panel = rect.with_min_y(rect.top() + above);
    let painter = ui.painter();
    painter.add(page_kit::glow(blue::CYAN).as_shape(panel, 24));
    painter.rect(
        panel,
        24.0,
        blue::CARD_SURFACE_TOP,
        Stroke::new(1.5_f32, blue::CYAN.gamma_multiply(0.8)),
        egui::StrokeKind::Inside,
    );
    page_kit::paint_gradient(
        painter,
        panel.shrink2(vec2(24.0, 2.0)),
        &[
            Color32::TRANSPARENT,
            blue::VIOLET.gamma_multiply(0.36),
            blue::VIOLET.gamma_multiply(0.14),
            Color32::TRANSPARENT,
        ],
    );
    if figure > 0.0
        && let Some(Some(texture)) = &art
    {
        painter.image(
            texture.id(),
            Rect::from_min_size(
                pos2(panel.left() + 8.0, panel.bottom() - figure),
                vec2(figure_width, figure),
            ),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
    let top = panel.top() + (strip - content) / 2.0;
    let badge = Rect::from_min_size(pos2(panel.left() + left, top), badge);
    painter.add(page_kit::glow(blue::VIOLET).as_shape(badge, 12));
    painter.rect(
        badge,
        12.0,
        blue::VIOLET.lerp_to_gamma(blue::DEEP_BACKGROUND, 0.25),
        Stroke::new(1.0_f32, blue::VIOLET),
        egui::StrokeKind::Inside,
    );
    painter.galley(badge.center() - name.size() / 2.0, name, Color32::WHITE);
    let below = Rect::from_min_max(
        pos2(badge.left(), badge.bottom() + 6.0),
        panel.max - vec2(PAD, 0.0),
    );
    let mut area = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("home-wizzy")
            .max_rect(below)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    area.add(egui::Label::new(RichText::new(words).size(page_kit::BODY)).wrap());
    action.is_some_and(|action| neon::outline_button(&mut area, None, action).clicked())
}

fn figure_look(label: &str) -> (NavIcon, Color32) {
    match label {
        "Total Games" => (NavIcon::Stack, blue::CYAN),
        "Systems" => (NavIcon::Controller, blue::OK),
        "Verified" => (NavIcon::Book, neon::GOLD),
        "Emulators" => (NavIcon::Puzzle, blue::VIOLET),
        _ => (NavIcon::Bell, blue::MAGENTA),
    }
}

/// The hover edge and keyboard focus ring of a whole-card button.
pub(in crate::gui_v2) fn lit_edge(
    ui: &egui::Ui,
    response: &egui::Response,
    radius: f32,
    accent: Color32,
) {
    if response.hovered() {
        ui.painter().rect_stroke(
            response.rect,
            radius,
            Stroke::new(2.0_f32, accent),
            egui::StrokeKind::Inside,
        );
    }
    theme::paint_focus_ring(ui, response, response.rect, radius);
}

/// A full-width Quick Actions row; the first is the lit one.
fn action_row(ui: &mut egui::Ui, icon: NavIcon, label: &str, primary: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), page_kit::TARGET), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    if ui.is_rect_visible(rect) {
        let radius = f32::from(neon::CONTROL_RADIUS);
        let painter = ui.painter();
        let (fill, edge) = if primary {
            painter.add(page_kit::glow(blue::VIOLET).as_shape(rect, neon::CONTROL_RADIUS));
            (blue::PRIMARY_ACTION, blue::CYAN)
        } else {
            (blue::CARD_SURFACE_TOP, blue::BORDER_STRONG)
        };
        painter.rect_filled(rect, radius, fill);
        if primary {
            page_kit::paint_gradient(
                painter,
                rect.shrink2(vec2(radius, 1.0)),
                &[fill, blue::UNDO, fill],
            );
        }
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, edge),
            egui::StrokeKind::Inside,
        );
        paint_icon(
            painter,
            icon,
            Rect::from_center_size(pos2(rect.left() + 28.0, rect.center().y), vec2(24.0, 24.0)),
            if primary { Color32::WHITE } else { blue::CYAN },
        );
        painter.text(
            pos2(rect.left() + 54.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(page_kit::BODY),
            blue::PRIMARY_TEXT,
        );
        lit_edge(ui, &response, radius, blue::CYAN);
    }
    response
}
