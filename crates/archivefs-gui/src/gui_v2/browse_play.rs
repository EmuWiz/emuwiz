//! Low-noise, game-first presentation over the canonical GUI-v2 library.
//!
//! Browse & Play owns no catalogue, artwork, selection or launch state. A
//! selected game is represented by the route and actions hand off to the
//! existing GUI-v2 workflows.
//!
//! Layout: one toolbar, one compact systems row, then the shelf and the
//! selected-game panel side by side. The page itself never scrolls; only the
//! shelf does (virtualised, so a 132,000-game library is fully reachable), and
//! the selected-game panel stays in view beside it.

use std::sync::Arc;

use super::{
    App,
    artwork::Picture,
    library::{CheckedReadiness, Filter, Game, ReadinessCache, ReadinessFilter, SortOrder},
    media_sources::Kind,
    routes::{Route, Section},
};
use crate::gamer_view::alpha_jump::{ALPHA_BUCKETS, bucket_for_title, bucket_label};
use crate::ui::theme;
use eframe::egui::{self, Color32, RichText};

// Keep small-catalogue interactions immediate; larger scans use the existing
// generation-checked, debounced Filter worker rather than blocking paint.
pub(super) const IMMEDIATE_FILTER_LIMIT: usize = 10_000;
/// The ScreenScraper artwork batch picker (at most 25 games). It is separate
/// from the Library's Ctrl/Shift-click selection ("Selected games").
pub(super) const SELECT_FOR_ARTWORK: &str = "Select for artwork";
pub(super) const SELECT_FOR_ARTWORK_HINT: &str = "Select for artwork: pick up to 25 games to look \
     up artwork and details on ScreenScraper. This is separate from Selected games \
     (Ctrl/Shift-click or Ctrl+A).";
/// The toggle where "Select for artwork" does not fit but this does.
pub(super) const SELECT_FOR_ARTWORK_MEDIUM: &str = "Artwork (25 max)";
/// The toggle on a very narrow toolbar: no wider than "Done selecting", so the
/// row keeps its layout. Its accessible name is still the full one, and the
/// picker states its purpose on screen once opened.
pub(super) const SELECT_FOR_ARTWORK_SHORT: &str = "Artwork";
/// What keyboard focus and assistive tech announce for the toggle, whatever
/// label fits on screen.
pub(super) const SELECT_FOR_ARTWORK_NAME: &str = "Select for artwork (up to 25 games)";
/// Shown while the artwork picker is open, so its purpose never depends on hover.
/// Below this height the page keeps its rows for the games.
/// Play while a game's saved catalogue results are still being read.
pub(super) const PLAY_WAITS_FOR_CATALOGUE: &str =
    "Checking this game's catalogue match. You can press Play now.";
/// Where a page waits for the catalogue results and has no Play of its own.
pub(super) const CHECKING_THIS_GAME: &str =
    "Checking catalogue matches. This part is ready in a few seconds.";
/// Play pressed while the catalogue match is checked.
pub(super) const PLAY_AFTER_CHECKS: &str = "Checking this game, then it starts.";
/// The check took long: ask again rather than start out of the blue.
pub(super) const PLAY_AFTER_LONG_CHECK: &str = "Checked. Press Play to start it now.";
/// Play pressed during the catalogue check (see `remembered_play_step`).
#[derive(Clone, Copy, Debug)]
pub(super) struct RememberedPlay {
    pub(super) game: i64,
    pub(super) pressed: std::time::Instant,
    /// The last frame its waiting card was in front (no dialog over it).
    pub(super) seen_pass: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RememberedStep {
    /// Still checking (or nothing remembered for this game).
    Wait,
    /// Start it, as a click on Play would.
    Start,
    /// Checked, but it was too long or the card was not in front: ask.
    Ask,
}

/// Remembers Play pressed on `game` during the check. A second press keeps
/// the first one: one game, started at most once.
pub(super) fn remember_play(
    memory: &mut Option<RememberedPlay>,
    game: i64,
    now: std::time::Instant,
    pass: u64,
) {
    if memory.is_none_or(|held| held.game != game) {
        *memory = Some(RememberedPlay {
            game,
            pressed: now,
            seen_pass: pass,
        });
    }
}

/// What a remembered Play does now on `game`'s card. A final answer always
/// takes the memory, so it starts at most once; it starts by itself only when
/// Play is allowed, within [`PLAY_AFTER_CHECKS_AT_MOST`], and the card has
/// stayed in front (no other page, no dialog over it).
pub(super) fn remembered_play_step(
    memory: &mut Option<RememberedPlay>,
    game: i64,
    answer_final: bool,
    play_enabled: bool,
    now: std::time::Instant,
    pass: u64,
    in_front: bool,
) -> RememberedStep {
    let Some(held) = memory.as_mut() else {
        return RememberedStep::Wait;
    };
    if held.game != game {
        *memory = None;
        return RememberedStep::Wait;
    }
    let stayed = in_front && pass <= held.seen_pass + 2;
    if !answer_final {
        if stayed {
            held.seen_pass = pass;
        }
        return RememberedStep::Wait;
    }
    let held = memory.take().expect("held above");
    if !play_enabled {
        RememberedStep::Wait
    } else if stayed && now.duration_since(held.pressed) <= PLAY_AFTER_CHECKS_AT_MOST {
        RememberedStep::Start
    } else {
        RememberedStep::Ask
    }
}

/// The game that had focus among the first cards is not in the whole list
/// (it was listed under an older location or name).
pub(super) const FOCUSED_NOT_LISTED: &str = "The game you were on is not in the finished list: it moved or was renamed. Search for it by name.";
/// What stands beside the toolbar's game count while it is not final.
/// `total_known`: the number shown is the whole one already (a remembered
/// total on the start page), so it is never "so far", even while the games
/// are still arriving.
pub(super) fn count_marker(
    library: &super::library::Library,
    total_known: bool,
) -> Option<&'static str> {
    if library.still_loading() && !total_known {
        Some("so far…")
    } else if library.checks_pending() {
        Some(CHECKING_STORAGE_SHORT)
    } else {
        None
    }
}

/// In place of a count that waits for storage to be looked at.
pub(super) const CHECKING_STORAGE_SHORT: &str = "Checking…";
/// In place of the number of games while a live first page is shown.
pub(super) const COUNTING_GAMES: &str = "Counting your games…";
/// Under the remembered cards, until the whole list is read.
pub(super) const START_PAGE_NOTE: &str = "Showing your first games while the rest of your list loads. Search, letters and systems are ready in a moment.";

/// The shared "still checking" line for a game whose catalogue results are
/// being read, on every page that would otherwise show its readiness.
pub(super) fn pending_answer(ui: &mut egui::Ui) {
    pending_line(ui, CHECKING_THIS_GAME);
}

fn pending_line(ui: &mut egui::Ui, text: &str) {
    ui.add(
        egui::Label::new(
            RichText::new(text)
                .size(theme::METADATA_SIZE)
                .color(theme::SECONDARY_TEXT),
        )
        .wrap(),
    );
}

/// Whether `ui`'s area is what the person sees: no modal dialog and no
/// window over it.
fn card_in_front(ui: &egui::Ui) -> bool {
    let layer = ui.layer_id();
    let point = ui.cursor().left_top();
    ui.ctx().memory(|memory| memory.allows_interaction(layer))
        && ui.ctx().layer_id_at(point).is_none_or(|top| top == layer)
}

/// A remembered Play whose catalogue check could not be read.
pub(super) const PLAY_NOT_CHECKED: &str =
    "Not started: this game's catalogue match could not be read. Press Play to try it anyway.";
/// How long a remembered Play may wait and still start by itself.
pub(super) const PLAY_AFTER_CHECKS_AT_MOST: std::time::Duration =
    std::time::Duration::from_secs(10);
const SHORT_WINDOW: f32 = 640.0;
/// Below this height the view choices (All Games, One per Game, Options,
/// Counts by system) are one "View" menu instead of a row of buttons, so the
/// cover grid keeps the screen at large scale (1080p at 150% is 720 points).
const VIEW_MENU_BELOW: f32 = 800.0;
/// Below this height the collections, systems and view controls sit under one
/// collapsed panel, so the first row of covers is on screen without scrolling
/// (1080p at 150% is 720 points, at 200% 540, a 1440x900 screen leaves less than 900; a 941-point desktop window keeps
/// every control in view).
pub(super) const LIBRARY_COMPACT_BELOW: f32 = 920.0;

/// Whether the Library is laid out compactly for this window.
pub(super) fn library_compact(context: &egui::Context) -> bool {
    context.content_rect().height() < LIBRARY_COMPACT_BELOW
}
pub(super) const ARTWORK_PICKER_PURPOSE: &str = "Artwork selection: pick up to 25 games, then \
     Enrich metadata looks up their artwork and details on ScreenScraper. Separate from \
     Selected games.";

/// Which label the artwork toggle shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ArtworkLabel {
    Full,
    Medium,
    Short,
}

impl ArtworkLabel {
    pub(super) fn text(self) -> &'static str {
        match self {
            Self::Full => SELECT_FOR_ARTWORK,
            Self::Medium => SELECT_FOR_ARTWORK_MEDIUM,
            Self::Short => SELECT_FOR_ARTWORK_SHORT,
        }
    }
}

/// The widest label whose extra width (over the short one) still leaves
/// `spare` at least `min`. Pure, so the choice is unit tested.
pub(super) fn artwork_label_for(
    spare: f32,
    full_extra: f32,
    medium_extra: f32,
    min: f32,
) -> ArtworkLabel {
    if spare - full_extra >= min {
        ArtworkLabel::Full
    } else if spare - medium_extra >= min {
        ArtworkLabel::Medium
    } else {
        ArtworkLabel::Short
    }
}

const PLATFORM_ICON_SIZE: f32 = 22.0;
/// Largest systems shown as chips; the rest live in the dropdown.
const TOP_SYSTEMS: usize = 4;
const CARD_WIDTH: f32 = 220.0;
const CARD_MAX_WIDTH: f32 = 300.0;
const CARD_PAD: f32 = 8.0;
const COVER_HEIGHT: f32 = 196.0;
const CARD_HEIGHT: f32 = 292.0;
const LIST_ROW_HEIGHT: f32 = 84.0;
const LIST_COVER_SIZE: egui::Vec2 = egui::vec2(52.0, 68.0);
const SELECTED_COVER_SIZE: egui::Vec2 = egui::vec2(150.0, 196.0);
const COMPACT_COVER_SIZE: egui::Vec2 = egui::vec2(70.0, 92.0);
/// Below this width the selected-game panel becomes a strip above the shelf.
const SIDE_BY_SIDE_MIN_WIDTH: f32 = 1100.0;
const BIG_PICTURE: &str = "Big Picture";
/// Narrowest the Library search field is allowed to become before the
/// List/Grid switch moves to its own row.
const SEARCH_MIN_WIDTH: f32 = 140.0;
/// Width the search leaves free in the toolbar row for what the estimate misses.
/// Do not "tidy" this down to 12: the measured text widths run a fixed amount
/// short of the drawn buttons (probably the frames' own padding), and the
/// 1280x720 picture of a 12-point reserve showed the frames of "Not checked"
/// and "Big Picture" touching. 28 gives about 14 points between them, which
/// the frame-to-frame test `gui_v2_library_not_checked_does_not_run_under_big_picture_at_1280`
/// requires (at least 10).
const TOOLBAR_RESERVE: f32 = 28.0;
/// The search width the artwork label may not take away.
const SEARCH_COMFORT_WIDTH: f32 = 200.0;
/// The button at the end of the systems row that opens the Surprise Me picker.
pub(super) const SURPRISE_ME: &str = "Surprise me";
/// The Library's way into the existing read-only Check Games workflow.
pub(super) const VERIFY_GAMES: &str = "Verify Games";
/// Below this height the selected-game panel uses the compact cover so Play
/// stays beside it instead of below a tall picture.
const TIGHT_PANEL_HEIGHT: f32 = 560.0;
/// The shortest body the Library lays itself out in; a shorter window scrolls
/// the page to it rather than squeezing the shelf and the selected game.
pub(super) const MIN_BODY_HEIGHT: f32 = 300.0;
/// A compact selection needs space for its strip and a reachable shelf.
pub(super) fn minimum_body_height(width: f32, selected: bool, blue: bool) -> f32 {
    if blue && selected && width < SIDE_BY_SIDE_MIN_WIDTH {
        520.0
    } else {
        MIN_BODY_HEIGHT
    }
}

/// Horizontal padding inside each readiness button.
const READINESS_BUTTON_PAD: f32 = 5.0;
const ATTENTION_TEXT: Color32 = Color32::from_rgb(232, 170, 62);
/// How long a selection must stay put before its readiness check starts, so
/// moving quickly through the shelf reads no game files.
pub(super) const SELECTION_SETTLE_SECS: f64 = 0.35;

/// Platform, search, (readiness view, cache-aware), unverified-only, library.
type FilterKey = (
    String,
    String,
    (ReadinessFilter, bool),
    (bool, SortOrder, bool, bool),
    usize,
    CollectionKey,
    // The one-card join the list was made with.
    usize,
);
/// Which collection is listed, its version, and its order.
type CollectionKey = Option<(i64, u64, super::collections::CollectionSort)>;
/// Base list address, cache version, view, and the narrowed list.
type ReadinessView = (usize, u64, ReadinessFilter, Arc<Vec<usize>>);

/// Fewest games for which the A-Z strip is worth its row.
const ALPHA_STRIP_MIN: usize = 30;

/// Set (by the controller layer) to ask the shelf to move focus one grid row:
/// -1 up, +1 down. The shelf knows its own columns and which rows are drawn;
/// egui's spatial search cannot see a card that is fully scrolled out of view.
pub(super) fn row_step_id() -> egui::Id {
    egui::Id::new("browse_play_row_step")
}

/// The game id of the focused Library card, kept for the controller layer.
pub(super) fn focused_card_id() -> egui::Id {
    egui::Id::new("browse_play_focused_card")
}

/// The egui control id of that card.
pub(super) fn focused_card_control_id() -> egui::Id {
    egui::Id::new("browse_play_focused_card_control")
}

/// The cards shown before the whole list was read (remembered or a live
/// first page), until the first filter answer replaces them.
pub(super) struct StartShown {
    /// The total to show, when it is known (a live page has none yet).
    pub total: Option<usize>,
    /// The cards, in their order: compared with the answer that replaces them.
    pub ids: Arc<Vec<i64>>,
    /// The view the cards were made for: they stand only while it is shown.
    pub view: super::start_page::View,
}

/// Cached filter result so typing or scrolling never rescans the catalogue.
#[derive(Default)]
pub(super) struct BrowsePlayState {
    /// The A-Z strip: where each letter first appears in the list shown, for
    /// the list it was made from (address and length of the shown indices).
    alpha: Option<(usize, usize, [Option<usize>; ALPHA_BUCKETS])>,
    /// A jump asked for by the strip, applied by the shelf in the same pass.
    alpha_jump: Option<usize>,
    /// The game in the shelf's top visible row last frame (first column).
    pub(super) top_visible: Option<i64>,
    /// The shelf was not scrolled at all last frame.
    pub(super) at_top: bool,
    /// Scroll so this position's row is at the top, giving no focus (the
    /// place kept when the list changed under it).
    pub(super) scroll_to: Option<usize>,
    /// The game to focus once the shelf has drawn it (after a jump).
    pub(super) focus_game: Option<i64>,
    /// The card holding keyboard focus this frame: (control, game id).
    pub(super) focused_card: Option<(egui::Id, i64)>,
    /// Where the shelf's scrolling viewport was drawn last frame.
    pub(super) shelf_rect: Option<egui::Rect>,
    key: Option<FilterKey>,
    pub(super) indices: Arc<Vec<usize>>,
    applied_generation: Option<u64>,
    // Keep the allocation token alive so pointer-based keys cannot suffer ABA.
    library_token: std::sync::Weak<super::library::Library>,
    /// The shelf starts from the top again when the search or system changes.
    pub(super) reset_scroll: bool,
    /// The games shown before a reload nobody asked for: the shelf stays
    /// where it was if the new list holds the same games, in the same order.
    pub(super) place: Option<Vec<i64>>,
    /// The catalogue results just completed the rows shown (same games, same
    /// order): the shelf keeps drawing its list until the new filter answer,
    /// never emptying in between.
    pub(super) keep_list_until_answer: bool,
    /// The cards remembered from the last complete list, shown by the shelf
    /// (and nowhere else) until this start's first rows arrive.
    pub(super) start_page: Option<Arc<super::start_page::StartPage>>,
    /// The remembered total, shown while the list drawn is still the
    /// remembered cards (until the first filter answer).
    pub(super) start_shown: Option<StartShown>,
    /// The wide layout's systems rows as last drawn: (page width, height).
    pub(super) systems_measured: Option<(f32, f32)>,
    /// The whole list did not hold the card that had focus on the first
    /// cards: said under the count instead of jumping elsewhere.
    pub(super) focused_not_listed: bool,
    /// The last view remembered for the next start, so it is written once.
    pub(super) remembered_for: Option<(super::start_page::Stamp, super::start_page::View, usize)>,
    /// Play pressed on this game while its catalogue results were still being
    /// read, and when: it starts once they are in, by the usual rules.
    pub(super) play_after_checks: Option<RememberedPlay>,
    /// A remembered Play that was not started by itself: "Checked. Press
    /// Play…" stays under this game's card until another is selected.
    pub(super) play_checked_note: Option<(i64, &'static str)>,
    /// Plain-language reason some covers are missing, taken from the covers
    /// drawn last frame, so it is said once instead of on every card.
    cover_note: Option<String>,
    /// "How your library adds up" is open.
    pub(super) breakdown_open: bool,
    /// The list's length before and after One per Game grouping, as last drawn.
    pub(super) list_counts: Option<(usize, usize)>,
    /// The list with updates and DLC under their game, and what it was made
    /// from: worked out again only when that changes.
    under_games: Option<UnderGames>,
    /// The selected game and when it was first shown, for the settle delay.
    settling: Option<(i64, f64)>,
    /// The compact layout's "Collections, systems and view" panel is open.
    pub(super) filters_open: bool,
    /// Games whose readiness check has finished positive. Filled only by the
    /// selection check; the Ready view never plans launches in bulk.
    pub(super) readiness: ReadinessCache,
    /// The readiness view of `indices`, rebuilt only when the base list or
    /// the cache changes: (base list address, cache version, filter, result).
    readiness_view: Option<ReadinessView>,
    /// Games in the shown list missing the sort value:
    /// (list address, list length, order, count).
    sort_note: Option<(usize, usize, SortOrder, usize)>,
    /// Background checks for the games on screen.
    background: super::bg_readiness::Scheduler,
    /// The emulator-state snapshot the background checks run against, and the
    /// signature it was taken at; a different signature invalidates both.
    env: Option<(u64, super::bg_readiness::EnvSnapshot)>,
    env_signature: Option<u64>,
    /// The library snapshot generation the settled decisions were made at.
    database_generation: Option<u64>,
    /// Ids drawn this frame / last frame, nearest the top first.
    visible_now: Vec<i64>,
    visible: Vec<i64>,
    /// The Surprise Me picker's filter, seeded generator and current pick.
    pub(super) surprise: super::surprise_me::SurpriseState,
}

impl BrowsePlayState {
    /// The library snapshot generation moved: a rescan may have added a disc
    /// set or changed what a game belongs to, so every earlier answer (cached
    /// or settled) is dropped. Foreground answers re-record as games are drawn.
    fn note_database_generation(&mut self, generation: Option<u64>) {
        if self.database_generation != generation {
            self.database_generation = generation;
            self.background.invalidate();
            self.readiness.clear();
        }
    }

