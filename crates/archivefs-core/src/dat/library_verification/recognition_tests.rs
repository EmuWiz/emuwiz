//! The preview's catalogue check uses the same strict recognition as the
//! catalogue setup. Disposable fixtures only.
use super::*;
use crate::dat::catalogue_selection::{CatalogueInventoryInputs, CatalogueRef, resolve_catalogue};
use crate::dat::sources::{DatSourceEntry, DatSourceRegistry};

/// #753 acceptance (Amiberry B1): the refusal also says where it is fixed.
const PLATFORM_REFUSAL: &str = "Catalogue platform is unknown, ambiguous or incompatible with the selected system. To fix it, open All Tools > DAT Catalogues, select this catalogue and use \"Change…\" beside Platform to set the system it is for.";

/// The preview's answer for a catalogue with `header`, optionally set to
/// `assigned` by the person, checked for `platform`.
fn preview_for(header: &str, assigned: Option<&str>, platform: &str) -> Result<(), String> {
    preview_with(header, assigned, false, platform)
}

fn preview_with(
    header: &str,
    assigned: Option<&str>,
    recognised: bool,
    platform: &str,
) -> Result<(), String> {
    preview_full(header, assigned, recognised, false, platform)
}

/// As [`preview_for`], with the assignment marked as applied from a
/// recognised header (`recognised`), or saved with no record of who set it
/// (`unrecorded`), rather than chosen by the person.
fn preview_full(
    header: &str,
    assigned: Option<&str>,
    recognised: bool,
    unrecorded: bool,
    platform: &str,
) -> Result<(), String> {
    preview_header(
        &format!("<name>{header}</name>"),
        "catalogue.dat",
        assigned,
        recognised,
        unrecorded,
        platform,
    )
}

/// As [`preview_full`], with the header's inner XML (`header_xml`) and the
/// catalogue's file name given as they are.
fn preview_header(
    header_xml: &str,
    file_name: &str,
    assigned: Option<&str>,
    recognised: bool,
    unrecorded: bool,
    platform: &str,
) -> Result<(), String> {
    let header = header_xml;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.sqlite3");
    Database::open_or_create(&db).unwrap();
    let dat = dir.path().join(file_name);
    std::fs::write(
        &dat,
        format!(
            "<datafile><header>{header_xml}<version>1</version></header>\
             <game name=\"G\"><rom name=\"g.bin\" size=\"1\" sha1=\"{}\"/></game></datafile>",
            "0".repeat(40)
        ),
    )
    .unwrap();
    let mut entry = DatSourceEntry::new("c".into(), "c".into(), dat, DatSourceKind::File);
    if recognised {
        entry.platform = assigned.map(str::to_string);
        entry.platform_recognised_from = Some(header.to_string());
    } else {
        entry.set_platform_by_person(assigned.map(str::to_string));
    }
    if unrecorded {
        // As an older build saved it: a system with no record of who set it.
        entry.platform_chosen_by_person = false;
    }
    let mut registry = DatSourceRegistry::default();
    registry.add(entry).unwrap();
    let resolved = resolve_catalogue(
        &CatalogueRef::local("c"),
        CatalogueInventoryInputs {
            local_registry: &registry,
            managed_sources: &Default::default(),
            managed_root: dir.path(),
            limits: DatLimits::default(),
        },
    )
    .unwrap();
    preview_library_verification(resolved, db, platform.into(), None).map(|_| ())
}

fn refused_for_platform(result: Result<(), String>) -> bool {
    matches!(result, Err(error) if error == PLATFORM_REFUSAL)
}

#[test]
fn an_ordinary_game_list_for_the_system_is_accepted() {
    assert!(!refused_for_platform(preview_for(
        "Nintendo - Game Boy Color",
        None,
        "Game Boy Color"
    )));
    assert!(!refused_for_platform(preview_for(
        "Apple - II (WOZ)",
        Some("Apple II"),
        "Apple II"
    )));
}

