//! Research Centre coverage: every system EmuWiz knows about, under the best thing it can do
//! for that system today. A system is never left out because one automatic backend is missing.

use std::collections::BTreeMap;

/// How a system can be researched, best first.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Coverage {
    /// An AI model can investigate the game's own code with emulator tools.
    pub automated: Vec<String>,
    /// Others already documented discoveries for it: `(system, how many)`, open in the Museum.
    pub documented: Vec<(String, usize)>,
    /// Nothing documented yet and no automatic tools: research it by hand with the Cheat Finder.
    pub manual: Vec<String>,
}

/// Lower-case letters and digits only, with the common short names spelled out, so
/// "SNES" and "Nintendo - Super Nintendo Entertainment System" compare equal.
fn key(name: &str) -> String {
    let flat: String = name
        .to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    match flat.as_str() {
        "snes" | "sfc" | "superfamicom" => "supernintendoentertainmentsystem".into(),
        "nes" | "famicom" => "nintendoentertainmentsystem".into(),
        "psx" | "ps1" | "playstation1" => "playstation".into(),
        "n64" => "nintendo64".into(),
        "megadrive" | "genesis" => "megadrivegenesis".into(),
        "mastersystem" | "sms" => "mastersystem".into(),
        "gba" => "gameboyadvance".into(),
        "gbc" => "gameboycolor".into(),
        "gb" => "gameboy".into(),
        "ps2" => "playstation2".into(),
        "ps3" => "playstation3".into(),
        "psp" => "playstationportable".into(),
        "vita" | "psvita" => "playstationvita".into(),
        "3ds" => "nintendo3ds".into(),
        "nds" | "ds" => "nintendods".into(),
        "32x" => "sega32x".into(),
        "gcn" | "gc" => "nintendogamecube".into(),
        "pcengine" | "turbografx16" => "pcengine".into(),
        _ => flat,
    }
}

/// The system's own name without the maker in front: "Sega - Mega Drive - Genesis" is "Mega Drive - Genesis".
fn short_of(system: &str) -> String {
    system
        .split_once(" - ")
        .map_or(system, |(_, rest)| rest)
        .to_string()
}

/// `known` is every system named in the discoveries list, with its entry count;
/// `library` the platforms of the player's own games; `automated` the systems an AI model
/// can investigate right now.
pub(super) fn coverage(
    known: &BTreeMap<String, usize>,
    library: &[String],
    automated: &[String],
) -> Coverage {
    let auto_keys: Vec<String> = automated.iter().map(|s| key(s)).collect();
    let is_auto = |name: &str| {
        let k = key(&short_of(name));
        auto_keys.iter().any(|a| a == &k)
    };
    let mut out = Coverage::default();
    let mut shown: Vec<String> = Vec::new();
    // Two names are the same system when one is the other's start ("PC Engine" and
    // "PC Engine - TurboGrafx 16"); long enough that "NES" can never match "SNES".
    let same = |a: &str, b: &str| {
        a == b || (a.len().min(b.len()) >= 4 && (a.starts_with(b) || b.starts_with(a)))
    };
    for (system, count) in known {
        // Entries that name no real system ("all", a tool's info line) are not systems.
        let name = system.trim();
        if name.is_empty() || name.starts_with('[') || name.eq_ignore_ascii_case("all") {
            continue;
        }
        let short = short_of(system);
        if is_auto(system) {
            out.automated.push(short.clone());
        } else {
            out.documented.push((short.clone(), *count));
        }
        shown.push(key(&short));
    }
    for name in automated {
        if !out.automated.iter().any(|a| key(a) == key(name)) && !shown.contains(&key(name)) {
            out.automated.push(name.clone());
        }
    }
    let mut seen: Vec<String> = Vec::new();
    for platform in library {
        let k = key(platform);
        if k.is_empty() || k.starts_with("unknown") || seen.contains(&k) {
            continue;
        }
        seen.push(k.clone());
        let covered = shown.iter().any(|s| same(s, &k)) || auto_keys.iter().any(|a| same(a, &k));
        if !covered {
            out.manual.push(platform.clone());
        }
    }
    out.documented
        .sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out.automated.sort();
    out.automated.dedup();
    out.manual.sort();
    out
}

use eframe::egui;

use super::App;
use super::routes::{Route, ToolPage};
use crate::ui::page_kit as kit;