    /// Seconds still to wait before `game`'s readiness check may start.
    fn settle_remaining(&mut self, game: i64, now: f64) -> f64 {
        let since = match self.settling {
            Some((current, since)) if current == game => since,
            _ => {
                self.settling = Some((game, now));
                now
            }
        };
        (SELECTION_SETTLE_SECS - (now - since)).max(0.0)
    }
}

#[cfg(test)]
impl BrowsePlayState {
    pub(super) fn reset_scroll_pending(&self) -> bool {
        self.reset_scroll
    }
    pub(super) fn note_generation_for_test(&mut self, generation: Option<u64>) {
        self.note_database_generation(generation);
    }
    pub(super) fn is_ready_for_test(&self, game: &Game) -> bool {
        self.readiness.get(game).is_some()
    }
    pub(super) fn record_readiness(&mut self, game: &Game, result: Option<CheckedReadiness>) {
        self.readiness.record(game, result);
    }
}

fn browse_primary(ui: &mut egui::Ui, label: &str) -> bool {
    let fill = theme::primary_action_fill(ui);
    ui.add(
        egui::Button::new(RichText::new(label).strong())
            .fill(fill)
            .min_size(egui::vec2(120.0, 40.0)),
    )
    .clicked()
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn filtered_game_indices(app: &App) -> Vec<usize> {
    let base = app.library.filter(&app.filter);
    apply_readiness(&app.library, base, &app.filter, &app.browse_play.readiness)
}

/// Narrow a catalogue-filtered list to the readiness view.
fn apply_readiness(
    library: &super::library::Library,
    base: Vec<usize>,
    filter: &Filter,
    cache: &ReadinessCache,
) -> Vec<usize> {
    if !filter.uses_cache() {
        return base;
    }
    base.into_iter()
        .filter(|index| super::library::matches(&library.games[*index], filter, cache))
        .collect()
}

pub(super) fn browse_play_contextual_routes(game: i64) -> [(&'static str, Route); 4] {
    [
        (
            "Cheats & Mods",
            Route::Task {
                section: Section::Mods,
                game,
            },
        ),
        (
            "Saves & States",
            Route::Task {
                section: Section::Saves,
                game,
            },
        ),
        ("Manuals / Guides", Route::Game(game)),
        (
            "Problems & Repair",
            Route::Task {
                section: Section::Problems,
                game,
            },
        ),
    ]
}

/// `132064` -> `132,064`.
pub(super) fn thousands(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The card's status words and colour; Blue uses its own status tokens.
fn status_text(game: &Game, blue: bool) -> (&'static str, Color32) {
    if game.is_preservation_only() {
        (
            super::library::PRESERVATION_ONLY_STATUS,
            if blue {
                theme::blue::SECONDARY_TEXT
            } else {
                theme::SECONDARY_TEXT
            },
        )
    } else if game.is_installed_game() {
        (
            game.installed_status(),
            match (blue, game.installed_unchecked) {
                (true, false) => theme::blue::OK,
                (true, true) => theme::blue::WARN,
                (false, false) => theme::SUCCESS,
                (false, true) => ATTENTION_TEXT,
            },
        )
    } else if game.attention {
        (
            "Needs attention",
            if blue {
                theme::blue::WARN
            } else {
                ATTENTION_TEXT
            },
        )
    } else {
        match game.identity_summary() {
            known @ ("Verified" | super::library::VERIFIED_THIS_SESSION) => (
                known,
                if blue {
                    theme::blue::OK
                } else {
                    theme::SUCCESS
                },
            ),
            other => (
                other,
                if blue {
                    theme::blue::SECONDARY_TEXT
                } else {
                    theme::SECONDARY_TEXT
                },
            ),
        }
    }
}

/// Shown under Play in Blue (board `D10-GP-SelectVsPlay`).
pub(super) const SELECT_VS_PLAY: &str =
    "Clicking a cover only selects it. Press Play to start the game when it is ready.";
/// The filter value that lists only installed games.
pub(super) const INSTALLED_FILTER: &str = "Installed";
/// Said once RPCS3 has been started with an installed game.
pub(super) const INSTALLED_PLAY_STARTED: &str = "RPCS3 was started with this game.";
/// Where a view has no Play of its own for an installed game (the
/// The button from a game whose folder is not there to the folders page.
const OPEN_GAME_FOLDERS: &str = "Open Game Folders";

/// controller views): it is started from its Game details.
pub(super) const INSTALLED_GAME_SENTENCE: &str =
    "This game is installed in RPCS3. Open Game details to play it.";
/// Preservation-only media has no launch route, so it gets this instead of
/// a readiness check.
pub(super) const PRESERVATION_ONLY_SENTENCE: &str = "A recording of a play session, kept for \
     preservation. EmuWiz has no verified replay workflow, so Play is not offered.";

/// One sentence that says what Play will do for this game.
fn readiness_sentence(game: &Game) -> &'static str {
    if game.attention {
        "Something needs attention before this can start. Game Details shows what."
    } else if game.identity_summary() == "Mismatch" {
        "Game identity evidence conflicts. Review it before play."
    } else if game.identified {
        "Play starts this game when it is ready."
    } else if game.platform != super::library::UNKNOWN_PLATFORM {
        "Play checks that this game can start, then starts it. Catalogue (DAT) verification is optional."
    } else {
        "More platform evidence is needed. Assign the platform or review the source folder."
    }
}

/// Platform, identity and DAT state on one line, without conflating them.
fn status_line(
    game: &Game,
    width: f32,
    blue: bool,
    not_ready: Option<&str>,
) -> egui::text::LayoutJob {
    let (status, colour) = status_text(game, blue);
    let status = match not_ready {
        Some(reason) => format!("Not ready · {reason}"),
        // The card has room for a few words: the long form (platform known,
        // game not yet identified) is in Game Details and the hover text.
        None if status == "Platform recognised · Game not yet identified" => {
            "Not verified".to_string()
        }
        None => status.to_string(),
    };
    let colour = if not_ready.is_some() {
        if blue {
            theme::blue::WARN
        } else {
            ATTENTION_TEXT
        }
    } else {
        colour
    };
    let font = egui::FontId::proportional(theme::METADATA_SIZE);
    let mut job = egui::text::LayoutJob::default();
    // The system comes last: some have long names, and the status is what the
    // card must still say when the line is cut.
    job.append(
        &status,
        0.0,
        egui::TextFormat {
            font_id: font.clone(),
            color: colour,
            ..Default::default()
        },
    );
    // A game whose folder is not there now says so on the card, right after
    // its status, so it survives the cut at the end of the line.
    if let Some(drive) = game.drive_mark() {
        job.append(
            &format!("  ·  {drive}"),
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: if blue {
                    theme::blue::WARN
                } else {
                    ATTENTION_TEXT
                },
                ..Default::default()
            },
        );
    }
    // Several records that are the same file stand as one card: say so after the status.
    if game.copies > 1 {
        job.append(
            &format!("  ·  {} copies", game.copies),
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: colour,
                ..Default::default()
            },
        );
    }
    // One status per card. The catalogue half is added only where it says
    // something the status does not: "Verified · DAT: Not checked" and
    // "Verified · DAT: Verified" were two statements about one question.
    let dat = game.dat_identity_summary();
    if super::status_words::dat_adds_something(&status, dat) {
        job.append(
            &format!("  ·  DAT: {dat}"),
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: theme::SECONDARY_TEXT,
                ..Default::default()
            },
        );
    }
    job.append(
        &format!(" · {}", game.system_name()),
        0.0,
        egui::TextFormat {
            font_id: font,
            color: theme::SECONDARY_TEXT,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 1,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    job
}

/// A title clamped to two lines so every card is the same height.
fn two_line_title(text: &str, width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: egui::FontId::proportional(theme::BODY_SIZE),
            color: theme::PRIMARY_TEXT,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: 2,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    job
}

impl App {
    /// The start-page view the shelf shows now (`None` for one no start
    /// page is made for).
    pub(super) fn browse_play_start_view(&self) -> Option<super::start_page::View> {
        super::start_page::view_of(
            &self.filter,
            self.one_per_game.view.enabled,
            self.collections.scoped().is_some(),
        )
    }

    pub(super) fn browse_play(&mut self, ui: &mut egui::Ui, selected_id: Option<i64>) {
        // Before this start's first rows: the remembered cards, while the
        // shelf still opens with the view they were for (a search or another
        // system shows "Loading…" instead).
        if !self.loaded
            && self
                .browse_play
                .start_page
                .as_ref()
                .is_some_and(|page| self.browse_play_start_view().as_ref() != Some(&page.view))
        {
            self.browse_play.start_page = None;
        }
        let preview = (!self.loaded)
            .then(|| self.browse_play.start_page.clone())
            .flatten();
        let library = match &preview {
            Some(page) => page.library.clone(),
            None => self.library.clone(),
        };
        let selected_game = selected_id.and_then(|id| library.game(id).cloned());
        // Decided before anything is drawn: a widget that overflows widens the
        // parent, and the layout below must not be sized from that.
        // Leaves the right-hand gutter, so the selected-game panel and the
        // view switch never sit flush against the window edge.
        let page_width = ui.available_width() - theme::SPACE_MD;

        self.folder_names_notice_row(ui);
        let sort_in_toolbar = self.browse_play_toolbar(ui);
        let short = ui.ctx().screen_rect().height() < VIEW_MENU_BELOW;
        if preview.is_some() {
            // Systems, batches and collections wait for the whole list; the
            // compact layout's panel header holds its place meanwhile, so the
            // cards stay where they are when it arrives.
            if library_compact(ui.ctx()) {
                ui.add_enabled_ui(false, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Button::new(
                                RichText::new("▶ Collections, systems and view")
                                    .size(20.0)
                                    .strong(),
                            )
                            .frame(false),
                        );
                        let _ = ui.button(SURPRISE_ME);
                    });
                });
            } else if let Some(page) = &preview {
                // The wide layout's systems rows: the height they had at this
                // width when the list was last complete, else one row. Taller
                // after all: the place is kept by game.
                let one_row = theme::SPACE_XS + 2.0 * ui.spacing().interact_size.y;
                let height = (page.systems)
                    .filter(|(width, _)| (width - page_width).abs() < 1.0)
                    .map_or(one_row, |(_, height)| height);
                // Read from a file: a damaged value never pushes the cards
                // off the page.
                let height = reserved_systems_height(height, one_row);
                ui.add_space(height);
            }
        } else if library_compact(ui.ctx()) {
            self.batch_selection
                .retain(|id| library.by_id.contains_key(&id));
            self.browse_play_batch_controls(ui, &library);
            self.library_filters_panel(ui, &library, sort_in_toolbar, short);
        } else {
            self.batch_selection
                .retain(|id| library.by_id.contains_key(&id));
            self.browse_play_batch_controls(ui, &library);
            let top = ui.cursor().top();
            ui.add_space(theme::SPACE_XS);
            self.browse_play_systems(ui, &library, !sort_in_toolbar, short);
            self.library_more_row(ui, &library, short);
            self.browse_play.systems_measured = Some((page_width, ui.cursor().top() - top));
        }
        let indices = if let Some(page) = &preview {
            self.browse_play.start_shown = Some(StartShown {
                total: page.total,
                ids: page.ids(),
                view: page.view.clone(),
            });
            page.indices.clone()
        } else {
            let indices = self.browse_play_indices();
            let before_grouping = indices.len();
            let indices = self.updates_under_their_game(indices);
            let indices = self.one_per_game_rows(ui.ctx(), indices);
            self.browse_play.list_counts = Some((before_grouping, indices.len()));
            self.library_selection_shortcuts(ui.ctx(), &indices);
            self.browse_play_sort_note(ui, &library, &indices);
            self.library_selection_bar(ui, &indices);
            self.library_selection_claim_escape(ui.ctx());
            self.remember_start_page(&indices);
            indices
        };
        let blue = theme::blue_profile(ui);
        self.browse_play_background(ui.ctx(), blue);
        ui.add_space(theme::SPACE_XS);
        ui.separator();

        let size = egui::vec2(page_width, ui.available_height());
        let height = size.y.max(260.0);
        let side_by_side_min = if theme::blue_profile(ui) {
            SIDE_BY_SIDE_MIN_WIDTH
        } else {
            900.0
        };
        if size.x >= side_by_side_min {
            let panel_width = (size.x * 0.32).clamp(340.0, 420.0);
            let gap = ui.spacing().item_spacing.x;
            let shelf_width = size.x - panel_width - gap;
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(shelf_width, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_size(egui::vec2(shelf_width, height));
                        self.browse_play_games(ui, &library, &indices, selected_id);
                    },
                );
                ui.allocate_ui_with_layout(
                    egui::vec2(panel_width, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_min_size(egui::vec2(panel_width, height));
                        match selected_game.as_ref() {
                            Some(game) => self.browse_play_selected(ui, game, false),
                            None => Self::selected_game_prompt(ui),
                        }
                    },
                );
            });
        } else {
            if let Some(game) = selected_game.as_ref() {
                self.browse_play_selected(ui, game, true);
                ui.add_space(theme::SPACE_SM);
            }
            self.browse_play_games(ui, &library, &indices, selected_id);
        }
        self.browse_play_batch_window(ui.ctx());
        self.collection_dialogs(ui.ctx());
        self.surprise_me_window(ui.ctx());
        self.edition_counts_window(ui.ctx());
        self.library_breakdown_window(ui.ctx());
        self.systems_review_window(ui.ctx());
    }

    /// One plain account of the library's numbers, so every total reconciles.
    fn library_breakdown_window(&mut self, context: &egui::Context) {
        if !self.browse_play.breakdown_open {
            return;
        }
        let library = self.library.clone();
        let scoped = self.collections.scoped().is_some();
        let (before, shown) = self
            .browse_play
            .list_counts
            .unwrap_or((library.games.len(), library.games.len()));
        let b = library.breakdown(before, shown, self.filter.shows_missing());
        let mut open = true;
        egui::Window::new("How your library adds up")
            .id(egui::Id::new("v2_library_breakdown"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .show(context, |ui| {
                ui.label("Every record EmuWiz keeps is counted once below. Nothing here has been deleted, and your game files are unchanged.");
                if scoped {
                    ui.small("A collection is open, so the list shows only its games. Close it to see the whole library.");
                }
                ui.add_space(theme::SPACE_SM);
                egui::Grid::new("v2_library_breakdown_grid")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        let row = |ui: &mut egui::Ui, label: &str, value: usize, hint: &str| {
                            ui.label(label).on_hover_text(hint);
                            ui.label(RichText::new(thousands(value)).monospace());
                            ui.end_row();
                        };
                        row(ui, "Games and archives shown now", b.shown, "The list on the Games page right now.");
                        row(ui, "Versions, updates and DLC shown under one game", b.grouped, "One per Game shows a single row for several versions of a game. Turn it off in View to list every file. Wii U updates and DLC are shown on their game's page.");
                        row(ui, "Identical copies shown on one card", b.copies, "The same file recorded twice (same size and SHA-1): one card stands for both. Nothing was removed.");
                        row(ui, "Hidden by your system, search or filters", b.filtered, "Choose All systems and clear the search to list them.");
                        if b.storage_pending {
                            ui.label("Missing games, hidden").on_hover_text("Known once your storage has been looked at.");
                            ui.label(RichText::new(CHECKING_STORAGE_SHORT).monospace());
                            ui.end_row();
                        } else {
                            row(ui, "Missing games, hidden", b.missing_hidden, "Their files were gone at the last scan. The records and saved information are kept. Use Show missing games to list them.");
                        }
                        row(ui, "Older versions replaced by a current game", b.older_versions, "Kept for history. A current record replaces each of them.");
                        row(ui, "Records of removed folders", b.removed_locations, "Their folder was removed from the library, and the files are no longer there or could not be checked. Kept, not deleted.");
                        ui.strong("Total records");
                        ui.label(RichText::new(thousands(b.records)).monospace().strong());
                        ui.end_row();
                    });
                ui.add_space(theme::SPACE_SM);
                if b.storage_pending {
                    ui.label("Your storage is still being looked at: games that can't be reached are counted in a moment.");
                } else if b.unreachable > 0 {
                    ui.label(format!(
                        "{} of the games above can't be reached right now (storage not connected or not responding). They stay listed.",
                        thousands(b.unreachable)
                    ));
                    if ui.button("Check storage").clicked()
                        && let Some(route) = super::nav_groups::entry("storage").and_then(|e| e.route())
                    {
                        self.go(route);
                    }
                }
                if b.accounted() != b.records {
                    ui.colored_label(ui.visuals().warn_fg_color, "These lines do not add up yet: the list is still being worked out.");
                }
            });
        if !open {
            self.browse_play.breakdown_open = false;
        }
    }

    /// The compact layout: collections, systems and the view choices under one
    /// panel (closed until asked for), headed by what is currently chosen, so
    /// the search and readiness row and the covers keep the screen.
    fn library_filters_panel(
        &mut self,
        ui: &mut egui::Ui,
        library: &super::library::Library,
        sort_in_toolbar: bool,
        short: bool,
    ) {
        let mut chosen = Vec::new();
        if !self.filter.platform.is_empty() {
            chosen
                .push(archivefs_core::platform::display_name_for(&self.filter.platform).to_owned());
        }
        // Every hidden choice is named, so a filter inside is never a surprise.
        chosen.extend(self.library_more_marks());
        let title = if chosen.is_empty() {
            "Collections, systems and view".to_string()
        } else {
            format!("Collections, systems and view · {}", chosen.join(" · "))
        };
        // Errors, the retry offer and the paused note stay in view whether or
        // not the panel is open.
        self.collection_message(ui);
        self.collection_journal_note(ui);
        // A collection being worked in keeps the panel open: its sort, rename
        // and delete controls are what the player is using.
        let working_in_collection = self
            .collections
            .scoped()
            .is_some_and(|view| !view.favourites);
        let open = self.browse_play.filters_open || working_in_collection;
        ui.horizontal(|ui| {
            let arrow = if open { "⬇" } else { "▶" };
            let header = ui.add(
                egui::Button::new(
                    RichText::new(format!("{arrow} {title}"))
                        .size(20.0)
                        .strong(),
                )
                .frame(false),
            );
            if header.clicked() && !working_in_collection {
                self.browse_play.filters_open = !open;
            }
            // Surprise me stays in this header; the wide layout has it (and
            // Verify Games) in the Quick actions menu.
            self.browse_play_surprise_button(ui);
        });
        if open {
            self.browse_play_scope_bar(ui, !short);
            if !short {
                self.missing_games_bar(ui, library);
            }
            self.edition_notices_bar(ui);
            ui.add_space(theme::SPACE_XS);
            self.browse_play_systems(ui, library, !sort_in_toolbar, short);
        }
    }

    /// What the closed More row stands for: every choice inside it that is
    /// not at its default, so nobody misses games because of a hidden filter.
    fn library_more_marks(&self) -> Vec<String> {
        let mut marks = Vec::new();
        if let Some(view) = self.collections.scoped() {
            marks.push(if view.favourites {
                "Favourites".to_string()
            } else {
                view.name.clone()
            });
        }
        if self.one_per_game.view.enabled {
            marks.push("One per Game".into());
        }
        if self.filter.show_missing {
            marks.push("missing games shown".into());
        }
        if self.filter.installed_only {
            marks.push("installed only".into());
        }
        // Not a filter, but never to be hidden: games on storage that is not
        // connected stay listed, and the way to check them is inside.
        let unreachable: usize = self.library.unavailable.values().sum();
        if unreachable > 0 && self.collections.scoped().is_none() {
            // Each state in the same words as Setup and Home ("not connected"
            // is only for a drive that is away; a folder that is gone says so).
            let mut by_state: Vec<(archivefs_core::catalogue_health::FolderState, usize)> =
                Vec::new();
            for (finding, games) in &self.library.storage_findings {
                match by_state
                    .iter_mut()
                    .find(|(state, _)| *state == finding.state)
                {
                    Some((_, total)) => *total += games,
                    None => by_state.push((finding.state, *games)),
                }
            }
            if by_state.is_empty() {
                marks.push(format!("{} not reachable", thousands(unreachable)));
            }
            for (state, games) in by_state {
                marks.push(format!(
                    "{}: {}",
                    super::home_blue::front::folder_state_name(state),
                    thousands(games)
                ));
            }
        }
        marks
    }

    /// The More button, at the end of the systems row: collections, views and
    /// missing games, marked with whatever is chosen inside it.
    fn library_more_toggle(&mut self, ui: &mut egui::Ui) {
        let working_in_collection = self
            .collections
            .scoped()
            .is_some_and(|view| !view.favourites);
        let open = self.browse_play.filters_open || working_in_collection;
        let marks = self.library_more_marks();
        // The font has no down-pointing triangle: an open row says so in words.
        let label = match (open, marks.is_empty()) {
            (false, true) => "▶ More".to_string(),
            (false, false) => format!("▶ More · {}", marks.join(" · ")),
            // The opened row shows the choices themselves; repeating them in
            // the label made it wrap onto a row of its own at 1920.
            (true, _) => "Fewer".to_string(),
        };
        let button = ui.button(label).on_hover_text(
            "Collections, Favourites, One per Game, missing games and Library Views.",
        );
        if button.clicked() && !working_in_collection {
            self.browse_play.filters_open = !open;
        }
    }

    /// What the More button (see `library_more_toggle`) opens: collections,
    /// views and missing games, the same controls the rows above the games
    /// used to show.
    fn library_more_row(
        &mut self,
        ui: &mut egui::Ui,
        library: &super::library::Library,
        short: bool,
    ) {
        self.collection_message(ui);
        self.collection_journal_note(ui);
        // A collection being worked in keeps the row open: its sort, rename
        // and delete controls are what the player is using.
        let working_in_collection = self
            .collections
            .scoped()
            .is_some_and(|view| !view.favourites);
        let open = self.browse_play.filters_open || working_in_collection;
        if open {
            self.browse_play_scope_bar(ui, !short);
            // A short window has no room for another row: the same choices
            // are in a menu beside the systems.
            if !short {
                self.missing_games_bar(ui, library);
            }
        }
        // Saved choices that do not apply, and settings that cannot be read.
        self.edition_notices_bar(ui);
    }

    /// The view choices as one button, for a short window.
    fn view_menu(&mut self, ui: &mut egui::Ui) {
        let library = self.library.clone();
        ui.menu_button("View", |ui| {
            ui.set_min_width(280.0);
            self.one_per_game_bar(ui);
            self.missing_games_bar(ui, &library);
            self.installed_games_bar(ui, &library);
        });
    }

    /// The "Installed" view: only games an emulator already has installed.
    /// Offered once the Library has such a game.
    fn installed_games_bar(&mut self, ui: &mut egui::Ui, library: &super::library::Library) {
        if library.installed.is_empty() && !self.filter.installed_only {
            return;
        }
        if ui
            .checkbox(&mut self.filter.installed_only, INSTALLED_FILTER)
            .on_hover_text(
                "Show only games an emulator already has installed (PlayStation 3 games in RPCS3).",
            )
            .changed()
        {
            self.browse_play_reset_scroll();
            self.interacted = true;
        }
    }

    /// Games whose files are known to be missing: hidden unless asked for.
    fn missing_games_bar(&mut self, ui: &mut egui::Ui, library: &super::library::Library) {
        if self.collections.scoped().is_some() {
            return;
        }
        let here = |counts: &std::collections::BTreeMap<String, usize>| -> usize {
            match self.filter.platform.as_str() {
                "" => counts.values().sum(),
                platform => counts.get(platform).copied().unwrap_or(0),
            }
        };
        let (missing, unavailable) = (here(&library.known_missing), here(&library.unavailable));
        if missing == 0 && unavailable == 0 && !self.filter.show_missing {
            return;
        }
        let mut go = None;
        ui.horizontal_wrapped(|ui| {
            let changed = ui
                .checkbox(&mut self.filter.show_missing, "Show missing games")
                .on_hover_text(
                    "Games whose files were gone when EmuWiz last scanned their folder. Their records and saved information are kept either way. Files on storage that is not connected are not hidden. The numbers are for the whole library or the chosen system; a search does not change them.",
                )
                .changed();
            let scope = match self.filter.platform.as_str() {
                "" => "in all systems",
                platform => &format!("in {}", archivefs_core::platform::display_name_for(platform)),
            };
            let games = format!(
                "{} missing {}",
                thousands(missing),
                if missing == 1 { "game" } else { "games" }
            );
            let shown = match self.filter.shows_missing() {
                true => "included",
                false => "hidden",
            };
            ui.small(format!("{games} {shown} {scope}"));
            if unavailable > 0 {
                ui.small(format!(
                    "· {} can't be reached right now, still listed",
                    thousands(unavailable)
                ))
                .on_hover_text(
                    "The drive or network folder is not connected, is not responding, or cannot be shown to be the one EmuWiz recorded, or the game folder is empty or gone and has not been scanned since. These games are not counted as missing, and nothing is removed because of it.",
                );
                if ui.small_button("Check storage").clicked()
                    && let Some(route) = super::nav_groups::entry("storage").and_then(|e| e.route())
                {
                    go = Some(route);
                }
            }
            if changed {
                self.browse_play_reset_scroll();
                self.interacted = true;
                self.preferences_dirty = Some(std::time::Instant::now());
            }
        });
        if let Some(route) = go {
            self.go(route);
        }
    }

    fn browse_play_batch_controls(&mut self, ui: &mut egui::Ui, library: &super::library::Library) {
        if !self.batch_selecting && self.batch_selection.len() == 0 && !self.batch_state.active() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(format!(
                "{} / 25 selected for artwork",
                self.batch_selection.len()
            ))
            .on_hover_text(SELECT_FOR_ARTWORK_HINT);
            if ui
                .add_enabled(
                    // Saved metadata is part of what is still being read.
                    library.settled()
                        && (self.batch_selection.len() > 0 || self.batch_state.active()),
                    egui::Button::new(if self.batch_state.active() {
                        "Resume batch"
                    } else {
                        "Enrich metadata"
                    }),
                )
                .clicked()
            {
                if !self.batch_state.active() {
                    let games = self
                        .batch_selection
                        .ids()
                        .filter_map(|id| library.game(id))
                        .map(|game| (game.archive.clone(), game.screenscraper.clone()))
                        .collect();
                    self.batch_message = self.batch_state.prepare_blue(games).err();
                }
                self.batch_open = true;
            }
            if ui.small_button("Clear selection").clicked() {
                self.batch_selection.clear();
            }
        });
        if self.batch_selecting {
            ui.add(
                egui::Label::new(
                    RichText::new(ARTWORK_PICKER_PURPOSE)
                        .size(theme::METADATA_SIZE)
                        .color(theme::SECONDARY_TEXT),
                )
                .wrap(),
            );
        }
        if let Some(message) = &self.batch_message {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
    }

    fn browse_play_batch_window(&mut self, context: &egui::Context) {
        if !self.batch_open {
            return;
        }
        let mut open = self.batch_open;
        egui::Window::new("Batch metadata enrichment")
            .open(&mut open).resizable(true).vscroll(true)
            .default_width(580.0).max_width(700.0).max_height(500.0)
            .show(context, |ui| {
                let workflows = self.native_workflows.get_or_insert_with(||
                    Box::new(super::native_workflows::NativeWorkflows::new(context.clone())));
                let batch_action = crate::screenscraper_batch_enrichment_page::show_blue(
                    ui, &mut self.batch_state, &workflows.app.screenscraper_page);
                if let Some(crate::screenscraper_enrichment_page::ScreenScraperEnrichmentAction::UndoBatch { applied }) = &batch_action {
                    // Each game is undone with the receipt its own batch Apply
                    // returned, so a newer change is left alone. (Limit: this
                    // small write still runs on the window thread, like Apply.)
                    let job = self.activity.queue("Undoing metadata", self.router.current.clone(), false);
                    self.activity.start(job);
                    let results = archivefs_core::default_database_path()
                        .and_then(archivefs_core::Database::open_existing)
                        .map(|mut db| db.undo_screenscraper_enrichments(applied))
                        .unwrap_or_else(|error| {
                            let text = error.to_string();
                            applied.iter().map(|(id, _)| (*id, Err(text.clone()))).collect()
                        });
                    self.batch_state.finish_undo(&results);
                    let done = results.iter().filter(|(_, result)| result.is_ok()).count();
                    let rows = archivefs_core::default_database_path()
                        .and_then(|path| archivefs_core::Database::open_read_only(&path))
                        .and_then(|db| db.load_screenscraper_enrichments());
                    match rows {
                        Ok(rows) => {
                            for (id, result) in &results {
                                if result.is_ok() {
                                    let saved = rows.iter().find(|row| row.archive_id == *id).cloned();
                                    self.set_batch_row_enrichment(*id, saved);
                                }
                            }
                        }
                        // Keep the rows as they are and say so, rather than
                        // showing every game as without metadata.
                        Err(_) => self.batch_state.note_undo(
                            "The saved metadata could not be read again, so the game list may still show the old state until you reopen it.",
                        ),
                    }
                    self.activity.finish(
                        job,
                        format!("Undone for {done} of {} games.", results.len()),
                        (done < results.len()).then(|| format!("{} games were left as they are.", results.len() - done)),
                    );
                } else if let Some(crate::screenscraper_enrichment_page::ScreenScraperEnrichmentAction::Apply { archive_id, values, receipt }) = batch_action
                {
                    let result = self.batch_state.current_blue_write(archive_id)
                        .ok_or_else(|| "The reviewed game is no longer current.".to_string())
                        .and_then(|(expected, prior_values, prior_receipt)| {
                            archivefs_core::default_database_path()
                                .and_then(archivefs_core::Database::open_existing)
                                .and_then(|mut db| db.apply_screenscraper_enrichment_if_current(&expected, prior_values.as_ref(), prior_receipt.as_ref(), &values, &receipt))
                                .map_err(|error| error.to_string())
                        });
                    match result {
                        Ok(stored) => {
                            self.batch_state.mark_applied(archive_id, stored.clone());
                            self.cache_applied_batch_enrichment(
                                archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment {
                                    archive_id, values, receipt: stored,
                                },
                            );
                        }
                        Err(error) => self.batch_state.mark_apply_failed(archive_id, error),
                    }
                }
                if self.batch_state.active() { context.request_repaint_after(std::time::Duration::from_millis(100)); }
            });
        self.batch_open = open;
    }

    pub(super) fn cache_applied_batch_enrichment(
        &mut self,
        saved: archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment,
    ) {
        self.set_batch_row_enrichment(saved.archive_id, Some(saved));
    }

    /// The library row's saved metadata after an Apply or an Undo.
    fn set_batch_row_enrichment(
        &mut self,
        archive_id: i64,
        saved: Option<archivefs_core::screenscraper_enrichment::PersistedScreenScraperEnrichment>,
    ) {
        if let Some(index) = self.library.by_id.get(&archive_id).copied() {
            Arc::make_mut(&mut self.library).games[index].screenscraper = saved;
            // A resolved row may already contain the previous provider values.
            // reload also advances the generation when indexing is in flight, so
            // an older worker cannot publish its stale snapshot afterward.
            self.artwork.reload(self.library.clone());
        }
    }

    /// The games matching the current search and system. Recomputed only when
    /// the filter or the library changes.
    /// A Wii U game's updates and DLC, each one click away; on the page of an
    /// update or DLC, its game, or that it is not in the library. For a Switch
    /// package, what its own contents say that its name does not.
    pub(super) fn updates_and_dlc_panel(&mut self, ui: &mut egui::Ui, game: &super::library::Game) {
        if game.platform == "Switch"
            && let Some(words) =
                archivefs_core::dat::rom_organisation::switch_kind::words_from_contents(
                    &game.archive.absolute_path,
                    &game.platform,
                )
        {
            ui.add_space(theme::SPACE_SM);
            ui.label(words);
            if !game.counts_as_a_game() {
                ui.label("This is not a game of its own: it needs the game it belongs to.");
            }
        }
        if game.platform != "WiiU" {
            return;
        }
        let library = self.library.clone();
        let Some(at) = library.by_id.get(&game.archive.id).copied() else {
            return;
        };
        let mut open = None;
        let mut link = |ui: &mut egui::Ui, other: &super::library::Game| {
            let words = archivefs_core::dat::rom_organisation::switch_kind::kind_words(
                &other.archive.absolute_path,
                &other.platform,
            );
            if ui
                .link(other.list_title())
                .on_hover_text(words.unwrap_or_default())
                .clicked()
            {
                open = Some(other.archive.id);
            }
        };
        if !game.counts_as_a_game() {
            ui.add_space(theme::SPACE_SM);
            match library
                .under_game
                .get(&at)
                .and_then(|base| library.games.get(*base))
            {
                Some(base) => {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("This is not a game of its own. It belongs to:");
                        link(ui, base);
                    });
                }
                None => {
                    ui.label("This is an update or DLC, not a game of its own. The game it belongs to is not in your library.");
                }
            }
        } else {
            let extras: Vec<_> = library.updates_and_dlc_of(at).collect();
            if extras.is_empty() {
                return;
            }
            ui.add_space(theme::SPACE_SM);
            ui.strong("Updates and DLC");
            for extra in extras {
                link(ui, extra);
            }
            ui.small(
                "Told apart by the title ID in each file's name. EmuWiz does not install them.",
            );
        }
        if let Some(id) = open {
            self.go(Route::Game(id));
        }
    }

    /// The list without the updates and DLC whose game is in it. A collection
    /// lists the exact files it was made of.
    pub(super) fn updates_under_their_game(&mut self, list: Arc<Vec<usize>>) -> Arc<Vec<usize>> {
        if self.library.under_game.is_empty() || self.collections.scoped().is_some() {
            self.browse_play.under_games = None;
            return list;
        }
        let library = Arc::downgrade(&self.library);
        if let Some(made) = &self.browse_play.under_games
            && made.library.ptr_eq(&library)
            && Arc::ptr_eq(&made.from, &list)
        {
            return made.rows.clone();
        }
        let rows = Arc::new(self.library.with_updates_under_their_game(&list));
        self.browse_play.under_games = Some(UnderGames {
            library,
            from: list,
            rows: rows.clone(),
        });
        rows
    }

    pub(super) fn browse_play_indices(&mut self) -> Arc<Vec<usize>> {
        let key = (
            self.filter.platform.clone(),
            self.filter.search.trim().to_lowercase(),
            (self.filter.readiness, self.filter.cache_aware),
            (
                self.filter.unverified_only,
                self.filter.sort,
                self.filter.show_missing,
                self.filter.installed_only,
            ),
            Arc::as_ptr(&self.library) as usize,
            self.collections
                .scoped()
                .map(|view| (view.id, self.collections.version(), self.collections.sort)),
            Arc::as_ptr(&self.filter.installed_twins) as usize,
        );
        let scoped = key.5.is_some();
        if self.browse_play.key.as_ref() != Some(&key) {
            // Starring inside a collection keeps the place in the list.
            let only_members_changed = self.browse_play.key.as_ref().is_some_and(|old| {
                (&old.0, &old.1, old.2, old.3, old.4) == (&key.0, &key.1, key.2, key.3, key.4)
                    && old.5.map(|(id, _, sort)| (id, sort))
                        == key.5.map(|(id, _, sort)| (id, sort))
            });
            // Only the library was read again (same search, system and
            // filters): keep the place until the new list says otherwise.
            let only_library_changed = self.browse_play.place.is_some()
                && self.browse_play.key.as_ref().is_some_and(|old| {
                    (&old.0, &old.1, old.2, old.3, old.5) == (&key.0, &key.1, key.2, key.3, key.5)
                });
            if !only_library_changed {
                self.browse_play.place = None;
            }
            // The remembered cards handed over: the same games, same place.
            // Only while the shelf still shows the cards' view: a search or
            // another system typed meanwhile gets its own answer, not them.
            let view = self.browse_play_start_view();
            let from_start_page = (self.browse_play.start_shown.as_ref())
                .is_some_and(|shown| view.as_ref() == Some(&shown.view));
            self.browse_play.reset_scroll |=
                !only_members_changed && !only_library_changed && !from_start_page;
            if self
                .browse_play
                .key
                .as_ref()
                .is_some_and(|old| old.4 != key.4)
            {
                // A different catalogue: earlier answers no longer describe it.
                self.browse_play.readiness.clear();
                self.browse_play.background.invalidate();
            }
            self.browse_play.key = Some(key);
            self.browse_play.library_token = Arc::downgrade(&self.library);
            if let Some(view) = self.collections.scoped() {
                self.browse_play.indices = Arc::new(super::collections::scoped_indices(
                    &self.library,
                    view,
                    &self.filter,
                    self.collections.sort,
                ));
                self.browse_play_check_place();
                // Classic shares the filter and reads the worker's list.
                if !only_members_changed && self.library.games.len() > IMMEDIATE_FILTER_LIMIT {
                    self.change_filter();
                }
            } else if self.library.games.len() <= IMMEDIATE_FILTER_LIMIT {
                self.browse_play.keep_list_until_answer = false;
                self.browse_play.start_shown = None;
                self.browse_play.indices = Arc::new(self.library.filter(&self.filter));
                self.browse_play_check_place();
            } else if (only_library_changed || from_start_page)
                && self.browse_play.keep_list_until_answer
                && (self.browse_play.indices.iter()).all(|&i| i < self.library.games.len())
            {
                // Same games in the same order: the list shown stays valid
                // until the worker's answer replaces it.
                self.browse_play.applied_generation = None;
                self.change_filter();
            } else {
                self.browse_play.keep_list_until_answer = false;
                self.browse_play.start_shown = None;
                self.browse_play.indices = Arc::default();
                self.browse_play.applied_generation = None;
                self.change_filter();
            }
        }
        if !scoped
            && self.library.games.len() > IMMEDIATE_FILTER_LIMIT
            && self.filter_dirty.is_none()
            && !self.filter_inflight
            && self.browse_play.applied_generation != Some(self.filter_generation)
        {
            // The list shown was kept for this answer (first cards, a reload):
            // the place goes over by game, not by pixels.
            if self.browse_play.keep_list_until_answer && self.browse_play.place.is_none() {
                self.browse_play_remember_place();
            }
            self.browse_play.indices = Arc::new(self.indices.clone());
            self.browse_play.applied_generation = Some(self.filter_generation);
            self.browse_play.keep_list_until_answer = false;
            if let Some(shown) = self.browse_play.start_shown.take() {
                // How the first cards compared with the whole list.
                let answer: Vec<i64> = (self.browse_play.indices.iter())
                    .take(shown.ids.len())
                    .filter_map(|&i| self.library.games.get(i))
                    .map(|game| game.archive.id)
                    .collect();
                let differ = (answer.iter().zip(shown.ids.iter()))
                    .filter(|(a, b)| a != b)
                    .count()
                    + shown.ids.len().abs_diff(answer.len());
                log::debug!(
                    "gui_v2 library: first cards {} the whole list ({differ} of {} places differ)",
                    if differ == 0 {
                        "matched"
                    } else {
                        "did not match"
                    },
                    shown.ids.len()
                );
                // The focused game stays the focused game, found by id.
                let focused = (self.browse_play.focused_card.map(|(_, id)| id))
                    .or(self.browse_play.focus_game);
                if differ > 0
                    && let Some(id) = focused
                {
                    let games = &self.library.games;
                    match (self.browse_play.indices.iter())
                        .position(|&i| games.get(i).is_some_and(|g| g.archive.id == id))
                    {
                        Some(position) => self.browse_play.alpha_jump = Some(position),
                        None => self.browse_play.focused_not_listed = true,
                    }
                }
            }
            self.browse_play_check_place();
        }
        let base = self.browse_play.indices.clone();
        let filter = self.filter.readiness;
        if !self.filter.uses_cache() {
            self.browse_play.readiness_view = None;
            return base;
        }
        let token = Arc::as_ptr(&base) as usize;
        let version = self.browse_play.readiness.version();
        if let Some((t, v, f, view)) = &self.browse_play.readiness_view
            && (*t, *v, *f) == (token, version, filter)
        {
            return view.clone();
        }
        let view = Arc::new(apply_readiness(
            &self.library,
            base.to_vec(),
            &self.filter,
            &self.browse_play.readiness,
        ));
        self.browse_play.readiness_view = Some((token, version, filter, view.clone()));
        view
    }

    /// Before a reload nobody asked for: which games the shelf shows now.
    /// The catalogue check that a remembered Play waited for will not come:
    /// nothing starts, and the card says why.
    pub(super) fn browse_play_drop_remembered_play(&mut self) {
        if let Some(held) = self.browse_play.play_after_checks.take() {
            self.browse_play.play_checked_note = Some((held.game, PLAY_NOT_CHECKED));
        }
    }

    pub(super) fn browse_play_remember_place(&mut self) {
        let shown = &self.browse_play.indices;
        let games = &self.library.games;
        self.browse_play.place = (!shown.is_empty()).then(|| {
            shown
                .iter()
                .filter_map(|i| games.get(*i).map(|game| game.archive.id))
                .collect()
        });
    }

    /// The new list after such a reload: the same list keeps its scroll. A
    /// different one keeps the place by game: the focused game, else the one
    /// at the top of the view, else the nearest one before the reload that is
    /// still listed. Only when none is left does it start at the top. Focus
    /// is never given to a card that did not have it.
    pub(super) fn browse_play_check_place(&mut self) {
        let Some(before) = self.browse_play.place.take() else {
            return;
        };
        let games = &self.library.games;
        let same = before.len() == self.browse_play.indices.len()
            && self
                .browse_play
                .indices
                .iter()
                .zip(&before)
                .all(|(i, id)| games.get(*i).is_some_and(|game| game.archive.id == *id));
        if same {
            return;
        }
        let position_of: std::collections::HashMap<i64, usize> = (self.browse_play.indices.iter())
            .enumerate()
            .filter_map(|(position, &i)| games.get(i).map(|game| (game.archive.id, position)))
            .collect();
        let focused = self.browse_play.focused_card.map(|(_, id)| id);
        // Not scrolled and no card in hand: the top stays the top, also when
        // the new list brings games before the first one shown.
        if focused.is_none() && self.browse_play.at_top {
            self.browse_play.reset_scroll = true;
            return;
        }
        let anchor = focused.or(self.browse_play.top_visible);
        let Some(at) = anchor.and_then(|id| before.iter().position(|b| *b == id)) else {
            self.browse_play.reset_scroll = true;
            return;
        };
        // The anchor itself, then outward: after it first, then before it.
        let found = (at..before.len())
            .chain((0..at).rev())
            .find_map(|k| position_of.get(&before[k]).map(|p| (before[k], *p)));
        match found {
            Some((id, position)) => {
                self.browse_play.scroll_to = Some(position);
                if focused == Some(id) {
                    self.browse_play.focus_game = Some(id);
                }
            }
            None => self.browse_play.reset_scroll = true,
        }
    }

    pub(super) fn browse_play_reset_scroll(&mut self) {
        self.browse_play.reset_scroll = true;
    }

    /// Drop every readiness answer whose inputs moved: the library snapshot
    /// (disc sets, catalogue rows) or what the checks read (emulator scans,
    /// BIOS evidence, emulator choice, settings). Until a game has been
    /// selected once, no scan has run and there is nothing to check against.
    fn sync_readiness_freshness(&mut self) {
        let state = &mut self.browse_play;
        let generation = self
            .native_workflows
            .as_ref()
            .map(|w| w.database_generation());
        state.note_database_generation(generation);
        let readiness = self
            .native_workflows
            .as_ref()
            .map(|w| w.emulator_readiness());
        // One signature, and one reuse window for its expensive part, shared
        // with the selected game's drawn launch input.
        let signature = self
            .native_workflows
            .as_ref()
            .and_then(|w| w.environment_signature(std::time::Instant::now()));
        if state.env_signature != signature {
            state.env_signature = signature;
            state.background.invalidate();
            state.readiness.clear();
            state.env =
                signature.zip(readiness.and_then(super::bg_readiness::EnvSnapshot::capture));
        }
    }

    /// Record a launch check another screen (Game Details, Setup & Doctor,
    /// Big Picture) just showed for `game` in the Library's one readiness
    /// cache, so the Ready view agrees with it. Freshness is checked first,
    /// so the answer is stored against the inputs it was taken under; a
    /// checking, stale or partial answer forgets the game (Not checked).
    /// Preservation-only media gets no launch check here, as in the Library.
    pub(super) fn note_checked_readiness(
        &mut self,
        game: &Game,
        view: &super::launch_readiness_summary::CompactReadiness,
    ) {
        if game.no_file_launch() || game.checks_pending {
            return;
        }
        self.sync_readiness_freshness();
        let result = CheckedReadiness::from_compact(view);
        self.browse_play.readiness.record(game, result);
    }

    /// Keep the background readiness checks in step with what is on screen.
    /// Blue only. Never selects a game, loads evidence for the details panel,
    /// or starts any scan; it waits until the foreground has finished them.
    fn browse_play_background(&mut self, context: &egui::Context, blue: bool) {
        if !blue {
            return;
        }
        self.sync_readiness_freshness();
        let state = &mut self.browse_play;
        for (id, outcome) in state.background.drain() {
            if let Some(game) = self.library.game(id) {
                super::bg_readiness::record_outcome(&mut state.readiness, game, outcome);
            }
        }
        // The games drawn last frame, in order and without repeats.
        state.visible = std::mem::take(&mut state.visible_now);
        state.visible.dedup();
        let Some((_, env)) = &state.env else {
            return;
        };
        let candidates = state.background.candidates(
            state.visible.iter().filter_map(|id| self.library.game(*id)),
            |game| state.readiness.get(game).is_some(),
        );
        let mut startable = Vec::with_capacity(candidates.len());
        for mut job in candidates {
            // Fail closed: with no workflows or no library snapshot the disc
            // set context is unknown, so the game is not answered (yet).
            job.multidisc = self
                .native_workflows
                .as_ref()
                .is_none_or(|w| w.has_multidisc_context(&job.archive.absolute_path));
            if job.multidisc {
                state.background.settle(job.id);
                continue;
            }
            startable.push(job);
        }
        // A game whose storage is not answering (or is still being asked,
        // or already holds as many readers as it may) is passed by and
        // offered again later: nothing is read from it, and the games after
        // it still get their turn.
        let admitted = state.background.admit(startable, |job| {
            crate::storage_gate::permit(&job.archive.absolute_path)
        });
        for (job, permit) in admitted {
            state.background.spawn(env, job, context.clone(), permit);
        }
    }

    /// Returns whether the sort control was drawn here. A narrow window
    /// stacks the toolbar, and the sort control then joins the view switch's
    /// row, which has room, instead of wrapping the systems row onto a line
    /// of its own and pushing the game panel down.
    fn browse_play_toolbar(&mut self, ui: &mut egui::Ui) -> bool {
        // The view switch keeps its width; the search takes what is left and
        // shrinks before it can run over List/Grid. When even a small search
        // cannot share the row, the switch drops to its own row.
        let font = egui::TextStyle::Button.resolve(ui.style());
        let pad = 2.0 * ui.spacing().button_padding.x;
        let gap = ui.spacing().item_spacing.x;
        let measure = |text: &str| super::title_fit::text_width(ui, text, &font) + pad;
        // The artwork toggle is laid out at its narrowest labels; a longer
        // one is shown only where the row has room left for it.
        // Counted at the label it really shows: "Done selecting" only while
        // the picker is open, otherwise the short one.
        let toggle = if self.batch_selecting {
            measure("Done selecting").max(measure(SELECT_FOR_ARTWORK_SHORT))
        } else {
            measure(SELECT_FOR_ARTWORK_SHORT)
        };
        let full_extra = (measure(SELECT_FOR_ARTWORK) - toggle).max(0.0);
        let medium_extra = (measure(SELECT_FOR_ARTWORK_MEDIUM) - toggle).max(0.0);
        let switch = measure("List") + measure("Grid") + toggle + measure(BIG_PICTURE) + 3.0 * gap;
        let clear = if self.filter.search.is_empty() {
            0.0
        } else {
            measure("Clear") + gap
        };
        let blue = theme::blue_profile(ui);
        let attention = |label: fn(ReadinessFilter) -> &'static str| {
            if blue {
                ReadinessFilter::ALL
                    .iter()
                    .map(|filter| measure(label(*filter)) - pad + 2.0 * READINESS_BUTTON_PAD + 2.0)
                    .sum::<f32>()
                    + gap
            } else {
                0.0
            }
        };
        let available = ui.available_width();
        let room_beside = |label: fn(ReadinessFilter) -> &'static str| {
            available - switch - clear - attention(label) - gap
        };
        // The four choices stay side by side with the short name where the
        // full one would turn them into a dropdown (1024 wide).
        let choice_label: fn(ReadinessFilter) -> &'static str =
            if room_beside(ReadinessFilter::label) < SEARCH_MIN_WIDTH {
                ReadinessFilter::short_label
            } else {
                ReadinessFilter::label
            };
        let room = room_beside(choice_label);
        let search = room.min(300.0);
        let stacked = search < SEARCH_MIN_WIDTH;
        // On one row a longer artwork label may take width from the search,
        // never below the search's minimum.
        // The label is chosen so the search keeps a comfortable width after
        // the reserve: at 1280 wide that is the short "Artwork", not a
        // search squeezed to a stub.
        let artwork_in_row = artwork_label_for(
            room - TOOLBAR_RESERVE,
            full_extra,
            medium_extra,
            SEARCH_COMFORT_WIDTH,
        );
        let search = if stacked {
            search
        } else {
            match artwork_in_row {
                ArtworkLabel::Full => (room - full_extra).min(300.0),
                ArtworkLabel::Medium => (room - medium_extra).min(300.0),
                ArtworkLabel::Short => search,
            }
        };
        let search = if stacked {
            let menu = measure("View") + gap;
            (available - clear - menu - gap).clamp(SEARCH_MIN_WIDTH.min(available), 300.0)
        } else {
            // Measured text runs narrower than the drawn buttons (frames,
            // rounding): the search gives up a reserve so "Not checked" never
            // touches Big Picture (seen at 1280 wide: 8 points touched, none
            // overlapped by about 8). The labels above were chosen from the
            // unreduced room, as before.
            (search - TOOLBAR_RESERVE).max(SEARCH_MIN_WIDTH.min(search))
        };
        let attention_filter = |this: &mut Self, ui: &mut egui::Ui| {
            if !blue {
                return;
            }
            if stacked {
                // A narrow window keeps one control's width: the same four
                // choices in a dropdown instead of a four-button row.
                let before = this.filter.readiness;
                egui::ComboBox::from_id_salt("readiness_filter")
                    .selected_text(this.filter.readiness.label())
                    .show_ui(ui, |ui| {
                        for choice in ReadinessFilter::ALL {
                            ui.selectable_value(&mut this.filter.readiness, choice, choice.label())
                                .on_hover_text(readiness_filter_hint(choice));
                        }
                    });
                if this.filter.readiness != before {
                    this.filter.cache_aware = true;
                }
                return;
            }
            // One tight segmented group, so four choices stay on the row.
            ui.scope(|ui| {
                ui.spacing_mut().button_padding.x = READINESS_BUTTON_PAD;
                ui.spacing_mut().item_spacing.x = 2.0;
                for choice in ReadinessFilter::ALL {
                    if ui
                        .add(toggle_button(
                            choice_label(choice),
                            this.filter.readiness == choice,
                        ))
                        .on_hover_text(readiness_filter_hint(choice))
                        .clicked()
                    {
                        this.filter.readiness = choice;
                        // Blue folds finished launch checks into these views.
                        this.filter.cache_aware = true;
                    }
                }
            });
        };
        let view_switch = |this: &mut Self, ui: &mut egui::Ui| {
            view_toggle(ui, &mut this.filter.list, false, "Grid");
            view_toggle(ui, &mut this.filter.list, true, "List");
        };
        ui.horizontal(|ui| {
            let field = ui
                .add_sized(
                    [search, 34.0],
                    egui::TextEdit::singleline(&mut self.filter.search)
                        .hint_text("Search games")
                        .desired_width(search),
                )
                .on_hover_text("Search by title or system name.");
            super::pad_shell::mark_suggestions(&field);
            if !self.filter.search.is_empty() && ui.button("Clear").clicked() {
                self.filter.search.clear();
            }
            if stacked && ui.ctx().screen_rect().height() < SHORT_WINDOW {
                self.view_menu(ui);
            }
            if !stacked {
                attention_filter(self, ui);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    view_toggle(ui, &mut self.filter.list, true, "List");
                    view_toggle(ui, &mut self.filter.list, false, "Grid");
                    self.browse_play_selection_toggle(ui, artwork_in_row);
                    self.big_picture_button(ui);
                });
            }
        });
        if stacked {
            ui.horizontal_wrapped(|ui| {
                attention_filter(self, ui);
                view_switch(self, ui);
                // The very narrow layout: the short label keeps Big Picture
                // and the Sort box on this row. The full name is announced on
                // focus and the picker states its purpose once open.
                self.browse_play_selection_toggle(ui, ArtworkLabel::Short);
                self.big_picture_button(ui);
                self.browse_play_sort_control(ui);
            });
        }
        if blue
            && let Some(note) = readiness_filter_note(
                self.filter.readiness,
                self.browse_play.readiness.len(),
                self.library.games.len(),
                self.browse_play.background.in_flight() > 0,
            )
        {
            ui.add(
                egui::Label::new(
                    RichText::new(note)
                        .size(theme::METADATA_SIZE)
                        .color(theme::blue::SECONDARY_TEXT),
                )
                .wrap(),
            );
        }
        stacked
    }

    /// The sort control. It sits at the end of the systems row (or of the
    /// stacked toolbar's second row), so it adds no row of its own: when the full "Sort: …" label
    /// does not fit on what is left of the row, a short "Sort" box takes its
    /// place and names the current order on hover.
    fn browse_play_sort_control(&mut self, ui: &mut egui::Ui) {
        // Inside a collection its own order (scope bar) applies instead.
        if self.collections.scoped().is_some() {
            return;
        }
        let full = sort_button_text(self.filter.sort);
        // A combo box asks the row only for the space left on it, so the
        // wrapping row never moves it down and its label runs off the edge.
        // Claiming the label's width first lets the row place it.
        let spacing = ui.spacing();
        let font = egui::TextStyle::Button.resolve(ui.style());
        let icon = spacing.icon_spacing + spacing.icon_width;
        let pad = spacing.button_padding.x;
        let combo_width = spacing.combo_width;
        let height = spacing.interact_size.y;
        let remaining = ui.available_rect_before_wrap().width();
        let full_width =
            (super::title_fit::text_width(ui, &full, &font) + icon + 2.0 * pad).max(combo_width);
        // The short box also trims its side padding: on a narrow Blue window
        // that is what keeps it on the row instead of wrapping it.
        let (text, width, pad) = if full_width <= remaining {
            (full, full_width, pad)
        } else {
            let short_pad = pad.min(SORT_SHORT_PAD);
            let width = (super::title_fit::text_width(ui, SORT_SHORT_LABEL, &font)
                + icon
                + 2.0 * short_pad)
                .ceil();
            (SORT_SHORT_LABEL.to_owned(), width, short_pad)
        };
        let hover = format!(
            "{}. {}",
            sort_button_text(self.filter.sort),
            self.filter.sort.hint()
        );
        ui.allocate_ui(egui::vec2(width, height), |ui| {
            ui.spacing_mut().button_padding.x = pad;
            egui::ComboBox::from_id_salt("library_sort")
                .selected_text(text)
                .width(width)
                .wrap_mode(egui::TextWrapMode::Extend)
                .show_ui(ui, |ui| {
                    for choice in SortOrder::ALL {
                        ui.selectable_value(&mut self.filter.sort, choice, choice.label())
                            .on_hover_text(choice.hint());
                    }
                })
                .response
                .on_hover_text(hover);
        });
    }

    /// When the list is sorted by a value some shown games lack, says how
    /// many, so a block of them at the end is explained. Nothing is drawn
    /// otherwise. The count is made once per list.
    fn browse_play_sort_note(
        &mut self,
        ui: &mut egui::Ui,
        library: &super::library::Library,
        indices: &Arc<Vec<usize>>,
    ) {
        let sort = self.filter.sort;
        let Some(noun) = sort.missing_noun() else {
            return;
        };
        if self.collections.scoped().is_some() {
            return;
        }
        let key = (Arc::as_ptr(indices) as usize, indices.len(), sort);
        let missing = match self.browse_play.sort_note {
            Some((k0, k1, k2, count)) if (k0, k1, k2) == key => count,
            _ => {
                let count = library.missing_sort_value(indices, sort);
                self.browse_play.sort_note = Some((key.0, key.1, key.2, count));
                count
            }
        };
        if let Some(note) = sort_missing_note(missing, indices.len(), noun) {
            ui.add(
                egui::Label::new(
                    RichText::new(note)
                        .size(theme::METADATA_SIZE)
                        .color(theme::SECONDARY_TEXT),
                )
                .wrap(),
            );
        }
    }

    fn big_picture_button(&mut self, ui: &mut egui::Ui) {
        if ui
            .button(BIG_PICTURE)
            .on_hover_text("Browse and launch from the sofa with a controller")
            .clicked()
        {
            self.enter_big_picture(ui.ctx());
        }
    }

    fn browse_play_surprise_button(&mut self, ui: &mut egui::Ui) {
        if ui
            .button(SURPRISE_ME)
            .on_hover_text("Pick a random game from your library")
            .clicked()
        {
            self.open_surprise_me();
        }
    }

    fn browse_play_verify_button(&mut self, ui: &mut egui::Ui) {
        let hint = if self.filter.platform.is_empty() {
            "Check your games against trusted catalogues. Opens Check Games; no game file is read until you preview and confirm.".to_string()
        } else {
            format!(
                "Check your {} games against trusted catalogues. Opens Check Games; no game file is read until you preview and confirm.",
                archivefs_core::platform::display_name_for(&self.filter.platform)
            )
        };
        if ui.button(VERIFY_GAMES).on_hover_text(hint).clicked() {
            self.open_verify_games();
        }
    }

    /// Navigation only: the existing Check Games page, on the system chosen in
    /// the Library when there is one, otherwise on its platform list. That
    /// page owns the summary, catalogue setup, Preview and confirmation.
    pub(super) fn open_verify_games(&mut self) {
        let platform = self.filter.platform.clone();
        if platform.is_empty() {
            self.check_platform = None;
            self.verification = None;
            self.go(Route::Section(Section::Check));
        } else {
            self.check_platform(platform);
        }
    }

    /// The ScreenScraper artwork picker toggle, with the label that fits its
    /// row. Keyboard focus and assistive tech always get the full name.
    fn browse_play_selection_toggle(&mut self, ui: &mut egui::Ui, label: ArtworkLabel) {
        let selecting = self.batch_selecting;
        let response = ui
            .button(if selecting {
                "Done selecting"
            } else {
                label.text()
            })
            .on_hover_text(SELECT_FOR_ARTWORK_HINT);
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                true,
                if selecting {
                    "Done selecting for artwork"
                } else {
                    SELECT_FOR_ARTWORK_NAME
                },
            )
        });
        if response.clicked() {
            self.batch_selecting = !self.batch_selecting;
        }
    }

    fn browse_play_systems(
        &mut self,
        ui: &mut egui::Ui,
        library: &super::library::Library,
        with_sort: bool,
        short: bool,
    ) {
        let ordered: Vec<(String, usize)> = match self.collections.scoped() {
            Some(view) => view.platforms.clone(),
            None => library.systems_to_choose(self.filter.shows_missing(), &self.filter.platform),
        };
        let total: usize = ordered.iter().map(|(_, count)| count).sum();
        let mut chosen: Option<String> = None;

        ui.horizontal_wrapped(|ui| {
            if self.system_chip(
                ui,
                None,
                "All systems",
                total,
                self.filter.platform.is_empty(),
            ) {
                chosen = Some(String::new());
            }
            let mut shown: Vec<&(String, usize)> = ordered.iter().take(TOP_SYSTEMS).collect();
            if !self.filter.platform.is_empty()
                && !shown.iter().any(|(name, _)| *name == self.filter.platform)
                && let Some(entry) = ordered
                    .iter()
                    .find(|(name, _)| *name == self.filter.platform)
            {
                shown.push(entry);
            }
            for (name, count) in shown {
                let selected = self.filter.platform == *name;
                let shown = archivefs_core::platform::display_name_for(name);
                if self.system_chip(ui, Some(name), shown, *count, selected) {
                    chosen = Some(name.clone());
                }
            }
            let mut rest: Vec<&(String, usize)> = ordered
                .iter()
                .filter(|(name, _)| {
                    !ordered.iter().take(TOP_SYSTEMS).any(|(top, _)| top == name)
                        && *name != self.filter.platform
                })
                .collect();
            if !rest.is_empty() {
                rest.sort_by(|a, b| {
                    let name = archivefs_core::platform::display_name_for;
                    name(&a.0).cmp(name(&b.0))
                });
                egui::ComboBox::from_id_salt("v2_browse_play_more_systems")
                    .selected_text(format!("More systems ({})", rest.len()))
                    // A known width lets the wrapping row place it instead of overflowing.
                    .width(190.0)
                    // Tall enough for the whole list but never taller than the
                    // window, so the menu is not cut off on short screens.
                    .height((ui.ctx().screen_rect().height() * 0.75).clamp(160.0, 720.0))
                    .show_ui(ui, |ui| {
                        for (name, count) in rest {
                            if ui
                                .selectable_label(
                                    false,
                                    format!(
                                        "{}  ·  {}",
                                        archivefs_core::platform::display_name_for(name),
                                        thousands(*count)
                                    ),
                                )
                                .clicked()
                            {
                                chosen = Some(name.clone());
                            }
                        }
                    });
            }
            if short && with_sort {
                self.view_menu(ui);
            }
            if library_compact(ui.ctx()) {
                self.browse_play_verify_button(ui);
            }
            if with_sort {
                self.browse_play_sort_control(ui);
            }
            // The wide layout ends the row with More (Verify Games and
            // Surprise me are in Quick actions).
            if !library_compact(ui.ctx()) {
                self.library_more_toggle(ui);
            }
        });
        if let Some(platform) = chosen {
            self.choose_system(platform);
        }
    }

    /// Applies a system chip. A selected game the new system hides is
    /// deselected, so the panel never shows (for example) an Acorn Electron
    /// game while the list is filtered to Acorn Archimedes.
    pub(super) fn choose_system(&mut self, platform: String) {
        self.filter.select_platform(platform);
        if let Route::BrowsePlayGame(id) = self.router.current
            && !self.filter.platform.is_empty()
            && self
                .library
                .game(id)
                .is_none_or(|game| game.platform != self.filter.platform)
        {
            self.go(Route::BrowsePlay);
        }
    }

    /// One compact, clickable system chip, sized from its text so a row of them
    /// wraps cleanly (nested frames do not wrap, and their overflow widens the
    /// whole page). Returns whether it was clicked.
    fn system_chip(
        &mut self,
        ui: &mut egui::Ui,
        icon_for: Option<&str>,
        label: &str,
        count: usize,
        selected: bool,
    ) -> bool {
        let name = ui.painter().layout_no_wrap(
            label.to_owned(),
            egui::FontId::proportional(theme::BODY_SIZE),
            theme::PRIMARY_TEXT,
        );
        let number = ui.painter().layout_no_wrap(
            thousands(count),
            egui::FontId::proportional(theme::METADATA_SIZE),
            theme::SECONDARY_TEXT,
        );
        let icon = if icon_for.is_some() {
            PLATFORM_ICON_SIZE + 6.0
        } else {
            0.0
        };
        let width = 12.0 + icon + name.size().x + 8.0 + number.size().x + 12.0;
        // Allocated directly in the wrapping row (a child scope would not wrap).
        let (_, rect) = ui.allocate_space(egui::vec2(width, 32.0));
        let response = ui.interact(
            rect,
            ui.id().with(("v2_browse_play_platform", label)),
            egui::Sense::click(),
        );
        let hovered = response.hovered();
        let fill = if selected {
            theme::primary_action_fill(ui)
        } else if hovered {
            theme::raised_fill(ui)
        } else {
            theme::card_fill(ui)
        };
        ui.painter().rect_filled(rect, 16.0, fill);
        ui.painter().rect_stroke(
            rect,
            16.0,
            egui::Stroke::new(
                1.0_f32,
                if selected && theme::blue_profile(ui) {
                    theme::blue::SELECTED_OUTLINE
                } else if selected {
                    theme::PRIMARY_ACTION_HOVER
                } else {
                    theme::border_color(ui)
                },
            ),
            egui::StrokeKind::Inside,
        );
        theme::paint_focus_ring(ui, &response, rect, 16.0);
        if let Some(platform) = icon_for {
            self.rename_platform_menu(&response, platform);
        }
        let mut x = rect.left() + 12.0;
        if let Some(platform) = icon_for {
            let icon_rect = egui::Rect::from_min_size(
                egui::pos2(x, rect.center().y - PLATFORM_ICON_SIZE / 2.0),
                egui::vec2(PLATFORM_ICON_SIZE, PLATFORM_ICON_SIZE),
            );
            self.imagery
                .paint_platform(ui, icon_rect, platform, Color32::WHITE);
            x += icon;
        }
        let name_pos = egui::pos2(x, rect.center().y - name.size().y / 2.0);
        let name_width = name.size().x;
        ui.painter().galley(name_pos, name, theme::PRIMARY_TEXT);
        let number_pos = egui::pos2(
            x + name_width + 8.0,
            rect.center().y - number.size().y / 2.0,
        );
        ui.painter()
            .galley(number_pos, number, theme::SECONDARY_TEXT);
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }

    fn browse_play_games(
        &mut self,
        ui: &mut egui::Ui,
        library: &super::library::Library,
        indices: &Arc<Vec<usize>>,
        selected_id: Option<i64>,
    ) {
        if self.collections.scoped().is_none()
            && library.games.len() > IMMEDIATE_FILTER_LIMIT
            && (self.filter_dirty.is_some() || self.filter_inflight)
            && !self.browse_play.keep_list_until_answer
        {
            ui.spinner();
            ui.label("Updating results…");
            return;
        }
        // Until the first answer, the remembered total: the list drawn is
        // the first of the remembered cards.
        match self
            .browse_play
            .start_shown
            .as_ref()
            .map(|shown| shown.total)
        {
            Some(None) => counting_row(ui),
            Some(Some(total)) => self.browse_play_summary(ui, total, true),
            // Nothing read yet: never "0 games" for a library still loading.
            None if !self.loaded && indices.is_empty() => counting_row(ui),
            None => self.browse_play_summary(ui, indices.len(), false),
        }
        if self.browse_play.focused_not_listed {
            ui.label(RichText::new(FOCUSED_NOT_LISTED).color(theme::SECONDARY_TEXT));
            // Until the next thing the person does (a click, a key, typing),
            // not just until some card holds focus again.
            if ui.input(|input| {
                input.pointer.any_pressed()
                    || input.events.iter().any(|event| {
                        matches!(
                            event,
                            egui::Event::Key { pressed: true, .. } | egui::Event::Text(_)
                        )
                    })
            }) {
                self.browse_play.focused_not_listed = false;
            }
        }
        if indices.is_empty() && self.collection_empty(ui) {
            return;
        }
        if indices.is_empty() {
            self.browse_play_empty(ui, library.games.is_empty());
            return;
        }

        // Letters need the whole list; until then their place holds the note.
        if self.browse_play.start_shown.is_none() {
            self.browse_play_alpha_strip(ui, library, indices);
        } else {
            start_page_letters_place(ui);
        }
        let reset = std::mem::take(&mut self.browse_play.reset_scroll);
        let list = self.filter.list;
        let scroll_height = ui.available_height().max(160.0);
        let spacing = ui.spacing().item_spacing;
        let usable = (ui.available_width() - 14.0).max(CARD_WIDTH);
        let columns = if list {
            1
        } else {
            (((usable + spacing.x) / (CARD_WIDTH + spacing.x)).floor() as usize).max(1)
        };
        // Cards share the row evenly, so the shelf has no ragged gap on its right.
        let card_width = if list {
            usable
        } else {
            ((usable - spacing.x * (columns as f32 - 1.0)) / columns as f32)
                .clamp(CARD_WIDTH, CARD_MAX_WIDTH)
        };
        let rows = indices.len().div_ceil(columns);
        let row_height = if list { LIST_ROW_HEIGHT } else { CARD_HEIGHT };
        let mut cover_note: Option<String> = None;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("v2_browse_play_shelf")
            .auto_shrink([false, false])
            // A card focused from the keyboard must be in view in the pass
            // that finds it, not after a scroll animation.
            .animated(false)
            .max_height(scroll_height);
        if reset {
            area = area.vertical_scroll_offset(0.0);
        }
        if let Some(position) = self.browse_play.scroll_to.take() {
            let row = (position / columns) as f32;
            area = area.vertical_scroll_offset(row * (row_height + spacing.y));
        }
        if let Some(position) = self.browse_play.alpha_jump.take() {
            // Land on the letter's first game: scroll its row to the top and
            // hand it keyboard/controller focus when it is drawn.
            let row = (position / columns) as f32;
            area = area.vertical_scroll_offset(row * (row_height + spacing.y));
            self.browse_play.focus_game = indices
                .get(position)
                .and_then(|i| library.games.get(*i))
                .map(|game| game.archive.id);
        }
        // Virtualised like `show_rows` (which already draws one row below the
        // viewport), plus one row ABOVE it: a controller move to the row above
        // the first visible one must find a card there, or it escapes to the
        // controls over the shelf instead of scrolling up.
        self.browse_play.focused_card = None;
        let row_step = row_height + spacing.y;
        // A controller Up/Down on a card: move one grid row in the list shown
        // (spatial search at the edge of a scrolling shelf would miss it).
        if let Some(step) = ui.data_mut(|d| d.remove_temp::<i32>(row_step_id())) {
            let current = ui.data(|d| d.get_temp::<i64>(focused_card_id()));
            let position = current.and_then(|game| {
                indices
                    .iter()
                    .position(|i| library.games.get(*i).is_some_and(|g| g.archive.id == game))
            });
            let target = position
                .map(|p| p as isize + step as isize * columns as isize)
                .filter(|t| *t >= 0 && (*t as usize) < indices.len());
            match target.and_then(|t| library.games.get(indices[t as usize])) {
                Some(game) => self.browse_play.focus_game = Some(game.archive.id),
                None => ui.ctx().memory_mut(|m| {
                    m.move_focus(if step < 0 {
                        egui::FocusDirection::Up
                    } else {
                        egui::FocusDirection::Down
                    })
                }),
            }
        }
        let shelf = area.show_viewport(ui, |ui, viewport| {
            ui.set_height((row_step * rows as f32 - spacing.y).max(0.0));
            let top_row = (viewport.min.y / row_step).floor().max(0.0) as usize;
            self.browse_play.at_top = viewport.min.y <= 0.5;
            self.browse_play.top_visible = indices
                .get(top_row * columns)
                .and_then(|i| library.games.get(*i))
                .map(|game| game.archive.id);
            let first = top_row.saturating_sub(1);
            let mut last = (viewport.max.y / row_step).ceil() as usize + 1;
            let mut first = first;
            if last > rows {
                let span = last.saturating_sub(first);
                last = rows;
                first = rows.saturating_sub(span);
            }
            let top = ui.max_rect().top();
            let band = egui::Rect::from_x_y_ranges(
                ui.max_rect().x_range(),
                (top + first as f32 * row_step)..=(top + last as f32 * row_step),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(band), |ui| {
                ui.skip_ahead_auto_ids(first);
                for row in first..last {
                    let start = row * columns;
                    let end = (start + columns).min(indices.len());
                    ui.horizontal_top(|ui| {
                        for position in start..end {
                            let Some(game) = library.games.get(indices[position]) else {
                                continue;
                            };
                            let selected = selected_id == Some(game.archive.id);
                            if list {
                                self.browse_play_list_row(
                                    ui,
                                    game,
                                    selected,
                                    indices,
                                    &mut cover_note,
                                );
                            } else {
                                self.browse_play_card(
                                    ui,
                                    game,
                                    selected,
                                    card_width,
                                    indices,
                                    &mut cover_note,
                                );
                            }
                        }
                    });
                }
            });
        });
        ui.data_mut(|d| match self.browse_play.focused_card {
            Some((control, game)) => {
                d.insert_temp(focused_card_id(), game);
                d.insert_temp(focused_card_control_id(), control);
            }
            None => {
                d.remove::<i64>(focused_card_id());
                d.remove::<egui::Id>(focused_card_control_id());
            }
        });
        self.browse_play.shelf_rect = Some(shelf.inner_rect);
        self.browse_play.cover_note = cover_note;
    }

    /// `#` and A-Z over the list shown: each letter jumps to its first game,
    /// and a letter with no game is disabled (so the controller skips it). It
    /// follows the current sort, filter and search because it is made from
    /// the list the shelf is showing; it is rebuilt only when that list changes.
    fn browse_play_alpha_strip(
        &mut self,
        ui: &mut egui::Ui,
        library: &super::library::Library,
        indices: &Arc<Vec<usize>>,
    ) {
        // Letters only mean something while the list is in title order.
        if indices.len() < ALPHA_STRIP_MIN
            || !matches!(self.filter.sort, SortOrder::TitleAsc | SortOrder::TitleDesc)
        {
            return;
        }
        let key = (Arc::as_ptr(indices) as usize, indices.len());
        if self.browse_play.alpha.as_ref().map(|a| (a.0, a.1)) != Some(key) {
            let mut first = [None; ALPHA_BUCKETS];
            for (position, index) in indices.iter().enumerate() {
                if let Some(game) = library.games.get(*index) {
                    let slot = &mut first[bucket_for_title(&game.title)];
                    if slot.is_none() {
                        *slot = Some(position);
                    }
                }
            }
            self.browse_play.alpha = Some((key.0, key.1, first));
        }
        let first = self
            .browse_play
            .alpha
            .as_ref()
            .map(|a| a.2)
            .unwrap_or_default();
        if let Some(position) = alpha_buttons(ui, &first) {
            self.browse_play.alpha_jump = Some(position);
        }
    }

    /// "392 games matching "005" in Arcade" with one-click removal of each part.
    fn browse_play_summary(&mut self, ui: &mut egui::Ui, count: usize, total_known: bool) {
        ui.horizontal_wrapped(|ui| {
            // With One per Game the number says what it counts and how many
            // files stand behind it, so it never reads as games gone missing.
            let files = match self.browse_play.list_counts {
                Some((before, after)) if self.one_per_game.view.enabled && before != after => {
                    Some(before)
                }
                _ => None,
            };
            let noun = if count == 1 { "game" } else { "games" };
            let text = match files {
                Some(files) => format!(
                    "{} {noun}, one per game ({} files)",
                    thousands(count),
                    thousands(files)
                ),
                None => format!("{} {noun}", thousands(count)),
            };
            ui.label(RichText::new(text).strong());
            // Games still arriving or storage not yet looked at: any count is
            // "so far", said once beside it and never as a final figure.
            if let Some(marker) = count_marker(&self.library, total_known) {
                ui.small(marker);
            }
            let search = self.filter.search.trim().to_owned();
            if !search.is_empty()
                && ui
                    .small_button(format!("matching \"{search}\"  ×"))
                    .on_hover_text("Clear the search")
                    .clicked()
            {
                self.filter.search.clear();
            }
            if !self.filter.platform.is_empty()
                && ui
                    .small_button(format!(
                        "in {}  ×",
                        archivefs_core::platform::display_name_for(&self.filter.platform)
                    ))
                    .on_hover_text("Show all systems")
                    .clicked()
            {
                self.filter.select_platform(String::new());
            }
            if ui
                .small_button("How your library adds up")
                .on_hover_text(
                    "See where every record is: shown, grouped, hidden, missing, older or removed.",
                )
                .clicked()
            {
                self.browse_play.breakdown_open = true;
            }
            let under = (self.browse_play.under_games.as_ref())
                .map_or(0, |made| made.from.len() - made.rows.len());
            if let Some((note, detail)) = under_games_note(under) {
                ui.label(
                    RichText::new(note)
                        .size(theme::METADATA_SIZE)
                        .color(theme::SECONDARY_TEXT),
                )
                .on_hover_text(detail);
            }
            if let Some((note, detail)) = retired_note(&self.library) {
                ui.label(
                    RichText::new(note)
                        .size(theme::METADATA_SIZE)
                        .color(theme::SECONDARY_TEXT),
                )
                .on_hover_text(detail);
            }
            if let Some(note) = self.browse_play.cover_note.as_deref() {
                ui.label(
                    RichText::new(format!("Some covers cannot load right now: {note}"))
                        .size(theme::METADATA_SIZE)
                        .color(theme::SECONDARY_TEXT),
                );
            }
        });
        ui.add_space(theme::SPACE_XS);
    }

    /// Tab (or Shift+Tab) onto a card scrolls the shelf so the whole card is
    /// shown. Pointer presses and the wheel never scroll it.
    fn reveal_keyboard_focus(ui: &egui::Ui, response: &egui::Response) {
        let pointer = ui.input(|input| input.pointer.any_pressed() || input.pointer.any_released());
        // egui reports `gained_focus` for Tab but not for a directional
        // (controller) move, so notice the change ourselves: the focused card
        // is revealed once, in the pass that finds it newly focused.
        let key = egui::Id::new("browse_play_revealed_card");
        let revealed = ui.data(|d| d.get_temp::<egui::Id>(key));
        if response.has_focus() {
            if revealed != Some(response.id) {
                ui.data_mut(|d| d.insert_temp(key, response.id));
                if !pointer {
                    ui.scroll_to_rect(response.rect, None);
                }
            }
        } else if revealed == Some(response.id) {
            ui.data_mut(|d| d.remove::<egui::Id>(key));
        }
    }

    /// `selected` is the game open in the panel; `in_set` is a game in the
    /// multi-select set. Both get the selected look; a set member's check mark
    /// is painted by `paint_selection_mark` once the content is drawn.
    fn card_background(
        ui: &egui::Ui,
        rect: egui::Rect,
        selected: bool,
        in_set: bool,
        response: &egui::Response,
    ) {
        Self::card_background_fill(ui, rect, selected || in_set, response);
    }

    /// The check mark of a multi-select set member, painted after the card's
    /// content so the cover cannot hide it.
    fn paint_selection_mark(ui: &egui::Ui, rect: egui::Rect, in_set: bool) {
        if in_set {
            let centre = selection_mark_rect(rect).center();
            let painter = ui.painter();
            painter.circle_filled(centre, 9.0, theme::primary_action_fill(ui));
            let stroke = egui::Stroke::new(2.0_f32, egui::Color32::WHITE);
            painter.line_segment(
                [
                    centre + egui::vec2(-4.5, 0.0),
                    centre + egui::vec2(-1.0, 3.5),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    centre + egui::vec2(-1.0, 3.5),
                    centre + egui::vec2(4.5, -3.5),
                ],
                stroke,
            );
        }
    }

    fn card_background_fill(
        ui: &egui::Ui,
        rect: egui::Rect,
        selected: bool,
        response: &egui::Response,
    ) {
        let hovered = response.hovered();
        let blue = theme::blue_profile(ui);
        let fill = if selected && blue {
            theme::blue::SELECTED_FILL
        } else if selected || hovered {
            theme::raised_fill(ui)
        } else {
            theme::card_fill(ui)
        };
        ui.painter().rect_filled(rect, 10.0, fill);
        let stroke = if selected && blue {
            egui::Stroke::new(2.0_f32, theme::blue::SELECTED_OUTLINE)
        } else if selected {
            egui::Stroke::new(2.0_f32, theme::PRIMARY_ACTION_HOVER)
        } else if hovered {
            egui::Stroke::new(1.0_f32, theme::BORDER_FOCUS)
        } else {
            theme::border(ui)
        };
        ui.painter()
            .rect_stroke(rect, 10.0, stroke, egui::StrokeKind::Inside);
        theme::paint_focus_ring(ui, response, rect, 10.0);
    }

    fn note_cover_problem(&self, game: &Game, note: &mut Option<String>) {
        if note.is_none() {
            let key = self.artwork.key(game.archive.id, Kind::Cover);
            if let Some(Picture::Unavailable { issue, .. }) = self.artwork.pictures.get(&key) {
                *note = Some(issue.plain_message().to_string());
            }
        }
    }

    /// Title and system, and which copy this is when another shares the title:
    /// favourites belong to one copy, not to a title.
    /// The card's tip: only what the card does not already show. The title
    /// and system are readable on it, so the tip appears only to tell two
    /// copies of one title apart.
    fn game_hover(&self, game: &Game) -> Option<String> {
        let copy = self
            .library
            .has_title_twin(game.archive.id)
            .then(|| {
                super::pages::disambiguating_hint(
                    &game.title,
                    &game.archive.relative_path,
                    &game.archive.absolute_path,
                )
            })
            .flatten();
        let places = self.library.copy_places(game.archive.id);
        let copies = (places.len() > 1).then(|| {
            let words: Vec<&str> = places.iter().map(|(_, place)| *place).collect();
            format!(
                "{} copies of this file: {}. Each one has its own page; nothing was merged.",
                places.len(),
                words.join(", ")
            )
        });
        match (copy, copies) {
            (None, None) => None,
            (copy, copies) => Some(
                [
                    Some(format!("{}\n{}", game.title_to_read(), game.platform)),
                    copy,
                    copies,
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join("\n"),
            ),
        }
    }

    /// A whole-card button: picture, two-line title, and "system · status".
    fn browse_play_card(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        selected: bool,
        card_width: f32,
        list: &[usize],
        note: &mut Option<String>,
    ) {
        let id = game.archive.id;
        self.browse_play.visible_now.push(id);
        ui.push_id(("v2_browse_play_game", id), |ui| {
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(card_width, CARD_HEIGHT), egui::Sense::click());
            if self.browse_play.focus_game == Some(id) {
                self.browse_play.focus_game = None;
                response.request_focus();
            }
            if response.has_focus() {
                self.browse_play.focused_card = Some((response.id, id));
            }
            Self::reveal_keyboard_focus(ui, &response);
            // Name the card for assistive tech and the controller layer.
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, game.title_to_read())
            });
            if !ui.is_rect_visible(rect) {
                return;
            }
            let in_set = self.library_selection.contains(id);
            Self::card_background(ui, rect, selected, in_set, &response);
            let inner = rect.shrink(CARD_PAD);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            child.set_clip_rect(rect.intersect(ui.clip_rect()));
            self.picture_tile(
                &mut child,
                game,
                Kind::Cover,
                egui::vec2(inner.width(), COVER_HEIGHT),
            );
            self.note_cover_problem(game, note);
            child.add_space(6.0);
            // Reserve two rows even for a short title: metadata aligns across
            // the shelf while covers and placeholders keep identical bounds.
            child.allocate_ui_with_layout(
                egui::vec2(inner.width(), 42.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_height(42.0);
                    ui.add(
                        egui::Label::new(two_line_title(&game.list_title(), inner.width()))
                            .wrap()
                            .show_tooltip_when_elided(false)
                            .selectable(false),
                    );
                },
            );
            let blue = theme::blue_profile(&child);
            child
                .add(
                    egui::Label::new(status_line(
                        game,
                        inner.width(),
                        blue,
                        self.browse_play.readiness.not_ready_reason(game),
                    ))
                    .wrap()
                    .selectable(false),
                )
                .on_hover_text(super::status_words::hover(game));
            // The star stays usable while games are multi-selected; it sits
            // beside the selection tick, never under it.
            if !self.batch_selecting {
                let mut over_cover =
                    child.new_child(egui::UiBuilder::new().max_rect(grid_star_rect(rect)));
                let star = self.favourite_star(&mut over_cover, id, &game.title);
                self.note_focused_star(star, id);
                let mut on_cover =
                    child.new_child(egui::UiBuilder::new().max_rect(edition_badge_rect(rect)));
                let badge = self.edition_badge(&mut on_cover, id);
                self.note_focused_star(badge, id);
            }
            Self::paint_selection_mark(ui, rect, in_set);
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            let response = match self.game_hover(game) {
                Some(tip) => response.on_hover_text(tip),
                None => response,
            };
            self.rename_game_menu(&response, id);
            if self.batch_selecting {
                let mark = if self.batch_selection.contains(id) {
                    "☑"
                } else {
                    "☐"
                };
                child.label(format!("{mark} Select"));
                if response.clicked() {
                    self.batch_message = self
                        .batch_selection
                        .toggle(id)
                        .err()
                        .map(|limit| format!("Select no more than {limit} games."));
                }
            } else if response.clicked() {
                self.browse_play_row_clicked(ui, id, list);
            }
        });
    }

    /// A focused star counts as focus on its card, so a controller Up/Down
    /// from the star still steps one grid row instead of escaping the shelf.
    fn note_focused_star(&mut self, star: Option<egui::Response>, game: i64) {
        if let Some(star) = star.filter(egui::Response::has_focus) {
            self.browse_play.focused_card = Some((star.id, game));
        }
    }

    #[cfg(test)]
    pub(super) fn focus_library_card_for_test(&mut self, game: i64) {
        self.browse_play.focus_game = Some(game);
    }

    /// A card or list row was clicked (or activated from the keyboard). Ctrl
    /// and Shift change the multi-select set; a plain click opens the game
    /// exactly as before and empties the set.
    fn browse_play_row_clicked(&mut self, ui: &egui::Ui, id: i64, list: &[usize]) {
        // A remembered card is opened, never put in a selection: the list
        // it belongs to is not read yet.
        if !self.loaded {
            self.go(Route::BrowsePlayGame(id));
            return;
        }
        let modifiers = ui.input(|input| input.modifiers);
        if !self.library_selection_click(id, modifiers, list) {
            self.go(Route::BrowsePlayGame(id));
        }
    }

    fn browse_play_list_row(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        selected: bool,
        list: &[usize],
        note: &mut Option<String>,
    ) {
        let id = game.archive.id;
        self.browse_play.visible_now.push(id);
        ui.push_id(("v2_browse_play_game", id), |ui| {
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), LIST_ROW_HEIGHT - 8.0),
                egui::Sense::click(),
            );
            if self.browse_play.focus_game == Some(id) {
                self.browse_play.focus_game = None;
                response.request_focus();
            }
            if response.has_focus() {
                self.browse_play.focused_card = Some((response.id, id));
            }
            Self::reveal_keyboard_focus(ui, &response);
            // Name the card for assistive tech and the controller layer.
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, game.title_to_read())
            });
            if !ui.is_rect_visible(rect) {
                return;
            }
            let in_set = self.library_selection.contains(id);
            Self::card_background(ui, rect, selected, in_set, &response);
            let inner = rect.shrink(CARD_PAD);
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            self.picture_tile(&mut child, game, Kind::Cover, LIST_COVER_SIZE);
            self.note_cover_problem(game, note);
            let badge_room = if self.has_edition_badge(id) {
                EDITION_BADGE_WIDTH
            } else {
                0.0
            };
            let text_width = (inner.width() - LIST_COVER_SIZE.x - 44.0 - badge_room).max(80.0);
            child.vertical(|ui| {
                ui.set_width(text_width);
                ui.add(
                    egui::Label::new(
                        RichText::new(game.list_title())
                            .strong()
                            .color(theme::PRIMARY_TEXT),
                    )
                    .truncate()
                    .selectable(false),
                );
                let blue = theme::blue_profile(ui);
                ui.add(
                    egui::Label::new(status_line(
                        game,
                        text_width,
                        blue,
                        self.browse_play.readiness.not_ready_reason(game),
                    ))
                    .wrap()
                    .selectable(false),
                )
                .on_hover_text(super::status_words::hover(game));
            });
            // Centred in the row, so below the selection tick in its corner.
            if !self.batch_selecting {
                let badge = self.edition_badge(&mut child, id);
                self.note_focused_star(badge, id);
                let star = self.favourite_star(&mut child, id, &game.title);
                self.note_focused_star(star, id);
            }
            Self::paint_selection_mark(ui, rect, in_set);
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            let response = match self.game_hover(game) {
                Some(tip) => response.on_hover_text(tip),
                None => response,
            };
            self.rename_game_menu(&response, id);
            if self.batch_selecting {
                let mark = if self.batch_selection.contains(id) {
                    "☑"
                } else {
                    "☐"
                };
                child.label(mark);
                if response.clicked() {
                    self.batch_message = self
                        .batch_selection
                        .toggle(id)
                        .err()
                        .map(|limit| format!("Select no more than {limit} games."));
                }
            } else if response.clicked() {
                self.browse_play_row_clicked(ui, id, list);
            }
        });
    }

    /// The selected game. Full panel beside the shelf, or a compact strip when
    /// the window is narrow. Play is always the first thing to see.
    fn browse_play_selected(&mut self, ui: &mut egui::Ui, game: &Game, compact: bool) {
        let id = game.archive.id;
        egui::Frame::new()
            .fill(theme::card_fill(ui))
            .stroke(theme::border(ui))
            .corner_radius(10.0)
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.push_id(("v2_browse_play_selected", id), |ui| {
                    // Widths are fixed before anything is drawn: a widget that
                    // does not fit would otherwise widen the panel and every
                    // width computed after it.
                    let inner = ui.available_width();
                    ui.set_width(inner);
                    let gap = ui.spacing().item_spacing.x;
                    // A short panel keeps the small cover and puts Play beside
                    // it, so Play is on screen without scrolling.
                    let tight = compact || ui.available_height() < TIGHT_PANEL_HEIGHT;
                    let cover = if tight || inner < 420.0 {
                        COMPACT_COVER_SIZE
                    } else {
                        SELECTED_COVER_SIZE
                    };
                    let text_width = (inner - cover.x - gap).max(120.0);
                    let heading = |this: &mut Self, ui: &mut egui::Ui| {
                        let not_ready = this.browse_play.readiness.not_ready_reason(game);
                        // In a short, narrow window title and actions share a strip.
                        // Stacking every piece would put Play below the footer.
                        if compact && theme::blue_profile(ui) && inner >= 600.0 {
                            let remaining = inner - cover.x - gap * 2.0;
                            let title_width = remaining * 0.38;
                            let action_width = remaining - title_width;
                            ui.horizontal_top(|ui| {
                                this.picture_tile(ui, game, Kind::Cover, cover);
                                ui.allocate_ui_with_layout(
                                    egui::vec2(title_width, 0.0),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        super::title_fit::title_label(
                                            ui,
                                            game.title_to_read(),
                                            theme::TextRole::CardTitle,
                                            2,
                                        );
                                        ui.add(
                                            egui::Label::new(status_line(
                                                game,
                                                title_width,
                                                theme::blue_profile(ui),
                                                not_ready,
                                            ))
                                            .wrap()
                                            .selectable(false),
                                        ).on_hover_text(super::status_words::hover(game));
                                        this.game_collection_actions(ui, id, &game.title);
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    egui::vec2(action_width, 0.0),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| Self::play_row(this, ui, game, action_width, true),
                                );
                            });
                            return;
                        }
                        ui.horizontal_top(|ui| {
                            this.picture_tile(ui, game, Kind::Cover, cover);
                            ui.vertical(|ui| {
                                ui.set_width(text_width);
                                super::title_fit::title_label(
                                    ui,
                                    game.title_to_read(),
                                    theme::TextRole::SectionTitle,
                                    2,
                                );
                                let blue = theme::blue_profile(ui);
                                if tight {
                                    // One line, so Play stays above the fold.
                                    ui.add(
                                        egui::Label::new(status_line(
                                            game, text_width, blue, not_ready,
                                        ))
                                        .wrap()
                                        .selectable(false),
                                    ).on_hover_text(super::status_words::hover(game));
                                } else {
                                    ui.label(
                                        RichText::new(&game.platform).color(theme::SECONDARY_TEXT),
                                    );
                                    if let Some(discs) =
                                        this.library.disc_lines.get(&game.archive.absolute_path)
                                    {
                                        ui.label(RichText::new(discs).color(theme::SECONDARY_TEXT));
                                    }
                                    let (status, colour) = status_text(game, blue);
                                    match not_ready {
                                        Some(reason) => ui.label(
                                            RichText::new(format!("Not ready · {reason}"))
                                                .strong()
                                                .color(if blue {
                                                    theme::blue::WARN
                                                } else {
                                                    ATTENTION_TEXT
                                                }),
                                        ),
                                        None => {
                                            ui.label(RichText::new(status).strong().color(colour))
                                        }
                                    };
                                    if let Some(drive) = game.drive_mark() {
                                        ui.label(
                                            RichText::new(format!("Game folder: {drive}"))
                                                .strong()
                                                .color(if blue {
                                                    theme::blue::WARN
                                                } else {
                                                    ATTENTION_TEXT
                                                }),
                                        );
                                        if ui.button(OPEN_GAME_FOLDERS).clicked() {
                                            this.go(Route::LibraryFolders);
                                        }
                                    }
                                    let dat =
                                        ui.label(format!("DAT: {}", game.dat_identity_summary()));
                                    if let Some(note) = game.weak_storage_note() {
                                        dat.on_hover_text(note);
                                    }
                                }
                                if tight {
                                    // The detail scroll bar takes 12 points.
                                    let scrollbar = if compact { 0.0 } else { 12.0 };
                                    // Play, Cancel and the reason come before
                                    // Favourite and Collections, so they are in
                                    // view without scrolling.
                                    Self::play_row(this, ui, game, text_width - scrollbar, tight);
                                }
                                this.game_collection_actions(ui, id, &game.title);
                            });
                        });
                    };
                    if compact {
                        heading(self, ui);
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("v2_browse_play_detail")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.set_width(inner - 12.0);
                            heading(self, ui);
                            ui.add_space(theme::SPACE_SM);
                            if !tight {
                                Self::play_row(self, ui, game, inner - 12.0, tight);
                            }
                            ui.add_space(theme::SPACE_LG);
                            self.updates_and_dlc_panel(ui, game);
                            self.edition_summary(ui, game);
                            // A visible entry point: opens Rename Games for
                            // this game (or the whole selection when the
                            // game is part of one). Nothing changes until
                            // the person confirms a preview there.
                            // A card shown before the library is read cannot
                            // be renamed yet: said, not silently ignored.
                            // Applying waits for a load by itself.
                            let ready = self.library.game(id).is_some();
                            ui.push_id(("v2_browse_play_rename", id), |ui| {
                                if ui
                                    .add_enabled(
                                        ready,
                                        egui::Button::new("Rename").min_size(egui::vec2(inner - 12.0, 34.0)),
                                    )
                                    .on_hover_text(
                                        "Preview a new file name for this game. Nothing changes until you confirm, and Undo is available.",
                                    )
                                    .on_disabled_hover_text(super::library::APPLY_AFTER_LOADING)
                                    .clicked()
                                {
                                    self.rename_from_game(id);
                                }
                                if !ready {
                                    ui.label(
                                        RichText::new(super::library::APPLY_AFTER_LOADING)
                                            .size(theme::METADATA_SIZE)
                                            .color(theme::SECONDARY_TEXT),
                                    );
                                }
                            });
                            ui.add_space(theme::SPACE_SM);
                            ui.label(RichText::new("More for this game").strong());
                            for (label, route) in browse_play_contextual_routes(id) {
                                ui.push_id(("v2_browse_play_action", id, label), |ui| {
                                    if ui
                                        .add_sized([inner - 12.0, 34.0], egui::Button::new(label))
                                        .clicked()
                                    {
                                        self.go(route.clone());
                                    }
                                });
                            }
                            self.game_setting_sections(ui, game);
                            ui.add_space(theme::SPACE_SM);
                            ui.collapsing("Advanced details", |ui| {
                                self.artwork_provider_details(ui, id);
                            });
                        });
                });
            });
    }

    /// The per-game setting sections that used to live only in the selected-game
    /// panel: Picture style, the enhancements, the controller page and the
    /// PS2 picture/performance/audio page. One place draws them, for the
    /// Library's side panel and for Game details, so both show the same state.
    pub(super) fn game_setting_sections(&mut self, ui: &mut egui::Ui, game: &Game) {
        let id = game.archive.id;
        let style_target = (super::picture_style::applies_to_platform(&game.platform)
            || super::picture_style::is_retroarch_style_system(&game.platform)
            || super::picture_style::is_mame_style_platform(&game.platform))
        .then(|| {
            self.native_workflows
                .as_ref()
                .and_then(|w| w.display_target(id, &game.archive.absolute_path))
        });
        if let Some(target) = style_target
            .filter(|target| super::picture_style::offered_for(&game.platform, target.as_ref()))
        {
            ui.add_space(theme::SPACE_SM);
            egui::CollapsingHeader::new("Picture style")
                .id_salt(("v2_picture_style", id))
                .default_open(false)
                .show(ui, |ui| {
                    super::picture_style::show(ui, &mut self.picture_style, id, target.as_ref())
                });
        }
        if super::enhancements_panel::applies_to_platform(&game.platform) {
            super::enhancements_panel::show(
                ui,
                &mut self.enhancements,
                id,
                &game.archive.absolute_path,
                &game.title,
            );
        }
        if let Some(target) = super::controller_panel::target_for_platform(&game.platform) {
            let source = self
                .native_workflows
                .as_ref()
                .map_or(super::native_workflows::PlaySource::Waiting, |workflows| {
                    workflows.play_source(id, &game.archive.absolute_path)
                });
            match super::controller_panel::gate(target, &source) {
                super::controller_panel::Gate::Show => {
                    super::controller_panel::show(ui, &mut self.pcsx2_controller, id, target);
                }
                super::controller_panel::Gate::Say(line) => {
                    ui.add_space(theme::SPACE_SM);
                    ui.add(egui::Label::new(egui::RichText::new(&line).weak()).wrap());
                    super::controller_panel::show_unavailable(
                        ui,
                        &mut self.pcsx2_controller,
                        id,
                        target,
                        &line,
                    );
                }
            }
        }
        if super::duckstation_style::DUCKSTATION_STYLES_SHOWN
            && super::duckstation_style::applies_to_platform(&game.platform)
        {
            ui.add_space(theme::SPACE_SM);
            egui::CollapsingHeader::new("Picture style")
                .id_salt(("v2_duckstation_style", id))
                .default_open(false)
                .show(ui, |ui| {
                    super::duckstation_style::show(
                        ui,
                        &mut self.duckstation_style,
                        id,
                        &game.archive.absolute_path,
                    )
                });
        }
        if super::ps2_style::PS2_STYLES_SHOWN
            && super::ps2_style::applies_to_platform(&game.platform)
        {
            ui.add_space(theme::SPACE_SM);
            egui::CollapsingHeader::new("Picture style")
                .id_salt(("v2_ps2_style", id))
                .default_open(false)
                .show(ui, |ui| {
                    super::ps2_style::show(
                        ui,
                        &mut self.ps2_style,
                        id,
                        &game.archive.absolute_path,
                        &game.title,
                    )
                });
        }
    }

    /// Remembers the first cards of the list shown, for the next start,
    /// once the list is complete and answered for a view a start opens with.
    /// Written once per library read and view, off this thread.
    fn remember_start_page(&mut self, indices: &Arc<Vec<usize>>) {
        let library = &self.library;
        let Some(stamp) = library.start_stamp.clone() else {
            return;
        };
        let answered = self.browse_play.start_shown.is_none()
            && !self.browse_play.keep_list_until_answer
            && (library.games.len() <= IMMEDIATE_FILTER_LIMIT
                || (self.filter_dirty.is_none()
                    && !self.filter_inflight
                    && self.browse_play.applied_generation == Some(self.filter_generation)));
        if !answered || !library.settled() || library.results_failed() {
            return;
        }
        let Some(view) = super::start_page::view_of(
            &self.filter,
            self.one_per_game.view.enabled,
            self.collections.scoped().is_some(),
        ) else {
            return;
        };
        let key = (stamp.clone(), view.clone(), indices.len());
        if self.browse_play.remembered_for.as_ref() == Some(&key) {
            return;
        }
        self.browse_play.remembered_for = Some(key);
        let remembered = super::start_page::Remembered {
            stamp,
            view,
            total: indices.len(),
            ids: (indices.iter())
                .take(super::start_page::PAGE)
                .filter_map(|&index| library.games.get(index))
                .map(|game| game.archive.id)
                .collect(),
            systems: self.browse_play.systems_measured,
        };
        let Some(target) = super::start_page::file() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("start-page".into())
            .spawn(move || {
                if let Err(error) = super::start_page::write_to(&target, &remembered) {
                    log::debug!("gui_v2 library: the start page was not remembered: {error}");
                }
            });
    }

    /// The one answer for a game whose catalogue results are still being
    /// read, wherever its Play is shown (Library card, Game details): Play
    /// can be pressed now and is remembered; the usual rules decide once the
    /// results are in. No readiness check starts without them.
    pub(super) fn pending_play(this: &mut Self, ui: &mut egui::Ui, id: i64, width: f32) {
        let pass = ui.ctx().cumulative_pass_nr();
        // Another game selected meanwhile drops its press; this one notes
        // that its card is still in front.
        remembered_play_step(
            &mut this.browse_play.play_after_checks,
            id,
            false,
            false,
            std::time::Instant::now(),
            pass,
            card_in_front(ui),
        );
        if this.browse_play.play_after_checks.is_some() {
            ui.horizontal(|ui| {
                super::busy_symbol::show(ui);
                ui.label(RichText::new(PLAY_AFTER_CHECKS).strong());
            });
            if ui
                .add_sized([width, 34.0], egui::Button::new("Cancel"))
                .clicked()
            {
                this.browse_play.play_after_checks = None;
            }
            return;
        }
        if ui
            .add(
                egui::Button::new(RichText::new("Play").strong()).min_size(egui::vec2(width, 40.0)),
            )
            .clicked()
        {
            remember_play(
                &mut this.browse_play.play_after_checks,
                id,
                std::time::Instant::now(),
                pass,
            );
        }
        pending_line(ui, PLAY_WAITS_FOR_CATALOGUE);
    }

    /// After the catalogue results: a Play remembered on this game starts
    /// here, by the usual rules, or asks (see [`remembered_play_step`]).
    /// The route to go to, if it starts.
    pub(super) fn remembered_play_now(
        this: &mut Self,
        ui: &mut egui::Ui,
        id: i64,
        view: &super::launch_readiness_summary::CompactReadiness,
    ) -> Option<Route> {
        let step = remembered_play_step(
            &mut this.browse_play.play_after_checks,
            id,
            !view.pending && !view.spinner,
            view.play_enabled,
            std::time::Instant::now(),
            ui.ctx().cumulative_pass_nr(),
            card_in_front(ui),
        );
        if step == RememberedStep::Ask {
            this.browse_play.play_checked_note = Some((id, PLAY_AFTER_LONG_CHECK));
        } else if (this.browse_play.play_checked_note).is_some_and(|(game, _)| game != id) {
            this.browse_play.play_checked_note = None;
        }
        if let Some((_, note)) = this.browse_play.play_checked_note {
            ui.label(RichText::new(note).strong());
        }
        (step == RememberedStep::Start)
            .then(|| {
                this.native_workflows.as_mut()?.readiness_action_route(
                    ui.ctx(),
                    super::launch_readiness_summary::ReadinessAction::Play,
                    id,
                )
            })
            .flatten()
    }

    /// The game's real launch readiness with its one primary button (Play
    /// when the game is ready or not yet checked, otherwise the step that
    /// fixes the first problem), then Game details. Preservation-only media
    /// gets no readiness check and no Play, only Game details.
    pub(super) fn play_row(
        this: &mut Self,
        ui: &mut egui::Ui,
        game: &Game,
        width: f32,
        tight: bool,
    ) {
        use super::launch_readiness_summary::{self as readiness, CompactChoice};
        let id = game.archive.id;
        // A remembered Play that may start now (see `play_after_checks`).
        let mut start_remembered = None;
        let mut open_copy: Option<i64> = None;
        let details = if game.is_preservation_only() {
            ui.add(
                egui::Label::new(
                    RichText::new(PRESERVATION_ONLY_SENTENCE)
                        .size(theme::METADATA_SIZE)
                        .color(theme::SECONDARY_TEXT),
                )
                .wrap(),
            );
            ui.add_sized([width, 34.0], egui::Button::new("Game details"))
                .clicked()
        } else if game.is_installed_game() {
            // No launch check reads an installation: Play asks RPCS3 to
            // start its own installed game, exactly as on Game details.
            if let Some(play) = this.installed_play_state(ui.ctx(), id) {
                if ui
                    .add_enabled(
                        play.offer.is_ok() && play.idle,
                        egui::Button::new(RichText::new("Play").strong())
                            .min_size(egui::vec2(width, 40.0)),
                    )
                    .clicked()
                {
                    this.installed_play(ui.ctx(), id);
                }
                let line = match (&play.offer, play.playing, &play.message) {
                    (Err(reason), _, _) => Some(reason.as_str()),
                    (Ok(()), true, _) => Some(INSTALLED_PLAY_STARTED),
                    (Ok(()), false, Some(message)) => Some(message.as_str()),
                    (Ok(()), false, None) => None,
                };
                if let Some(line) = line {
                    ui.add(
                        egui::Label::new(
                            RichText::new(line)
                                .size(theme::METADATA_SIZE)
                                .color(theme::SECONDARY_TEXT),
                        )
                        .wrap(),
                    );
                    if line.contains(super::tool_pages::rpcs3_installed::PS3_FIRMWARE_URL) {
                        ui.hyperlink_to(
                            "Official PlayStation 3 system software",
                            super::tool_pages::rpcs3_installed::PS3_FIRMWARE_URL,
                        );
                    }
                }
                if play.rpcs3_missing
                    && ui
                        .add_sized(
                            [width, 34.0],
                            egui::Button::new(super::tool_pages::rpcs3_installed::SET_UP_RPCS3),
                        )
                        .on_hover_text(super::tool_pages::rpcs3_installed::RPCS3_MISSING_GUIDANCE)
                        .clicked()
                {
                    super::setup_target::request(ui.ctx(), "RPCS3");
                    this.go(Route::Section(Section::Emulators));
                }
            }
            ui.add_sized([width, 34.0], egui::Button::new("Game details"))
                .clicked()
        } else if game.checks_pending {
            Self::pending_play(this, ui, id, width);
            ui.add_sized([width, 34.0], egui::Button::new("Game details"))
                .clicked()
        } else {
            let now = ui.input(|input| input.time);
            let remaining = this.browse_play.settle_remaining(id, now);
            let other_copies = this.library.other_copies(id);
            let workflows = this.native_workflows.get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    ui.ctx().clone(),
                ))
            });
            let path = &game.archive.absolute_path;
            // Evidence already gathered (or being gathered) for this game is
            // reused at once; otherwise the check waits for the selection to
            // settle, and until then the card says Checking.
            let view = if remaining > 0.0 && !workflows.has_evidence_for(path) {
                workflows.release_other_selection(path);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(remaining));
                readiness::compact(&readiness::not_started_summary(), false)
            } else {
                workflows.note_catalogue_row(&game.archive);
                workflows.note_verified_system(game, game.dat_exact.is_some());
                workflows.compact_readiness(
                    ui.ctx(),
                    id,
                    path,
                    game.archive.identity_report.as_ref(),
                    game.dat_exact.is_some(),
                    &mut this.activity,
                )
            };
            {
                // Only a finished, current answer is kept; checking, stale
                // and partial answers leave the game Not checked.
                let result = CheckedReadiness::from_compact(&view);
                this.browse_play.readiness.record(game, result);
            }
            // A Play remembered while the catalogue match was checked: once
            // the answer is final, today's rules decide; after a long wait the
            // person is asked instead.
            let step = remembered_play_step(
                &mut this.browse_play.play_after_checks,
                id,
                !view.pending && !view.spinner,
                view.play_enabled,
                std::time::Instant::now(),
                ui.ctx().cumulative_pass_nr(),
                card_in_front(ui),
            );
            if step == RememberedStep::Ask {
                this.browse_play.play_checked_note = Some((id, PLAY_AFTER_LONG_CHECK));
            } else if (this.browse_play.play_checked_note).is_some_and(|(game, _)| game != id) {
                this.browse_play.play_checked_note = None;
            }
            if let Some((_, note)) = this.browse_play.play_checked_note {
                ui.label(RichText::new(note).strong());
            }
            if step == RememberedStep::Start
                && let Some(route) =
                    workflows.readiness_action_route(ui.ctx(), readiness::ReadinessAction::Play, id)
            {
                start_remembered = Some(route);
            }
            let rows = if tight { 2 } else { 3 };
            if let Some(route) = workflows.show_card_disc_refusal(ui, id) {
                start_remembered = Some(route);
            }
            if let Some(note) = workflows.copies_changed_note(id) {
                ui.colored_label(crate::ui::theme::warning(ui), note);
            }
            // Every other copy of this file stays one click away, with its own page, its own
            // Play and its own state.
            for (copy, words) in &other_copies {
                if ui
                    .add_sized(
                        [width, 30.0],
                        egui::Button::new(format!("Open the copy {words}")),
                    )
                    .clicked()
                {
                    open_copy = Some(*copy);
                }
            }
            match readiness::show_compact(ui, &view, width, rows, Some("Game details")) {
                Some(CompactChoice::Trailing) => true,
                Some(CompactChoice::Action(action)) => {
                    if action == readiness::ReadinessAction::Play {
                        this.browse_play.play_checked_note = None;
                    }
                    if let Some(route) = workflows.readiness_action_route(ui.ctx(), action, id) {
                        this.go(route);
                    }
                    false
                }
                None => {
                    if let Some(route) = workflows.take_card_play_route(ui.ctx(), id) {
                        this.go(route);
                    }
                    false
                }
            }
        };
        if details {
            this.go(Route::Game(id));
        } else if let Some(copy) = open_copy {
            this.go(Route::Game(copy));
        } else if let Some(route) = start_remembered {
            this.go(route);
        }
        // A game whose folder is not there: one button to the page that
        // lists the game folders, on the card as on the game page.
        if game.drive_mark().is_some() && ui.button(OPEN_GAME_FOLDERS).clicked() {
            this.go(Route::LibraryFolders);
        }
        this.surprise_retry_offer(ui, game);
        if !game.no_file_launch() && !library_compact(ui.ctx()) && theme::blue_profile(ui) {
            ui.add(
                egui::Label::new(
                    RichText::new(SELECT_VS_PLAY)
                        .size(13.0)
                        .color(theme::blue::SECONDARY_TEXT),
                )
                .wrap(),
            );
            ui.small(readiness_sentence(game));
        }
    }

    fn selected_game_prompt(ui: &mut egui::Ui) {
        egui::Frame::new()
            .fill(theme::card_fill(ui))
            .stroke(theme::border(ui))
            .corner_radius(10.0)
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(theme::section_title("Pick a game"));
                ui.label(
                    RichText::new("Choose a game on the left to see its cover and whether it is ready to play.")
                        .color(theme::SECONDARY_TEXT),
                );
            });
    }

    fn browse_play_empty(&mut self, ui: &mut egui::Ui, library_empty: bool) {
        egui::Frame::new()
            .fill(theme::card_fill(ui))
            .stroke(theme::border(ui))
            .corner_radius(10.0)
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if library_empty && !self.loaded {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(theme::section_title("Loading your game list…"));
                    });
                    ui.label("This can take a moment for a large library. Nothing is being changed.");
                } else if library_empty {
                    ui.label(theme::section_title("No games have been added yet"));
                    ui.label("Choose the folder your games are in. EmuWiz adds it and looks through it for you.");
                    if browse_primary(ui, "Add a game folder") {
                        self.quick_target(super::quick_actions::QuickTarget::AddFolder);
                    }
                } else {
                    if !self.loaded {
                        // Still reading: the list may yet fill in, so nobody
                        // is sent to clear anything for nothing.
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(theme::section_title("Still reading your game list…"));
                        });
                        ui.label("Games are added to the list as they are read. Nothing is being changed.");
                        return;
                    }
                    ui.label(theme::section_title("No games match"));
                    let hidden_missing = match self.filter.platform.as_str() {
                        "" => self.library.known_missing.values().sum(),
                        platform => self.library.known_missing.get(platform).copied().unwrap_or(0),
                    };
                    for line in hidden_by(&self.filter, hidden_missing) {
                        ui.label(line);
                    }
                    ui.horizontal_wrapped(|ui| {
                        if narrowed(&self.filter) && ui.button("Clear these choices").clicked() {
                            clear_narrowing(&mut self.filter);
                        }
                        if hidden_missing > 0
                            && !self.filter.shows_missing()
                            && ui.button("Show missing games").clicked()
                        {
                            self.filter.show_missing = true;
                        }
                    });
                }
            });
    }
}

