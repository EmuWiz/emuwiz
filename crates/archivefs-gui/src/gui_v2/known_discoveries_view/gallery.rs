//! The Museum's rooms: the entries the list marks as exhibits, shown as cards
//! with their own screenshot. Play or Explore starts the copy in the library that
//! the discovery was verified on; without one the card says why.
use std::sync::Arc;

use archivefs_core::patch_manager::{
    KnownActivationWay as ActivationWay, KnownDiscoveries, KnownDiscovery, KnownFit, KnownTier,
    MuseumKind, RestorationOrigin,
};
use eframe::egui;

use super::{KnownView, Load, RowEnv, Thumbs, Want, row};
use crate::gui_v2::museum_copies::{Copies, Offer, Standing, exhibit_explorable};
use crate::ui::neon;
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// Cards drawn before "Show more" is needed.
const PAGE: usize = 24;
const CARD_WIDTH: f32 = 250.0;
const PICTURE_HEIGHT: f32 = 130.0;
/// The room that holds open questions: nothing there can be played.
const MYSTERIES: &str = "Unsolved Mysteries";
/// Rooms in the order they are offered; any other room follows by name.
const ROOMS: [&str; 7] = [
    "Lost Levels",
    "Developer Secrets",
    "Prototype Vault",
    "Removed Content",
    "Hidden Worlds",
    "Easter Eggs",
    MYSTERIES,
];

/// What the Museum page is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Rooms,
    /// The Restoration Vault: content brought back into its game.
    Vault,
    Everything,
}

/// Which exhibits to show by how they fit the player's own games.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Mine {
    #[default]
    All,
    /// Verified on the exact file the player owns.
    Exact,
    /// The same game or a partial match, not shown to fit their copy yet.
    Possible,
}

#[derive(Default)]
pub(super) struct Gallery {
    /// Filter: how the exhibit is switched on.
    way: Option<ActivationWay>,
    mine: Mine,
    tab: Tab,
    /// The Vault's own filter: whose work it is.
    origin: Option<RestorationOrigin>,
    vault: Option<Arc<Vec<KnownDiscovery>>>,
    room: Option<String>,
    system: Option<String>,
    shown: usize,
    /// The entry whose full card is open.
    open: Option<String>,
    exhibits: Option<Arc<Vec<KnownDiscovery>>>,
}

fn room_order(name: &str) -> (usize, &str) {
    let place = ROOMS.iter().position(|room| *room == name);
    (place.unwrap_or(ROOMS.len()), name)
}

/// Every restoration, whether or not it also hangs in a room.
fn restorations(list: &KnownDiscoveries) -> Vec<KnownDiscovery> {
    sorted(list, |entry| entry.restoration.is_some())
}

fn exhibits(list: &KnownDiscoveries) -> Vec<KnownDiscovery> {
    sorted(list, |entry| !entry.section.is_empty())
}

fn sorted(list: &KnownDiscoveries, keep: fn(&KnownDiscovery) -> bool) -> Vec<KnownDiscovery> {
    let mut found: Vec<KnownDiscovery> = list
        .search("", usize::MAX)
        .into_iter()
        .filter(|entry| keep(entry))
        .cloned()
        .collect();
    found.sort_by(|a, b| {
        room_order(&a.section)
            .cmp(&room_order(&b.section))
            .then(b.rank.cmp(&a.rank))
            .then_with(|| a.game.cmp(&b.game))
    });
    found
}

/// Open questions are never started, whatever their entry carries.
fn can_explore(entry: &KnownDiscovery) -> bool {
    entry.section != MYSTERIES && exhibit_explorable(entry)
}

impl Gallery {
    #[allow(clippy::type_complexity)]
    fn filters(
        &self,
    ) -> (
        Option<String>,
        Option<String>,
        Option<RestorationOrigin>,
        Option<ActivationWay>,
        Mine,
    ) {
        (
            self.room.clone(),
            self.system.clone(),
            self.origin,
            self.way,
            self.mine,
        )
    }

    /// The way and fit filters; with neither chosen everything passes.
    fn keeps_for(&self, entry: &KnownDiscovery, copies: Option<&Copies>) -> bool {
        if self.way.is_some_and(|way| entry.activation_way() != way) {
            return false;
        }
        let fit = copies.map_or(KnownFit::Other, |copies| copies.best_fit(entry));
        match self.mine {
            Mine::All => true,
            Mine::Exact => fit == KnownFit::Exact && entry.tier() == Some(KnownTier::Verified),
            Mine::Possible => matches!(fit, KnownFit::Partial | KnownFit::Unchecked),
        }
    }

