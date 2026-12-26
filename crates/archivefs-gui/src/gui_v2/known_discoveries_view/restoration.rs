//! What a Restoration Vault entry says about itself: who made it, how it is
//! brought back, what it fits, and what was and was not tested. Shown wherever
//! the entry is shown. Nothing here starts or switches on anything.
use archivefs_core::patch_manager::{
    KnownDiscovery, KnownFit, KnownRestoration, RestorationOrigin, RestorationRoom, TrySaves,
};
use eframe::egui;

use super::gallery::picture;
use super::{RowEnv, explore_section, long_text, wrap_chip};
use crate::ui::neon;
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// Exactly one origin, always in words: colour alone never carries it.
pub(super) fn origin_chip(ui: &mut egui::Ui, restoration: &KnownRestoration) {
    let origin = restoration.origin();
    let colour = match origin {
        RestorationOrigin::Original => neon::GOLD,
        RestorationOrigin::OurChange => blue::CYAN,
        RestorationOrigin::Community => blue::MAGENTA,
        RestorationOrigin::Unknown => blue::SECONDARY_TEXT,
    };
    egui::Frame::new()
        .fill(colour.gamma_multiply(0.15))
        .stroke(egui::Stroke::new(1.0_f32, colour))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            let text = egui::RichText::new(origin.label())
                .size(kit::SMALL)
                .strong()
                .color(colour);
            ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
        });
}

/// A section's name. Size, colour and space set it apart from the facts: the
/// app has no bold typeface to do it with.
fn heading(ui: &mut egui::Ui, title: &str) {
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(title)
            .size(kit::H3)
            .strong()
            .color(blue::CYAN),
    );
}