/// What is hiding the games when the list is empty, in plain words, one line
/// each: the search, the system and every other choice that narrows the list,
/// and the missing games that are left out. Empty when nothing narrows it.
pub(super) fn hidden_by(filter: &Filter, hidden_missing: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let search = filter.search.trim();
    if !search.is_empty() {
        lines.push(format!(
            "Your search \u{201c}{search}\u{201d} matches none of them."
        ));
    }
    if !filter.platform.is_empty() {
        lines.push(format!(
            "Only {} is shown.",
            archivefs_core::platform::display_name_for(&filter.platform)
        ));
    }
    match filter.readiness {
        ReadinessFilter::All => {}
        other => lines.push(format!(
            "Only games marked \u{201c}{}\u{201d} are shown.",
            other.label()
        )),
    }
    if filter.unverified_only {
        lines.push("Only games not yet verified are shown.".into());
    }
    if filter.installed_only {
        lines.push(format!(
            "Only \u{201c}{INSTALLED_FILTER}\u{201d} games are shown."
        ));
    }
    if hidden_missing > 0 && !filter.shows_missing() {
        lines.push(format!(
            "{} missing {} left out. Their records are kept.",
            thousands(hidden_missing),
            if hidden_missing == 1 {
                "game is"
            } else {
                "games are"
            }
        ));
    }
    if lines.is_empty() {
        lines.push("Nothing in the list fits what you have chosen.".into());
    }
    lines
}

