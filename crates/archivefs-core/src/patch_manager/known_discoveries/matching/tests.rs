use super::super::{Tier, parse_known_discoveries};
use super::*;

const GBA: &str = "Nintendo - Game Boy Advance";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER: &str = "ffffffffffffffffffffffffffffffffffffffff";

/// (id, system, game, sha1, revision)
fn list(entries: &[(&str, &str, &str, &str, &str)]) -> KnownDiscoveries {
    let entries: Vec<serde_json::Value> = entries
        .iter()
        .map(|(id, system, game, sha1, revision)| {
            serde_json::json!({"id": id, "system": system, "game": game, "title": id,
                "tier": "verified", "sha1": sha1, "revision": revision})
        })
        .collect();
    let text = serde_json::json!({"version": 2, "entries": entries}).to_string();
    parse_known_discoveries(text.as_bytes()).unwrap()
}

fn file(platform: &str, name: &str) -> KnownGame {
    KnownGame {
        platform: platform.into(),
        file_name: name.into(),
        ..KnownGame::default()
    }
}

/// The gap of the only entry found, or `None` when nothing is found.
fn only(system: &str, entry: &str, game: &str) -> Option<MatchGap> {
    let list = list(&[("e", system, entry, "", "")]);
    let found = list.for_game(&file(system, game));
    assert!(found.len() <= 1);
    assert!(found.iter().all(|found| !found.verified()), "name only");
    found.into_iter().next().and_then(|found| found.gap)
}

#[test]
fn a_package_shows_the_original_games_discoveries_and_never_as_verified() {
    let list = list(&[
        ("p", "PSP", "Fighter, The (Europe)", SHA, ""),
        ("other", "PSP", "Racer (Europe)", OTHER, ""),
    ]);
    let mut game = KnownGame {
        catalogue_names: vec!["Fighter, The (Europe)".into()],
        sha1s: vec![OTHER.into()],
        content_hashed: true,
        ..file("PS3", "NPEH00000")
    };
    assert!(list.for_game(&game).is_empty());
    game.made_for = Some("PSP".into());
    let found = list.for_game(&game);
    assert_eq!(found.len(), 1);
    assert!(!found[0].verified());
    assert_eq!(found[0].fit(), Fit::Other);
    let why = found[0].gap.as_ref().unwrap().explain();
    assert!(why.contains("the original PSP game"), "{why}");
}

#[test]
fn only_the_complete_checksum_verifies_whatever_the_file_is_called() {
    let list = list(&[("e", GBA, "Wario Land 4 (USA, Europe)", SHA, "")]);
    let mut game = file("Game Boy Advance", "renamed by hand");
    assert!(list.for_game(&game).is_empty());
    game.sha1s = vec![SHA.to_uppercase()];
    let found = list.for_game(&game);
    assert!(found[0].verified());
    assert_eq!(found[0].fit(), Fit::Exact);
    // The same title with another, missing or partial checksum never does.
    for (sha1s, hashed) in [
        (vec![], false),
        (vec![OTHER.to_string()], true),
        (vec![OTHER.to_string()], false),
        (vec![SHA[..39].to_string()], true),
    ] {
        let game = KnownGame {
            sha1s,
            content_hashed: hashed,
            catalogue_names: vec!["Wario Land 4 (USA, Europe)".into()],
            ..file("Game Boy Advance", "Wario Land 4 (USA, Europe)")
        };
        let found = list.for_game(&game);
        assert_eq!(found.len(), 1);
        assert!(!found[0].verified());
        assert_ne!(found[0].fit(), Fit::Exact);
    }
}

#[test]
fn a_possible_match_becomes_verified_once_the_game_is_identified() {
    let list = list(&[("e", GBA, "Wario Land 4 (USA, Europe)", SHA, "")]);
    let mut game = file("Game Boy Advance", "Wario Land 4 (USA)");
    assert_eq!(list.for_game(&game)[0].gap, Some(MatchGap::NotIdentified));
    // The archive's own checksum is not the game's: still only possible, and
    // not called another version.
    game.sha1s = vec![OTHER.into()];
    assert_eq!(list.for_game(&game)[0].gap, Some(MatchGap::NotIdentified));
    game.content_hashed = true;
    assert_eq!(list.for_game(&game)[0].gap, Some(MatchGap::OtherChecksum));
    game.sha1s.push(SHA.into());
    assert!(list.for_game(&game)[0].verified());
}

