//! Console families on the Platforms page: PlayStation, Nintendo, Sega and so
//! on. One small data table plus one family-neutral header; the platform cards
//! themselves are the existing ones. A family says only what EmuWiz really does
//! for its members today, and each line links to the page that does it.
use super::routes::{Route, ToolPage};
use crate::ui::{platform_artwork::canonical_platform_for_artwork, theme};
use eframe::egui::{self, Color32, RichText};

/// Something EmuWiz really offers for a family, and the page that offers it.
pub(super) struct Feature {
    pub label: &'static str,
    pub route: fn() -> Route,
}

pub(super) struct Family {
    pub name: &'static str,
    pub blurb: &'static str,
    pub accent: Color32,
    /// Canonical platform ids (`archivefs_core::platform`).
    pub members: &'static [&'static str],
    pub features: &'static [Feature],
}

const MEMORY_CARDS: Feature = Feature {
    label: "Memory cards",
    route: || Route::Tool(ToolPage::MemoryCards),
};

pub(super) const FAMILIES: &[Family] = &[
    Family {
        name: "PlayStation",
        blurb: "Sony's consoles and handhelds, from the first PlayStation to Vita. Discs, PBP and CHD images.",
        accent: Color32::from_rgb(0x4a, 0x7b, 0xe8),
        members: &["PSX", "PS2", "PS3", "PS4", "PSP", "PlayStation Vita"],
        features: &[MEMORY_CARDS],
    },
    Family {
        name: "Nintendo",
        blurb: "Cartridge and disc systems from the NES to Switch, plus the Game Boy and DS handhelds.",
        accent: Color32::from_rgb(0xe0, 0x4a, 0x4a),
        members: &[
            "NES",
            "SNES",
            "N64",
            "GameCube",
            "Wii",
            "WiiU",
            "Switch",
            "Game Boy",
            "Game Boy Color",
            "Game Boy Advance",
            "Nintendo DS",
            "Nintendo 3DS",
            "Virtual Boy",
            "Pokemon Mini",
        ],
        features: &[],
    },
    Family {
        name: "Sega",
        blurb: "Master System to Dreamcast, with the Game Gear, Mega CD and 32X add-ons.",
        accent: Color32::from_rgb(0x3f, 0xa0, 0xe8),
        members: &[
            "MasterSystem",
            "MegaDrive",
            "Sega CD",
            "Sega 32X",
            "Saturn",
            "Dreamcast",
            "GameGear",
            "Sega Pico",
        ],
        features: &[MEMORY_CARDS],
    },
    Family {
        name: "Xbox",
        blurb: "Microsoft's Xbox and Xbox 360 discs.",
        accent: Color32::from_rgb(0x4c, 0xc2, 0x4c),
        members: &["Xbox", "Xbox360"],
        features: &[],
    },
    Family {
        name: "Atari",
        blurb: "From the 2600 to the Jaguar, Lynx and the 8-bit and ST computers.",
        accent: Color32::from_rgb(0xd8, 0x8a, 0x30),
        members: &[
            "Atari2600",
            "Atari5200",
            "Atari7800",
            "Atari Jaguar",
            "Atari Lynx",
            "Atari 8-bit",
            "AtariST",
        ],
        features: &[],
    },
    Family {
        name: "Commodore",
        blurb: "The VIC-20, 64, 128 and Amiga line, including CDTV and CD32.",
        accent: Color32::from_rgb(0xa8, 0x8c, 0xf0),
        members: &[
            "VIC-20",
            "Commodore 16",
            "Commodore Plus-4",
            "Commodore 64",
            "Commodore 128",
            "Amiga",
            "AmigaCD32",
            "Commodore CDTV",
        ],
        features: &[],
    },
    Family {
        name: "NEC",
        blurb: "PC Engine and TurboGrafx-16, their CD drives, the PC-FX and the PC-88 and PC-98 computers.",
        accent: Color32::from_rgb(0xe8, 0xb0, 0x3f),
        members: &[
            "PC Engine",
            "TurboGrafx-16",
            "PC Engine CD",
            "PC-FX",
            "NEC PC-8801",
            "NEC PC-9801",
            "PC-98",
        ],
        features: &[],
    },
    Family {
        name: "SNK",
        blurb: "Neo Geo cartridges and CD, and the Neo Geo Pocket handhelds.",
        accent: Color32::from_rgb(0xe4, 0x5c, 0xd0),
        members: &[
            "NeoGeo",
            "NeoGeo64",
            "Neo Geo CD",
            "Neo Geo Pocket",
            "Neo Geo Pocket Color",
        ],
        features: &[],
    },
    Family {
        name: "Acorn",
        blurb: "BBC Micro, Electron and Archimedes.",
        accent: Color32::from_rgb(0x6c, 0xc8, 0xb0),
        members: &["BBC Micro", "Acorn Electron", "Acorn Archimedes"],
        features: &[],
    },
    Family {
        name: "Arcade",
        blurb: "Arcade boards, played through MAME.",
        accent: Color32::from_rgb(0xf0, 0x6a, 0x3f),
        members: &["Arcade"],
        features: &[],
    },
    Family {
        name: "Home computers",
        blurb: "Micros from the 1980s and 90s: Spectrum, Amstrad, MSX, Apple, Sharp, Thomson and more.",
        accent: Color32::from_rgb(0x9c, 0xc8, 0x4c),
        members: &[
            "ZX Spectrum",
            "Amstrad CPC",
            "AmstradGX4000",
            "MSX",
            "MSX2",
            "MSX turbo R",
            "Apple II",
            "Macintosh",
            "Sharp X68000",
            "Thomson MO",
            "Thomson TO",
            "Oric",
            "Enterprise",
            "Dragon / Tandy CoCo",
            "FM Towns",
        ],
        features: &[],
    },
    Family {
        name: "PC",
        blurb: "DOS, Windows PC and ScummVM games.",
        accent: Color32::from_rgb(0x8a, 0xa0, 0xb8),
        members: &["DOS", "PC", "ScummVM"],
        features: &[],
    },
    Family {
        name: "Other consoles",
        blurb: "Philips, Coleco, Mattel, GCE, 3DO, Casio and other consoles.",
        accent: Color32::from_rgb(0xb0, 0xb0, 0xc8),
        members: &[
            "Philips CD-i",
            "Videopac",
            "VC 4000",
            "Sega Beena",
            "ColecoVision",
            "Intellivision",
            "Vectrex",
            "3DO",
            "CasioLoopy",
        ],
        features: &[],
    },
    Family {
        name: "Other handhelds",
        blurb: "WonderSwan, Watara Supervision, N-Gage and phone and organiser games.",
        accent: Color32::from_rgb(0x60, 0xc0, 0xd0),
        members: &[
            "WonderSwan",
            "WonderSwan Color",
            "Watara Supervision",
            "NGage",
            "J2ME",
            "Palm OS",
        ],
        features: &[],
    },
];