    /// The open tab's own filter: the origin in the Vault, the room elsewhere.
    fn keeps(&self, entry: &KnownDiscovery) -> bool {
        match self.tab {
            Tab::Vault => self.origin.is_none_or(|origin| {
                entry
                    .restoration
                    .as_ref()
                    .is_some_and(|it| it.origin() == origin)
            }),
            _ => self.room.as_ref().is_none_or(|r| *r == entry.section),
        }
    }
}

fn blurb(entry: &KnownDiscovery) -> String {
    let words = [&entry.story, &entry.unlocks, &entry.text]
        .into_iter()
        .find(|text| !text.trim().is_empty())
        .map_or("", String::as_str);
    let mut short: String = words.chars().take(100).collect();
    if short.len() < words.len() {
        short.push('…');
    }
    short.replace('\n', " ")
}

/// One of the entry's screenshots, whole, on black. Read only once it is in
/// view, so a long list does not read every picture at the start.
#[allow(clippy::too_many_arguments)]
pub(super) fn picture(
    ui: &mut egui::Ui,
    thumbs: &mut Thumbs,
    folder: Option<&std::path::Path>,
    id: &str,
    name: Option<&str>,
    caption: &str,
    height: f32,
    cover: Option<(&mut crate::gui_v2::artwork::Artwork, i64)>,
) {
    let size = egui::vec2(ui.available_width(), height);
    let (frame, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    // Behind a picture that does not fill the frame: the picture's own tint
    // (from its title), dark, never black bars; the picture is fitted whole,
    // not cropped, so the part that shows the game is never cut off.
    ui.painter().rect_filled(frame, 8, backdrop(caption));
    if !ui.is_rect_visible(frame) {
        return;
    }
    let picture = name.and_then(|name| thumbs.texture(ui.ctx(), folder, id, name));
    match picture {
        Some(texture) => {
            let size = texture.size_vec2();
            let scale = (frame.width() / size.x).min(frame.height() / size.y);
            let target = egui::Rect::from_center_size(frame.center(), size * scale);
            egui::Image::new((texture.id(), size)).paint_at(ui, target);
        }
        None => match cover.and_then(|(artwork, game)| own_cover(ui, artwork, game)) {
            Some(texture) => {
                let size = texture.size_vec2();
                let scale = (frame.width() / size.x).min(frame.height() / size.y);
                let target = egui::Rect::from_center_size(frame.center(), size * scale);
                egui::Image::new((texture.id(), size)).paint_at(ui, target);
            }
            None => fallback_panel(ui, frame, caption),
        },
    }
}

/// The player's own cover for a library game: local artwork and covers already
/// kept only, never a provider request. `None` until it is ready or when the
/// game has none.
fn own_cover(
    _ui: &egui::Ui,
    artwork: &mut crate::gui_v2::artwork::Artwork,
    game: i64,
) -> Option<egui::TextureHandle> {
    use crate::gui_v2::artwork::Picture;
    let key = artwork.request_local(game, crate::gui_v2::media_sources::Kind::Cover);
    match artwork.pictures.get(&key) {
        Some(Picture::Ready { texture, .. }) => Some(texture.clone()),
        _ => None,
    }
}

/// File extensions that mark a name as a file name, not a title.
const FILE_EXTENSIONS: &[&str] = &[
    "st", "stx", "msa", "zip", "7z", "rar", "adf", "d64", "t64", "md", "gen", "smd", "bin", "sfc",
    "smc", "nes", "gb", "gbc", "gba", "iso", "chd", "cue", "dsk", "tap", "tzx", "z80", "sna",
    "crt", "lha", "ipf", "z64", "n64", "v64", "nds", "pce", "sms", "gg",
];

/// A game name for the card only: when the name is really a file name
/// ("1_Atomix (1990)(U.S. Gold).st") the leading "1_", the extension and the
/// bracketed groups are left off ("Atomix"). Anything else is shown as it is;
/// Details keeps the exact name.
fn readable_game(name: &str) -> String {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return name.to_owned();
    };
    if !FILE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
        return name.to_owned();
    }
    let digits = stem.chars().take_while(char::is_ascii_digit).count();
    let stem = match stem[digits..].strip_prefix('_') {
        Some(rest) if digits > 0 => rest,
        _ => stem,
    };
    let (mut out, mut depth) = (String::new(), 0u32);
    for c in stem.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    let out = out.trim();
    if out.is_empty() {
        name.to_owned()
    } else {
        out.to_owned()
    }
}