#[test]
fn source_code_named_after_a_system_is_refused() {
    // The older resolver read this header as Game Boy Color.
    assert!(refused_for_platform(preview_for(
        "Source Code - Nintendo - Game Boy Color",
        Some("Game Boy Color"),
        "Game Boy Color"
    )));
}

#[test]
fn a_trimmed_name_is_not_a_match() {
    // "PlayStation Mobile" is not the PlayStation.
    let header = "Sony - PlayStation Mobile (PSN)";
    assert!(refused_for_platform(preview_for(header, None, "PSX")));
    assert!(preview_with(header, Some("PSX"), true, "PSX").is_err());
    // EmuWiz doesn't know that system, so the person's own choice counts.
    assert!(!refused_for_platform(preview_for(
        header,
        Some("PSX"),
        "PSX"
    )));
}

/// dev.10.4 refused this list even after the person chose Game Boy for it.
#[test]
fn a_homebrew_list_is_used_for_the_system_the_person_chose() {
    let header = "Nintendo Game Boy - Homebrew - Games";
    assert!(preview_for(header, Some("Game Boy"), "Game Boy").is_ok());
    // Its header names exactly one system, so it also counts for that system
    // when nobody chose it (never alone: `reaudit` leaves a system whose only
    // lists are extras unchecked), and never for a system it does not name.
    assert!(!refused_for_platform(preview_for(header, None, "Game Boy")));
    assert!(preview_with(header, Some("Game Boy"), true, "Game Boy").is_ok());
    assert!(refused_for_platform(preview_for(
        header,
        Some("NES"),
        "NES"
    )));
}

#[test]
fn a_header_that_names_no_known_system_counts_for_the_persons_choice_only() {
    for header_xml in ["<name>My own collection</name>", ""] {
        let preview = |assigned, recognised, unrecorded| {
            preview_header(
                header_xml,
                "catalogue.dat",
                assigned,
                recognised,
                unrecorded,
                "Game Boy",
            )
        };
        assert!(preview(Some("Game Boy"), false, false).is_ok());
        assert!(refused_for_platform(preview(None, false, false)));
        assert!(preview(Some("Game Boy"), true, false).is_err());
        assert!(preview(Some("Game Boy"), false, true).is_err());
        assert!(preview(Some("NES"), false, false).is_err());
    }
}

#[test]
fn extras_naming_exactly_one_system_count_for_that_system_only() {
    let header = "Nintendo - Game Boy Advance (e-Reader)";
    assert!(!refused_for_platform(preview_for(
        header,
        None,
        "Game Boy Advance"
    )));
    // Never for a system the header does not name (no nearest-name mapping).
    assert!(refused_for_platform(preview_for(header, None, "Game Boy")));
    assert!(!refused_for_platform(preview_for(
        header,
        Some("Game Boy Advance"),
        "Game Boy Advance"
    )));
}

#[test]
fn a_game_list_for_another_system_is_refused() {
    assert!(refused_for_platform(preview_for(
        "Nintendo - Game Boy Color",
        None,
        "Game Boy"
    )));
}

#[test]
fn an_ambiguous_catalogue_is_accepted_only_for_the_system_the_person_chose() {
    let header = "IBM - PC and Compatibles";
    assert!(refused_for_platform(preview_for(header, None, "PC")));
    assert!(!refused_for_platform(preview_for(header, Some("PC"), "PC")));
    assert!(!refused_for_platform(preview_for(
        header,
        Some("DOS"),
        "DOS"
    )));
    // Chose PC, checking DOS: refused.
    assert!(refused_for_platform(preview_for(header, Some("PC"), "DOS")));
    // A system the header does not name is refused even if chosen.
    assert!(refused_for_platform(preview_for(
        header,
        Some("Amiga"),
        "Amiga"
    )));
}

#[test]
fn multi_system_catalogues_are_refused() {
    assert!(refused_for_platform(preview_for(
        "Arcade - PC-based",
        Some("Arcade"),
        "Arcade"
    )));
}

