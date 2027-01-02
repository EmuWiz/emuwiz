use super::*;
use CatalogueRecognition::*;

fn no_intro(name: &str) -> CatalogueRecognition {
    recognise_catalogue(Some(name), Some(DatEcosystem::NoIntro))
}

fn tosec(name: &str) -> CatalogueRecognition {
    recognise_catalogue(Some(name), Some(DatEcosystem::Tosec))
}

fn games(platform: &'static str) -> CatalogueRecognition {
    Games { platform }
}

fn extras(recognition: &CatalogueRecognition, platform: &str) -> String {
    match recognition {
        Extras { platform: p, what } if *p == platform => what.clone(),
        other => panic!("expected {platform} extras, got {other:?}"),
    }
}

#[test]
fn ordinary_no_intro_game_lists_are_recognised() {
    for (name, platform) in [
        ("Nintendo - Game Boy Color", "Game Boy Color"),
        ("Nintendo - Game Boy Advance", "Game Boy Advance"),
        ("Nintendo - Game Boy", "Game Boy"),
        ("Nintendo - Super Nintendo Entertainment System", "SNES"),
        ("Sega - Mega Drive - Genesis", "MegaDrive"),
        ("Sega - Master System - Mark III", "MasterSystem"),
        ("Commodore - Amiga", "Amiga"),
        ("Atari - Atari 2600", "Atari2600"),
        ("Acorn - Archimedes", "Acorn Archimedes"),
    ] {
        assert_eq!(no_intro(name), games(platform), "{name}");
    }
}

#[test]
fn dump_format_labels_keep_the_ordinary_list() {
    for (name, platform) in [
        ("Nintendo - Nintendo Entertainment System (Headered)", "NES"),
        (
            "Nintendo - Nintendo Entertainment System (Headerless)",
            "NES",
        ),
        ("Nintendo - Nintendo 64 (BigEndian)", "N64"),
        ("Atari - Atari Jaguar (J64)", "Atari Jaguar"),
        ("Commodore - Amiga (Flux)", "Amiga"),
    ] {
        assert_eq!(no_intro(name), games(platform), "{name}");
    }
}

#[test]
fn redump_style_names_are_recognised() {
    assert_eq!(
        recognise_catalogue(Some("Sony - PlayStation"), Some(DatEcosystem::Redump)),
        games("PSX")
    );
}

fn needs_review(recognition: &CatalogueRecognition, platform: &str) -> String {
    match recognition {
        NeedsReview { platform: p, why } if *p == platform => why.clone(),
        other => panic!("expected {platform} to need review, got {other:?}"),
    }
}

#[test]
fn non_redump_discs_are_recognised_but_always_need_a_person_to_review_them() {
    for (name, platform) in [
        ("Non-Redump - Sega - Dreamcast", "Dreamcast"),
        (
            "Non-Redump - NEC - PC Engine CD + TurboGrafx CD",
            "PC Engine CD",
        ),
        ("Non-Redump - NEC - PC-88 series", "NEC PC-8801"),
    ] {
        let recognition = no_intro(name);
        assert_eq!(
            needs_review(&recognition, platform),
            "collected outside Redump",
            "{name}"
        );
        // Never an ordinary game list, so never a safe match, but still the
        // system's catalogue for a person who chooses it.
        assert_eq!(recognition.safe_platform(), None, "{name}");
        assert!(recognition.is_for(platform), "{name}");
    }
    assert_eq!(
        no_intro("Non-Redump - Sega - Dreamcast").describe(),
        "Sega Dreamcast discs collected outside Redump"
    );
    // Extras stay visible in the reason.
    assert!(
        needs_review(
            &no_intro("Non-Redump - Sega - Dreamcast (Demos)"),
            "Dreamcast"
        )
        .contains("Demos"),
    );
    assert!(
        needs_review(
            &no_intro("Non-Redump - Sega - Dreamcast - Prototypes"),
            "Dreamcast"
        )
        .starts_with("collected outside Redump ("),
    );
}

#[test]
fn non_redump_catalogues_that_are_not_games_or_unknown_are_still_refused() {
    for name in [
        "Non-Redump - Audio CD",
        "Non-Redump - DVD-Video",
        "Non-Redump - BD-Video",
    ] {
        assert!(matches!(no_intro(name), NotGames { .. }), "{name}");
    }
    assert!(
        matches!(
            no_intro("Non-Redump - Acme - Hypothetical Console"),
            NotRecognised { .. }
        ),
        "an unknown system is never treated as a game list"
    );
    assert_eq!(
        no_intro("Non-Redump - Acme - Hypothetical Console").platform(),
        None
    );
}

#[test]
fn reviewed_names_the_alias_registry_does_not_spell() {
    assert_eq!(no_intro("Apple - II (WOZ)"), games("Apple II"));
    assert_eq!(no_intro("Apple - IIGS (A2R)"), games("Apple IIGS"));
    assert_eq!(no_intro("Atari - 8-bit Family"), games("Atari 8-bit"));
    assert_eq!(no_intro("Sinclair - ZX Spectrum +3"), games("ZX Spectrum"));
}