/// The card title: the exhibit's own title, with the file name it quotes made
/// readable the same way. The data is not changed.
fn readable_title(entry: &KnownDiscovery) -> String {
    let readable = readable_game(&entry.game);
    if readable == entry.game {
        return entry.title.clone();
    }
    let bare = entry
        .game
        .rsplit_once('.')
        .map_or(entry.game.as_str(), |(stem, _)| stem);
    if entry.title.contains(&entry.game) {
        entry.title.replace(&entry.game, &readable)
    } else {
        entry.title.replace(bare, &readable)
    }
}

/// "Game · System" for a card, leaving out the part the list does not give
/// (a library entry may have no game name or no system yet).
fn game_and_system(game: &str, system: &str) -> String {
    let game = game.trim();
    let system = system.trim();
    match (game.is_empty(), system.is_empty()) {
        (false, false) => format!("{game} · {system}"),
        (false, true) => format!("{game} · system not named"),
        (true, false) => system.to_owned(),
        (true, true) => "Game and system not named".to_owned(),
    }
}

/// How the system is named in the room filter: an entry with no system is
/// not a blank line.
fn system_choice(system: &str) -> &str {
    if system.trim().is_empty() {
        "System not named"
    } else {
        system
    }
}

/// A card's text: wrapped, at most `rows` rows, ended with an ellipsis, the
/// whole text on hover. A name with no spaces at all (a long file name with
/// underscores) is broken at the card's edge instead of running out of it;
/// ordinary words are never broken.
fn capped_label(
    ui: &mut egui::Ui,
    text: &str,
    size: f32,
    colour: egui::Color32,
    rows: usize,
) -> egui::Response {
    let font = egui::FontId::proportional(size);
    let width = ui.available_width().max(1.0);
    let longest = text
        .split_whitespace()
        .map(|word| crate::gui_v2::title_fit::text_width(ui, word, &font))
        .fold(0.0_f32, f32::max);
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id: font,
            color: colour,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: width,
        max_rows: rows.max(1),
        break_anywhere: longest > width,
        overflow_character: Some('…'),
    };
    // Laid out here, not by `Label`, which replaces the wrapping rules.
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
    ui.painter().galley(rect.min, galley, colour);
    response.on_hover_text(text)
}

/// The title on a picture-less panel: at most four rows, so a long name stays
/// clear of "No picture yet" beneath it.
fn caption_job(caption: &str, frame_width: f32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::single_section(
        caption.to_owned(),
        egui::TextFormat {
            font_id: egui::FontId::proportional(kit::BODY),
            color: egui::Color32::WHITE,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: (frame_width - 24.0).max(40.0),
        max_rows: 4,
        break_anywhere: caption
            .split_whitespace()
            .any(|word| word.chars().count() > 22),
        overflow_character: Some('…'),
    };
    job.halign = egui::Align::Center;
    job
}

/// Where to paint a caption galley so the middle of its text sits a little
/// above the middle of `frame`. A centred galley's own rectangle does not
/// start at zero, so the galley's rectangle is centred, not its size.
fn caption_origin(frame: egui::Rect, galley: egui::Rect) -> egui::Pos2 {
    frame.center() - galley.center().to_vec2() - egui::vec2(0.0, 8.0)
}

/// A dark colour from the title, the same hue as its picture-less panel.
fn backdrop(caption: &str) -> egui::Color32 {
    let hue = caption.bytes().fold(0u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(u32::from(byte))
    }) % 360;
    egui::Color32::from(egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.45, 0.14, 1.0))
}

/// What stands in for a missing picture: a panel tinted from the title, so
/// every exhibit still has its own look, with the title on it.
fn fallback_panel(ui: &egui::Ui, frame: egui::Rect, caption: &str) {
    let hue = caption.bytes().fold(0u32, |sum, byte| {
        sum.wrapping_mul(31).wrapping_add(u32::from(byte))
    }) % 360;
    let tint = egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.45, 0.30, 1.0);
    ui.painter()
        .rect_filled(frame, 8, egui::Color32::from(tint));
    let title = ui.painter().layout_job(caption_job(caption, frame.width()));
    let at = caption_origin(frame, title.rect);
    ui.painter().galley(at, title, egui::Color32::WHITE);
    ui.painter().text(
        egui::pos2(frame.center().x, frame.bottom() - 10.0),
        egui::Align2::CENTER_BOTTOM,
        "No picture yet",
        egui::FontId::proportional(kit::SMALL),
        blue::SECONDARY_TEXT,
    );
}

impl KnownView {
    /// The width this page has: what it measured before drawing anything, or
    /// what the ui offers now when it was not measured (never more than that).
    fn page_width(&self, ui: &egui::Ui) -> f32 {
        let now = ui.available_width();
        if self.measured_width > 0.0 {
            self.measured_width.min(now)
        } else {
            now
        }
    }