/// A capability name as words: `cheat_codes` reads "Cheat codes".
fn sentence(name: &str) -> String {
    let words = name.replace('_', " ");
    let mut letters = words.chars();
    letters.next().map_or(String::new(), |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// The first few test results; the rest open on request.
fn tested(ui: &mut egui::Ui, entry: &KnownDiscovery, lines: &[String]) {
    const SHOWN: usize = 3;
    let lines: Vec<String> = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .map(|line| format!("\u{2022} {line}"))
        .collect();
    let (first, rest) = lines.split_at(lines.len().min(SHOWN));
    part(ui, "Tested", first, Some("Not stated."));
    if !rest.is_empty() {
        let more = format!("All test details ({} more)", rest.len());
        egui::CollapsingHeader::new(egui::RichText::new(more).size(kit::BODY))
            .id_salt((&entry.id, "tested"))
            .show(ui, |ui| {
                for line in rest {
                    ui.label(egui::RichText::new(line).size(kit::BODY));
                }
            });
    }
}

fn part(ui: &mut egui::Ui, title: &str, lines: &[String], missing: Option<&str>) {
    let mut lines = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .peekable();
    if lines.peek().is_none() && missing.is_none() {
        return;
    }
    heading(ui, title);
    if lines.peek().is_none() {
        ui.label(egui::RichText::new(missing.unwrap_or_default()).size(kit::BODY));
    }
    for line in lines {
        ui.label(egui::RichText::new(line).size(kit::BODY));
    }
}

/// The facts of a restoration, one under the other, for a list row. Draws
/// nothing for an ordinary discovery.
pub(super) fn facts(ui: &mut egui::Ui, entry: &KnownDiscovery) {
    if let Some(it) = &entry.restoration {
        told(ui, it);
        checked(ui, entry, it);
    }
}

/// What it is and how it came back.
fn told(ui: &mut egui::Ui, it: &KnownRestoration) {
    part(ui, "Where it comes from", &it.origin_note, None);
    let change = &it.change;
    part(ui, "How it was brought back", change, Some("Not recorded."));
    part(ui, "What you will notice", &it.notice, None);
    if it.origin() == RestorationOrigin::Community {
        // Each part is named even when missing, so it is clear what is needed.
        let line = |text: Option<&str>| [text.unwrap_or("Not recorded.").to_string()];
        part(ui, "Made by", &line(it.credit()), None);
        part(ui, "Licence", &line(it.licence()), None);
        match it.link() {
            Some(link) => {
                ui.hyperlink_to(
                    egui::RichText::new("The author's page").size(kit::BODY),
                    link,
                );
            }
            None => part(ui, "The author's page", &line(None), None),
        }
    }
}

/// What it fits, what was and was not tested, and what it does to saves.
fn checked(ui: &mut egui::Ui, entry: &KnownDiscovery, it: &KnownRestoration) {
    let versions: Vec<String> = it
        .versions
        .iter()
        .map(|version| {
            let short: String = version.sha1.chars().take(8).collect();
            format!("{} {} (checksum {short}…)", entry.game, version.revision)
        })
        .collect();
    part(ui, "Fits exactly", &versions, Some("Not stated."));
    let needs: Vec<String> = it.needs.iter().map(|n| sentence(n)).collect();
    part(ui, "The emulator must support", &needs, None);
    // While it cannot be started, this is said with the reason below.
    if entry.launch.is_some() {
        part(
            ui,
            "Why it needs one exact emulator",
            &it.pinned_build,
            None,
        );
    }
    tested(ui, entry, &it.tested);
    part(ui, "Not tested", &it.not_tested, Some("Not stated."));
    let issues = &it.known_issues;
    part(ui, "Known issues", issues, Some("None recorded."));
    let can_start = entry.launch.is_some() && it.blocked().is_none();
    let saves = match it.try_saves() {
        TrySaves::Separate if can_start => {
            "Trying it uses its own save folder. Your saves are left alone."
        }
        TrySaves::Separate => {
            "When it can be tried, it will use its own save folder and leave your saves alone."
        }
        TrySaves::None => "This game has no saves. Nothing of yours is changed.",
        TrySaves::NotStated => "What happens to saves is not recorded.",
    };
    part(ui, "Your saves", &[], Some(saves));
    if !it.may_keep_on() {
        let why = if it.whole_game() {
            "Not offered yet. Only restorations tested in full can be kept on."
        } else {
            "Not offered. This is a quick look, not made for playing the whole game."
        };
        part(ui, "Keep it on for this game", &[], Some(why));
    }
    let reason = it.blocked().or(entry
        .launch
        .is_none()
        .then_some("You can read about this one, but EmuWiz can't start it yet."));
    if let Some(reason) = reason {
        ui.add_space(kit::GAP);
        neon::panel(ui, Some(blue::MAGENTA), |ui| {
            let line = |ui: &mut egui::Ui, words: &str| {
                let text = egui::RichText::new(words).size(kit::BODY);
                ui.label(text.color(blue::PRIMARY_TEXT));
            };
            line(ui, reason);
            if entry.launch.is_none() {
                for why in &it.pinned_build {
                    line(
                        ui,
                        &format!("It will also need a particular emulator. {why}"),
                    );
                }
            }
        });
    }
}

/// One restoration's own page: the picture and its story beside the facts,
/// with Try it under them. Narrow windows put one under the other.
pub(super) fn page(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    it: &KnownRestoration,
    fit: Option<KnownFit>,
    env: &mut RowEnv<'_>,
) {
    if ui.available_width() >= 640.0 {
        ui.columns(2, |sides| {
            // Columns stretch words to fill the line; keep the text ragged.
            let plain = egui::Layout::top_down(egui::Align::Min);
            sides[0].with_layout(plain, |ui| story_side(ui, entry, it, fit, env));
            sides[1].with_layout(plain, |ui| facts_side(ui, entry, it, fit, env));
        });
    } else {
        story_side(ui, entry, it, fit, env);
        facts_side(ui, entry, it, fit, env);
    }
    rooms(ui, entry, it, env);
}

/// The rooms whose title or note contains the words typed.
fn matching<'a>(all: &'a [RestorationRoom], words: &str) -> Vec<&'a RestorationRoom> {
    let words = words.trim().to_lowercase();
    all.iter()
        .filter(|room| {
            words.is_empty()
                || room.title.to_lowercase().contains(&words)
                || room.note.to_lowercase().contains(&words)
        })
        .collect()
}