#[test]
fn extras_name_the_right_system_but_are_never_the_ordinary_list() {
    let cases = [
        (
            "Nintendo - Game Boy Advance (e-Reader)",
            "Game Boy Advance",
            "e-Reader cards",
        ),
        (
            "Nintendo - Game Boy Advance (Multiboot)",
            "Game Boy Advance",
            "multiboot programs",
        ),
        (
            "Sony - PlayStation 3 (PSN) (DLC)",
            "PS3",
            "digital downloads, downloadable content",
        ),
        (
            "Nintendo - Nintendo GameCube (Memory Card)",
            "GameCube",
            "memory card data",
        ),
        (
            "Nintendo - Nintendo DSi (Encrypted)",
            "Nintendo DS",
            "DSi software, encrypted copies",
        ),
        (
            "Sega - Dreamcast (Development Kit Hard Drives)",
            "Dreamcast",
            "development material",
        ),
        ("Sony - PlayStation - BIOS Images", "PSX", "BIOS files"),
        (
            "Unofficial - Sony - PlayStation Vita (VPK)",
            "PlayStation Vita",
            "unofficial dumps, \u{201c}VPK\u{201d}",
        ),
    ];
    for (name, platform, what) in cases {
        let recognition = no_intro(name);
        assert_eq!(extras(&recognition, platform), what, "{name}");
        assert_eq!(recognition.safe_platform(), None, "{name}");
        assert!(recognition.is_for(platform));
    }
}

#[test]
fn the_decrypted_and_encrypted_nintendo_ds_sets_are_the_ordinary_ds_list() {
    // The real No-Intro set names. Only the dump form differs.
    for name in [
        "Nintendo - Nintendo DS (Decrypted)",
        "Nintendo - Nintendo DS (Encrypted)",
    ] {
        let recognition = no_intro(name);
        assert_eq!(recognition.safe_platform(), Some("Nintendo DS"), "{name}");
    }
    // DSi, Download Play, source code and unofficial sets stay extras.
    for name in [
        "Nintendo - Nintendo DSi (Decrypted)",
        "Nintendo - Nintendo DSi (Encrypted)",
        "Nintendo - Nintendo DS (Download Play)",
        "Nintendo - Nintendo DS (DSvision SD cards)",
        "Unofficial - Nintendo - Nintendo DS (Decrypted)",
    ] {
        assert_eq!(no_intro(name).safe_platform(), None, "{name}");
    }
    // The relaxation is for this one system.
    assert_eq!(
        no_intro("Nintendo - Game Boy Advance (Encrypted)").safe_platform(),
        None
    );
}

#[test]
fn add_on_systems_are_extras_of_their_parent() {
    assert_eq!(
        extras(
            &no_intro("Nintendo - Family Computer Disk System (FDS)"),
            "NES"
        ),
        "Famicom Disk System disks"
    );
    assert_eq!(
        extras(
            &no_intro("Nintendo - Nintendo DSi (Decrypted)"),
            "Nintendo DS"
        ),
        "DSi software, decrypted copies"
    );
    assert_eq!(
        extras(&no_intro("NEC - PC Engine SuperGrafx"), "PC Engine"),
        "SuperGrafx games"
    );
}

#[test]
fn an_unfamiliar_label_is_extras_not_the_ordinary_list() {
    let recognition = no_intro("Nintendo - Game Boy Color (Something New)");
    assert_eq!(
        extras(&recognition, "Game Boy Color"),
        "\u{201c}Something New\u{201d}"
    );
}

#[test]
fn non_game_catalogues_are_never_assigned() {
    for name in [
        "Source Code - Nintendo - Game Boy Color",
        "Source Code - Various",
        "Unofficial - Video Game OSTs",
        "Unofficial - Video Game Magazine Scans (Some Magazine)",
        "Unofficial - Super Mario Maker Courses",
        "Nintendo - amiibo",
        "Non-Redump - Audio CD",
        "CD-ROM",
    ] {
        let recognition = no_intro(name);
        assert!(
            matches!(recognition, NotGames { .. }),
            "{name}: {recognition:?}"
        );
        assert_eq!(recognition.platform(), None, "{name}");
    }
}

#[test]
fn multi_system_catalogues_are_never_assigned() {
    // A MAME arcade list is the ordinary Arcade list, whatever it is called.
    assert_eq!(
        recognise_catalogue(Some("MAME"), Some(DatEcosystem::MAMEArcade)).safe_platform(),
        Some("Arcade")
    );
    for ecosystem in [DatEcosystem::MAMESoftwareList, DatEcosystem::FBNeo] {
        assert_eq!(
            recognise_catalogue(Some("Nintendo - Game Boy"), Some(ecosystem)),
            SeveralSystems
        );
    }
    for name in ["Arcade - PC-based", "Project EGG", "Nintendo - Misc"] {
        assert_eq!(no_intro(name), SeveralSystems, "{name}");
    }
}