/// Whether any choice besides the missing games narrows the list.
fn narrowed(filter: &Filter) -> bool {
    !filter.search.trim().is_empty()
        || !filter.platform.is_empty()
        || filter.readiness != ReadinessFilter::All
        || filter.unverified_only
        || filter.installed_only
}

/// Clears exactly the choices [`hidden_by`] names; the chosen sorting, the
/// list or grid view and everything else stay.
fn clear_narrowing(filter: &mut Filter) {
    filter.search.clear();
    filter.platform.clear();
    filter.readiness = ReadinessFilter::All;
    filter.unverified_only = false;
    filter.installed_only = false;
}

/// A toolbar on/off control: a real button, so the unselected state matches
/// Select games beside it instead of reading as plain text.
fn readiness_filter_hint(filter: ReadinessFilter) -> &'static str {
    match filter {
        ReadinessFilter::All => "Show every game.",
        ReadinessFilter::Ready => {
            "Games whose launch check has already passed. Select a game to check it."
        }
        ReadinessFilter::NeedsAttention => "Show only games that need attention.",
        ReadinessFilter::NotChecked => {
            "Games whose launch is not checked yet (this is not about verification)."
        }
    }
}

/// See `State::under_games`.
struct UnderGames {
    library: std::sync::Weak<super::library::Library>,
    from: Arc<Vec<usize>>,
    rows: Arc<Vec<usize>>,
}

