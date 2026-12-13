//! The Museum's rooms: the entries the list marks as exhibits, shown as cards
//! with their own screenshot. A Play or Explore button is offered only for a
//! game in the library that the discovery was verified on.
use std::collections::HashMap;
use std::sync::Arc;

use archivefs_core::patch_manager::{
    KnownDiscoveries, KnownDiscovery, KnownFit, KnownTier, MuseumKind, RestorationOrigin,
};
use eframe::egui;

use super::{Game, KnownView, Load, RowEnv, Thumbs, game_sha1, row};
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

#[derive(Default)]
pub(super) struct Gallery {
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
    /// Exhibit id to library game, for the library it was worked out from.
    owned: HashMap<String, usize>,
    owned_for: Option<(usize, usize)>,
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

/// Only a verified discovery with a recipe, outside the open questions.
fn can_explore(entry: &KnownDiscovery) -> bool {
    entry.section != MYSTERIES
        && entry.launch.is_some()
        && entry.compat_limit().is_none()
        && entry.restoration_blocked().is_none()
        && entry.tier() == Some(KnownTier::Verified)
}

/// The library game each playable exhibit was verified on: its exact file, or
/// for a PlayStation disc (rarely hashed) its name; Explore hashes it first.
fn owned_games(exhibits: &[KnownDiscovery], games: &[Game]) -> HashMap<String, usize> {
    let hashes: Vec<Option<String>> = games.iter().map(game_sha1).collect();
    exhibits
        .iter()
        .filter(|entry| can_explore(entry))
        .filter_map(|entry| {
            let disc = entry
                .launch
                .as_ref()
                .is_some_and(|l| l.core == "pcsx_rearmed_libretro");
            let exact = hashes
                .iter()
                .position(|sha1| sha1.is_some() && entry.fit(sha1.as_deref()) == KnownFit::Exact);
            let index = exact.or_else(|| {
                (0..games.len()).find(|&i| {
                    disc && hashes[i].is_none()
                        && entry.is_named_by(&games[i].platform, &games[i].title)
                })
            })?;
            Some((entry.id.clone(), index))
        })
        .collect()
}

impl Gallery {
    fn filters(&self) -> (Option<String>, Option<String>, Option<RestorationOrigin>) {
        (self.room.clone(), self.system.clone(), self.origin)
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
pub(super) fn picture(
    ui: &mut egui::Ui,
    thumbs: &mut Thumbs,
    folder: Option<&std::path::Path>,
    id: &str,
    name: Option<&str>,
    height: f32,
) {
    let size = egui::vec2(ui.available_width(), height);
    let (frame, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(frame, 8, egui::Color32::BLACK);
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
        None => {
            ui.painter().text(
                frame.center(),
                egui::Align2::CENTER_CENTER,
                "No screenshot",
                egui::FontId::proportional(kit::SMALL),
                blue::SECONDARY_TEXT,
            );
        }
    }
}

impl KnownView {
    /// Draws the Museum's rooms. False when the whole list should be drawn
    /// instead: it is not loaded, has no exhibits, or was asked for.
    pub(super) fn show_gallery(&mut self, ui: &mut egui::Ui, games: &[Game]) -> bool {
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
        let counts = list.kind_counts();
        let tiles: Vec<(MuseumKind, usize)> = MuseumKind::ALL.into_iter().zip(counts).collect();
        let columns = kit::columns_for(ui.available_width(), 180.0).min(4);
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
                    // Worked out for the other tab's entries.
                    self.gallery.owned_for = None;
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
            self.rooms(ui, &vault, games);
        } else {
            self.rooms(ui, &exhibits, games);
        }
        true
    }

    fn rooms(&mut self, ui: &mut egui::Ui, exhibits: &[KnownDiscovery], games: &[Game]) {
        let library = (games.as_ptr() as usize, games.len());
        if self.gallery.owned_for != Some(library) {
            self.gallery.owned = owned_games(exhibits, games);
            self.gallery.owned_for = Some(library);
        }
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
            .selected_text(self.gallery.system.as_deref().unwrap_or("All systems"))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.gallery.system, None, "All systems");
                for name in &systems {
                    ui.selectable_value(&mut self.gallery.system, Some((*name).to_string()), *name);
                }
            });
        if before != self.gallery.filters() {
            self.gallery.shown = 0;
        }
        let chosen: Vec<&KnownDiscovery> = exhibits
            .iter()
            .filter(|e| self.gallery.keeps(e))
            .filter(|e| self.gallery.system.as_ref().is_none_or(|s| *s == e.system))
            .collect();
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
        kit::card_grid(ui, "museum_cards", CARD_WIDTH, shown, |ui, index| {
            let entry = chosen[index];
            self.card(ui, entry, &mut play);
        });
        if shown < chosen.len()
            && kit::secondary_button(ui, &format!("Show more ({} left)", chosen.len() - shown))
                .clicked()
        {
            self.gallery.shown = shown + PAGE;
        }
        if let Some(entry) = play {
            self.play(ui.ctx(), &entry, games);
        }
        self.open_card(ui.ctx(), exhibits, games);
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