#[test]
fn a_header_naming_two_systems_is_ambiguous() {
    assert_eq!(
        no_intro("IBM - PC and Compatibles (Flux)"),
        Ambiguous {
            platforms: vec!["DOS", "PC"]
        }
    );
    let recognition = no_intro("Nintendo - Game Boy + Sega - Game Gear");
    assert!(matches!(recognition, Ambiguous { .. }), "{recognition:?}");
    assert_eq!(recognition.platform(), None);
}

#[test]
fn equivalent_names_for_one_machine_are_not_ambiguous() {
    assert_eq!(
        no_intro("NEC - PC Engine - TurboGrafx-16"),
        games("PC Engine")
    );
    assert_eq!(
        tosec("Sega Mark III & Master System - Games"),
        games("MasterSystem")
    );
}

/// Casio Loopy, Amstrad GX4000 and Philips Videopac joined the registry with
/// loose `.bin` cartridge support (owner-approved): their own catalogues map
/// to them, and their neighbours keep their existing mappings.
#[test]
fn newly_supported_cartridge_systems_map_to_themselves_only() {
    assert_eq!(no_intro("Casio - Loopy"), games("CasioLoopy"));
    assert_eq!(no_intro("Magnavox - Odyssey 2"), games("Videopac"));
    assert_eq!(no_intro("Philips - Videopac"), games("Videopac"));
    assert_eq!(tosec("Amstrad GX4000 - Games"), games("AmstradGX4000"));
    // Neighbours are unchanged, never pulled onto the new systems.
    assert_eq!(no_intro("Amstrad - CPC"), games("Amstrad CPC"));
    for name in ["Magnavox - Odyssey", "Casio - PV-1000", "Philips - CD-i"] {
        let recognition = no_intro(name);
        assert!(
            !matches!(
                recognition.platform(),
                Some("CasioLoopy" | "Videopac" | "AmstradGX4000")
            ),
            "{name}: {recognition:?}"
        );
    }
}

#[test]
fn unsupported_systems_are_not_mapped_to_a_neighbour() {
    for name in [
        "Sony - PlayStation Mobile (PSN)",
        "Epoch - Super Cassette Vision",
        "Microsoft - Xbox One (Digital) (CDN)",
        "Totally Unknown Maker - Imaginary Console",
    ] {
        let recognition = no_intro(name);
        assert!(
            matches!(recognition, NotRecognised { .. }),
            "{name}: {recognition:?}"
        );
    }
}

#[test]
fn tosec_game_lists_are_recognised() {
    for (name, platform) in [
        ("Commodore Amiga - Games - [ADF]", "Amiga"),
        ("Sinclair ZX Spectrum - Games - [TAP]", "ZX Spectrum"),
        ("Nintendo Game Boy Advance - Games", "Game Boy Advance"),
        ("Atari Lynx - Games - [O]", "Atari Lynx"),
        ("Acorn BBC - Games - [SSD]", "BBC Micro"),
    ] {
        assert_eq!(tosec(name), games(platform), "{name}");
    }
}

#[test]
fn tosec_game_lists_split_by_a_reviewed_genre_are_ordinary_game_lists() {
    for (name, platform) in [
        ("Commodore C64 - Games - Sports - [D64]", "Commodore 64"),
        (
            "Commodore C64 - Games - Shoot'em Up - [T64]",
            "Commodore 64",
        ),
        ("Commodore C64 - Games - Misc - [CRT]", "Commodore 64"),
        ("Commodore C64 - Games - Arcade", "Commodore 64"),
        (
            "Sinclair ZX Spectrum - Games - Adventure - [TZX]",
            "ZX Spectrum",
        ),
        ("Commodore VIC20 - Games - [PRG] - Singlepart", "VIC-20"),
        ("Commodore Amiga - Games - [ADF] - Multipart", "Amiga"),
    ] {
        assert_eq!(tosec(name), games(platform), "{name}");
    }
}