/// How many updates and DLC the list shows under their game, and where.
fn under_games_note(left_out: usize) -> Option<(String, &'static str)> {
    let what = match left_out {
        0 => return None,
        1 => "1 update or DLC is".to_owned(),
        some => format!("{} updates and DLC are", thousands(some)),
    };
    Some((
        format!("{what} shown under the game"),
        "Told apart by the title ID in each file's name. Open the game to see them. An update or DLC whose game is not in this list is listed by itself. No file or record was changed.",
    ))
}

/// How many records of removed library locations are not listed, and why.
/// The records are kept; this only says they exist.
pub(super) fn retired_note(library: &super::library::Library) -> Option<(String, String)> {
    use archivefs_core::catalogue_supersession::Retirement;
    if library.retired.is_empty() {
        return None;
    }
    let count = |reason| {
        library
            .retired_reasons
            .values()
            .filter(|r| **r == reason)
            .count()
    };
    let mut detail = format!(
        "Their library location was removed. Kept in the database, not deleted. {} have a file with the same name in your library that could not be confirmed as the same game; {} were not found in your library.",
        thousands(count(Retirement::UnresolvedCopies)),
        thousands(count(Retirement::NotFoundAnywhere))
    );
    if !library.retired_unanswered.is_empty() {
        detail.push_str(&format!(
            " {} are on storage that isn't connected or can't be checked, so their files may still be there. Add their folder again to list them.",
            thousands(library.retired_unanswered.len())
        ));
    }
    Some((
        format!(
            "{} older records not listed",
            thousands(library.retired.len())
        ),
        detail,
    ))
}