/// Half of the NES entries name the game without its file header, so a saved
/// checksum that differs does not say it is another version. Its name still can.
#[test]
fn a_nes_checksum_that_differs_is_left_to_the_check_of_the_file() {
    let system = "Nintendo - Nintendo Entertainment System";
    let list = list(&[("e", system, "Zed (USA)", SHA, "")]);
    let gap = |name: &str, sha1: &str| {
        let game = KnownGame {
            sha1s: vec![sha1.into()],
            content_hashed: true,
            ..file("NES", name)
        };
        list.for_game(&game)[0].gap.clone()
    };
    let other = gap("Zed (USA)", OTHER).unwrap();
    assert_eq!(other, MatchGap::NesHeader);
    assert!(!other.other_version() && other.explain().contains("checks your exact file"));
    assert_eq!(gap("Zed (USA)", SHA), None);
    assert!(gap("Zed (Europe)", OTHER).unwrap().other_version());
}

#[test]
fn another_region_or_revision_is_shown_and_said_to_be_one() {
    let region = only(GBA, "Zed (Europe)", "Zed (USA)").unwrap();
    assert_eq!(
        region,
        MatchGap::OtherRegion {
            made_for: "Europe".into(),
            yours: "USA".into()
        }
    );
    assert!(region.explain().contains("Europe; yours is USA"));
    let revision = only(GBA, "Zed (USA) (Rev 1)", "Zed (USA)").unwrap();
    assert!(revision.other_version());
    assert!(
        revision
            .explain()
            .contains("made for another revision (Rev 1")
    );
    for (entry, game) in [
        ("Zed (USA) (Rev 1)", "Zed (USA) (Rev 2)"),
        ("Zed (USA)", "Zed (USA) (Rev A)"),
        // `v1.0` is the first release, not `Rev 1`.
        ("Zed (USA) (v1.0)", "Zed (USA) (Rev 1)"),
        ("Zed (J) (1.1)", "Zed (Japan)"),
    ] {
        assert!(
            matches!(only(GBA, entry, game), Some(MatchGap::OtherRevision { .. })),
            "{entry} / {game}"
        );
    }
    for (entry, game) in [
        ("Zed (USA) (v1.0)", "Zed (USA)"),
        ("Zed (USA) (Rev 0)", "Zed (USA)"),
        ("Zed (NA, Rev 1).gba", "Zed (USA) (Rev 1)"),
        ("Zed (World) (GameShark)", "Zed (USA, Europe) (En,Fr)"),
        (
            "Legend of Zed, The - A Story (USA)",
            "The Legend of Zed: A Story (USA)",
        ),
    ] {
        assert_eq!(
            only(GBA, entry, game),
            Some(MatchGap::NoChecksum),
            "{entry}"
        );
    }
    assert_eq!(
        only(GBA, "Zed", "Zed (USA)"),
        Some(MatchGap::EditionNotStated)
    );
}

#[test]
fn a_demo_video_prototype_hack_or_translation_is_never_the_retail_game() {
    for other in [
        "Zed (USA) (Demo)",
        "Zed (USA) (Demo) (Kiosk)",
        "Zed (USA) (Video)",
        "Zed (USA) (Proto)",
        "Zed (USA) (Beta 2)",
        "Zed (USA) (Sample)",
        "Zed (USA) (Pirate)",
        "Zed (USA) (Zed - Refined Edition (v3.2))",
        "Zed (Japan) (English Translated)",
        "Zed (USA) [h Someone]",
        "Zed (USA) [T+Eng1.0_Someone]",
        "Zed (USA) (Download Play)",
        "Zed (USA) (Something new)",
    ] {
        assert_eq!(only(GBA, other, "Zed (USA)"), None, "entry {other}");
        assert_eq!(only(GBA, "Zed (USA)", other), None, "game {other}");
        assert!(only(GBA, other, other).is_some(), "{other} is itself");
    }
    // Prose in the revision field says it too.
    let list = list(&[
        ("demo", GBA, "Zed", "", "Air Forge Demo, NTSC and PAL"),
        ("proto", GBA, "Zed", "", "2003-09-29 prototype"),
    ]);
    assert!(
        list.for_game(&file("Game Boy Advance", "Zed (USA)"))
            .is_empty()
    );
}