#[test]
fn tosec_headings_outside_the_reviewed_genres_stay_extras() {
    for (name, platform, what) in [
        (
            "Commodore C64 - Games - Boulder Dash - [D64]",
            "Commodore 64",
            "Boulder Dash",
        ),
        (
            "Commodore Amiga - Games - Emerald Mine",
            "Amiga",
            "Emerald Mine",
        ),
        (
            "Atari ST - Games - Save Disks - [ST]",
            "AtariST",
            "Save Disks",
        ),
        (
            "Commodore Amiga - Games - Public Domain - [EXE]",
            "Amiga",
            "Public Domain",
        ),
        (
            "Commodore C128 - Games - CPM - [D71]",
            "Commodore 128",
            "CPM",
        ),
        // A genre followed by another heading narrows the list further.
        (
            "Commodore C64 - Games - Sports - Unreleased - [D64]",
            "Commodore 64",
            "Sports",
        ),
        // Exact text only: a differently written heading is not reviewed.
        (
            "Commodore C64 - Games - sports - [D64]",
            "Commodore 64",
            "sports",
        ),
        (
            "Commodore C64 - Games - Shoot-em Up - [D64]",
            "Commodore 64",
            "Shoot-em Up",
        ),
    ] {
        assert_eq!(
            extras(&tosec(name), platform),
            format!("\u{201c}{what}\u{201d}"),
            "{name}"
        );
    }
    // Compilations stay compilations even when split by genre.
    assert_eq!(
        extras(
            &tosec("Commodore C64 - Compilations - Games - Sports - [D64]"),
            "Commodore 64"
        ),
        "compilations"
    );
}

#[test]
fn a_reviewed_genre_never_makes_an_unsupported_system_usable() {
    for name in [
        "Commodore C64DTV - Games - Sports",
        "Tandy Radio Shack TRS-80 Model 4 - Games - Arcade",
        "Sinclair ZX81 - Games - Adventure - [TZX]",
    ] {
        let recognition = tosec(name);
        assert_eq!(recognition.safe_platform(), None, "{name}: {recognition:?}");
    }
}

#[test]
fn tosec_non_game_collections_are_extras_or_not_games() {
    assert_eq!(extras(&tosec("Commodore Amiga - Demos"), "Amiga"), "demos");
    assert_eq!(
        extras(
            &tosec("Acorn Archimedes - Compilations - Games - [JFD]"),
            "Acorn Archimedes"
        ),
        "compilations"
    );
    assert_eq!(
        extras(
            &tosec("Commodore Amiga - Games - Unofficial Addons & Patches"),
            "Amiga"
        ),
        "\u{201c}Unofficial Addons & Patches\u{201d}"
    );
    assert!(matches!(
        tosec("Commodore Amiga - Manuals"),
        NotGames { .. }
    ));
    assert!(matches!(
        tosec("Sinclair ZX81 - Games - [TZX]"),
        NotRecognised { .. }
    ));
}

#[test]
fn a_tosec_homebrew_list_names_its_system_but_is_not_the_ordinary_list() {
    for (name, platform) in [
        ("Nintendo Game Boy - Homebrew - Games", "Game Boy"),
        ("Atari 2600 & VCS - Homebrew - Games - [BIN]", "Atari2600"),
        ("Atari Jaguar - Homebrew - Games - [J64]", "Atari Jaguar"),
    ] {
        assert_eq!(extras(&tosec(name), platform), "homebrew games", "{name}");
    }
}

#[test]
fn a_missing_or_blank_header_name_is_never_guessed() {
    assert_eq!(
        recognise_catalogue(None, Some(DatEcosystem::NoIntro)),
        NoName
    );
    assert_eq!(recognise_catalogue(Some("   "), None), NoName);
}

#[test]
fn a_file_name_style_string_is_not_treated_as_a_header() {
    // A DAT file name carries a date and an extension; recognition is only
    // ever given header text, and this text names no system exactly.
    let recognition = no_intro("Nintendo - Game Boy Color (20260806-082610).dat");
    assert_eq!(recognition.safe_platform(), None, "{recognition:?}");
}

#[test]
fn descriptions_are_plain_english() {
    assert_eq!(
        no_intro("Nintendo - Game Boy Color").describe(),
        "Nintendo Game Boy Color games"
    );
    assert_eq!(
        no_intro("Source Code - Nintendo - Game Boy Color").describe(),
        "Not a game list (source code)"
    );
    assert!(
        no_intro("Nintendo - Game Boy Advance (e-Reader)")
            .describe()
            .ends_with("extras: e-Reader cards")
    );
}

#[test]
fn recognition_is_deterministic() {
    let name = "Sega - Mega Drive - Genesis";
    let first = no_intro(name);
    for _ in 0..10 {
        assert_eq!(no_intro(name), first);
    }
}

#[test]
fn an_unrecognised_name_segment_is_never_ignored() {
    // A trailing " - qualifier" that names no system could be a subset of
    // the system's games, so it is extras, never the ordinary list.
    for (name, platform, what) in [
        (
            "Nintendo - Nintendo 3DS - Digital",
            "Nintendo 3DS",
            "\u{201c}Digital\u{201d}",
        ),
        ("Sony - PlayStation 3 - Demos", "PS3", "demos"),
        (
            "Nintendo - Game Boy Color - Something New",
            "Game Boy Color",
            "\u{201c}Something New\u{201d}",
        ),
        (
            "Nintendo - Nintendo 3DS - Digital (CDN)",
            "Nintendo 3DS",
            "digital downloads, \u{201c}Digital\u{201d}",
        ),
    ] {
        let recognition = no_intro(name);
        assert_eq!(extras(&recognition, platform), what, "{name}");
        assert_eq!(recognition.safe_platform(), None, "{name}");
    }
}