/// The family a platform name (display name, id or alias) belongs to.
pub(super) fn family_of(platform: &str) -> Option<&'static Family> {
    let id = canonical_platform_for_artwork(platform)?.id;
    FAMILIES.iter().find(|family| family.members.contains(&id))
}

fn selected_id() -> egui::Id {
    egui::Id::new("platforms_family_filter")
}

/// The family chosen on the Platforms page, if any.
pub(super) fn selected(ui: &egui::Ui) -> Option<&'static Family> {
    let name: Option<String> = ui.data(|data| data.get_temp(selected_id()));
    FAMILIES
        .iter()
        .find(|family| Some(family.name) == name.as_deref())
}

/// Family chips plus, for a chosen family, its header. `present` are the
/// platform names in the library. Returns a page to open, if a link was used.
pub(super) fn bar(ui: &mut egui::Ui, present: &[&str]) -> Option<Route> {
    let counts: Vec<usize> = FAMILIES
        .iter()
        .map(|family| {
            present
                .iter()
                .filter(|platform| family_of(platform).is_some_and(|f| std::ptr::eq(f, family)))
                .count()
        })
        .collect();
    if counts.iter().all(|count| *count == 0) {
        return None;
    }
    let chosen = selected(ui);
    let mut next = chosen.map(|family| family.name.to_owned());
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(chosen.is_none(), "All systems")
            .clicked()
        {
            next = None;
        }
        for (family, count) in FAMILIES.iter().zip(&counts) {
            if *count == 0 {
                continue;
            }
            let text = RichText::new(format!("{} ({count})", family.name)).color(family.accent);
            if ui
                .selectable_label(chosen.is_some_and(|c| std::ptr::eq(c, family)), text)
                .clicked()
            {
                next = Some(family.name.to_owned());
            }
        }
    });
    ui.data_mut(|data| {
        if let Some(name) = &next {
            data.insert_temp(selected_id(), name.clone());
        } else {
            data.remove::<String>(selected_id());
        }
    });
    let family = FAMILIES.iter().find(|f| Some(f.name) == next.as_deref())?;
    let mut open = None;
    egui::Frame::new()
        .fill(theme::card_fill(ui))
        .stroke(egui::Stroke::new(1.5_f32, family.accent))
        .corner_radius(10)
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!("{} family", family.name))
                    .strong()
                    .size(theme::SECTION_TITLE_SIZE)
                    .color(family.accent),
            );
            ui.label(family.blurb);
            if !family.features.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("EmuWiz can also:").color(theme::muted(ui)));
                    for feature in family.features {
                        if ui.button(feature.label).clicked() {
                            open = Some((feature.route)());
                        }
                    }
                });
            }
        });
    ui.add_space(theme::SPACE_SM);
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_member_is_a_real_platform_in_exactly_one_family() {
        let mut seen = std::collections::HashSet::new();
        for family in FAMILIES {
            for id in family.members {
                assert!(
                    archivefs_core::platform::platform_by_id(id).is_some(),
                    "{id} is not a platform id"
                );
                assert!(seen.insert(*id), "{id} is in two families");
            }
        }
    }

    #[test]
    fn names_and_aliases_find_their_family() {
        assert_eq!(family_of("Sony PlayStation 2").unwrap().name, "PlayStation");
        assert_eq!(family_of("PSP").unwrap().name, "PlayStation");
        assert_eq!(family_of("Dreamcast").unwrap().name, "Sega");
        assert_eq!(family_of("Arcade").unwrap().name, "Arcade");
        assert!(family_of("not a system").is_none());
    }
}