#[test]
fn a_system_applied_from_recognition_never_vouches_for_extras_or_ambiguity() {
    // The catalogue was replaced after its system was applied automatically.
    for (header, platform) in [("Source Code - Nintendo - Game Boy", "Game Boy")] {
        assert!(
            preview_with(header, Some(platform), true, platform).is_err(),
            "{header}"
        );
    }
    // Extras whose header names exactly the system count for it (owner
    // 2026-12-26), whoever set it: positive evidence only.
    assert!(
        preview_with(
            "Nintendo - Game Boy (Private)",
            Some("Game Boy"),
            true,
            "Game Boy"
        )
        .is_ok()
    );
    // An ordinary game list still counts, whoever set the system.
    assert!(preview_with("Nintendo - Game Boy", Some("Game Boy"), true, "Game Boy").is_ok());
    // Extras whose header names exactly the system count for it, whoever set it.
    assert!(
        preview_with(
            "Nintendo - Game Boy Advance (e-Reader)",
            Some("Game Boy Advance"),
            true,
            "Game Boy Advance"
        )
        .is_ok()
    );
    // The person choosing the same extras themselves is still accepted.
    assert!(
        preview_with(
            "Nintendo - Game Boy Advance (e-Reader)",
            Some("Game Boy Advance"),
            false,
            "Game Boy Advance"
        )
        .is_ok()
    );
}

#[test]
fn an_unrecognised_name_segment_is_extras_that_count_only_for_the_system_it_names() {
    // The header names exactly one system, so the list counts for it as
    // positive evidence (never as an ordinary list that can say "absent").
    assert!(preview_for("Nintendo - Nintendo 3DS - Digital", None, "Nintendo 3DS").is_ok());
    assert!(preview_for("Nintendo - Nintendo 3DS - Digital", None, "Game Boy").is_err());
    assert!(
        preview_for(
            "Nintendo - Nintendo 3DS - Digital",
            Some("Nintendo 3DS"),
            "Nintendo 3DS"
        )
        .is_ok()
    );
}

#[test]
fn a_system_with_no_record_of_who_set_it_is_treated_strictly() {
    // An ordinary game list is still accepted, as before.
    assert!(
        preview_full(
            "Nintendo - Game Boy",
            Some("Game Boy"),
            false,
            true,
            "Game Boy"
        )
        .is_ok()
    );
    // But it never vouches for one of several systems.
    for (header, platform) in [("IBM - PC and Compatibles (Flux)", "DOS")] {
        assert!(
            preview_full(header, Some(platform), false, true, platform).is_err(),
            "{header}"
        );
    }
}

#[test]
fn non_redump_discs_are_accepted_only_for_the_system_the_person_chose() {
    let header = "Non-Redump - Sega - Dreamcast";
    // Nobody chose it: refused.
    assert!(refused_for_platform(preview_for(header, None, "Dreamcast")));
    // Set automatically, or with no record of who set it: refused.
    assert!(preview_with(header, Some("Dreamcast"), true, "Dreamcast").is_err());
    assert!(preview_full(header, Some("Dreamcast"), false, true, "Dreamcast").is_err());
    // The person's own choice, for the system the header names: accepted.
    assert!(!refused_for_platform(preview_for(
        header,
        Some("Dreamcast"),
        "Dreamcast"
    )));
    // A system the header does not name is refused even if chosen.
    assert!(refused_for_platform(preview_for(
        header,
        Some("PSX"),
        "PSX"
    )));
    // Non-game Non-Redump discs are refused even if chosen.
    assert!(refused_for_platform(preview_for(
        "Non-Redump - Audio CD",
        Some("Dreamcast"),
        "Dreamcast"
    )));
}