    /// Draws the Museum's rooms. False when the whole list should be drawn
    /// instead: it is not loaded, has no exhibits, or was asked for.
    pub(super) fn show_gallery(
        &mut self,
        ui: &mut egui::Ui,
        artwork: Option<&mut crate::gui_v2::artwork::Artwork>,
    ) -> bool {
        let Load::Ready(list) = &self.load else {
            return false;
        };
        let list = list.clone();
        let exhibits = self
            .gallery
            .exhibits
            .get_or_insert_with(|| Arc::new(exhibits(&list)))
            .clone();
        let vault = self
            .gallery
            .vault
            .get_or_insert_with(|| Arc::new(restorations(&list)))
            .clone();
        let copies = self.in_library.copies();
        let fits = |entry: &KnownDiscovery| {
            copies
                .as_deref()
                .map_or(KnownFit::Other, |copies| copies.best_fit(entry))
        };
        ui.label(egui::RichText::new(list.counts(&fits).sentence()).size(kit::BODY));
        ui.label(
            egui::RichText::new(
                "Counts follow the list you have and your library: they change when you refresh the list or your games change.",
            )
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
        let counts = list.kind_counts();
        let tiles: Vec<(MuseumKind, usize)> = MuseumKind::ALL.into_iter().zip(counts).collect();
        let columns = kit::columns_for(self.page_width(ui), 180.0).min(4);
        ui.columns(columns, |cells| {
            for (i, (kind, count)) in tiles.iter().enumerate() {
                let accent = match kind {
                    MuseumKind::Playable => blue::CYAN,
                    MuseumKind::Documented => neon::GOLD,
                    MuseumKind::Mystery => blue::VIOLET,
                    MuseumKind::Limited => blue::MAGENTA,
                };
                let ui = &mut cells[i % columns];
                neon::stat_tile(
                    ui,
                    &|painter, rect, colour| {
                        painter.circle_stroke(
                            rect.center(),
                            9.0,
                            egui::Stroke::new(2.0_f32, colour),
                        );
                    },
                    &count.to_string(),
                    kind.label(),
                    accent,
                );
            }
        });
        if exhibits.is_empty() && vault.is_empty() {
            return false;
        }
        ui.add_space(kit::GAP);
        ui.horizontal_wrapped(|ui| {
            let rooms = format!("Exhibit rooms ({})", exhibits.len());
            let all = format!("All entries ({})", list.len());
            let restored = format!("Restoration Vault ({})", vault.len());
            for (tab, label) in [
                (Tab::Rooms, rooms),
                (Tab::Vault, restored),
                (Tab::Everything, all),
            ] {
                let text = egui::RichText::new(label).size(kit::BODY).strong();
                if ui.selectable_label(self.gallery.tab == tab, text).clicked()
                    && self.gallery.tab != tab
                {
                    self.gallery.tab = tab;
                    self.gallery.shown = 0;
                    self.gallery.system = None;
                    self.gallery.open = None;
                }
            }
        });
        if self.gallery.tab == Tab::Everything {
            return false;
        }
        // Rooms come from each entry's own section, so a refreshed list shows
        // new exhibits, rooms and systems without a rebuild.
        self.refresh_controls(ui);
        if self.gallery.tab == Tab::Vault {
            self.rooms(ui, &vault, artwork);
        } else {
            self.rooms(ui, &exhibits, artwork);
        }
        true
    }

    fn rooms(
        &mut self,
        ui: &mut egui::Ui,
        exhibits: &[KnownDiscovery],
        mut artwork: Option<&mut crate::gui_v2::artwork::Artwork>,
    ) {
        let copies = self.in_library.copies();
        let copies = copies.as_deref();
        let mut rooms: Vec<(&str, usize)> = Vec::new();
        for entry in exhibits {
            match rooms.last_mut() {
                Some((name, count)) if *name == entry.section => *count += 1,
                _ => rooms.push((&entry.section, 1)),
            }
        }
        let mut systems: Vec<&str> = exhibits.iter().map(|e| e.system.as_str()).collect();
        systems.sort_unstable();
        systems.dedup();
        let vault = self.gallery.tab == Tab::Vault;
        let before = self.gallery.filters();
        if vault {
            self.origins(ui, exhibits);
        }
        ui.horizontal_wrapped(|ui| {
            if vault {
                return;
            }
            if ui
                .selectable_label(self.gallery.room.is_none(), "All rooms")
                .clicked()
            {
                self.gallery.room = None;
            }
            for (name, count) in &rooms {
                let chosen = self.gallery.room.as_deref() == Some(*name);
                if ui
                    .selectable_label(chosen, format!("{name} ({count})"))
                    .clicked()
                {
                    self.gallery.room = Some((*name).to_string());
                }
            }
        });
        egui::ComboBox::from_id_salt("museum_room_system")
            .selected_text(
                self.gallery
                    .system
                    .as_deref()
                    .map_or("All systems", system_choice),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.gallery.system, None, "All systems");
                for name in &systems {
                    ui.selectable_value(
                        &mut self.gallery.system,
                        Some((*name).to_string()),
                        system_choice(name),
                    );
                }
            });
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new("Show")
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
            for (mine, label) in [
                (Mine::All, "Everything"),
                (Mine::Exact, "Playable with my exact games"),
                (Mine::Possible, "Possible matches"),
            ] {
                if ui
                    .selectable_label(self.gallery.mine == mine, label)
                    .clicked()
                {
                    self.gallery.mine = mine;
                }
            }
            ui.separator();
            if ui
                .selectable_label(self.gallery.way.is_none(), "Any way")
                .clicked()
            {
                self.gallery.way = None;
            }
            for way in ActivationWay::ALL {
                if ui
                    .selectable_label(self.gallery.way == Some(way), way.label())
                    .on_hover_text(way.explain())
                    .clicked()
                {
                    self.gallery.way = Some(way);
                }
            }
        });
        if before != self.gallery.filters() {
            self.gallery.shown = 0;
        }
        let mut chosen: Vec<&KnownDiscovery> = exhibits
            .iter()
            .filter(|e| self.gallery.keeps(e))
            .filter(|e| self.gallery.keeps_for(e, copies))
            .filter(|e| self.gallery.system.as_ref().is_none_or(|s| *s == e.system))
            .collect();
        // The player's own come first; each group keeps its order.
        if let Some(copies) = copies {
            chosen.sort_by_cached_key(|entry| copies.place(entry));
        }
        let shown = self.gallery.shown.max(PAGE).min(chosen.len());
        ui.add_space(kit::GAP);
        if chosen.is_empty() {
            ui.label(
                egui::RichText::new(if vault {
                    "No restoration to show here yet."
                } else {
                    "No exhibit for that system here."
                })
                .size(kit::BODY),
            );
        }
        let mut play = None;
        let width = self.page_width(ui);
        kit::card_grid_within(ui, "museum_cards", CARD_WIDTH, width, shown, |ui, index| {
            let entry = chosen[index];
            self.card(ui, entry, copies, &mut play, artwork.as_deref_mut());
        });
        if shown < chosen.len()
            && kit::secondary_button(ui, &format!("Show more ({} left)", chosen.len() - shown))
                .clicked()
        {
            self.gallery.shown = shown + PAGE;
        }
        self.start_wanted(ui.ctx(), play);
        self.open_card(ui.ctx(), exhibits, copies);
        self.thumbs.show_enlarged(ui.ctx());
    }

    /// The Vault's introduction and its filter by whose work it is.
    fn origins(&mut self, ui: &mut egui::Ui, vault: &[KnownDiscovery]) {
        ui.label(
            egui::RichText::new(
                "Things left unused or unfinished in a game, brought back to look at. Nothing \
                 here is switched on by itself, and your game files are never changed.",
            )
            .size(kit::BODY)
            .color(blue::SECONDARY_TEXT),
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(self.gallery.origin.is_none(), "Everyone's work")
                .clicked()
            {
                self.gallery.origin = None;
            }
            for origin in RestorationOrigin::ALL {
                let count = vault
                    .iter()
                    .filter_map(|e| e.restoration.as_ref())
                    .filter(|it| it.origin() == origin)
                    .count();
                if count == 0 {
                    continue;
                }
                let label = format!("{} ({count})", origin.label());
                if ui
                    .selectable_label(self.gallery.origin == Some(origin), label)
                    .clicked()
                {
                    self.gallery.origin = Some(origin);
                }
            }
        });
    }

    fn card(
        &mut self,
        ui: &mut egui::Ui,
        entry: &KnownDiscovery,
        copies: Option<&Copies>,
        play: &mut Want,
        artwork: Option<&mut crate::gui_v2::artwork::Artwork>,
    ) {
        let folder = self.list_folder.as_deref();
        let first = entry.evidence_files().first().copied();
        picture(
            ui,
            &mut self.thumbs,
            folder,
            &entry.id,
            first,
            &readable_game(&entry.game),
            PICTURE_HEIGHT,
            artwork.zip(copies.and_then(|copies| copies.cover_game(entry))),
        );
        if let Some(it) = &entry.restoration {
            super::restoration::origin_chip(ui, it);
        }
        let standing = Standing::of(entry);
        kit::status_chip(ui, standing.label(), standing.tone());
        let here = crate::gui_v2::museum_starts::of(entry);
        kit::status_chip(ui, &here.label(), here.tone());
        // A restoration's own chip already says what it is. The others say
        // how they are switched on: by Explore, with the last steps yours, or
        // by hand.
        if entry.restoration.is_none() {
            let way = if entry.section == MYSTERIES {
                ActivationWay::Manual
            } else {
                entry.activation_way()
            };
            kit::status_chip(
                ui,
                way.label(),
                match way {
                    ActivationWay::Automatic => Chip::Good,
                    ActivationWay::Assisted => Chip::Attention,
                    ActivationWay::Manual => Chip::Neutral,
                },
            );
        }
        capped_label(ui, &readable_title(entry), kit::BODY, blue::PRIMARY_TEXT, 3);
        capped_label(
            ui,
            &game_and_system(&readable_game(&entry.game), &entry.system),
            kit::SMALL,
            blue::SECONDARY_TEXT,
            2,
        );
        let story = blurb(entry);
        let text_colour = ui.visuals().text_color();
        if !story.is_empty() {
            capped_label(ui, &story, kit::SMALL, text_colour, 4);
        }
        let offer = copies
            .filter(|_| can_explore(entry))
            .map(|copies| copies.offer(entry));
        ui.horizontal_wrapped(|ui| {
            if let Some(Offer::Copies { copies, .. }) = &offer {
                let word = if entry.restoration.is_some() {
                    "Try it"
                } else if entry.explore == "play" {
                    "Play"
                } else {
                    "Explore"
                };
                // Several copies: the full card lists them to choose from.
                let one = copies.len() == 1;
                let label = if one {
                    word.to_string()
                } else {
                    format!("{word}…")
                };
                let mut button = ui
                    .add_enabled_ui(!self.explore.busy(), |ui| kit::primary_button(ui, &label))
                    .inner;
                if !one {
                    button = button.on_hover_text(format!(
                        "You have {} copies: choose which one.",
                        copies.len()
                    ));
                }
                if button.clicked() {
                    if one {
                        *play = Some((entry.clone(), Some(copies[0].path.clone())));
                    }
                    // The full card also says what the session is doing.
                    self.gallery.open = Some(entry.id.clone());
                }
            }
            // Not one Explore opens: the player's own game, with the steps in Details.
            if offer.is_none()
                && let Some([own]) = copies.map(|copies| copies.own(entry))
                && own.exact
                && kit::secondary_button(ui, "Play").clicked()
            {
                self.code.play_file(&own.file);
            }
            if kit::secondary_button(ui, "Details").clicked() {
                self.gallery.open = Some(entry.id.clone());
            }
        });
        let why = match offer {
            Some(Offer::No(why)) => Some(why),
            Some(Offer::Copies { .. }) => None,
            None if entry.tier() == Some(KnownTier::Verified) && !can_explore(entry) => {
                Some("EmuWiz cannot open this one for you yet. Details has what is known.".into())
            }
            None => None,
        };
        if let Some(why) = why {
            ui.label(
                egui::RichText::new(why)
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
    }

    /// The exhibit's full card, with everything the list view shows.
    fn open_card(
        &mut self,
        ctx: &egui::Context,
        exhibits: &[KnownDiscovery],
        copies: Option<&Copies>,
    ) {
        let Some(id) = self.gallery.open.clone() else {
            return;
        };
        let Some(entry) = exhibits.iter().find(|e| e.id == id) else {
            self.gallery.open = None;
            return;
        };
        let mut open = true;
        let mut want = None;
        let screen = ctx.screen_rect().size();
        let title = if entry.restoration.is_some() {
            "Restoration"
        } else {
            "Exhibit"
        };
        let (width, height) = exhibit_window_size(screen, entry.restoration.is_some());
        // Always in the middle of the window, tall enough to read, never in a
        // corner: the exhibit is what the player just asked to see. It opens at
        // a reading height instead of shrinking to the first screenful of its
        // content (a narrow, short box with the card scrolling inside it).
        let window = crate::ui::components::centered_window(title)
            .open(&mut open)
            .default_width(width)
            .default_height(height)
            .max_height(screen.y * 0.9)
            .vscroll(true);
        window.show(ctx, |ui| {
            let mut env = RowEnv {
                thumbs: &mut self.thumbs,
                folder: self.list_folder.as_deref(),
                explore: &mut self.explore,
                copies,
                want: &mut want,
                code: &mut self.code,
                page_game: None,
            };
            match &entry.restoration {
                Some(it) => super::restoration::page(ui, entry, it, None, &mut env),
                None => row(ui, entry, None, None, &mut env),
            }
        });
        self.start_wanted(ctx, want);
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.gallery.open = None;
        }
    }
}