#[test]
fn the_verified_catalogue_name_outranks_the_file_name() {
    let list = list(&[
        ("zed", GBA, "Zed (USA)", "", ""),
        ("yak", GBA, "Yak (USA) (Rev 1)", "", ""),
    ]);
    let game = KnownGame {
        catalogue_names: vec!["Yak (USA) (Rev 1)".into()],
        ..file("Game Boy Advance", "Zed (USA)")
    };
    let found = list.for_game(&game);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].entry.id, "yak");
    // A demo filed under the retail name is a demo.
    let game = KnownGame {
        catalogue_names: vec!["Zed (USA) (Demo)".into()],
        ..file("Game Boy Advance", "Zed (USA)")
    };
    assert!(list.for_game(&game).is_empty());
}

#[test]
fn alternative_names_and_cheat_list_spellings_are_the_same_title() {
    assert!(only(GBA, "Zed ~ Biozed (USA)", "Biozed (USA)").is_some());
    assert!(only(GBA, "Zed _ Biozed (USA)", "Zed ~ Biozed (USA)").is_some());
    assert!(only(GBA, "Putt _ Putter (USA)", "Putt & Putter (USA)").is_some());
    assert!(only(GBA, "Zed (USA)", "Zed [aka Yak] (USA)").is_some());
    assert!(only(GBA, "Yak (USA)", "Zed (USA)[aka Yak]").is_some());
    assert!(only(GBA, "Zed (USA)", "Zed II (USA)").is_none());
    assert!(only(GBA, "Zed (USA)", "2403 - Zed (USA)").is_some());
    assert!(only(GBA, "Zed (USA, Australia)", "Zed (USA Australia)").is_some());
    assert!(only(GBA, "Zed (USA)", "Zed (USA Special)").is_none());
}

#[test]
fn another_disc_of_the_same_game_is_not_a_match() {
    let psx = "Sony - PlayStation";
    for entry in ["Zed (NA - Disc 1)", "Zed (NA) (Disc 1)"] {
        assert!(only(psx, entry, "Zed (NA - Disc 1)").is_some(), "{entry}");
        assert!(only(psx, entry, "Zed (NA) (Disc 1)").is_some(), "{entry}");
        assert!(only(psx, entry, "Zed (NA - Disc 2)").is_none(), "{entry}");
        assert!(only(psx, entry, "Zed (NA) (Disc 2)").is_none(), "{entry}");
    }
}

#[test]
fn a_disc_serial_finds_its_entry_under_any_title_but_does_not_verify_it() {
    let psp = "Sony - PlayStation Portable";
    let list = list(&[
        ("us", psp, "Zed - Ghost of Yak [US] [ULUS-10160]", "", ""),
        ("eu", psp, "Zed - Ghost of Yak [EU] [ULES-00160]", "", ""),
    ]);
    let game = KnownGame {
        serials: vec![discovery_serial("ULUS10160").unwrap()],
        ..file("PSP", "2403 - Something else (v2.00)")
    };
    let found = list.for_game(&game);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].entry.id, "us");
    assert_eq!(
        found[0].gap,
        Some(MatchGap::SerialOnly("ULUS-10160".into()))
    );
    // With the right title both are listed, the other serial as another release.
    let game = KnownGame {
        file_name: "Zed - Ghost of Yak (USA)".into(),
        ..game
    };
    let found = list.for_game(&game);
    assert_eq!(found.len(), 2);
    assert!(matches!(found[1].gap, Some(MatchGap::OtherSerial { .. })));
}

#[test]
fn whdload_and_tosec_names_are_read_by_their_own_rules() {
    let amiga = "Commodore - Amiga";
    assert_eq!(
        only(amiga, "Zed_v1.1_0662.lha", "Zed_v1.1_0700.hdf"),
        Some(MatchGap::NoChecksum)
    );
    assert!(matches!(
        only(amiga, "Zed_v1.1.lha", "Zed_v1.2"),
        Some(MatchGap::OtherRevision { .. })
    ));
    let spectrum = "Sinclair - ZX Spectrum";
    let entry = "Zed (1987)(Ocean)[a].tap";
    assert!(only(spectrum, entry, "Zed (1987)(Ocean)").is_some());
    // The same title from another publisher is another game.
    assert_eq!(only(spectrum, entry, "Zed (1987)(Quicksilva)"), None);
    assert_eq!(only(spectrum, entry, "Zed (1987)(Ocean)[cr Someone]"), None);
}