#[test]
fn known_extras_qualifiers_stay_extras_and_spelled_names_stay_games() {
    assert_eq!(
        extras(&no_intro("Sony - PlayStation - BIOS Images"), "PSX"),
        "BIOS files"
    );
    assert_eq!(
        extras(
            &no_intro("Nintendo - Nintendo 3DS (Digital) (CDN)"),
            "Nintendo 3DS"
        ),
        "digital downloads"
    );
    // Every segment names the same machine, so these remain game lists.
    for (name, platform) in [
        ("Sega - Mega Drive - Genesis", "MegaDrive"),
        ("Sega - Master System - Mark III", "MasterSystem"),
        ("NEC - PC Engine - TurboGrafx-16", "PC Engine"),
    ] {
        assert_eq!(no_intro(name), games(platform), "{name}");
    }
}

#[test]
fn an_unknown_leading_word_is_never_ignored() {
    assert_eq!(
        extras(&no_intro("Hacks - Game Boy"), "Game Boy"),
        "\u{201c}Hacks\u{201d}"
    );
    let recognition = no_intro("Homebrew - Nintendo - Game Boy");
    assert_eq!(recognition.safe_platform(), None, "{recognition:?}");
    assert!(recognition.is_for("Game Boy"), "{recognition:?}");
    // Reviewed makers still lead ordinary lists.
    assert_eq!(no_intro("Nintendo - Game Boy"), games("Game Boy"));
}

#[test]
fn an_unknown_part_of_a_tosec_system_name_is_never_ignored() {
    let recognition = tosec("Nintendo Game Boy & Foo - Games");
    assert!(
        matches!(
            recognition,
            Extras {
                platform: "Game Boy",
                ..
            }
        ),
        "{recognition:?}"
    );
}

#[test]
fn reviewed_tosec_names_with_two_spellings_stay_game_lists() {
    for (name, platform) in [
        ("Nintendo Famicom & Entertainment System - Games", "NES"),
        ("Atari 2600 & VCS - Games", "Atari2600"),
        ("Sega Mega Drive & Genesis - Games", "MegaDrive"),
        ("NEC PC-Engine & TurboGrafx-16 - Games", "PC Engine"),
    ] {
        assert_eq!(tosec(name), games(platform), "{name}");
    }
}

#[test]
fn c16_and_plus4_catalogues_are_recognised_for_the_ted_machines_never_the_c64() {
    for name in [
        "Commodore C16, C116 & Plus-4 - Games - [PRG]",
        "Commodore C16, C116 & Plus-4 - Games - [TAP]",
    ] {
        let recognition = tosec(name);
        assert_eq!(recognition, games("Commodore 16"), "{name}");
        assert!(recognition.is_for("Commodore 16"), "{name}");
        assert!(recognition.is_for("Commodore Plus-4"), "{name}");
        for other in ["Commodore 64", "VIC-20", "Commodore 128"] {
            assert!(!recognition.is_for(other), "{name} must not be for {other}");
        }
    }
    let plus4 = no_intro("Commodore - Plus-4");
    assert_eq!(plus4, games("Commodore Plus-4"));
    assert!(plus4.is_for("Commodore 16"));
    assert!(!plus4.is_for("Commodore 64"));
}

/// Independent review F4 (2026-11-26): Check Games admits a catalogue with
/// `recognise_catalogue`, and the save guard reads the same header with
/// `dat_platform_from_catalogue_names`. Where both name a system they must
/// name the same one, or every result Check Games produces would be refused
/// as "assigned system and header disagree". Checked for every real header
/// in `header_samples.txt` and every header literal in these tests.
#[test]
fn recognisers_agree_on_every_known_header() {
    use crate::dat::identity::{DatPlatformIdentity, dat_platform_from_catalogue_names};
    let mut headers: Vec<String> = include_str!("header_samples.txt")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .map(str::to_string)
        .collect();
    let source = include_str!("tests.rs");
    for literal in source.split('"').skip(1).step_by(2) {
        if literal.contains(" - ") && !literal.contains('{') && !literal.contains('\\') {
            headers.push(literal.to_string());
        }
    }
    assert!(headers.len() > 300, "{}", headers.len());
    let mut disagreements = Vec::new();
    for header in &headers {
        for ecosystem in [
            DatEcosystem::NoIntro,
            DatEcosystem::Redump,
            DatEcosystem::Tosec,
            DatEcosystem::GenericLogiqx,
        ] {
            let admitted = recognise_catalogue(Some(header), Some(ecosystem));
            let Some(admitted) = admitted.platform() else {
                continue;
            };
            match dat_platform_from_catalogue_names(std::slice::from_ref(header), Some(ecosystem)) {
                DatPlatformIdentity::Resolved { platform, .. }
                    if !same_platform(admitted, &platform) =>
                {
                    disagreements.push(format!(
                        "{header} ({ecosystem:?}): admitted {admitted}, guard {platform}"
                    ));
                }
                DatPlatformIdentity::Ambiguous { candidates, .. }
                    if !candidates
                        .iter()
                        .any(|c| same_platform(admitted, &c.platform)) =>
                {
                    disagreements.push(format!("{header} ({ecosystem:?}): admitted {admitted}, guard ambiguous {candidates:?}"));
                }
                _ => {}
            }
        }
    }
    assert!(disagreements.is_empty(), "{}", disagreements.join("\n"));
}

