//! The Museum's rooms: the entries the list marks as exhibits, shown as cards
//! with their own screenshot. A Play or Explore button is offered only for a
//! game in the library that the discovery was verified on.
use std::collections::HashMap;
use std::sync::Arc;

use archivefs_core::patch_manager::{KnownDiscoveries, KnownDiscovery, KnownTier, MuseumKind};
use eframe::egui;

use super::{Game, KnownView, Load, RowEnv, row};
use crate::gui_v2::museum_library::known_game;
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

#[derive(Default)]
pub(super) struct Gallery {
    everything: bool,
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

fn exhibits(list: &KnownDiscoveries) -> Vec<KnownDiscovery> {
    let mut found: Vec<KnownDiscovery> = list
        .search("", usize::MAX)
        .into_iter()
        .filter(|entry| !entry.section.is_empty())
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
        // The same check Explore itself makes: never offer what it would refuse.
        && entry.playable_gap().is_none()
}

/// The library game each playable exhibit was verified on: its exact file, or
/// for a PlayStation disc (rarely hashed) its name; Explore hashes it first.
fn owned_games(
    list: &KnownDiscoveries,
    exhibits: &[KnownDiscovery],
    games: &[Game],
) -> HashMap<String, usize> {
    let wanted: HashMap<&str, &KnownDiscovery> = exhibits
        .iter()
        .filter(|entry| can_explore(entry))
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut exact = HashMap::new();
    let mut by_name = HashMap::new();
    for (index, game) in games.iter().enumerate() {
        let known = known_game(game);
        for found in list.for_game(&known) {
            let Some(entry) = wanted.get(found.entry.id.as_str()) else {
                continue;
            };
            let disc = entry
                .launch
                .as_ref()
                .is_some_and(|l| l.core == "pcsx_rearmed_libretro");
            let other = found.gap.as_ref().is_some_and(|gap| gap.other_version());
            if found.verified() {
                exact.entry(entry.id.clone()).or_insert(index);
            } else if disc && known.sha1s.is_empty() && !other {
                by_name.entry(entry.id.clone()).or_insert(index);
            }
        }
    }
    for (id, index) in by_name {
        exact.entry(id).or_insert(index);
    }
    exact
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
        if exhibits.is_empty() {
            return false;
        }
        ui.add_space(kit::GAP);
        ui.horizontal_wrapped(|ui| {
            let rooms = format!("Exhibit rooms ({})", exhibits.len());
            let all = format!("All entries ({})", list.len());
            for (everything, label) in [(false, rooms), (true, all)] {
                let text = egui::RichText::new(label).size(kit::BODY).strong();
                if ui
                    .selectable_label(self.gallery.everything == everything, text)
                    .clicked()
                {
                    self.gallery.everything = everything;
                }
            }
        });
        if self.gallery.everything {
            return false;
        }
        // Rooms come from each entry's own section, so a refreshed list shows
        // new exhibits, rooms and systems without a rebuild.
        self.refresh_controls(ui);
        self.rooms(ui, &exhibits, games);
        true
    }

    fn rooms(&mut self, ui: &mut egui::Ui, exhibits: &[KnownDiscovery], games: &[Game]) {
        let library = (games.as_ptr() as usize, games.len());
        if self.gallery.owned_for != Some(library) {
            self.gallery.owned = match self.list() {
                Some(list) => owned_games(list, exhibits, games),
                None => HashMap::new(),
            };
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
        let before = (self.gallery.room.clone(), self.gallery.system.clone());
        ui.horizontal_wrapped(|ui| {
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
        if before != (self.gallery.room.clone(), self.gallery.system.clone()) {
            self.gallery.shown = 0;
        }
        let chosen: Vec<&KnownDiscovery> = exhibits
            .iter()
            .filter(|e| self.gallery.room.as_ref().is_none_or(|r| *r == e.section))
            .filter(|e| self.gallery.system.as_ref().is_none_or(|s| *s == e.system))
            .collect();
        let shown = self.gallery.shown.max(PAGE).min(chosen.len());
        ui.add_space(kit::GAP);
        if chosen.is_empty() {
            ui.label(egui::RichText::new("No exhibit for that system here.").size(kit::BODY));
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
        let size = egui::vec2(ui.available_width(), PICTURE_HEIGHT);
        let (frame, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_filled(frame, 8, egui::Color32::BLACK);
        let picture = entry.evidence_files().first().and_then(|name| {
            self.thumbs
                .texture(ui.ctx(), self.list_folder.as_deref(), &entry.id, name)
        });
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
        // The same answer the list view gives for this copy.
        let found = game.zip(self.list()).and_then(|(game, list)| {
            list.for_game(&known_game(game))
                .into_iter()
                .find(|found| found.entry.id == entry.id)
                .map(|found| (found.fit(), found.gap))
        });
        let fit = found.as_ref().map(|(fit, _)| *fit);
        let gap = found.and_then(|(_, gap)| gap);
        let mut open = true;
        let mut want = None;
        let screen = ctx.screen_rect().size();
        egui::Window::new("Exhibit")
            .open(&mut open)
            .collapsible(false)
            .default_width((screen.x * 0.6).min(760.0))
            .max_height(screen.y * 0.8)
            .vscroll(true)
            .show(ctx, |ui| {
                let mut env = RowEnv {
                    thumbs: &mut self.thumbs,
                    folder: self.list_folder.as_deref(),
                    explore: &mut self.explore,
                    want: &mut want,
                };
                row(ui, entry, fit, gap.as_ref(), &mut env);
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
    fn play_is_offered_only_for_the_exact_file_it_was_verified_on() {
        use crate::gui_v2::library::Library;
        use crate::gui_v2::tests::archive;

        let sha1 = "a".repeat(40);
        let list = parse_known_discoveries(
            format!(
                r#"{{"version":2,"entries":[{{"id":"l","system":"Sega - Mega Drive - Genesis","game":"A","tier":"verified","kind":"note","title":"Room","section":"Lost Levels","sha1":"{sha1}","launch":{{"core":"genesis_plus_gx_libretro","rom_sha1":"{sha1}"}}}}]}}"#
            )
            .as_bytes(),
        )
        .unwrap();
        let found = exhibits(&list);
        let mut library = Library::new(vec![archive(1, "A", Some("MegaDrive"))]);
        assert!(
            owned_games(&list, &found, &library.games).is_empty(),
            "a name is not enough"
        );
        library.games[0].saved_hashes = Some(
            archivefs_core::dat::library_identity_summary::LibraryItemHashes {
                sha1: Some(sha1),
                ..Default::default()
            },
        );
        assert_eq!(
            owned_games(&list, &found, &library.games).get("l"),
            Some(&0)
        );
    }
}