impl App {
    /// Every system, under the best way EmuWiz can help with it: automated investigation, documented
    /// discoveries (the Museum), or research by hand. Nothing is left out for lack of one backend.
    pub(super) fn research_coverage_panel(&mut self, ui: &mut egui::Ui) {
        self.cheats_centre.known.ensure_loaded(ui.ctx());
        let known = self
            .cheats_centre
            .known
            .list()
            .map(|list| list.systems().into_iter().collect::<BTreeMap<_, _>>())
            .unwrap_or_default();
        let library: Vec<String> = self
            .library
            .games
            .iter()
            .map(|g| g.platform.clone())
            .collect();
        let automated: Vec<String> = self
            .rosetta
            .systems
            .iter()
            .filter(|(id, ok, _)| *ok && self.rosetta.system_ready(id))
            .map(|(id, _, _)| id.clone())
            .collect();
        let c = coverage(&known, &library, &automated);
        kit::section_title(ui, "What EmuWiz can do for every system");
        let line = |ui: &mut egui::Ui, text: String| {
            ui.label(egui::RichText::new(text).size(kit::SMALL));
        };
        kit::card_frame(ui, |ui| {
            ui.label(
                egui::RichText::new("Automated investigation")
                    .size(kit::H3)
                    .strong(),
            );
            line(ui, "An AI model you run yourself studies the game and tests ideas in a disposable emulator.".into());
            if c.automated.is_empty() {
                line(ui, "No system is ready for this yet.".into());
            } else {
                line(ui, c.automated.join(" · "));
            }
        });
        ui.add_space(6.0);
        kit::card_frame(ui, |ui| {
            ui.label(
                egui::RichText::new("Documented discoveries")
                    .size(kit::H3)
                    .strong(),
            );
            line(ui, "Hidden menus, codes and secrets already found for these systems. Choose the mode \"Previously documented discoveries\" above, or browse them in the Museum.".into());
            let all: Vec<String> = c
                .documented
                .iter()
                .map(|(s, n)| format!("{s} ({n})"))
                .collect();
            if all.is_empty() {
                line(ui, "The discoveries list has not loaded yet.".into());
            } else {
                line(ui, all.join(" · "));
            }
            if kit::secondary_button(ui, "Open the ROSETTA Museum").clicked() {
                self.go(Route::Tool(ToolPage::RosettaMuseum));
            }
        });
        if !c.manual.is_empty() {
            ui.add_space(6.0);
            kit::card_frame(ui, |ui| {
                ui.label(
                    egui::RichText::new("Assisted or manual research")
                        .size(kit::H3)
                        .strong(),
                );
                line(ui, "Nothing documented yet and no automatic tools for these. Search memory by hand with the Cheat Finder, or ask Mr Wizzy for ideas.".into());
                line(ui, c.manual.join(" · "));
            });
        }
        ui.add_space(kit::GAP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_appears_once_under_its_best_kind() {
        let mut known = BTreeMap::new();
        known.insert("Sega - Mega Drive - Genesis".to_string(), 900);
        known.insert(
            "Nintendo - Super Nintendo Entertainment System".to_string(),
            700,
        );
        known.insert("Nintendo - Nintendo 64".to_string(), 500);
        known.insert("Sinclair - ZX Spectrum".to_string(), 3000);
        let library = ["MegaDrive", "SNES", "N64", "Atari2600", "ZX Spectrum"]
            .map(String::from)
            .to_vec();
        let c = coverage(&known, &library, &["megadrive".into(), "snes".into()]);
        assert_eq!(
            c.automated,
            vec![
                "Mega Drive - Genesis",
                "Super Nintendo Entertainment System"
            ]
        );
        assert_eq!(c.documented[0], ("ZX Spectrum".to_string(), 3000));
        assert!(
            c.documented
                .iter()
                .any(|(s, n)| s == "Nintendo 64" && *n == 500)
        );
        assert!(
            !c.documented.iter().any(|(s, _)| s.contains("Mega Drive")),
            "best kind only"
        );
        assert_eq!(
            c.manual,
            vec!["Atari2600"],
            "a system with nothing documented is still listed"
        );
    }

    #[test]
    fn a_system_with_only_an_automatic_backend_is_still_listed() {
        let c = coverage(&BTreeMap::new(), &[], &["amiga".to_string()]);
        assert_eq!(c.automated, vec!["amiga"]);
    }
}