#[test]
fn a_nameless_header_is_read_from_its_description_by_the_same_rules() {
    let non_redump = "<description>Non-Redump - Sega - Dreamcast</description>";
    // Nobody chose it: a Non-Redump description backs nothing.
    assert!(refused_for_platform(preview_header(
        non_redump,
        "catalogue.dat",
        None,
        false,
        false,
        "Dreamcast"
    )));
    // With no record of who set it: still refused.
    assert!(
        preview_header(
            non_redump,
            "catalogue.dat",
            Some("Dreamcast"),
            false,
            true,
            "Dreamcast"
        )
        .is_err()
    );
    // The person's own choice: accepted, as for a named header.
    assert!(!refused_for_platform(preview_header(
        non_redump,
        "catalogue.dat",
        Some("Dreamcast"),
        false,
        false,
        "Dreamcast"
    )));
    // An extras description naming exactly the system counts for it.
    assert!(!refused_for_platform(preview_header(
        "<description>Nintendo - Game Boy Advance (e-Reader)</description>",
        "catalogue.dat",
        None,
        false,
        false,
        "Game Boy Advance"
    )));
    // An ordinary game list description is accepted for its own system.
    assert!(!refused_for_platform(preview_header(
        "<description>Nintendo - Game Boy Color</description>",
        "catalogue.dat",
        None,
        false,
        false,
        "Game Boy Color"
    )));
}

#[test]
fn a_file_name_alone_never_backs_a_system() {
    // Only the file name hints at a system: that alone backs nothing.
    let file = "Nintendo - Game Boy Color.dat";
    assert!(refused_for_platform(preview_header(
        "",
        file,
        None,
        false,
        false,
        "Game Boy Color"
    )));
    assert!(refused_for_platform(preview_header(
        "",
        file,
        Some("Game Boy Color"),
        true,
        false,
        "Game Boy Color"
    )));
    assert!(
        preview_header(
            "",
            file,
            Some("Game Boy Color"),
            false,
            true,
            "Game Boy Color"
        )
        .is_err()
    );
}

/// A TOSEC list of extras whose header names exactly one system: used with the
/// system's game lists for a positive match, never alone, never for another
/// system, and a hand-assigned list is the person's choice, not "extras".
#[test]
fn an_extras_list_is_told_from_a_game_list_and_is_never_taken_for_another_system() {
    let parse = |header: &str| {
        let dir = tempfile::tempdir().unwrap();
        let dat = dir.path().join("catalogue.dat");
        std::fs::write(
            &dat,
            format!(
                "<?xml version=\"1.0\"?><datafile><header><name>{header}</name><version>1</version><author>TOSEC</author></header><game name=\"G\"><rom name=\"G.iso\" size=\"1\" sha1=\"{}\"/></game></datafile>",
                "ab".repeat(20)
            ),
        )
        .unwrap();
        crate::dat::parsers::parse_dat_file(&dat, crate::dat::limits::DatLimits::default())
            .unwrap()
            .dat
    };
    let extras = parse("Commodore Amiga CDTV - Educational - [IMG]");
    let games = parse("Commodore Amiga CDTV - Games - [IMG]");
    assert!(is_extras_list(&extras, None));
    assert!(!is_extras_list(&games, None));
    // A system a person set by hand is their choice, whatever the header.
    assert!(!is_extras_list(&extras, Some("Commodore CDTV")));
    // It counts for the system its header names, and for no other.
    assert!(catalogue_is_for(&extras, "Commodore CDTV", None));
    assert!(!catalogue_is_for(&extras, "AmigaCD32", None));
}

/// Neo Geo CD is a disc system: the arcade-machine rule (cartridge boards and
/// MAME sets) must never catch it, so its CHDs go the disc route.
#[test]
fn neo_geo_cd_is_not_an_arcade_machine_system() {
    for alias in ["Neo Geo CD", "neogeocd", "NGCD", "SNK Neo Geo CD"] {
        let canonical = crate::canonical_platform_for_alias(alias).unwrap_or(alias);
        assert!(
            !crate::dat::identity::ARCADE_MACHINE_SYSTEMS
                .iter()
                .any(|s| *s == canonical
                    || crate::platform::equivalent_platform_ids(s).contains(&canonical)),
            "{alias} -> {canonical} must not be an arcade machine system"
        );
    }
}