/// The size an exhibit (or restoration) window opens at in a window of
/// `screen` points: wide enough for the card's text and pictures, tall enough
/// to read without scrolling at once, and never more than the window allows.
pub(super) fn exhibit_window_size(screen: egui::Vec2, restoration: bool) -> (f32, f32) {
    let width = if restoration {
        (screen.x * 0.8).min(1100.0)
    } else {
        (screen.x * 0.65).clamp(480.0, 1000.0).min(screen.x)
    };
    let height = (screen.y * 0.75).clamp(360.0, 900.0).min(screen.y * 0.9);
    (width, height)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_file_name_is_shown_as_a_readable_game_name_and_a_title_is_left_alone() {
        use super::readable_game;
        assert_eq!(readable_game("1_Atomix (1990)(U.S. Gold).st"), "Atomix");
        assert_eq!(readable_game("Beach-Head (Europe).zip"), "Beach-Head");
        assert_eq!(readable_game("Comix Zone (USA)"), "Comix Zone (USA)");
        assert_eq!(readable_game("Dr. Mario"), "Dr. Mario");
        assert_eq!(readable_game("(Beta).st"), "(Beta).st");
    }

    use super::*;
    use archivefs_core::patch_manager::parse_known_discoveries;

    #[test]
    fn an_entry_with_no_game_or_no_system_reads_plainly() {
        assert_eq!(game_and_system("Atomix", "Atari ST"), "Atomix · Atari ST");
        assert_eq!(game_and_system("Atomix", " "), "Atomix · system not named");
        assert_eq!(game_and_system("", "Atari ST"), "Atari ST");
        assert_eq!(game_and_system("", ""), "Game and system not named");
        assert_eq!(system_choice(""), "System not named");
        assert_eq!(system_choice("Atari ST"), "Atari ST");
    }

    fn in_card_width(test: impl FnOnce(&mut egui::Ui)) {
        let context = egui::Context::default();
        let mut test = Some(test);
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                // A child ui of exactly the card's width: `set_max_width` on
                // the panel's own ui left the test offered the whole (huge)
                // test screen.
                ui.allocate_ui_with_layout(
                    egui::vec2(CARD_WIDTH - 20.0, 2000.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        assert!(
                            ui.available_width() <= CARD_WIDTH - 19.0,
                            "the test ui offers {} px",
                            ui.available_width()
                        );
                        if let Some(test) = test.take() {
                            test(ui);
                        }
                    },
                );
            });
        });
    }

    #[test]
    fn a_caption_is_centred_on_its_picture_less_panel() {
        in_card_width(|ui| {
            let frame =
                egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(230.0, 130.0));
            for caption in [
                "Made Up Maze",
                "Made Up Knight (Europe)",
                "1_The_Extremely_Long_Unbroken_File_Name_Of_A_Game_Nobody_Retitled_(1991)",
            ] {
                let galley = ui.painter().layout_job(caption_job(caption, frame.width()));
                let at = caption_origin(frame, galley.rect);
                let painted = galley.rect.translate(at.to_vec2());
                assert!(
                    (painted.center().x - frame.center().x).abs() < 1.0,
                    "{caption}: text centre {} against panel centre {}",
                    painted.center().x,
                    frame.center().x
                );
                assert!(
                    painted.left() >= frame.left() - 0.5 && painted.right() <= frame.right() + 0.5,
                    "{caption}: {painted:?} outside {frame:?}"
                );
            }
        });
    }

    #[test]
    fn the_exhibit_window_opens_wide_and_tall_in_a_large_window() {
        let (width, height) = exhibit_window_size(egui::vec2(2200.0, 1200.0), false);
        assert!((900.0..=1000.0).contains(&width), "{width}");
        assert!(height >= 800.0, "{height}");
        let (small_w, small_h) = exhibit_window_size(egui::vec2(700.0, 500.0), false);
        assert!(
            small_w <= 700.0 && small_h <= 450.0,
            "{small_w} x {small_h}"
        );
    }

    /// The exhibit window once opened in the top left corner, over the sidebar.
    #[test]
    fn the_exhibit_and_screenshot_windows_open_in_the_middle() {
        let gallery = include_str!("gallery.rs");
        let view = include_str!("../known_discoveries_view.rs");
        // Written in pieces so this test does not match itself.
        let plain = concat!("egui::Window", "::new(");
        assert!(gallery.contains(concat!("centered_window", "(title)")));
        assert!(view.contains(concat!("centered_window", "(\"Screenshot\")")));
        assert!(!gallery.contains(&format!("{plain}title)")));
        assert!(!view.contains(&format!("{plain}\"Screenshot\")")));
    }

    #[test]
    fn a_long_name_without_spaces_stays_inside_the_card() {
        in_card_width(|ui| {
            let name = "1_The_Extremely_Long_Unbroken_File_Name_Of_A_Game_Nobody_Retitled_(1991)(Some_Publisher)(Europe)_disk_1_of_3";
            let (available, max_rect) = (ui.available_width(), ui.max_rect());
            let shown = capped_label(ui, name, kit::BODY, blue::PRIMARY_TEXT, 3);
            assert!(
                shown.rect.width() <= CARD_WIDTH - 20.0 + 1.0,
                "label {:?}; the ui offered width {available} inside {max_rect:?}",
                shown.rect
            );
            // Three rows at most, whatever the length.
            assert!(
                shown.rect.height() <= 3.0 * (kit::BODY * 1.6),
                "{:?}",
                shown.rect
            );
        });
    }

    #[test]
    fn ordinary_words_are_not_broken_in_the_middle() {
        in_card_width(|ui| {
            let plain = capped_label(ui, "Level select", kit::BODY, blue::PRIMARY_TEXT, 3);
            let one_row = plain.rect.height();
            assert!(one_row <= kit::BODY * 1.6, "{one_row}");
        });
    }

    #[test]
    fn a_long_name_on_a_missing_picture_keeps_four_rows_at_most() {
        let context = egui::Context::default();
        let mut rows = 0;
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                let galley = ui.painter().layout_job(caption_job(
                    "A very long exhibit title that goes on and on about a game with a very long name indeed",
                    250.0,
                ));
                rows = galley.rows.len();
            });
        });
        assert!((1..=4).contains(&rows), "{rows}");
    }

    const LIST: &str = r#"{"version":2,"entries":[
      {"id":"m","system":"Sega - Mega Drive - Genesis","game":"B","tier":"lead","kind":"note","title":"Open","section":"Unsolved Mysteries","launch":{"core":"x"}},
      {"id":"l","system":"Sega - Mega Drive - Genesis","game":"A","tier":"verified","kind":"note","title":"Room","section":"Lost Levels","story":"A room nobody reaches in play.","explore":"straight_in"},
      {"id":"p","system":"Sega - Mega Drive - Genesis","game":"C","tier":"verified","kind":"note","title":"Plain"}
    ]}"#;

    #[test]
    fn a_recipe_explore_would_refuse_is_never_offered() {
        let sha1 = "a".repeat(40);
        let list = parse_known_discoveries(
            format!(
                r#"{{"version":2,"entries":[{{"id":"h","system":"Sega - Mega Drive - Genesis","game":"A","tier":"verified","verification":"emulator_verified","kind":"note","title":"Room","section":"Lost Levels","sha1":"{sha1}","launch":{{"core":"genesis_plus_gx_libretro"}}}}]}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(list.search("", 1)[0].playable_gap().is_some());
        assert!(!can_explore(&exhibits(&list)[0]));
    }

    #[test]
    fn only_entries_with_a_room_are_exhibits_and_open_questions_cannot_be_played() {
        let list = parse_known_discoveries(LIST.as_bytes()).unwrap();
        let found = exhibits(&list);
        let ids: Vec<&str> = found.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["l", "m"]);
        assert_eq!(blurb(&found[0]), "A room nobody reaches in play.");
        assert!(!can_explore(&found[1]));
    }

    #[test]
    fn the_vault_lists_every_restoration_under_exactly_one_origin() {
        let list = parse_known_discoveries(
            br#"{"version":2,"entries":[
              {"id":"a","system":"S","game":"A","tier":"verified","title":"x","restoration":{"origin":"original"}},
              {"id":"b","system":"S","game":"B","tier":"verified","title":"x","section":"Lost Levels","restoration":{}},
              {"id":"c","system":"S","game":"C","tier":"verified","title":"x","section":"Lost Levels"}
            ]}"#,
        )
        .unwrap();
        let vault = restorations(&list);
        assert_eq!(vault.len(), 2);
        let mut gallery = Gallery {
            tab: Tab::Vault,
            // A room chosen in the other tab does not hide restorations.
            room: Some("Easter Eggs".into()),
            ..Gallery::default()
        };
        assert_eq!(vault.iter().filter(|e| gallery.keeps(e)).count(), 2);
        let mut total = 0;
        for origin in RestorationOrigin::ALL {
            gallery.origin = Some(origin);
            total += vault.iter().filter(|e| gallery.keeps(e)).count();
        }
        assert_eq!(total, 2);
    }
}