    fn play(&mut self, ctx: &egui::Context, entry: &KnownDiscovery, games: &[Game]) {
        let Some(game) = self
            .gallery
            .owned
            .get(&entry.id)
            .and_then(|&i| games.get(i))
        else {
            return;
        };
        let rom = game.archive.absolute_path.clone();
        self.explore
            .start(ctx, entry, rom, self.list_folder.clone());
        // The full card says what the session is doing.
        self.gallery.open = Some(entry.id.clone());
    }

    fn card(
        &mut self,
        ui: &mut egui::Ui,
        entry: &KnownDiscovery,
        play: &mut Option<KnownDiscovery>,
    ) {
        let folder = self.list_folder.as_deref();
        let first = entry.evidence_files().first().copied();
        picture(
            ui,
            &mut self.thumbs,
            folder,
            &entry.id,
            first,
            PICTURE_HEIGHT,
        );
        if let Some(it) = &entry.restoration {
            super::restoration::origin_chip(ui, it);
        }
        kit::status_chip(
            ui,
            entry.tier().unwrap_or(KnownTier::KnownUntested).label(),
            if entry.tier() == Some(KnownTier::Verified) {
                Chip::Good
            } else {
                Chip::Attention
            },
        );
        ui.label(
            egui::RichText::new(&entry.title)
                .size(kit::BODY)
                .strong()
                .color(blue::PRIMARY_TEXT),
        );
        ui.label(
            egui::RichText::new(format!("{} · {}", entry.game, entry.system))
                .size(kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
        ui.label(egui::RichText::new(blurb(entry)).size(kit::SMALL));
        ui.horizontal_wrapped(|ui| {
            if self.gallery.owned.contains_key(&entry.id) {
                let label = if entry.explore == "play" {
                    "Play"
                } else {
                    "Explore"
                };
                if ui
                    .add_enabled_ui(!self.explore.busy(), |ui| kit::primary_button(ui, label))
                    .inner
                    .clicked()
                {
                    *play = Some(entry.clone());
                }
            }
            if kit::secondary_button(ui, "Details").clicked() {
                self.gallery.open = Some(entry.id.clone());
            }
        });
    }

    /// The exhibit's full card, with everything the list view shows.
    fn open_card(&mut self, ctx: &egui::Context, exhibits: &[KnownDiscovery], games: &[Game]) {
        let Some(id) = self.gallery.open.clone() else {
            return;
        };
        let Some(entry) = exhibits.iter().find(|e| e.id == id) else {
            self.gallery.open = None;
            return;
        };
        let game = self.gallery.owned.get(&id).and_then(|&i| games.get(i));
        let fit = game.map(|game| entry.fit(game_sha1(game).as_deref()));
        let mut open = true;
        let mut want = None;
        let screen = ctx.screen_rect().size();
        egui::Window::new(if entry.restoration.is_some() {
            "Restoration"
        } else {
            "Exhibit"
        })
        .open(&mut open)
        .collapsible(false)
        .default_width(if entry.restoration.is_some() {
            (screen.x * 0.8).min(1100.0)
        } else {
            (screen.x * 0.6).min(760.0)
        })
        .max_height(screen.y * 0.8)
        .vscroll(true)
        .show(ctx, |ui| {
            let mut env = RowEnv {
                thumbs: &mut self.thumbs,
                folder: self.list_folder.as_deref(),
                explore: &mut self.explore,
                want: &mut want,
            };
            match &entry.restoration {
                Some(it) => super::restoration::page(ui, entry, it, fit, &mut env),
                None => row(ui, entry, fit, None, &mut env),
            }
        });
        if want.is_some() {
            self.play(ctx, entry, games);
        }
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.gallery.open = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::patch_manager::parse_known_discoveries;

    const LIST: &str = r#"{"version":2,"entries":[
      {"id":"m","system":"Sega - Mega Drive - Genesis","game":"B","tier":"lead","kind":"note","title":"Open","section":"Unsolved Mysteries","launch":{"core":"x"}},
      {"id":"l","system":"Sega - Mega Drive - Genesis","game":"A","tier":"verified","kind":"note","title":"Room","section":"Lost Levels","story":"A room nobody reaches in play.","explore":"straight_in"},
      {"id":"p","system":"Sega - Mega Drive - Genesis","game":"C","tier":"verified","kind":"note","title":"Plain"}
    ]}"#;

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

    #[test]
    fn play_is_offered_only_for_the_exact_file_it_was_verified_on() {
        use crate::gui_v2::library::Library;
        use crate::gui_v2::tests::archive;

        let sha1 = "a".repeat(40);
        let list = parse_known_discoveries(
            format!(
                r#"{{"version":2,"entries":[{{"id":"l","system":"Sega - Mega Drive - Genesis","game":"A","tier":"verified","kind":"note","title":"Room","section":"Lost Levels","sha1":"{sha1}","launch":{{"core":"genesis_plus_gx_libretro"}}}}]}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        let found = exhibits(&list);
        let mut library = Library::new(vec![archive(1, "A", Some("MegaDrive"))]);
        assert!(
            owned_games(&found, &library.games).is_empty(),
            "a name is not enough"
        );
        library.games[0].saved_hashes = Some(
            archivefs_core::dat::library_identity_summary::LibraryItemHashes {
                sha1: Some(sha1),
                ..Default::default()
            },
        );
        assert_eq!(owned_games(&found, &library.games).get("l"), Some(&0));
    }
}
