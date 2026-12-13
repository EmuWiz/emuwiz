//! What a Restoration Vault entry says about itself: who made it, how it is
//! brought back, what it fits, and what was and was not tested. Shown wherever
//! the entry is shown. Nothing here starts or switches on anything.
use archivefs_core::patch_manager::{
    KnownDiscovery, KnownRestoration, RestorationOrigin, TrySaves,
};
use eframe::egui;

use super::wrap_chip;
use crate::ui::page_kit::{self as kit, Chip};
use crate::ui::theme::blue;

/// Exactly one origin, always in words: colour alone never carries it.
pub(super) fn origin_chip(ui: &mut egui::Ui, restoration: &KnownRestoration) {
    let origin = restoration.origin();
    let tone = match origin {
        RestorationOrigin::Original => Chip::Good,
        RestorationOrigin::OurChange | RestorationOrigin::Community => Chip::Neutral,
        RestorationOrigin::Unknown => Chip::Attention,
    };
    wrap_chip(ui, origin.label(), tone);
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
    ui.label(
        egui::RichText::new(title)
            .size(kit::SMALL)
            .strong()
            .color(blue::SECONDARY_TEXT),
    );
    if lines.peek().is_none() {
        ui.label(egui::RichText::new(missing.unwrap_or_default()).size(kit::BODY));
    }
    for line in lines {
        ui.label(egui::RichText::new(line).size(kit::BODY));
    }
}

/// The facts of a restoration. Draws nothing for an ordinary discovery.
pub(super) fn facts(ui: &mut egui::Ui, entry: &KnownDiscovery) {
    let Some(it) = &entry.restoration else {
        return;
    };
    ui.label(
        egui::RichText::new(if it.whole_game() {
            "Made for playing the whole game."
        } else {
            "A quick look, not made for playing the whole game."
        })
        .size(kit::BODY)
        .color(blue::PRIMARY_TEXT),
    );
    part(ui, "Where it comes from", &it.origin_note, None);
    part(
        ui,
        "How it was brought back",
        &it.change,
        Some("Not recorded."),
    );
    part(ui, "What you will notice", &it.notice, None);
    part(ui, "Known issues", &it.known_issues, None);
    part(ui, "Not tested", &it.not_tested, Some("Not stated."));
    let saves = match it.try_saves() {
        TrySaves::Separate => "Trying it uses its own save folder. Your saves are left alone.",
        TrySaves::None => "This game has no saves. Nothing of yours is changed.",
        TrySaves::NotStated => "What happens to saves is not recorded.",
    };
    part(ui, "Your saves", &[], Some(saves));
    egui::CollapsingHeader::new(
        egui::RichText::new("Versions, emulators and tests").size(kit::SMALL),
    )
    .id_salt((&entry.id, "restoration"))
    .show(ui, |ui| {
        let versions: Vec<String> = it
            .versions
            .iter()
            .map(|version| {
                let short: String = version.sha1.chars().take(8).collect();
                format!("{} (checksum {short}…)", version.revision)
                    .trim()
                    .to_string()
            })
            .collect();
        part(
            ui,
            "Fits exactly these versions",
            &versions,
            Some("Not stated."),
        );
        let needs: Vec<String> = it.needs.iter().map(|n| n.replace('_', " ")).collect();
        part(ui, "The emulator must support", &needs, None);
        part(
            ui,
            "Why it needs one exact emulator",
            &it.pinned_build,
            None,
        );
        part(ui, "Tested", &it.tested, Some("Not stated."));
    });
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
    if let Some(reason) = it.blocked() {
        ui.label(
            egui::RichText::new(reason)
                .size(kit::BODY)
                .color(ui.visuals().warn_fg_color),
        );
    } else if entry.launch.is_none() {
        ui.label(
            egui::RichText::new("You can read about this one, but EmuWiz can't start it yet.")
                .size(kit::BODY)
                .color(blue::SECONDARY_TEXT),
        );
    }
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
            "A quick look",
            "Explore this in a disposable session",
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
        assert!(!says(&texts, "Explore this"), "{texts:?}");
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
        assert!(!says(&texts, "Explore this"), "{texts:?}");
        it["link"] = "https://example.org/p".into();
        it["licence"] = "MIT".into();
        assert!(says(&shown(it), "Explore this in a disposable session"));
    }
}