/// The way in, when every room has the same one: said once, not on each card.
fn shared_way(rooms: &[RestorationRoom]) -> Option<&str> {
    let first = rooms.first()?.how.trim();
    (rooms.len() > 1 && !first.is_empty() && rooms.iter().all(|room| room.how.trim() == first))
        .then_some(first)
}

/// The catalogue of places in one restoration, each with its own picture.
/// Looking only: starting one belongs to the shared Explore.
fn rooms(ui: &mut egui::Ui, entry: &KnownDiscovery, it: &KnownRestoration, env: &mut RowEnv<'_>) {
    const PAGE: usize = 12;
    if it.rooms.is_empty() {
        return;
    }
    ui.add_space(kit::GAP);
    ui.separator();
    ui.label(
        egui::RichText::new(format!("Rooms ({})", it.rooms.len()))
            .size(kit::H2)
            .strong()
            .color(blue::PRIMARY_TEXT),
    );
    let shared = shared_way(&it.rooms);
    if let Some(way) = shared {
        // No room has a button yet, so this is not a thing to do now.
        let text = format!(
            "These rooms can't be opened from here yet. When they can, you will first need to: \
             {way}"
        );
        ui.label(egui::RichText::new(text).size(kit::BODY));
    }
    // What was typed and how many are shown, for as long as EmuWiz is open.
    let key = egui::Id::new(("restoration_rooms", &entry.id));
    let (mut words, mut shown) = ui
        .data(|data| data.get_temp::<(String, usize)>(key))
        .unwrap_or_default();
    if it.rooms.len() > PAGE {
        let box_ = egui::TextEdit::singleline(&mut words)
            .hint_text("Find a room by name")
            .desired_width(280.0);
        if ui.add(box_).changed() {
            shown = 0;
        }
    }
    let found = matching(&it.rooms, &words);
    if found.is_empty() {
        ui.label(egui::RichText::new("No room with that name.").size(kit::BODY));
    }
    let count = shown.max(PAGE).min(found.len());
    kit::card_grid(ui, ("rooms", &entry.id), 220.0, count, |ui, index| {
        let room = found[index];
        picture(
            ui,
            env.thumbs,
            env.folder,
            &entry.id,
            room.picture(),
            &room.title,
            130.0,
            None,
        );
        ui.label(
            egui::RichText::new(&room.title)
                .size(kit::BODY)
                .strong()
                .color(blue::PRIMARY_TEXT),
        );
        let way = if shared.is_some() { "" } else { &room.how };
        for line in [way, &room.note] {
            if !line.trim().is_empty() {
                ui.label(egui::RichText::new(line).size(kit::SMALL));
            }
        }
    });
    if count < found.len() {
        let more = format!("Show more rooms ({} left)", found.len() - count);
        if kit::secondary_button(ui, &more).clicked() {
            shown = count + PAGE;
        }
    }
    ui.data_mut(|data| data.insert_temp(key, (words, shown)));
}

fn story_side(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    it: &KnownRestoration,
    fit: Option<KnownFit>,
    env: &mut RowEnv<'_>,
) {
    let first = entry.evidence_files().first().copied();
    picture(
        ui,
        env.thumbs,
        env.folder,
        &entry.id,
        first,
        &entry.game,
        240.0,
        None,
    );
    let words = [&entry.unlocks, &entry.story, &entry.text]
        .into_iter()
        .find(|text| !text.trim().is_empty());
    if let Some(words) = words {
        heading(ui, "What it is");
        long_text(ui, &entry.id, "what", "What it is", words, kit::BODY, false);
    }
    told(ui, it);
    // A code for another version, or for uncredited work, is never handed out.
    if fit != Some(KnownFit::Other)
        && it.blocked().is_none()
        && let Some(code) = entry.code()
    {
        part(ui, "The code", &[code.to_string()], None);
        crate::gui_v2::copy_button::copy_button(ui, "Copy code", code);
    }
}