/// Stage D (2026-11-28): TOSEC's "MSX MSX2" system names one machine, MSX2.
/// It was not recognised at all, so the MSX2 [DSK] catalogue was refused for
/// MSX2 even when a person chose it.
#[test]
fn tosec_msx_msx2_is_the_msx2() {
    for name in ["MSX MSX2 - Games - [DSK]", "MSX MSX2 - Games - [ROM]"] {
        assert_eq!(
            recognise_catalogue(Some(name), Some(DatEcosystem::Tosec)),
            CatalogueRecognition::Games { platform: "MSX2" },
            "{name}"
        );
    }
}

/// TOSEC's own spelling of systems EmuWiz already knows (2026-12-22). The save
/// guard must name the same system, or a checked game is never saved.
#[test]
fn tosec_spellings_of_known_systems_are_recognised_and_saved_for_the_same_system() {
    use crate::dat::identity::{DatPlatformIdentity, dat_platform_from_catalogue_names};
    for (name, platform) in [
        ("MSX MSX - Games - [ROM]", "MSX"),
        (
            "Nintendo Super Famicom & Super Entertainment System - Games",
            "SNES",
        ),
        ("Tangerine Oric-1 & Oric Atmos - Games - [TAP]", "Oric"),
        ("Enterprise 64 & 128 - Games - [COM]", "Enterprise"),
        ("Thomson MO5 - Games - [K7]", "Thomson MO"),
        ("Thomson MO6 - Games", "Thomson MO"),
        ("Thomson TO7 - Games - [K7]", "Thomson TO"),
        ("Thomson TO8, TO8D, TO9, TO9+ - Games - [FD]", "Thomson TO"),
        (
            "Tandy Radio Shack TRS-80 Color Computer - Games - [CAS]",
            "Dragon / Tandy CoCo",
        ),
        ("Apple II - Hard Disks - Games", "Apple II"),
        ("Apple IIGS - Hard Disks - Games - [PO]", "Apple IIGS"),
    ] {
        assert_eq!(tosec(name), games(platform), "{name}");
        match dat_platform_from_catalogue_names(&[name.to_string()], Some(DatEcosystem::Tosec)) {
            DatPlatformIdentity::Resolved {
                platform: saved, ..
            } => {
                assert_eq!(saved, platform, "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    // Extras of the same systems stay a person's choice.
    assert!(matches!(
        tosec("MSX MSX - Demos - [DSK]"),
        CatalogueRecognition::Extras {
            platform: "MSX",
            ..
        }
    ));
}

/// The save guard read "MSX MSX2+" as the plain MSX, so MSX2 chosen by hand
/// was refused as a contradiction and nothing was ever saved.
#[test]
fn an_extended_msx_list_serves_the_system_the_person_chose() {
    use crate::dat::identity::{CatalogueSystems, catalogue_systems};
    for name in ["MSX MSX2+ - Games - [DSK]", "MSX TurboR - Games - [DSK]"] {
        for chosen in ["MSX2", "MSX"] {
            let source = crate::dat::library_identity_summary::DatSourceProvenance {
                source_id: "list".into(),
                source_name: "list".into(),
                ecosystem: Some(DatEcosystem::Tosec),
                variant: None,
                source_revision: None,
                catalogue_sha256: None,
                author: None,
                configured_platform: Some(chosen.to_string()),
                catalogue_names: vec![name.to_string()],
                dat_path: String::new(),
            };
            assert_eq!(
                catalogue_systems(&source),
                CatalogueSystems::One(chosen.to_string()),
                "{name}"
            );
        }
    }
}

/// The turbo R list names its own system by itself, and never another MSX.
#[test]
fn a_turbo_r_list_is_for_the_turbo_r_alone() {
    assert_eq!(
        tosec("MSX TurboR - Games - [DSK]"),
        CatalogueRecognition::Games {
            platform: "MSX turboR"
        }
    );
    assert!(matches!(
        tosec("MSX TurboR - Educational - [DSK]"),
        CatalogueRecognition::Extras {
            platform: "MSX turboR",
            ..
        }
    ));
    let of = |name| crate::platform::platform_for_alias(name).map(|p| p.id);
    assert_eq!(of("MSX TurboR"), Some("MSX turboR"));
    assert_eq!(of("msx2plus"), Some("MSX2"));
    assert_eq!(of("msx"), Some("MSX"));
}

#[test]
fn different_or_extended_machines_get_no_system_by_themselves() {
    for name in [
        "MSX MSX2+ - Games",
        "Tangerine Oric Telestrat - Games",
        "Dragon Data Dragon Alpha - Applications",
        "Dragon Data Dragon Beta - Applications",
        "Atari Falcon030 - Games",
        "Commodore C64DTV - Games",
        "Commodore C65 - Games",
        "Tandy Radio Shack TRS-80 Model III - Games",
    ] {
        assert!(
            !matches!(tosec(name), CatalogueRecognition::Games { .. }),
            "{name}"
        );
    }
}

/// The DSi became a system of its own, so its list names that system and not
/// the DS.
#[test]
fn a_dsi_list_is_the_dsis_own_not_the_ds() {
    let recognition = tosec("Nintendo DSi - Games");
    assert!(
        matches!(
            recognition,
            CatalogueRecognition::Games { platform, .. } if platform == "Nintendo DSi"
        ),
        "{recognition:?}"
    );
}

/// One No-Intro list for two systems: neither is picked for the person.
#[test]
fn the_sg_1000_and_sc_3000_list_names_both_and_picks_neither() {
    match no_intro("Sega - SG-1000 - SC-3000") {
        CatalogueRecognition::Ambiguous { mut platforms } => {
            platforms.sort_unstable();
            assert_eq!(platforms, ["SC-3000", "SG-1000"]);
        }
        other => panic!("{other:?}"),
    }
}

/// Setting a system by itself stays strict; what counts as a system's normal
/// list does not hang on how its dumps are stored or on a region.
#[test]
fn a_main_list_split_by_region_or_storage_is_no_special_list() {
    use DatEcosystem::{NoIntro, Tosec};
    for (name, from) in [
        ("Nintendo - Nintendo 3DS (Decrypted)", NoIntro),
        ("Nintendo - Nintendo 3DS (Encrypted)", NoIntro),
        ("Nintendo - Game Boy", NoIntro),
        ("Sony - PlayStation 3 (PSN) (Content)", NoIntro),
        ("Sony - PlayStation Vita (PSN) (Content)", NoIntro),
        ("Sega Dreamcast - Games - US", Tosec),
        ("Sega Dreamcast - Games - PAL - [ISO]", Tosec),
        ("Sega Dreamcast - Games - JP", Tosec),
        ("Somebody's own list", NoIntro),
    ] {
        assert!(!is_special_list(Some(name), Some(from)), "{name}");
    }
    assert!(!is_special_list(None, None), "nothing is known of it");
    assert!(matches!(
        no_intro("Nintendo - Nintendo 3DS (Decrypted)"),
        Extras { .. }
    ));
    for (name, from) in [
        ("Nintendo - Nintendo 3DS (Digital) (SpotPass)", NoIntro),
        (
            "Unofficial - Nintendo - Nintendo 3DS (Digital) (Updates and DLC) (Decrypted)",
            NoIntro,
        ),
        ("Nintendo - Game Boy Advance (e-Reader)", NoIntro),
        ("Sony - PlayStation 3 (PSN) (DLC)", NoIntro),
        ("Sony - PlayStation Portable (PSN) (Decrypted)", NoIntro),
        ("Non-Redump - Sega - Dreamcast", NoIntro),
        ("Sega Dreamcast - Applications", Tosec),
        ("Sega Dreamcast - Demos", Tosec),
    ] {
        assert!(is_special_list(Some(name), Some(from)), "{name}");
    }
}

#[test]
fn a_checked_mame_software_list_is_its_systems_list_and_others_stay_unassigned() {
    let list = |name| recognise_catalogue(Some(name), Some(DatEcosystem::MAMESoftwareList));
    assert_eq!(list("gx4000").safe_platform(), Some("AmstradGX4000"));
    // Systems with a No-Intro list keep the MAME list out of the way.
    assert_eq!(list("vboy"), SeveralSystems);
    assert_eq!(list("pce"), SeveralSystems);
    // Lists that were not checked stay unassigned.
    assert_eq!(list("nes"), SeveralSystems);
    // A TOSEC catalogue that is called just "gx4000" never reaches the MAME
    // branch: by the ordinary rule a name that is only a system's alias is
    // that system's list, so it is the GX4000's, whoever published it.
    assert_eq!(
        recognise_catalogue(Some("gx4000"), Some(DatEcosystem::Tosec)),
        games("AmstradGX4000")
    );
}

#[test]
fn tosec_game_lists_split_by_region_are_ordinary_game_lists() {
    for name in [
        "Sony PlayStation 2 - Games - PAL - [ISO]",
        "Sony PlayStation 2 - Games - JP - [ISO]",
    ] {
        assert!(
            matches!(tosec(name), CatalogueRecognition::Games { .. }),
            "{name}: {:?}",
            tosec(name)
        );
    }
    // A heading that is not a reviewed region is still another collection.
    assert!(!matches!(
        tosec("Sony PlayStation 2 - Games - Prototypes - [ISO]"),
        CatalogueRecognition::Games { .. }
    ));
}

/// TOSEC lists of a known system whose kind EmuWiz did not know (2027-01-02):
/// they were in no system's set of lists, and nothing said so.
#[test]
fn tosec_cover_disks_collections_and_discs_are_a_part_of_their_system() {
    for (name, platform) in [
        ("Commodore Amiga - Coverdisks - [ADF]", "Amiga"),
        ("Commodore Amiga - Collections - Fred Fish", "Amiga"),
        ("Commodore C64 - Public Domain - [D64]", "Commodore 64"),
        ("Sinclair ZX Spectrum - Covertapes - [TZX]", "ZX Spectrum"),
        ("IBM PC Compatibles - CD - Games - [ISO]", "DOS"),
        ("Acorn BBC - Compilations - [DSD]", "BBC Micro"),
        (
            "Sony PlayStation - Samplers - [BIN] (TOSEC-v2020-01-01_CM)",
            "PSX",
        ),
    ] {
        match tosec(name) {
            CatalogueRecognition::Extras {
                platform: found, ..
            } => {
                assert_eq!(found, platform, "{name}")
            }
            other => panic!("{name}: {other:?}"),
        }
        assert!(lists_part_of_a_system(name), "{name}");
    }
    for paper in [
        "Commodore Amiga - Manuals - Games",
        "Commodore Amiga - CD - Manuals",
        "Atari 2600 & VCS - Commercials - Games",
        "Nintendo Game Boy Advance - Videos",
        "Commodore C64 - Graphics - [PRG]",
        "Commodore Amiga - Demos - Music",
    ] {
        assert!(
            matches!(tosec(paper), CatalogueRecognition::NotGames { .. }),
            "{paper}: {:?}",
            tosec(paper)
        );
    }
    // Nothing is guessed: another machine, an unchecked dump, an unknown word.
    for unknown in [
        "Apple III - Collections - Made Up Group",
        "Sega Dreamcast - Various Unverified Dumps",
        "Commodore Amiga - Made Up Kind",
        "Commodore C64DTV - Compilations",
    ] {
        assert_eq!(tosec(unknown).platform(), None, "{unknown}");
    }
    assert!(!lists_part_of_a_system("Commodore Amiga - Games - [ADF]"));
    assert!(!lists_part_of_a_system(
        "Commodore C64 - Games - Sports - [D64]"
    ));
}

/// Every name reviewed as one machine is that machine as a whole: no part of
/// it ("TurboGrafx-16 CD") is read as another system beside it.
#[test]
fn a_reviewed_name_is_one_system_and_never_its_parts() {
    use crate::dat::identity::{DatPlatformIdentity, dat_platform_from_catalogue_names};
    for (system, platform) in REVIEWED_TOSEC_SYSTEMS {
        for name in [system.to_string(), format!("{system} - Games - [IMG]")] {
            let names = [name.clone()];
            match dat_platform_from_catalogue_names(&names, Some(DatEcosystem::Tosec)) {
                DatPlatformIdentity::Resolved {
                    platform: saved, ..
                } => assert_eq!(saved, *platform, "{name}"),
                other => panic!("{name}: {other:?}"),
            }
        }
    }
    let of = |name| crate::platform::platform_for_alias(name).map(|p| p.id);
    assert_eq!(of("TurboGrafx-16 CD"), Some("PC Engine CD"));
    assert_eq!(of("TurboGrafx-16"), Some("TurboGrafx-16"));
}

/// Names of one machine TOSEC spells its own way: their game lists are game
/// lists, and the save guard names the same system.
#[test]
fn tosec_names_of_one_machine_are_its_game_lists() {
    use crate::dat::identity::{DatPlatformIdentity, dat_platform_from_catalogue_names};
    for (name, platform) in [
        ("3DO 3DO Interactive Multiplayer - Games", "3DO"),
        ("Fairchild VES & Channel F - Games", "Channel F"),
        (
            "NEC PC-Engine CD & TurboGrafx-16 CD - Games - [IMG]",
            "PC Engine CD",
        ),
        ("Sanyo MBC-550 & 555 - Games - [TD0]", "Sanyo MBC-550"),
        ("Sega Game 1000 - Games", "SG-1000"),
        ("Sega Computer 3000 - Games - [WAV]", "SC-3000"),
    ] {
        assert_eq!(tosec(name), games(platform), "{name}");
        match dat_platform_from_catalogue_names(&[name.to_string()], Some(DatEcosystem::Tosec)) {
            DatPlatformIdentity::Resolved {
                platform: saved, ..
            } => assert_eq!(saved, platform, "{name}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}