/// Said under every readiness view that could be mistaken for a verdict on
/// the whole library. Launch checks run for the game you select, so nothing
/// here has assessed every game.
/// The sort control's closed text when the row has no room for the order.
const SORT_SHORT_LABEL: &str = "Sort";
/// Side padding of the short sort box.
const SORT_SHORT_PAD: f32 = 6.0;

/// Where a multi-selected card or row draws its tick: the top-right corner.
fn selection_mark_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_center_size(
        egui::pos2(rect.right() - 14.0, rect.top() + 14.0),
        egui::vec2(18.0, 18.0),
    )
}

/// A grid card's favourite star: over the cover, just left of the selection
/// tick, so both stay visible and the star never moves when a game is selected.
fn grid_star_rect(rect: egui::Rect) -> egui::Rect {
    let mark = selection_mark_rect(rect);
    egui::Rect::from_min_size(
        egui::pos2(mark.left() - 1.0 - 28.0, rect.top() + CARD_PAD),
        egui::vec2(28.0, 28.0),
    )
}

/// Room the list keeps for a game's versions button.
const EDITION_BADGE_WIDTH: f32 = 160.0;

/// Over the top left of the cover, clear of the star, the selection tick and
/// a placeholder's name.
fn edition_badge_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.left() + CARD_PAD + 4.0, rect.top() + CARD_PAD + 24.0),
        egui::vec2(rect.width() - 2.0 * CARD_PAD - 72.0, 24.0),
    )
}