fn facts_side(
    ui: &mut egui::Ui,
    entry: &KnownDiscovery,
    it: &KnownRestoration,
    fit: Option<KnownFit>,
    env: &mut RowEnv<'_>,
) {
    ui.horizontal_wrapped(|ui| {
        origin_chip(ui, it);
        if fit == Some(KnownFit::Exact) {
            wrap_chip(ui, "Your copy fits", Chip::Good);
        }
    });
    ui.label(
        egui::RichText::new(&entry.title)
            .size(kit::H2)
            .strong()
            .color(blue::PRIMARY_TEXT),
    );
    ui.label(
        egui::RichText::new(format!("{} · {}", entry.game, entry.system))
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
    );
    explore_section(ui, entry, fit, env);
    checked(ui, entry, it);
}

#[cfg(test)]
mod tests {
    use super::super::tests::{SHA, drawn, game, says};
    use archivefs_core::patch_manager::{KnownDiscoveries, parse_known_discoveries};
    use std::sync::Arc;

    const SYSTEM: &str = "Nintendo - Super Nintendo Entertainment System";

    fn vault(restoration: serde_json::Value) -> Arc<KnownDiscoveries> {
        let text = serde_json::json!({"version": 2, "entries": [{
            "id": "lost", "system": SYSTEM, "game": "Zed (USA)", "title": "Lost scenes",
            "tier": "verified", "sha1": SHA, "verification": "retroarch_verified",
            "launch": {"core": "snes9x_libretro", "rom_sha1": SHA},
            "restoration": restoration,
        }]});
        Arc::new(parse_known_discoveries(text.to_string().as_bytes()).unwrap())
    }

    fn shown(restoration: serde_json::Value) -> Vec<String> {
        let mut mine = game("Zed (USA)", "SNES");
        mine.verified_content = Some(Box::new(super::super::super::library::VerifiedContent {
            names: Vec::new(),
            sha1: Some(SHA.into()),
            sha256: None,
        }));
        drawn(&vault(restoration), &mine)
    }

    #[test]
    fn the_developers_work_and_our_change_are_told_apart() {
        let texts = shown(serde_json::json!({
            "origin": "original", "change": "One byte stops the game skipping them.",
            "not_tested": ["A full playthrough."], "saves": {"try": "separate"},
        }));
        for words in [
            "Original developer content",
            "How it was brought back",
            "One byte stops the game skipping them.",
            "A full playthrough.",
            "Your saves are left alone",
            "a quick look",
            "Try it",
        ] {
            assert!(says(&texts, words), "{words}: {texts:?}");
        }
        assert!(!says(&texts, "Our own change"), "{texts:?}");
    }

    #[test]
    fn an_entry_without_a_recipe_says_it_cannot_be_started_yet() {
        let text = serde_json::json!({"version": 2, "entries": [{
            "id": "lost", "system": SYSTEM, "game": "Zed (USA)", "title": "Lost scenes",
            "tier": "verified", "restoration": {"origin": "original"},
        }]});
        let list = Arc::new(parse_known_discoveries(text.to_string().as_bytes()).unwrap());
        let texts = drawn(&list, &game("Zed (USA)", "SNES"));
        assert!(says(&texts, "can't start it yet"), "{texts:?}");
        assert!(!texts.iter().any(|text| text == "Try it"), "{texts:?}");
    }