#[test]
fn a_cut_header_name_is_possible_and_a_short_title_is_not_a_cut_one() {
    let n64 = "Nintendo - Nintendo 64";
    assert_eq!(
        only(n64, "AERO FIGHTERS ASSAUL", "Aero Fighters Assault (USA)"),
        Some(MatchGap::ShortName)
    );
    assert_eq!(
        only(n64, "Ready 2 Rumble", "Ready 2 Rumble Boxing (USA)"),
        Some(MatchGap::ShortName)
    );
    let baseball = "All-Star Baseball 2001 (USA)";
    assert_eq!(
        only(n64, "All Star Baseball 20", baseball),
        Some(MatchGap::ShortName)
    );
    let demo = "Aero Fighters Assault (USA) (Demo)";
    assert_eq!(only(n64, "AERO FIGHTERS ASSAUL", demo), None);
    assert_eq!(
        only(n64, "Pokemon Stadium", "Pokemon Stadium 2 (USA)"),
        None
    );
}

#[test]
fn a_match_never_changes_the_entrys_tier_and_nearest_comes_first() {
    let text = format!(
        r#"{{"version":2,"entries":[
        {{"id":"far","system":"{GBA}","game":"Zed (Japan)","tier":"verified","title":"x"}},
        {{"id":"near","system":"{GBA}","game":"Zed (USA)","tier":"lead","title":"x"}},
        {{"id":"exact","system":"{GBA}","game":"Other","tier":"lead","title":"x","sha1":"{SHA}"}}
        ]}}"#
    );
    let list = parse_known_discoveries(text.as_bytes()).unwrap();
    let game = KnownGame {
        sha1s: vec![SHA.into()],
        content_hashed: true,
        ..file("Game Boy Advance", "Zed (USA)")
    };
    let found = list.for_game(&game);
    let order: Vec<_> = found.iter().map(|found| found.entry.id.as_str()).collect();
    assert_eq!(order, ["exact", "near", "far"]);
    assert_eq!(found[0].entry.tier(), Some(Tier::Lead));
    assert_eq!(found[1].entry.tier(), Some(Tier::Lead));
}

#[test]
fn the_start_of_a_checksum_finds_an_entry_but_does_not_verify_it() {
    let list = list(&[("e", GBA, "Wario 4 notes", &SHA[..8], "")]);
    let mut game = file("Game Boy Advance", "Wario Land 4 (USA)");
    assert!(list.for_game(&game).is_empty());
    game.sha1s = vec![SHA.into()];
    let found = list.for_game(&game);
    assert_eq!(found[0].gap, Some(MatchGap::PartialChecksum));
    assert_eq!(found[0].fit(), Fit::Partial);
    game.sha1s = vec![format!("{}f", &SHA[..39]).replace("01234567", "01234568")];
    assert!(list.for_game(&game).is_empty());
}

#[test]
fn a_shared_serial_never_hides_a_known_other_version() {
    let psx = "Sony - PlayStation";
    let list = list(&[
        ("content", psx, "Zed (USA) [SLUS-12345]", SHA, ""),
        ("revision", psx, "Zed (USA) (Rev 1) [SLUS-12345]", "", ""),
    ]);
    for name in ["Zed (USA)", "Another title (USA)"] {
        let game = KnownGame {
            sha1s: vec![OTHER.into()],
            content_hashed: true,
            serials: vec!["SLUS-12345".into()],
            ..file("PSX", name)
        };
        let found = list.for_game(&game);
        assert_eq!(found.len(), 2, "{name}");
        assert!(
            found.iter().all(|found| found.fit() == Fit::Other),
            "{name}: {found:?}"
        );
    }
}

#[test]
fn names_outside_ascii_are_read_without_harm() {
    assert!(only(GBA, "Zed (日本語)", "Zed (日本語)").is_some());
    assert!(only(GBA, "ゼッド [日本語]", "Zed (日本語)").is_none());
    assert_eq!(discovery_serial("日本語"), None);
    let n64 = "Nintendo - Nintendo 64";
    assert!(only(n64, "AERO FIGHTERS ASSAUL", "Pokémon Pokémon Pokémon").is_none());
}