/// The sort control's closed text: says what it is, not just the order.
fn sort_button_text(sort: SortOrder) -> String {
    format!("Sort: {}", sort.label())
}

/// Plain note for games placed last because they lack the sorted value.
pub(super) fn sort_missing_note(missing: usize, shown: usize, noun: &str) -> Option<String> {
    if missing == 0 || shown == 0 {
        return None;
    }
    if missing == shown {
        return Some(format!(
            "None of these {shown} games has a {} yet, so they stay in title order.",
            noun.trim_start_matches("no ")
        ));
    }
    Some(if missing == 1 {
        format!("1 of {shown} games has {noun}; it is listed after the rest, by title.")
    } else {
        format!("{missing} of {shown} games have {noun}; they are listed after the rest, by title.")
    })
}

fn readiness_filter_note(
    filter: ReadinessFilter,
    checked: usize,
    total: usize,
    checking: bool,
) -> Option<String> {
    let progress = format!(
        "{checked} of {total} games launch-checked so far. This is whether a game can start, not whether it is verified: a game is launch-checked when you select it, and most systems are also launch-checked in the background as they scroll into view."
    );
    let progress = if checking {
        format!("{progress} Checking more now…")
    } else {
        progress
    };
    match filter {
        ReadinessFilter::All => None,
        ReadinessFilter::Ready => Some(format!(
            "{progress} Only launch-checked games can appear here; the rest are Launch not checked."
        )),
        ReadinessFilter::NeedsAttention => Some(format!(
            "{progress} This lists games flagged by the catalogue and launch-checked games that are Not ready, with the reason. Games whose launch is not checked are not listed."
        )),
        ReadinessFilter::NotChecked => Some(format!(
            "{progress} Launch not checked only means no result yet, not a problem."
        )),
    }
}