    #[test]
    fn a_long_room_catalogue_is_shown_in_parts_and_never_shows_a_code() {
        let rooms: Vec<serde_json::Value> = (0..81)
            .map(|i| serde_json::json!({"id": format!("r{i}"), "title": format!("Room {i:02}"), "how": "Enter Grass Land.", "code": "4053D32B"}))
            .collect();
        let list = vault(serde_json::json!({"origin": "original", "rooms": rooms}));
        let entry = list.search("", 1)[0].clone();
        let it = entry.restoration.clone().unwrap();
        assert_eq!(super::matching(&it.rooms, " ROOM 8").len(), 1);
        assert_eq!(super::matching(&it.rooms, "").len(), 81);
        let mut texts = Vec::new();
        let context = eframe::egui::Context::default();
        for _ in 0..3 {
            let output = context.run(eframe::egui::RawInput::default(), |context| {
                eframe::egui::CentralPanel::default().show(context, |ui| {
                    ui.set_width(1000.0);
                    let mut env = super::RowEnv {
                        thumbs: &mut Default::default(),
                        folder: None,
                        explore: &mut Default::default(),
                        copies: None,
                        want: &mut None,
                        code: &mut Default::default(),
                        page_game: None,
                    };
                    super::rooms(ui, &entry, &it, &mut env);
                });
            });
            texts = crate::gui_v2::tests::text(&output);
        }
        assert!(says(&texts, "Rooms (81)"), "{texts:?}");
        assert!(says(&texts, "69 left"), "{texts:?}");
        assert!(says(&texts, "can't be opened from here yet"), "{texts:?}");
        let ways = texts.iter().filter(|t| t.contains("Enter Grass Land."));
        assert_eq!(ways.count(), 1, "said once: {texts:?}");
        assert!(!says(&texts, "4053D32B"), "{texts:?}");
    }

    #[test]
    fn what_cannot_be_started_is_not_worded_as_if_it_could() {
        let text = serde_json::json!({"version": 2, "entries": [{
            "id": "lost", "system": SYSTEM, "game": "Zed (USA)", "title": "Lost scenes",
            "tier": "verified", "restoration": {
                "origin": "original", "saves": {"try": "separate"},
                "needs": ["cheat_codes"], "pinned_build": "The core must supply the memory.",
                "tested": ["One.", "Two.", "Three.", "Four."],
            },
        }]});
        let list = Arc::new(parse_known_discoveries(text.to_string().as_bytes()).unwrap());
        let texts = drawn(&list, &game("Zed (USA)", "SNES"));
        for words in [
            "When it can be tried",
            "Cheat codes",
            "The core must supply the memory.",
            "All test details (1 more)",
        ] {
            assert!(says(&texts, words), "{words}: {texts:?}");
        }
        assert!(!says(&texts, "Trying it uses"), "{texts:?}");
        assert!(!says(&texts, "Four."), "folded away: {texts:?}");
    }

    #[test]
    fn what_is_not_recorded_is_said_and_never_filled_in() {
        let texts = shown(serde_json::json!({}));
        for words in [
            "Origin unknown",
            "Not recorded.",
            "Not stated.",
            "What happens to saves is not recorded.",
        ] {
            assert!(says(&texts, words), "{words}: {texts:?}");
        }
    }

    #[test]
    fn uncredited_community_work_is_shown_but_cannot_be_started() {
        let mut it = serde_json::json!({"origin": "community", "credit": "A. Maker"});
        let texts = shown(it.clone());
        assert!(says(&texts, "Community enhancement"), "{texts:?}");
        assert!(says(&texts, "can't be started"), "{texts:?}");
        // Still readable, with what is known and what is missing named.
        for words in ["Lost scenes", "A. Maker", "Licence", "Not recorded."] {
            assert!(says(&texts, words), "{words}: {texts:?}");
        }
        assert!(!texts.iter().any(|text| text == "Try it"), "{texts:?}");
        it["link"] = "https://example.org/p".into();
        it["licence"] = "MIT".into();
        assert!(says(&shown(it), "Try it"));
    }
}