fn toggle_button(text: &str, selected: bool) -> egui::Button<'_> {
    egui::Button::new(text).selected(selected)
}

fn view_toggle(ui: &mut egui::Ui, current: &mut bool, value: bool, text: &str) {
    if ui.add(toggle_button(text, *current == value)).clicked() {
        *current = value;
    }
}

#[cfg(test)]
mod classic_identity_status_tests {
    use super::{readiness_sentence, status_text};
    use crate::gui_v2::library::Game;
    use archivefs_core::PersistedArchive;
    use archivefs_core::game_identity::*;

    #[test]
    fn conflicting_game_identity_is_not_hidden_by_recognised_platform() {
        let path = std::path::PathBuf::from("/fixture/conflict.zip");
        let mut archive = PersistedArchive {
            id: 1,
            source_folder_id: 1,
            relative_path: "conflict.zip".into(),
            absolute_path: path.clone(),
            archive_kind: "zip".into(),
            display_name: "Conflict".into(),
            normalized_name: "conflict".into(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("PSX".into()),
            platform_source: Some("folder_alias".into()),
            last_known_health: "pending".into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        archive.identity_report = Some(GameIdentityReport {
            archive_path: path.clone(),
            platform: IdentityPlatform::PlayStation,
            format: IdentityImageFormat::Iso,
            evidence: ["SCUS-94163", "SLUS-00001"]
                .into_iter()
                .map(|value| IdentityEvidence {
                    kind: IdentityKind::Ps1Serial,
                    status: IdentityStatus::Verified,
                    value: Some(value.into()),
                    confidence: IdentityConfidence::StructuredMetadata,
                    provenance: IdentityProvenance {
                        archive_path: path.clone(),
                        member_path: None,
                        member_index: None,
                        method: "fixture".into(),
                    },
                    diagnostic: "fixture".into(),
                })
                .collect(),
            warnings: vec![],
            bytes_read: 1,
            archive_members_inspected: 0,
            metadata_paths_inspected: 1,
            nested_container_depth: 0,
            complete: true,
        });
        let mut game = Game::from_archive(archive);
        game.dat_state = Some(archivefs_core::LibraryDatState::NoMatch);
        assert_eq!(game.identity_summary(), "Mismatch");
        assert_eq!(game.status(), "Identity conflict · review evidence");
        assert_eq!(status_text(&game, true).0, "Mismatch");
        assert!(readiness_sentence(&game).contains("conflicts"));
        let mut exact = game.clone();
        exact.dat_state = None;
        exact.mark_dat_exact(Some("DAT"));
        assert_eq!(exact.identity_summary(), "Mismatch");
        assert_eq!(exact.status(), "Identity conflict · review evidence");
    }
}

#[cfg(test)]
mod play_wording_tests {
    use super::SELECT_VS_PLAY;
    use crate::gui_v2::launch_readiness_summary::PLAY_WAITS_FOR_CHECKS;

    /// Play launches directly now; no hint may still promise a detour through
    /// a readiness page or a confirmation step.
    #[test]
    fn play_hints_do_not_describe_the_old_detour() {
        for text in [
            SELECT_VS_PLAY,
            PLAY_WAITS_FOR_CHECKS,
            crate::gui_v2::surprise_me::PLAY_NOTE,
        ] {
            let lower = text.to_lowercase();
            assert!(!lower.contains("opens the"), "{text}");
            assert!(!lower.contains("until you confirm"), "{text}");
            assert!(!lower.contains("readiness check first"), "{text}");
        }
    }
}

#[cfg(test)]
mod favourite_star_placement_tests {
    use eframe::egui;

    use super::{
        CARD_HEIGHT, CARD_PAD, COVER_HEIGHT, LIST_ROW_HEIGHT, grid_star_rect, selection_mark_rect,
    };

    /// Multi-selection draws a tick; the favourite star stays visible and
    /// clickable beside it, on the cover, at every card width Blue uses.
    #[test]
    fn the_grid_star_never_sits_under_the_selection_tick() {
        for width in [150.0_f32, 170.0, 200.0, 260.0] {
            let card =
                egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(width, CARD_HEIGHT));
            let star = grid_star_rect(card);
            let mark = selection_mark_rect(card);
            assert!(!star.intersects(mark), "{width}: {star:?} {mark:?}");
            let cover = egui::Rect::from_min_size(
                card.min + egui::vec2(CARD_PAD, CARD_PAD),
                egui::vec2(width - 2.0 * CARD_PAD, COVER_HEIGHT),
            );
            assert!(cover.contains_rect(star), "{width}: star leaves the cover");
            assert!(card.contains_rect(mark));
        }
    }

    /// A list row centres its star vertically; the tick sits in the top corner,
    /// so even a 28-point star stays clear of it.
    #[test]
    fn the_list_star_is_centred_below_the_selection_tick() {
        let row =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(600.0, LIST_ROW_HEIGHT));
        let mark = selection_mark_rect(row);
        let star_top = row.center().y - 14.0;
        assert!(star_top > mark.bottom(), "{star_top} vs {}", mark.bottom());
    }
}

/// The letter buttons; the position of the one clicked.
fn alpha_buttons(ui: &mut egui::Ui, first: &[Option<usize>; ALPHA_BUCKETS]) -> Option<usize> {
    alpha_row(ui, first, true).0
}

/// The letters row, laid out the same whether `visible` or not, and the
/// rect of its buttons: the place the early page keeps for it is exactly
/// the room the letters take.
fn alpha_row(
    ui: &mut egui::Ui,
    first: &[Option<usize>; ALPHA_BUCKETS],
    visible: bool,
) -> (Option<usize>, egui::Rect) {
    let mut jump = None;
    let row = ui.horizontal_wrapped(|ui| {
        if !visible {
            ui.set_invisible();
        }
        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
        // 28 letters fit one row in a 1280 window only with slim buttons.
        ui.spacing_mut().button_padding.x = 3.0;
        ui.spacing_mut().interact_size.x = 20.0;
        for (bucket, position) in first.iter().enumerate() {
            let button = egui::Button::new(RichText::new(bucket_label(bucket)).strong())
                .min_size(egui::vec2(20.0, 24.0));
            let response = ui
                .add_enabled(position.is_some(), button)
                .on_hover_text(format!("Jump to {}", bucket_label(bucket)));
            if response.clicked() {
                jump = *position;
            }
        }
    });
    ui.add_space(theme::SPACE_XS);
    (jump, row.response.rect)
}

/// While the first cards show: the letters' place, holding the note, so the
/// cards do not move down when the letters arrive.
fn start_page_letters_place(ui: &mut egui::Ui) {
    // The letters themselves, invisible, in the same layout as the real
    // row: an extra container around them took one more line of spacing.
    let (_, place) = alpha_row(ui, &[None; ALPHA_BUCKETS], false);
    // One line, never taller than the letters it holds the place of: a
    // wrapped note moved the cards when the letters arrived. The whole
    // note is on hover when the line is cut short.
    // Painted, not added: a second widget in the same place took more room
    // than the letters and moved the cards when they arrived.
    let note = egui::WidgetText::from(
        RichText::new(START_PAGE_NOTE)
            .size(theme::METADATA_SIZE)
            .color(theme::SECONDARY_TEXT),
    )
    .into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        place.width(),
        egui::TextStyle::Body,
    );
    let at = egui::pos2(place.left(), place.center().y - note.size().y / 2.0);
    ui.painter().galley(at, note, theme::SECONDARY_TEXT);
    ui.interact(place, ui.id().with("start_page_note"), egui::Sense::hover())
        .on_hover_text(START_PAGE_NOTE);
}

/// The place kept for the wide layout's systems rows: the remembered
/// height when it is a sensible one (finite, 0 to 400 px), else one row.
pub(super) fn reserved_systems_height(remembered: f32, one_row: f32) -> f32 {
    if remembered.is_finite() && (0.0..=400.0).contains(&remembered) {
        remembered
    } else {
        one_row
    }
}

/// "Counting your games…" in the same row as the count that follows, button
/// included, so the cards do not move down when the number arrives.
fn counting_row(ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(COUNTING_GAMES).strong());
        ui.add_enabled(false, egui::Button::new("How your library adds up").small());
    });
}

#[cfg(test)]
mod empty_list_tests {
    use super::*;

    #[test]
    fn a_search_alone_is_named_and_nothing_else() {
        let filter = Filter {
            search: "zelda".into(),
            ..Default::default()
        };
        let lines = hidden_by(&filter, 0);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("zelda"));
        assert!(narrowed(&filter));
    }

    #[test]
    fn a_system_alone_is_named() {
        let filter = Filter {
            platform: "PSX".into(),
            ..Default::default()
        };
        let lines = hidden_by(&filter, 0);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("Only "));
    }

    #[test]
    fn a_readiness_view_is_named_by_its_own_word() {
        let filter = Filter {
            readiness: ReadinessFilter::NeedsAttention,
            ..Default::default()
        };
        let lines = hidden_by(&filter, 0);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("Needs attention"));
    }

    #[test]
    fn missing_games_left_out_are_counted_and_not_called_a_choice() {
        let filter = Filter::default();
        let lines = hidden_by(&filter, 3);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].starts_with("3 missing games are left out"));
        assert!(!narrowed(&filter), "nothing to clear, only to show");
        // Shown already: not named.
        let shown = Filter {
            show_missing: true,
            ..Default::default()
        };
        assert!(hidden_by(&shown, 3)[0].contains("Nothing in the list"));
        assert!(hidden_by(&filter, 1)[0].starts_with("1 missing game is left out"));
    }

    #[test]
    fn several_choices_are_all_named_and_clearing_resets_exactly_those() {
        let mut filter = Filter {
            search: "mario".into(),
            platform: "NES".into(),
            readiness: ReadinessFilter::Ready,
            unverified_only: true,
            installed_only: true,
            list: true,
            sort: SortOrder::LargestFirst,
            show_missing: true,
            ..Default::default()
        };
        assert_eq!(hidden_by(&filter, 0).len(), 5);
        clear_narrowing(&mut filter);
        assert!(!narrowed(&filter));
        assert!(filter.list);
        assert_eq!(filter.sort, SortOrder::LargestFirst);
        assert!(filter.show_missing);
        assert_eq!(
            hidden_by(&filter, 0),
            vec!["Nothing in the list fits what you have chosen.".to_string()]
        );
    }
}
