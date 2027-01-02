use super::preferences::{EditionRef, Pin, clear_at, load_at, pin_for, set_at};
use super::tokens::{EditionClass, edition_tokens, tosec_key};
use super::*;
use crate::dat::model::{DatGameEntry, DatRomEntry};

fn entry(name: &str, parent: Option<&str>) -> DatGameEntry {
    DatGameEntry {
        name: name.into(),
        clone_of: parent.map(str::to_string),
        roms: vec![DatRomEntry {
            name: format!("{name}.bin"),
            ..DatRomEntry::default()
        }],
        ..DatGameEntry::default()
    }
}

fn file(id: i64, platform: &str, stem: &str) -> GameInput {
    GameInput {
        id,
        file_stem: stem.into(),
        path: format!("/games/{id}-{stem}.zip").into(),
        platform: Some(platform.into()),
        missing: false,
        unavailable: false,
        size: None,
        virtual_path: false,
        verified: Vec::new(),
        verified_serials: Vec::new(),
        release_qualifiers: Vec::new(),
    }
}

/// A file verified against `name` in catalogue `source`, with its own content.
fn verified(id: i64, platform: &str, source: &str, name: &str) -> GameInput {
    let mut file = file(id, platform, name);
    file.verified = vec![VerifiedEntry {
        source_id: source.into(),
        game_name: name.into(),
        rom_name: Some(format!("{name}.bin")),
        sha1: Some(format!("{:040x}", crc(name))),
    }];
    file
}

fn crc(text: &str) -> u64 {
    text.bytes().fold(7u64, |hash, byte| {
        hash.wrapping_mul(1_000_003) ^ u64::from(byte)
    })
}

fn evidence(catalogues: &[(&str, Vec<DatGameEntry>)]) -> Evidence {
    Evidence {
        catalogues: catalogues
            .iter()
            .map(|(id, games)| {
                (
                    id.to_string(),
                    Catalogue::from_games(format!("Catalogue {id}"), games),
                )
            })
            .collect(),
        ..Evidence::default()
    }
}

/// One family: the first name is the parent.
fn family(names: &[&str]) -> Evidence {
    evidence(&[(
        "c",
        names
            .iter()
            .enumerate()
            .map(|(at, name)| entry(name, (at > 0).then_some(names[0])))
            .collect(),
    )])
}

fn all_verified(names: &[&str]) -> Vec<GameInput> {
    names
        .iter()
        .enumerate()
        .map(|(at, name)| verified(at as i64 + 1, "Game Boy", "c", name))
        .collect()
}

fn index_with(games: &[GameInput], evidence: &Evidence, options: Options) -> EditionIndex {
    build_index(games, evidence, options, &[])
}

fn only_work(names: &[&str], options: Options) -> Work {
    let index = index_with(&all_verified(names), &family(names), options);
    assert_eq!(index.works.len(), 1, "{names:?}");
    index.works[0].clone()
}

fn shown_names(work: &Work) -> Vec<&str> {
    work.shown()
        .into_iter()
        .map(|at| work.editions[at].name.as_str())
        .collect()
}

fn winner(names: &[&str]) -> String {
    let work = only_work(names, Options::default());
    assert_eq!(work.shown().len(), 1, "{:?}", shown_names(&work));
    shown_names(&work)[0].to_string()
}

#[test]
fn every_disc_shape_without_a_total_is_read_as_specified() {
    // M1-PLAN 5.1: the 339 files, one invented title per shape.
    let cases: &[(&str, u32, Option<char>, Option<&str>)] = &[
        ("Zed (Disk 2)", 2, None, None),
        ("Zed (Disc 2)", 2, None, None),
        ("Zed (Disk 1 Side A)", 1, Some('A'), None),
        ("Zed (Disk 1 Side B)", 1, Some('B'), None),
        ("Zed (Disk 1, Game Disk)", 1, None, Some("Game Disk")),
        ("Zed (Disk 2, Maps Disk)", 2, None, Some("Maps Disk")),
        ("Zed (Disk 3, Misson Addon)", 3, None, Some("Misson Addon")),
        (
            "Zed (Disk 1 - Installation Disc One)",
            1,
            None,
            Some("Installation Disc One"),
        ),
        (
            "Zed (Disk 2 - Installation Disc Two)",
            2,
            None,
            Some("Installation Disc Two"),
        ),
        (
            "Zed (Disk 3 - Installation Disc Three)",
            3,
            None,
            Some("Installation Disc Three"),
        ),
        (
            "Zed (Disk 1 - Mad Person - BUZZ Version)",
            1,
            None,
            Some("Mad Person - BUZZ Version"),
        ),
        ("Zed (Disk 2 - Pipe Work)", 2, None, Some("Pipe Work")),
        (
            "Zed (Disk 3 - Shout! - BUZZ Version)",
            3,
            None,
            Some("Shout! - BUZZ Version"),
        ),
        ("Zed (Disk 4 - Terraform)", 4, None, Some("Terraform")),
        (
            "Zed (Disk 1 - Introduction Disk)",
            1,
            None,
            Some("Introduction Disk"),
        ),
        ("Zed (Disk 2 - Courses)", 2, None, Some("Courses")),
        (
            "Zed (Disk 3 - Mirror Picture)",
            3,
            None,
            Some("Mirror Picture"),
        ),
        ("Zed (Disk 4 - Murp)", 4, None, Some("Murp")),
        (
            "Zed (Disc 1 - English Translated by Alpha)",
            1,
            None,
            Some("English Translated by Alpha"),
        ),
        (
            "Zed (Disc 1 - English Translated by Beta)",
            1,
            None,
            Some("English Translated by Beta"),
        ),
        (
            "Zed (Disc 1 - English Translated by Gamma)",
            1,
            None,
            Some("English Translated by Gamma"),
        ),
        ("Zed (Disc 1 - EU)", 1, None, Some("EU")),
    ];
    for (name, number, side, label) in cases {
        let tokens = edition_tokens(name);
        let disc = tokens.disc.as_ref().unwrap_or_else(|| panic!("{name}"));
        assert_eq!(disc.number, *number, "{name}");
        assert_eq!(disc.total, None, "{name}");
        assert_eq!(disc.side, *side, "{name}");
        assert_eq!(disc.label.as_deref(), *label, "{name}");
        assert_eq!(tokens.title, "Zed", "{name}");
        match *label {
            Some(text) if text.starts_with("English Translated by ") => {
                assert_eq!(tokens.class, EditionClass::Translation, "{name}");
                assert_eq!(tokens.translation_language.as_deref(), Some("en"));
                assert!(tokens.edition_key.contains(&text[22..]), "{name}");
            }
            Some("EU") => assert_eq!(tokens.regions, ["Europe"], "{name}"),
            // A label is for display and never changes the edition.
            _ => assert_eq!(tokens.edition_key, "Zed", "{name}"),
        }
    }
    let of = edition_tokens("Zed (USA) (Disc 2 of 4)").disc.unwrap();
    assert_eq!((of.number, of.total), (2, Some(4)));
    for not_a_disc in [
        "Zed (Disk 1a)",
        "Zed (Disc)",
        "Zed (Disc 0)",
        "Zed (Disc 3 of 2)",
    ] {
        assert_eq!(edition_tokens(not_a_disc).disc, None, "{not_a_disc}");
    }
}

#[test]
fn release_facts_are_read_and_nothing_is_invented() {
    let tokens = edition_tokens("Zed (Europe)");
    assert!(tokens.languages.is_empty() && tokens.usually_english());
    assert_eq!(language_text(&tokens), "Language not stated");
    let tokens = edition_tokens("Zed (Europe) (En,Fr,De) (Rev 1)");
    assert!(tokens.states_language("en") && !tokens.usually_english());
    assert_eq!(tokens.revision.unwrap().major, 1);
    assert!(!edition_tokens("Zen Garden Token (Japan)").states_language("en"));
    assert!(edition_tokens("Zed (Germany)").languages.is_empty());
    assert_eq!(
        edition_tokens("Zed (Beta 2)").class,
        EditionClass::PreRelease
    );
    assert_eq!(
        edition_tokens("Zed (USA) (Proto 1)").class,
        EditionClass::PreRelease
    );
    assert_eq!(edition_tokens("Zed (Unl)").class, EditionClass::Unlicensed);
    assert_eq!(
        edition_tokens("Zed (Taiwan) (Pirate)").class,
        EditionClass::Pirate
    );
    assert_eq!(
        edition_tokens("Zed (1986)(Pub)[h Foo]").class,
        EditionClass::Hack
    );
    assert_eq!(
        edition_tokens("Zed (1986)(Pub)[cr]").class,
        EditionClass::Hack
    );
    assert_eq!(
        edition_tokens("Zed (J) [T+Eng1.0]").class,
        EditionClass::Translation
    );
    assert_eq!(
        edition_tokens("Zed (1986)(Pub)(JP)[tr en]")
            .translation_language
            .as_deref(),
        Some("en")
    );
    assert!(edition_tokens("Zed (1986)(Pub)[a2]").alternate);
    assert!(edition_tokens("Zed (1986)(Pub)[b]").bad_dump);
    assert!(edition_tokens("Zed (USA) (Virtual Console)").rerelease);
    // TOSEC: countries in capitals, languages in lower case.
    let tokens = edition_tokens("Zed (1986)(Pub)(DE)(de)");
    assert_eq!(tokens.regions, ["Germany"]);
    assert!(tokens.states_language("de"));
    assert!(edition_tokens("Zed (Rev 1) (Rev 2)").contradictory_revision);
}

#[test]
fn odd_names_never_panic() {
    for name in [
        "",
        "(",
        ")",
        "[",
        "((",
        "Zed (",
        "é (Disc 1é)",
        "(Disk 1 Side é)",
        "Zed (Disc 999999)",
        "Zed ()",
        "([)]",
    ] {
        let _ = edition_tokens(name);
        let _ = tosec_key(name);
    }
}

#[test]
fn families_come_from_catalogue_links_only() {
    let games = all_verified(&["Zed (Europe)", "Zed (USA)", "Zed II (Europe)"]);
    let linked = family(&["Zed (Europe)", "Zed (USA)"]);
    let index = index_with(&games, &linked, Options::default());
    assert_eq!(index.works.len(), 1);
    assert_eq!(index.works[0].file_count(), 2);
    assert_eq!(index.alone_reason(3), Some(Alone::NoLinks));
    // The same names without a link stay apart.
    let unlinked = evidence(&[(
        "c",
        vec![entry("Zed (Europe)", None), entry("Zed (USA)", None)],
    )]);
    let index = index_with(&games[..2], &unlinked, Options::default());
    assert!(index.works.is_empty());
    assert_eq!(index.alone_reason(1), Some(Alone::OnlyEdition));
    // A link the catalogue cannot resolve stays apart too.
    let broken = evidence(&[(
        "c",
        vec![
            entry("Zed (Europe)", None),
            entry("Zed (USA)", Some("Gone")),
        ],
    )]);
    assert!(
        index_with(&games[..2], &broken, Options::default())
            .works
            .is_empty()
    );
}

#[test]
fn families_never_cross_catalogues_systems_or_missing_systems() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let one = vec![entry(names[0], None), entry(names[1], Some(names[0]))];
    let both = evidence(&[("a", one.clone()), ("b", one)]);
    let mut games = vec![
        verified(1, "Game Boy", "a", names[0]),
        verified(2, "Game Boy", "b", names[1]),
    ];
    assert!(
        index_with(&games, &both, Options::default())
            .works
            .is_empty()
    );
    games[1].verified[0].source_id = "a".into();
    games[1].platform = Some("NES".into());
    assert!(
        index_with(&games, &both, Options::default())
            .works
            .is_empty()
    );
    games[1].platform = None;
    let index = index_with(
        &games,
        &both,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    assert!(index.works.is_empty());
    assert_eq!(index.alone_reason(2), Some(Alone::NoPlatform));
    // Verified by two catalogues that both link games: not settled.
    games[1].platform = Some("Game Boy".into());
    let other = VerifiedEntry {
        source_id: "b".into(),
        ..games[1].verified[0].clone()
    };
    games[1].verified.push(other);
    let index = index_with(&games, &both, Options::default());
    assert_eq!(index.alone_reason(2), Some(Alone::SeveralCatalogues));
}

#[test]
fn the_approved_order_decides() {
    // Language before region; unstated Europe is level with stated English.
    assert_eq!(
        winner(&["Zed (Japan) (Ja)", "Zed (USA) (En)"]),
        "Zed (USA) (En)"
    );
    assert_eq!(winner(&["Zed (USA) (En)", "Zed (Europe)"]), "Zed (Europe)");
    assert_eq!(winner(&["Zed (USA)", "Zed (World)"]), "Zed (World)");
    assert_eq!(winner(&["Zed (Germany)", "Zed (USA)"]), "Zed (USA)");
    assert_eq!(
        winner(&["Zed (Germany) (De)", "Zed (Korea)"]),
        "Zed (Korea)"
    );
    // Official before anything else a name can offer.
    for other in [
        "Zed (USA) (Beta)",
        "Zed (USA) (En) (Pirate)",
        "Zed (USA) (En) (Unl)",
        "Zed (USA) (En) [h Foo]",
        "Zed (USA) (En) [T+Eng]",
    ] {
        assert_eq!(
            winner(&[other, "Zed (Japan) (Ja)"]),
            "Zed (Japan) (Ja)",
            "{other}"
        );
    }
    assert_eq!(
        winner(&["Zed (Europe) (Virtual Console)", "Zed (USA)"]),
        "Zed (USA)"
    );
    assert_eq!(
        winner(&["Zed (Europe)", "Zed (Europe) (Rev 1)"]),
        "Zed (Europe) (Rev 1)"
    );
    assert_eq!(
        winner(&["Zed (Europe)", "Zed (Europe) (Foo)"]),
        "Zed (Europe)",
        "catalogue parent"
    );
}

#[test]
fn an_unstated_language_is_never_called_english() {
    let work = only_work(&["Zed (Europe)", "Zed (Japan) (Ja)"], Options::default());
    assert_eq!(shown_names(&work), ["Zed (Europe)"]);
    assert_eq!(
        work.reason(),
        "Shown first because of its region. Its language is not stated."
    );
    assert!(!work.reason().contains("English"));
    let stated = only_work(
        &["Zed (Europe) (En)", "Zed (Japan) (Ja)"],
        Options::default(),
    );
    assert_eq!(stated.reason(), "Shown first because it is in English.");
}

#[test]
fn ties_show_every_tied_edition() {
    let names = ["Zed (Japan)", "Zed (USA) (Foo)", "Zed (USA) (Bar)"];
    let work = only_work(&names, Options::default());
    assert!(work.is_tie());
    let mut tied = shown_names(&work);
    tied.sort();
    assert_eq!(tied, ["Zed (USA) (Bar)", "Zed (USA) (Foo)"]);
}

#[test]
fn english_translations_win_only_when_asked_verified_whole_and_no_official_english() {
    let names = ["Zed (Japan) (Ja)", "Zed (Japan) [T+Eng]"];
    let on = Options {
        election: ElectionPreferences {
            prefer_english_translations: true,
        },
        ..Options::default()
    };
    assert_eq!(
        shown_names(&only_work(&names, Options::default())),
        [names[0]]
    );
    assert_eq!(shown_names(&only_work(&names, on)), [names[1]]);
    let official = ["Zed (Japan) (Ja)", "Zed (Japan) [T+Eng]", "Zed (USA)"];
    assert_eq!(shown_names(&only_work(&official, on)), ["Zed (USA)"]);
    let mut games = all_verified(&names);
    games[1].missing = true;
    let index = index_with(&games, &family(&names), on);
    assert_eq!(shown_names(&index.works[0]), [names[0]]);
    // Unverified: never, whatever the setting.
    games[1] = file(2, "Game Boy", names[1]);
    let index = index_with(
        &games,
        &family(&names),
        Options {
            suggested: true,
            ..on
        },
    );
    assert_eq!(shown_names(&index.works[0]), [names[0]]);
    assert_eq!(
        index.works[0].not_chosen(1),
        Some("Not shown first: grouped by name only")
    );
}

#[test]
fn copies_are_not_editions_and_nothing_is_dropped() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let mut games = all_verified(&names);
    games.push(verified(9, "Game Boy", "c", names[0]));
    let index = index_with(&games, &family(&names), Options::default());
    let work = &index.works[0];
    assert_eq!(work.editions.len(), 2);
    assert_eq!(work.file_count(), 3);
    let europe = work.edition_of(9).unwrap();
    assert_eq!(work.edition_of(1), Some(europe));
    assert_eq!(work.editions[europe].checked_copies(), 1);
    assert_eq!(work.editions[europe].content.len(), 1);
    // One edition with two copies is still one row.
    let alone = index_with(
        &[games[0].clone(), games[2].clone()],
        &family(&names),
        Options::default(),
    );
    assert_eq!(alone.works[0].shown().len(), 1);
    assert_eq!(alone.works[0].editions.len(), 1);
    // A missing copy never leads a present one.
    games[0].missing = true;
    let index = index_with(&games, &family(&names), Options::default());
    assert_eq!(index.works[0].editions[europe].first_game(), 9);
    assert_eq!(
        index.works[0].editions[europe].playability,
        Playability::Present
    );
}

#[test]
fn discs_stay_with_their_edition_and_incomplete_never_displaces_complete() {
    let names = [
        "Zed (Europe) (Disc 1)",
        "Zed (Europe) (Disc 2)",
        "Zed (USA) (Disc 1)",
        "Zed (USA) (Disc 2)",
    ];
    let dat = evidence(&[(
        "c",
        vec![
            entry(names[0], None),
            entry(names[1], None),
            entry(names[2], Some(names[0])),
            entry(names[3], Some(names[1])),
        ],
    )]);
    let games = all_verified(&names);
    let index = index_with(&games, &dat, Options::default());
    assert_eq!(index.works.len(), 1);
    let work = &index.works[0];
    assert_eq!(work.editions.len(), 2);
    assert_eq!(shown_names(work), ["Zed (Europe)"]);
    for edition in &work.editions {
        let discs: Vec<u32> = edition
            .files
            .iter()
            .map(|f| f.disc.as_ref().unwrap().number)
            .collect();
        assert_eq!(discs, [1, 2]);
        assert_eq!(edition.playability, Playability::Present);
        assert_eq!(edition.content.len(), 2);
    }
    // Europe without disc 2: the catalogue says there are two.
    let without = [games[0].clone(), games[2].clone(), games[3].clone()];
    let index = index_with(&without, &dat, Options::default());
    let work = &index.works[0];
    assert_eq!(shown_names(work), ["Zed (USA)"]);
    assert_eq!(
        work.not_chosen(work.edition_of(1).unwrap()),
        Some("Not shown first: files are missing or not available")
    );
    // Two different files for one name-only disc: said, never picked.
    let twice = [
        file(1, "PSX", "Zed (Japan) (Disc 1)"),
        file(2, "PSX", "Zed (Japan) (Disc 1)"),
        file(3, "PSX", "Zed (Japan) (Disc 2)"),
    ];
    let mut twice = twice;
    twice[1].path = "/other/Zed (Japan) (Disc 1).chd".into();
    let index = index_with(
        &twice,
        &dat,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    assert!(index.works[0].editions[0].duplicate_disc);
    assert_eq!(
        index.works[0].editions[0].playability,
        Playability::Incomplete
    );
}

#[test]
fn both_sides_of_a_disk_are_needed() {
    let names = ["Zed (Disk 1 Side A)", "Zed (Disk 1 Side B)"];
    let dat = evidence(&[("c", vec![entry(names[0], None), entry(names[1], None)])]);
    let games = all_verified(&names);
    let index = index_with(&games, &dat, Options::default());
    let edition = &index.works[0].editions[0];
    assert!(!edition.duplicate_disc);
    assert_eq!(edition.playability, Playability::Present);
}

fn arcade_evidence() -> Evidence {
    let mut evidence = Evidence::default();
    for (id, set, parent, game, complete) in [
        (1, "zed", None, true, true),
        (2, "zedu", Some("zed"), true, true),
        (3, "zedbios", None, false, true),
        (4, "other", None, true, true),
        (5, "zedj", Some("zed"), true, false),
    ] {
        evidence.arcade_files.insert(
            id,
            ArcadeSetFile {
                set_name: set.into(),
                complete,
                dependencies: Some(true),
            },
        );
        evidence.arcade_sets.insert(
            set.into(),
            ArcadeSet {
                description: Some(format!("Zed ({set})")),
                manufacturer: None,
                clone_of: parent.map(str::to_string),
                is_game: game,
                mame_version: "0.174".into(),
                content: Some(format!("digest-{set}")),
            },
        );
    }
    evidence
}

#[test]
fn arcade_uses_mame_data_only() {
    let games: Vec<GameInput> = (1..=6)
        .map(|id| file(id, "Arcade", "zed (Europe)"))
        .collect();
    for suggested in [false, true] {
        let index = index_with(
            &games,
            &arcade_evidence(),
            Options {
                suggested,
                ..Options::default()
            },
        );
        assert_eq!(index.works.len(), 1);
        let work = &index.works[0];
        assert_eq!(work.kind, WorkKind::Arcade);
        assert_eq!(work.editions.len(), 3);
        assert_eq!(shown_names(work), ["Zed (zed) [zed]"]);
        assert!(
            work.editions
                .iter()
                .all(|e| e.evidence == FileEvidence::ArcadeSet)
        );
        assert_eq!(index.alone_reason(3), Some(Alone::ArcadeNotAGame));
        assert_eq!(index.alone_reason(6), Some(Alone::ArcadeNotAudited));
    }
    // An incomplete parent gives way; two equal clones tie.
    let mut evidence = arcade_evidence();
    evidence.arcade_files.get_mut(&1).unwrap().complete = false;
    let index = index_with(&games, &evidence, Options::default());
    assert_eq!(shown_names(&index.works[0]), ["Zed (zedu) [zedu]"]);
    evidence.arcade_files.get_mut(&5).unwrap().complete = true;
    let index = index_with(&games, &evidence, Options::default());
    assert!(index.works[0].is_tie());
    // A loop in the data groups nothing.
    evidence.arcade_sets.get_mut("zed").unwrap().clone_of = Some("zedu".into());
    assert!(
        index_with(&games, &evidence, Options::default())
            .works
            .is_empty()
    );
}

#[test]
fn suggested_groups_are_separate_labelled_and_change_nothing_else() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let mut games = all_verified(&names);
    games.push(file(10, "Game Boy", "Zed (Japan)"));
    games.push(file(11, "Game Boy", "Zed (USA)"));
    games.push(file(12, "Game Boy", "Yak (USA)"));
    games.push(file(13, "Game Boy", "Yak (Europe)"));
    games.push(file(14, "Game Boy", "Just A Name"));
    let dat = family(&names);
    let off = index_with(&games, &dat, Options::default());
    assert_eq!(off.works.len(), 1);
    let on = index_with(
        &games,
        &dat,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    assert_eq!(on.works.len(), 2);
    let again = index_with(&games, &dat, Options::default());
    assert_eq!(again.systems, off.systems);
    let work = on.work(1).unwrap();
    assert_eq!(work.kind, WorkKind::Catalogue);
    // Name-only members never change the catalogue family's choice.
    assert_eq!(shown_names(work), shown_names(off.work(1).unwrap()));
    let japan = &work.editions[work.edition_of(10).unwrap()];
    assert_eq!(japan.evidence, FileEvidence::SuggestedName);
    let copy = work.edition_of(11).unwrap();
    assert_eq!(work.edition_of(2), Some(copy));
    let copy_file = work.editions[copy]
        .files
        .iter()
        .find(|f| f.game == 11)
        .unwrap();
    assert_eq!(copy_file.evidence, FileEvidence::SuspectedCopy);
    assert_eq!(work.editions[copy].evidence, FileEvidence::Verified);
    assert_eq!(
        work.editions[copy].content.len(),
        1,
        "a suspected copy anchors nothing"
    );
    assert_eq!(work.by_name(), 2);
    assert!(work.work_ref.is_some());
    let yak = on.work(12).unwrap();
    assert_eq!(yak.kind, WorkKind::Suggested);
    assert!(yak.work_ref.is_none());
    assert!(pin_for(yak, 0).is_err());
    assert_eq!(on.alone_reason(14), Some(Alone::UnclearName));
    let counts = &on.systems["Game Boy"];
    assert_eq!(counts.grouped[&FileEvidence::Verified], 2);
    assert_eq!(counts.grouped[&FileEvidence::SuspectedCopy], 1);
    assert_eq!(
        counts.files,
        counts.grouped.values().sum::<usize>() + counts.alone.values().sum::<usize>()
    );
}

#[test]
fn suggestions_respect_publishers_issues_spectrum_and_ambiguity() {
    let on = Options {
        suggested: true,
        ..Options::default()
    };
    let none = Evidence::default();
    let works = |names: &[&str], platform: &str| {
        let games: Vec<GameInput> = names
            .iter()
            .enumerate()
            .map(|(at, name)| file(at as i64, platform, name))
            .collect();
        index_with(&games, &none, on).works.len()
    };
    assert_eq!(
        works(
            &[
                "Zed (1986)(Pub)",
                "Zed (1986)(Pub)[a2]",
                "Zed (1986)(Pub)[cr]"
            ],
            "Amiga"
        ),
        1
    );
    assert_eq!(works(&["Zed (1986)(Pub)", "Zed (1986)(Other)"], "Amiga"), 0);
    assert_eq!(
        works(&["Mag (1987-05)(Pub)", "Mag (1987-06)(Pub)"], "Amiga"),
        0
    );
    assert_eq!(
        works(&["Zed (1986)(Pub)", "Zed (1986)(Pub)[a2]"], "ZX Spectrum"),
        0
    );
    assert_eq!(works(&["Zed", "Zed v2"], "Amiga"), 0);
    // A name that could mean two catalogue families joins neither.
    let dat = evidence(&[(
        "c",
        vec![entry("Zed (Europe)", None), entry("Zed (USA)", None)],
    )]);
    let mut games = all_verified(&["Zed (Europe)", "Zed (USA)"]);
    games.push(file(9, "Game Boy", "Zed (Japan)"));
    let index = index_with(&games, &dat, on);
    assert!(index.works.is_empty());
    assert_eq!(index.alone_reason(9), Some(Alone::Ambiguous));
}

fn pinned(work: &Work, name: &str) -> Pin {
    let at = work.editions.iter().position(|e| e.name == name).unwrap();
    let (work, edition) = pin_for(work, at).unwrap();
    Pin {
        id: "p".into(),
        work,
        edition,
        created_at: String::new(),
    }
}

#[test]
fn a_choice_applies_only_to_the_same_content_in_the_same_game() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let dat = family(&names);
    let games = all_verified(&names);
    let automatic = index_with(&games, &dat, Options::default());
    let pin = pinned(&automatic.works[0], names[1]);
    let index = build_index(&games, &dat, Options::default(), std::slice::from_ref(&pin));
    assert_eq!(shown_names(&index.works[0]), [names[1]]);
    assert_eq!(index.works[0].reason(), "You chose this version.");
    assert!(index.pin_problems.is_empty());

    let problem = |games: &[GameInput], dat: &Evidence, pins: &[Pin]| {
        let index = build_index(games, dat, Options::default(), pins);
        assert!(index.works.iter().all(|work| work.chosen.is_none()));
        assert!(!index.pin_problems.is_empty());
        index.pin_problems[0].reason
    };
    // The same name with other content.
    let mut changed = games.clone();
    changed[1].verified[0].sha1 = Some("f".repeat(40));
    assert!(problem(&changed, &dat, std::slice::from_ref(&pin)).contains("has changed"));
    // Gone from the library.
    assert!(problem(&games[..1], &dat, std::slice::from_ref(&pin)).contains("not in your library"));
    // The same content, now linked to another game.
    let mut moved_games = all_verified(&["Yak (Europe)", names[1]]);
    moved_games[1].verified[0] = games[1].verified[0].clone();
    let moved = family(&["Yak (Europe)", names[1]]);
    assert!(problem(&moved_games, &moved, std::slice::from_ref(&pin)).contains("different game"));
    // Two editions with the same content.
    let twins = ["Zed (Europe)", "Zed (USA)", "Zed (USA) (Alt)"];
    let mut twin_games = all_verified(&twins);
    twin_games[2].verified[0].sha1 = games[1].verified[0].sha1.clone();
    assert!(
        problem(&twin_games, &family(&twins), std::slice::from_ref(&pin)).contains("Two versions")
    );
    // Two choices for one game.
    let mut second = pinned(&automatic.works[0], names[0]);
    second.id = "q".into();
    assert!(problem(&games, &dat, &[pin.clone(), second]).contains("More than one"));
    // The one allowed follow: same content, same game, new catalogue name.
    let renamed = ["Zed (Europe)", "Zed (North America)"];
    let mut renamed_games = all_verified(&renamed);
    renamed_games[1].verified[0].sha1 = games[1].verified[0].sha1.clone();
    let index = build_index(
        &renamed_games,
        &family(&renamed),
        Options::default(),
        &[pin],
    );
    assert_eq!(shown_names(&index.works[0]), [renamed[1]]);
    assert_eq!(index.renamed_pins.len(), 1);
}

#[test]
fn an_arcade_choice_is_anchored_to_the_sets_members() {
    let games: Vec<GameInput> = (1..=5).map(|id| file(id, "Arcade", "x")).collect();
    let mut evidence = arcade_evidence();
    let automatic = index_with(&games, &evidence, Options::default());
    let pin = pinned(&automatic.works[0], "Zed (zedu) [zedu]");
    let index = build_index(
        &games,
        &evidence,
        Options::default(),
        std::slice::from_ref(&pin),
    );
    assert_eq!(shown_names(&index.works[0]), ["Zed (zedu) [zedu]"]);
    evidence.arcade_sets.get_mut("zedu").unwrap().content = Some("another".into());
    let index = build_index(&games, &evidence, Options::default(), &[pin]);
    assert_eq!(index.works[0].chosen, None);
    assert_eq!(index.pin_problems.len(), 1);
}

fn refs(root: &str, name: &str) -> (WorkRef, EditionRef) {
    (
        WorkRef {
            platform: "Game Boy".into(),
            kind: "catalogue".into(),
            catalogue: "C".into(),
            root: root.into(),
            root_id: None,
        },
        EditionRef {
            name: name.into(),
            content: vec![format!("sha1:{name}")],
        },
    )
}

#[test]
fn choices_are_saved_backed_up_private_and_forgotten_one_at_a_time() {
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("edition_preferences.json");
    assert_eq!(load_at(&path).unwrap(), preferences::Saved::default());
    let (zed, usa) = refs("Zed", "Zed (USA)");
    let (yak, yak_usa) = refs("Yak", "Yak (USA)");
    set_at(&path, &zed, &usa).unwrap();
    set_at(&path, &yak, &yak_usa).unwrap();
    let (_, japan) = refs("Zed", "Zed (Japan)");
    let saved = set_at(&path, &zed, &japan).unwrap();
    assert_eq!(saved.pins.len(), 2);
    assert_eq!(load_at(&path).unwrap(), saved);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let backups = std::fs::read_dir(path.with_extension("backups"))
        .unwrap()
        .count();
    assert_eq!(backups, 2, "each replaced file is kept");
    let saved = clear_at(&path, &zed).unwrap();
    assert_eq!(saved.pins.len(), 1);
    assert_eq!(saved.pins[0].work, yak);
    // Nothing to forget: nothing written.
    let before = std::fs::read(&path).unwrap();
    clear_at(&path, &zed).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    for turn in 0..30 {
        set_at(&path, &zed, &refs("Zed", &format!("Zed {turn}")).1).unwrap();
    }
    let backups = std::fs::read_dir(path.with_extension("backups"))
        .unwrap()
        .count();
    assert_eq!(backups, 20);
}

#[test]
fn unknown_fields_survive_and_unreadable_or_newer_files_are_never_written() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("edition_preferences.json");
    let (zed, usa) = refs("Zed", "Zed (USA)");
    set_at(&path, &zed, &usa).unwrap();
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["profiles"] = serde_json::json!({"global": {"later": true}});
    value["pins"][0]["note"] = "kept".into();
    std::fs::write(&path, value.to_string()).unwrap();
    let (yak, yak_usa) = refs("Yak", "Yak (USA)");
    set_at(&path, &yak, &yak_usa).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(after["profiles"], value["profiles"]);
    assert_eq!(after["pins"][0]["note"], "kept");

    value["version"] = 2.into();
    for contents in [
        value.to_string(),
        "{".into(),
        "[]".into(),
        r#"{"format":"other","version":1}"#.into(),
        r#"{"format":"emuwiz-edition-preferences","version":1,"pins":[{"id":3}]}"#.into(),
    ] {
        std::fs::write(&path, &contents).unwrap();
        assert!(set_at(&path, &zed, &usa).is_err(), "{contents}");
        assert!(clear_at(&path, &zed).is_err(), "{contents}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    }
    std::fs::write(&path, value.to_string()).unwrap();
    let newer = load_at(&path).unwrap();
    assert!(newer.read_only && newer.pins.len() == 1);
    // A link is never followed.
    std::fs::remove_file(&path).unwrap();
    let target = folder.path().join("target");
    std::fs::write(&target, "x").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(set_at(&path, &zed, &usa).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
}

#[test]
fn bad_dumps_rank_below_good_ones() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let mut games = vec![entry(names[0], None), entry(names[1], Some(names[0]))];
    games[0].roms = vec![DatRomEntry {
        status: Some("baddump".into()),
        ..games[0].roms[0].clone()
    }];
    let index = index_with(
        &all_verified(&names),
        &evidence(&[("c", games)]),
        Options::default(),
    );
    assert_eq!(shown_names(&index.works[0]), [names[1]]);
}

#[test]
fn arcade_descriptions_state_only_what_they_say() {
    use super::arcade::arcade_tokens;
    let facts = |text: &str, maker: &str| arcade_tokens(text, Some(maker));
    assert_eq!(facts("Zed (Japan set 1)", "X").regions, ["Japan"]);
    assert_eq!(facts("Zed (US set 1)", "X").regions, ["USA"]);
    assert_eq!(facts("Zed (Euro 930914)", "X").regions, ["Europe"]);
    let world = facts("Zed: The Return (World 910522)", "X");
    assert_eq!(world.regions, ["World"]);
    assert!(world.languages.is_empty(), "not stated");
    assert!(world.revision > facts("Zed (World 910318)", "X").revision);
    assert_eq!(facts("Zed (English, set 2)", "X").languages, ["En"]);
    assert_eq!(facts("Zed (German)", "X").languages, ["De"]);
    assert_eq!(
        facts("Zed (bootleg)", "bootleg").class,
        EditionClass::Pirate
    );
    assert_eq!(
        facts("Zed (set 2)", "bootleg (Who)").class,
        EditionClass::Pirate
    );
    assert_eq!(facts("Zed (hack)", "X").class, EditionClass::Hack);
    assert_eq!(
        facts("Zed (prototype)", "X").class,
        EditionClass::PreRelease
    );
    assert_eq!(
        facts("Zed (Midway)", "Namco (Midway license)").class,
        EditionClass::Official
    );
    assert_eq!(facts("Zed (ver EAA)", "Konami").regions, ["Europe"]);
    assert!(facts("Zed (ver EAA)", "Other").regions.is_empty());
    assert!(
        facts("Zed Usability World", "X").regions.is_empty(),
        "titles are not facts"
    );
    for odd in ["", "(", "Zed (", "Zed )(", "Zed (é ver é)"] {
        let _ = facts(odd, "");
    }
}

/// A family with the given sets: (set, description, maker). The first is the parent.
fn arcade_family(sets: &[(&str, &str, &str)]) -> (Vec<GameInput>, Evidence) {
    let mut evidence = Evidence::default();
    let mut games = Vec::new();
    for (at, (set, description, maker)) in sets.iter().enumerate() {
        let id = at as i64 + 1;
        games.push(file(id, "Arcade", set));
        evidence.arcade_files.insert(
            id,
            ArcadeSetFile {
                set_name: set.to_string(),
                complete: true,
                dependencies: Some(true),
            },
        );
        evidence.arcade_sets.insert(
            set.to_string(),
            ArcadeSet {
                description: Some(description.to_string()),
                manufacturer: Some(maker.to_string()),
                clone_of: (at > 0).then(|| sets[0].0.to_string()),
                is_game: true,
                mame_version: "0.174".into(),
                content: Some(format!("digest-{set}")),
            },
        );
    }
    (games, evidence)
}

fn arcade_winner(sets: &[(&str, &str, &str)]) -> String {
    let (games, evidence) = arcade_family(sets);
    let index = index_with(&games, &evidence, Options::default());
    let names = shown_names(&index.works[0]).join(" + ");
    assert!(!names.contains(" + "), "{names}");
    names
}

#[test]
fn an_arcade_parent_is_a_tie_breaker_only() {
    const JAPAN: (&str, &str, &str) = ("zed", "Zed (Japan)", "X");
    // A Japanese parent gives way to an English or European clone.
    for clone in [
        "Zed (World)",
        "Zed (Euro)",
        "Zed (US)",
        "Zed (English)",
        "Zed (Export, UK)",
    ] {
        assert_eq!(
            arcade_winner(&[JAPAN, ("zedc", clone, "X")]),
            format!("{clone} [zedc]")
        );
    }
    // Europe, World, USA in that order.
    assert_eq!(
        arcade_winner(&[
            JAPAN,
            ("a", "Zed (US)", "X"),
            ("b", "Zed (World)", "X"),
            ("c", "Zed (Euro)", "X")
        ]),
        "Zed (Euro) [c]"
    );
    // Never to a bootleg, hack or prototype of a better region.
    for (clone, maker) in [
        ("Zed (Euro, bootleg)", "bootleg"),
        ("Zed (World, hack)", "X"),
        ("Zed (US, prototype)", "X"),
    ] {
        assert_eq!(
            arcade_winner(&[JAPAN, ("zedc", clone, maker)]),
            "Zed (Japan) [zed]"
        );
    }
    // Equal by every preference: the parent, whatever its place.
    assert_eq!(
        arcade_winner(&[
            ("zed", "Zed (World, set 1)", "X"),
            ("z2", "Zed (World, set 2)", "X")
        ]),
        "Zed (World, set 1) [zed]"
    );
    // An unmarked general release is not displaced by a Japanese clone.
    assert_eq!(
        arcade_winner(&[("zed", "Zed", "X"), ("zedj", "Zed (Japan)", "X")]),
        "Zed [zed]"
    );
    assert_eq!(
        arcade_winner(&[
            JAPAN,
            ("a", "Zed (World 910318)", "X"),
            ("b", "Zed (World 910522)", "X")
        ]),
        "Zed (World 910522) [b]"
    );
    // Two clones nothing separates: both shown, not the Japanese parent.
    let (games, evidence) = arcade_family(&[
        JAPAN,
        ("a", "Zed (US set 1)", "X"),
        ("b", "Zed (US set 2)", "X"),
    ]);
    let index = index_with(&games, &evidence, Options::default());
    assert_eq!(
        shown_names(&index.works[0]),
        ["Zed (US set 1) [a]", "Zed (US set 2) [b]"]
    );
}

const LISTXML: &str = r#"<?xml version="1.0"?>
<!DOCTYPE mame [<!ELEMENT mame (machine+)>]>
<mame build="0.264 (test)" debug="no">
<machine name="zed"><description>Zed</description>
 <rom name="a" sha1="0000000000000000000000000000000000000001"/>
 <driver status="good" emulation="good"/></machine>
<machine name="zedw" cloneof="zed" romof="zed"><description>Zed</description>
 <rom name="a" merge="a" sha1="0000000000000000000000000000000000000001"/>
 <rom name="b" sha1="0000000000000000000000000000000000000002"/>
 <rom name="lost" status="nodump"/>
 <rom name="maybe" optional="yes" sha1="0000000000000000000000000000000000000009"/>
 <device_ref name="chip"/><driver status="imperfect" emulation="good"/></machine>
<machine name="zedu" cloneof="zed" romof="zed"><rom name="c" sha1="0000000000000000000000000000000000000003"/>
 <disk name="zeddisk" sha1="0000000000000000000000000000000000000004"/><driver status="good"/></machine>
<machine name="zedbad" cloneof="zed"><driver status="preliminary"/></machine>
<machine name="neo" isbios="yes"><biosset name="eu" default="yes"/><biosset name="jp"/>
 <rom name="e" bios="eu" sha1="0000000000000000000000000000000000000005"/>
 <rom name="j" bios="jp" sha1="0000000000000000000000000000000000000006"/></machine>
<machine name="neogame" romof="neo"><biosset name="eu" default="yes"/><biosset name="jp"/>
 <rom name="e" bios="eu" sha1="0000000000000000000000000000000000000005"/>
 <rom name="j" bios="jp" sha1="0000000000000000000000000000000000000006"/><driver status="good"/></machine>
<machine name="chip" isdevice="yes" runnable="no"><rom name="d" sha1="0000000000000000000000000000000000000007"/></machine>
</mame>"#;

fn sha(last: u8) -> arcade::Sha1 {
    let mut sha1 = [0; 20];
    sha1[19] = last;
    sha1
}

fn held(sets: &[(&str, &[u8])]) -> HashMap<String, arcade::SetFiles> {
    const NAMES: [&str; 8] = ["", "a", "b", "c", "", "e", "j", "d"];
    sets.iter()
        .map(|(set, roms)| {
            let files = roms
                .iter()
                .map(|rom| (NAMES[*rom as usize].to_string(), Some(sha(*rom))))
                .collect();
            (set.to_string(), files)
        })
        .collect()
}

fn recorded_at(
    folder: &std::path::Path,
    held: &HashMap<String, arcade::SetFiles>,
) -> HashMap<String, arcade::Recorded> {
    held.iter()
        .map(|(set, files)| {
            let recorded = arcade::Recorded {
                folder: folder.to_path_buf(),
                files: files.clone(),
            };
            (set.clone(), recorded)
        })
        .collect()
}

#[test]
fn the_installed_mame_decides_what_a_set_needs() {
    use super::arcade::{Holdings, InstalledMame};
    use crate::bounded_paths::PathGate;
    let mame = InstalledMame::parse(LISTXML.as_bytes()).unwrap();
    assert_eq!(mame.version, "0.264");
    assert!(
        InstalledMame::parse(&LISTXML.as_bytes()[..900]).is_err(),
        "truncated"
    );
    assert!(InstalledMame::parse(&b"<mame build='x'></mame>"[..]).is_err());
    let folder = tempfile::tempdir().unwrap();
    let roots = [folder.path().to_path_buf()];
    let gate = PathGate::new();
    let check = |set: &str, held: &HashMap<_, _>| {
        let recorded = recorded_at(folder.path(), held);
        mame.check_set(set, &roots, &Holdings::new(&recorded, &gate))
            .unwrap()
    };

    let parent_and_clone = held(&[("zed", &[1]), ("zedw", &[2]), ("chip", &[7])]);
    let clone = check("zedw", &parent_and_clone);
    assert!(clone.can_play() && clone.imperfect, "{clone:?}");
    // The parent and device it takes files from are named.
    assert_eq!(clone.uses.iter().collect::<Vec<_>>(), ["chip", "zed"]);
    // Without its parent it cannot play, however complete it is by itself.
    let alone = check("zedw", &held(&[("zedw", &[2]), ("chip", &[7])]));
    assert_eq!((alone.missing_roms, alone.can_play()), (1, false));
    // Without the device's ROM either.
    assert_eq!(
        check("zedw", &held(&[("zed", &[1]), ("zedw", &[2])])).missing_roms,
        1
    );
    // A folder that is there but was never checksummed is said to be unchecked.
    std::fs::create_dir(folder.path().join("chip")).unwrap();
    let files = held(&[("zed", &[1]), ("zedw", &[2])]);
    assert_eq!(check("zedw", &files).missing_roms, 1, "an empty folder");
    std::fs::write(folder.path().join("chip/d"), "x").unwrap();
    let unchecked = check("zedw", &files);
    assert!(unchecked.can_play());
    assert_eq!(unchecked.unchecked.iter().collect::<Vec<_>>(), ["chip"]);
    // A CHD must be there.
    let disk = check("zedu", &held(&[("zedu", &[3])]));
    assert_eq!(disk.missing_disks, ["zeddisk"]);
    assert!(!disk.can_play());
    std::fs::create_dir(folder.path().join("zedu")).unwrap();
    std::fs::write(folder.path().join("zedu/zeddisk.chd"), "x").unwrap();
    let disk = check("zedu", &held(&[("zedu", &[3])]));
    assert!(disk.can_play() && disk.disks_present == 1);
    // A zip's own file list answers by CRC, then by name.
    let zipped = |crc: &str, inside: &str| {
        let path = folder.path().join("bios.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file(inside, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, b"x").unwrap();
        zip.finish().unwrap();
        let xml = format!(
            r#"<mame build="1"><machine name="g" romof="bios"><rom name="r" crc="{crc}" sha1="0000000000000000000000000000000000000001"/></machine></mame>"#
        );
        InstalledMame::parse(xml.as_bytes())
            .unwrap()
            .check_set("g", &roots, &Holdings::new(&HashMap::new(), &gate))
            .unwrap()
    };
    let right = zipped("8cdc1683", "other"); // the CRC of "x"
    assert!(right.can_play() && right.unchecked.is_empty());
    assert!(right.uses.contains("bios"));
    assert_eq!(zipped("00000001", "R").differing_roms, 1);
    assert_eq!(zipped("00000001", "other").missing_roms, 1);
    std::fs::write(folder.path().join("bios.zip"), "not a zip").unwrap();
    // Only the default BIOS version's files are needed.
    assert!(check("neogame", &held(&[("neogame", &[]), ("neo", &[5])])).can_play());
    assert!(!check("neogame", &held(&[("neogame", &[]), ("neo", &[6])])).can_play());
    // A file with other contents is not a missing one: MAME warns and starts.
    let mut other = held(&[("zed", &[1]), ("zedw", &[2])]);
    other
        .get_mut("zed")
        .unwrap()
        .insert("a".into(), Some(sha(99)));
    let differs = check("zed", &other);
    assert!(differs.can_play());
    assert_eq!((differs.differing_roms, differs.missing_roms), (1, 0));
    // Never checksummed: unchecked, neither right nor wrong.
    other.get_mut("zed").unwrap().insert("a".into(), None);
    let unknown = check("zed", &other);
    assert_eq!((unknown.differing_roms, unknown.unchecked.len()), (0, 1));
    // The right contents under another name are not found by MAME.
    other.insert("zed".into(), [("renamed".to_string(), Some(sha(1)))].into());
    assert_eq!(check("zed", &other).missing_roms, 1);
    // Logic-chip data is told apart.
    let chip = InstalledMame::parse(
        &br#"<mame build="1"><machine name="p"><rom name="x" region="bplds" sha1="0000000000000000000000000000000000000001"/></machine></mame>"#[..],
    )
    .unwrap();
    let files = HashMap::from([("p".to_string(), [("x".to_string(), Some(sha(2)))].into())]);
    let files = recorded_at(folder.path(), &files);
    let pld = chip
        .check_set("p", &roots, &Holdings::new(&files, &gate))
        .unwrap();
    assert_eq!((pld.differing_chips, pld.differing_roms), (1, 0));
    // Unknown, not working, not a game.
    assert!(!check("gone", &held(&[("gone", &[1])])).known);
    assert!(check("zedbad", &held(&[("zedbad", &[])])).not_working);
    assert!(!check("neo", &held(&[("neo", &[5])])).can_play());
}

#[test]
fn arcade_playability_comes_before_every_preference() {
    use super::arcade::ArcadeCheck;
    let (games, mut evidence) = arcade_family(&[
        ("zed", "Zed (Japan)", "X"),
        ("zede", "Zed (Euro)", "X"),
        ("zedu", "Zed (US)", "X"),
    ]);
    let plays = ArcadeCheck {
        known: true,
        runnable: true,
        ..ArcadeCheck::default()
    };
    let shown = |evidence: &Evidence| {
        let index = index_with(&games, evidence, Options::default());
        let names: Vec<String> = shown_names(&index.works[0])
            .into_iter()
            .map(str::to_string)
            .collect();
        (names.join(" + "), index.works[0].clone())
    };
    // The catalogue audits all three complete; the installed MAME disagrees.
    evidence.installed_mame = Some("0.264".into());
    for id in 1..=3 {
        evidence.arcade_checks.insert(id, plays.clone());
    }
    assert_eq!(shown(&evidence).0, "Zed (Euro) [zede]");
    for broken in [
        ArcadeCheck {
            differing_roms: 1,
            ..plays.clone()
        },
        ArcadeCheck {
            missing_roms: 1,
            ..plays.clone()
        },
        ArcadeCheck {
            missing_disks: vec!["d".into()],
            ..plays.clone()
        },
        ArcadeCheck {
            not_working: true,
            ..plays.clone()
        },
        ArcadeCheck {
            seen_failing: true,
            ..plays.clone()
        },
        ArcadeCheck::default(),
    ] {
        evidence.arcade_checks.insert(2, broken);
        let (names, work) = shown(&evidence);
        assert_eq!(names, "Zed (US) [zedu]");
        // Still there, with a reason.
        let europe = work.edition_of(2).unwrap();
        assert!(work.not_chosen(europe).is_some());
    }
    // Files that were never checked are not proof either.
    evidence.arcade_checks.insert(
        2,
        ArcadeCheck {
            unchecked: ["neo".to_string()].into(),
            ..plays.clone()
        },
    );
    assert_eq!(shown(&evidence).0, "Zed (US) [zedu]");
    // Different logic-chip data alone does not demote an original.
    evidence.arcade_checks.insert(
        2,
        ArcadeCheck {
            differing_chips: 1,
            ..plays.clone()
        },
    );
    assert_eq!(shown(&evidence).0, "Zed (Euro) [zede]");
    evidence.arcade_checks.insert(2, ArcadeCheck::default());
    // Nothing else plays: the Japanese parent does.
    evidence.arcade_checks.insert(3, ArcadeCheck::default());
    assert_eq!(shown(&evidence).0, "Zed (Japan) [zed]");
    // MAME not asked: the catalogue audit's own dependencies count instead.
    evidence.installed_mame = None;
    evidence.arcade_checks.clear();
    evidence.arcade_files.get_mut(&2).unwrap().dependencies = Some(false);
    assert_eq!(shown(&evidence).0, "Zed (US) [zedu]");
}

#[cfg(unix)]
#[test]
fn the_installed_mame_is_only_asked_for_machine_data() {
    use super::arcade::InstalledMame;
    use std::os::unix::fs::PermissionsExt;
    let folder = tempfile::tempdir().unwrap();
    let xml = folder.path().join("data.xml");
    std::fs::write(&xml, LISTXML).unwrap();
    let log = folder.path().join("args");
    let fake = folder.path().join("mame");
    let script = |tail: &str| {
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n{tail}\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    script(&format!("cat '{}'", xml.display()));
    let mame = InstalledMame::query(&fake, &|| false).unwrap();
    assert_eq!(mame.version, "0.264");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "-noreadconfig -nowriteconfig -listxml"
    );
    script(&format!("cat '{}'; exit 3", xml.display()));
    assert!(InstalledMame::query(&fake, &|| false).is_err());
    // A process left holding the output never holds the answer up for good.
    script("setsid sleep 30 & exit 0");
    let started = std::time::Instant::now();
    let calls = std::cell::Cell::new(0);
    let after_a_while = || {
        calls.set(calls.get() + 1);
        calls.get() > 20
    };
    assert!(InstalledMame::query(&fake, &after_a_while).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
    script("sleep 30");
    let started = std::time::Instant::now();
    assert!(InstalledMame::query(&fake, &|| true).is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(InstalledMame::query(&folder.path().join("absent"), &|| false).is_err());
}

#[cfg(unix)]
#[test]
fn a_moment_of_lock_contention_never_loses_a_choice() {
    use std::os::fd::AsRawFd;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("edition_preferences.json");
    let (zed, usa) = refs("Zed", "Zed (USA)");
    let hold = || {
        let file = std::fs::File::create(path.with_extension("lock")).unwrap();
        // SAFETY: the descriptor is open.
        assert_eq!(unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) }, 0);
        file
    };
    // What a process being started does: holds the lock briefly.
    let held = hold();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        drop(held);
    });
    set_at(&path, &zed, &usa).unwrap();
    release.join().unwrap();
    assert_eq!(load_at(&path).unwrap().pins.len(), 1);
    // Another window that keeps it is said so, and nothing is written.
    let _held = hold();
    let before = std::fs::read(&path).unwrap();
    let error = clear_at(&path, &zed).unwrap_err();
    assert!(error.contains("Try again"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn a_group_only_names_make_is_suggested_even_around_a_verified_file() {
    let names = ["Zed (Europe)"];
    let games = [
        verified(1, "Game Boy", "c", "Zed (Europe)"),
        file(2, "Game Boy", "Zed (Japan)"),
    ];
    let dat = family(&names);
    let off = index_with(&games, &dat, Options::default());
    assert!(off.works.is_empty());
    let on = index_with(
        &games,
        &dat,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    let work = on.work(1).unwrap();
    assert_eq!(work.kind, WorkKind::Suggested);
    assert!(work.work_ref.is_none() && work.by_name() == 1);
    assert_eq!(on.systems["Game Boy"].catalogue_families, 0);
    assert_eq!(on.systems["Game Boy"].suggested_groups, 1);
    assert_eq!(shown_names(work), ["Zed (Europe)"]);
    assert!(work.reason().contains("only version verified"));
}

#[test]
fn file_lookups_stop_when_asked_or_late_and_never_give_half_an_answer() {
    use super::load::{Unfinished, check_sets};
    use std::time::{Duration, Instant};
    let sets = || [(1, "a"), (2, "b"), (3, "c")].into_iter();
    let later = Instant::now() + Duration::from_secs(60);
    let done = std::cell::Cell::new(0);
    let look = |_: i64, _: &str| {
        done.set(done.get() + 1);
        Some(())
    };
    assert_eq!(check_sets(sets(), later, &|| false, look).unwrap().len(), 3);
    done.set(0);
    let stopped = check_sets(sets(), later, &|| done.get() == 1, look);
    assert_eq!((stopped, done.get()), (Err(Unfinished::Stopped), 1));
    done.set(0);
    let late = check_sets(sets(), Instant::now(), &|| false, look);
    assert_eq!((late, done.get()), (Err(Unfinished::Late), 0));
    let silent = check_sets(sets(), later, &|| false, |id, _| (id != 2).then_some(()));
    assert_eq!(silent, Err(Unfinished::NoAnswer));
}

#[test]
fn a_lookup_that_never_returns_is_given_up_late_or_when_asked() {
    use super::load::{Unfinished, apart};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let soon = || Instant::now() + Duration::from_millis(100);
    let later = || Instant::now() + Duration::from_secs(60);
    let short = Duration::from_millis(50);
    for cancel in [false, true] {
        let earlier = Arc::new(AtomicBool::new(false));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let told = Arc::new(AtomicBool::new(false));
        let seen = told.clone();
        let started = Instant::now();
        let deadline = if cancel { later() } else { soon() };
        let answer = apart(&earlier, short, deadline, &|| cancel, move |stop| {
            let _ = held.recv();
            seen.store(stop.load(Ordering::Relaxed), Ordering::Release);
            Ok(())
        });
        let wanted = if cancel {
            Unfinished::Stopped
        } else {
            Unfinished::Late
        };
        assert_eq!(answer, Err(wanted));
        // While it has not come back no other thread is started, and the
        // caller still gets its answer.
        let next = apart(&earlier, short, later(), &|| false, |_| Ok(1));
        assert_eq!(next, Err(Unfinished::NoAnswer));
        let stopped = apart(&earlier, Duration::from_secs(60), later(), &|| true, |_| {
            Ok(1)
        });
        assert_eq!(stopped, Err(Unfinished::Stopped));
        assert!(started.elapsed() < Duration::from_secs(20));
        // Once it has, checks work again.
        release.send(()).unwrap();
        let next = apart(
            &earlier,
            Duration::from_secs(20),
            later(),
            &|| false,
            |_| Ok(2),
        );
        assert_eq!(next, Ok(2));
        assert!(told.load(Ordering::Acquire), "the work was told to stop");
    }
    // Work that fails is no answer, and does not block the next.
    let earlier = Arc::new(AtomicBool::new(false));
    let failed = apart(&earlier, short, later(), &|| false, |_| -> Result<(), _> {
        std::panic::resume_unwind(Box::new(()))
    });
    assert_eq!(failed, Err(Unfinished::NoAnswer));
    let next = apart(
        &earlier,
        Duration::from_secs(20),
        later(),
        &|| false,
        |_| Ok(3),
    );
    assert_eq!(next, Ok(3));
}

#[test]
fn arcade_files_count_only_where_a_launch_would_look() {
    use super::arcade::InstalledMame;
    use super::load::{MameFile, MameSetup, Unfinished, arcade_checks, recorded_sets};
    use crate::bounded_paths::PathGate;
    use crate::repair::duplicate_storage::StorageMap;
    use std::time::{Duration, Instant};
    let mame = InstalledMame::parse(LISTXML.as_bytes()).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let base = folder.path().canonicalize().unwrap();
    let [mine, other, extra] = ["mine", "other", "extra"].map(|name| {
        std::fs::create_dir(base.join(name)).unwrap();
        base.join(name)
    });
    // The clone is in one folder; its parent and device, and the CHD of
    // another set, only in an unrelated one.
    for set in ["zedw", "zedu"] {
        std::fs::create_dir(mine.join(set)).unwrap();
    }
    std::fs::write(mine.join("zedw/b"), "x").unwrap();
    std::fs::write(mine.join("zedu/c"), "x").unwrap();
    let fill = |root: &std::path::Path| {
        for file in ["zed/a", "chip/d", "zedu/zeddisk.chd"] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
    };
    fill(&other);
    let files = [
        (1, "zedw".to_string()),
        (2, "zedu".to_string()),
        (9, "zed".to_string()),
    ];
    let setup = |is_folder: bool, extras: &[&std::path::Path]| MameSetup {
        extras: extras.iter().map(|path| path.to_path_buf()).collect(),
        files: [(1, "zedw"), (2, "zedu")]
            .map(|(id, set)| {
                let path = mine.join(set);
                (id, MameFile { path, is_folder })
            })
            .into(),
        ..MameSetup::default()
    };
    let later = Instant::now() + Duration::from_secs(60);
    let run = |setup: &MameSetup, recorded: &HashMap<_, _>, gate: &PathGate| {
        arcade_checks(&mame, recorded, setup, &files, gate, later, &|| false)
    };
    let local = PathGate::new();
    let none = HashMap::new();
    let checks = run(&setup(true, &[]), &none, &local).unwrap();
    assert_eq!((checks[&1].missing_roms, checks[&1].can_play()), (2, false));
    assert_eq!(checks[&2].missing_disks, ["zeddisk"]);
    // A file the library does not list has no launch to speak of.
    assert!(!checks.contains_key(&9));
    // Checksums recorded in the unrelated folder do not count either.
    let everything = held(&[("zed", &[1]), ("zedw", &[2]), ("chip", &[7])]);
    let places = |chip: &std::path::Path| {
        HashMap::from([
            ("zed".to_string(), Some(other.join("zed"))),
            ("zedw".to_string(), Some(mine.join("zedw"))),
            ("chip".to_string(), Some(chip.join("chip"))),
        ])
    };
    let all = std::collections::HashSet::from(["zed", "zedw", "chip"]);
    let recorded = recorded_sets(everything.clone(), places(&other), &all);
    assert_eq!(recorded.len(), 3);
    let checks = run(&setup(true, &[]), &recorded, &local).unwrap();
    assert_eq!((checks[&1].missing_roms, checks[&1].can_play()), (2, false));
    // A configured extra folder is searched for a set folder...
    let checks = run(&setup(true, &[&other]), &recorded, &local).unwrap();
    assert!(checks[&1].can_play() && checks[&1].unchecked.is_empty());
    assert!(checks[&2].can_play());
    // ...but not for an archive, which is launched without them.
    let checks = run(&setup(false, &[&other]), &recorded, &local).unwrap();
    assert!(!checks[&1].can_play() && !checks[&2].can_play());
    // One that is not a folder, or not absolute, is not searched.
    let bad = [std::path::Path::new("other"), &base.join("gone")];
    assert!(!run(&setup(true, &bad), &recorded, &local).unwrap()[&1].can_play());
    // Recorded checksums of a set in two places, not held, or under another
    // name than MAME looks for, are not used: what is there is unchecked.
    let mut twice = places(&other);
    twice.insert("chip".into(), None);
    for (places, held) in [
        (twice, all.clone()),
        (
            places(&other),
            std::collections::HashSet::from(["zed", "zedw"]),
        ),
        (
            HashMap::from([("chip".to_string(), Some(other.join("Chip.zip")))]),
            all.clone(),
        ),
    ] {
        let recorded = recorded_sets(everything.clone(), places, &held);
        assert!(!recorded.contains_key("chip"));
        let check = &run(&setup(true, &[&other]), &recorded, &local).unwrap()[&1];
        assert!(check.unchecked.contains("chip"), "{check:?}");
    }
    // Storage that does not answer: no check at all, whichever folder it is.
    let table = |mounted: &std::path::Path| {
        format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {} rw - nfs4 server:/x rw\n",
            mounted.display()
        )
    };
    for silent in [&mine, &extra] {
        let gate = PathGate::with(
            StorageMap::from_mountinfo(&table(silent)),
            Duration::from_millis(100),
            Duration::from_secs(5),
        );
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(gate.ask(silent, move || held.recv().is_ok()), None);
        let setup = setup(true, &[&extra]);
        assert_eq!(run(&setup, &none, &gate), Err(Unfinished::NoAnswer));
        drop(release);
    }
}

#[test]
fn an_arcade_copy_counts_by_itself_and_one_not_checked_is_uncertain() {
    use super::arcade::ArcadeCheck;
    use crate::playing_library::one_per_game::Playability;
    let (mut games, mut evidence) = arcade_family(&[("zed", "Zed (Japan)", "X")]);
    let mut copy = file(7, "Arcade", "zed");
    copy.path = "/z/elsewhere/zed".into();
    games.push(copy);
    let entry = evidence.arcade_files[&1].clone();
    evidence.arcade_files.insert(7, entry);
    evidence.installed_mame = Some("0.264".into());
    let plays = ArcadeCheck {
        known: true,
        runnable: true,
        ..ArcadeCheck::default()
    };
    let broken = ArcadeCheck {
        missing_roms: 1,
        ..plays.clone()
    };
    let shown = |games: &[GameInput], evidence: &Evidence| {
        let index = index_with(games, evidence, Options::default());
        let edition = &index.works[0].editions[0];
        (edition.first_game(), edition.playability)
    };
    // The copy whose own launch finds its files leads and gives the answer.
    evidence.arcade_checks = [(1, broken.clone()), (7, plays.clone())].into();
    assert_eq!(shown(&games, &evidence), (7, Playability::Present));
    // One that is away does not speak for the one that is here.
    games[1].missing = true;
    assert_eq!(shown(&games, &evidence), (1, Playability::Incomplete));
    // Never checked is never a yes.
    evidence.arcade_checks.clear();
    assert_eq!(shown(&games, &evidence), (1, Playability::Uncertain));
    // A copy in a mounted archive stays behind, and lends nothing.
    games[1].missing = false;
    games[1].virtual_path = true;
    evidence.arcade_checks = [(1, broken), (7, plays)].into();
    assert_eq!(shown(&games, &evidence), (1, Playability::Incomplete));
    // MAME not asked: the catalogue's completeness of the copy that leads.
    games[1].virtual_path = false;
    evidence.installed_mame = None;
    evidence.arcade_checks.clear();
    evidence.arcade_files.get_mut(&1).unwrap().complete = false;
    assert_eq!(shown(&games, &evidence), (7, Playability::Present));
}

fn sized(id: i64, platform: &str, path: &str, size: u64) -> GameInput {
    let path = std::path::PathBuf::from(path);
    GameInput {
        id,
        file_stem: path.file_stem().unwrap().to_string_lossy().into_owned(),
        path,
        platform: Some(platform.into()),
        missing: false,
        unavailable: false,
        size: Some(size),
        virtual_path: false,
        verified: Vec::new(),
        verified_serials: Vec::new(),
        release_qualifiers: Vec::new(),
    }
}

fn suggested(games: &[GameInput], evidence: &Evidence) -> EditionIndex {
    let off = index_with(games, evidence, Options::default());
    let on = index_with(
        games,
        evidence,
        Options {
            suggested: true,
            ..Options::default()
        },
    );
    // What the catalogues say is never changed by suggestions.
    for work in &off.works {
        let first = work.editions[0].first_game();
        let same = on.work(first).unwrap();
        assert_eq!(
            (same.kind, shown_names(same)),
            (work.kind, shown_names(work))
        );
    }
    let files: usize = on.works.iter().map(Work::file_count).sum();
    assert_eq!(
        files + on.alone.len(),
        games.len(),
        "no file is lost or repeated"
    );
    on
}

fn together(index: &EditionIndex, left: i64, right: i64) -> bool {
    index.work_index(left).is_some() && index.work_index(left) == index.work_index(right)
}

fn evidence_of(index: &EditionIndex, game: i64) -> FileEvidence {
    index
        .work(game)
        .unwrap()
        .editions
        .iter()
        .flat_map(|edition| &edition.files)
        .find(|file| file.game == game)
        .unwrap()
        .evidence
}

#[test]
fn a_copy_that_can_be_reached_leads_and_storage_that_is_away_is_not_missing() {
    let gba = "Game Boy Advance";
    let mut games = vec![
        sized(1, gba, "/a/Zed (USA).gba", 10),
        sized(2, gba, "/b/Zed (USA).gba", 10),
        sized(3, gba, "/c/Zed (USA).gba", 10),
        sized(4, gba, "/d/Zed (Japan).gba", 10),
    ];
    (games[0].missing, games[0].unavailable) = (true, true);
    games[1].missing = true;
    let on = suggested(&games, &Evidence::default());
    let work = on.work(1).unwrap();
    let counts = |work: &Work| {
        (
            work.here_count(),
            work.unavailable_count(),
            work.missing_count(),
        )
    };
    assert_eq!(counts(work), (2, 1, 1));
    let usa = work.edition_of(1).unwrap();
    let order: Vec<i64> = work.editions[usa].files.iter().map(|f| f.game).collect();
    assert_eq!(order, [3, 1, 2], "there, then away, then gone");
    let counts = &on.systems[gba];
    assert_eq!((counts.missing, counts.unavailable), (1, 1));
    // Nothing of the preferred version can be reached: the other one leads.
    (games[2].missing, games[2].unavailable) = (true, true);
    let on = suggested(&games, &Evidence::default());
    let work = on.work(1).unwrap();
    assert_eq!(work.shown(), [work.edition_of(4).unwrap()]);
}

#[test]
fn same_name_files_are_copies_by_name_and_never_called_identical() {
    let gb = "Game Boy Advance";
    let mut games = vec![
        sized(1, gb, "/a/No Region Name.gba", 10),
        sized(2, gb, "/b/no region  name.gba", 10),
        sized(3, gb, "/c/No Region Name.zip", 7),
        sized(4, gb, "/d/Other Name.gba", 10),
        sized(5, gb, "/e/No Region Name.gba", 10),
    ];
    games[4].missing = true;
    games.insert(0, games[4].clone());
    games.pop();
    let on = suggested(&games, &Evidence::default());
    let work = on.work(1).unwrap();
    assert!(work.kind == WorkKind::Suggested && work.work_ref.is_none());
    assert_eq!(
        (work.editions.len(), work.file_count(), work.missing_count()),
        (1, 4, 1)
    );
    assert_eq!(
        work.editions[0].first_game(),
        1,
        "a missing record never leads"
    );
    assert_eq!(evidence_of(&on, 2), FileEvidence::SameNameAndSize);
    assert_eq!(evidence_of(&on, 5), FileEvidence::SameNameAndSize);
    assert_eq!(evidence_of(&on, 3), FileEvidence::SuspectedCopy);
    assert_eq!(work.editions[0].checked_copies(), 0);
    assert_eq!(on.alone_reason(4), Some(Alone::UnclearName));
    assert_eq!(on.systems[gb].missing, 1);
    // Spectrum, Arcade and files with no system stay out.
    for system in ["ZX Spectrum", "Arcade"] {
        let games = [
            sized(1, system, "/a/Same.tap", 9),
            sized(2, system, "/b/Same.tap", 9),
        ];
        assert!(suggested(&games, &Evidence::default()).works.is_empty());
    }
}

#[test]
fn files_the_catalogues_know_differ_are_not_called_copies() {
    let mut games = [
        sized(1, "Atari ST", "/a/Same.st", 9),
        sized(2, "Atari ST", "/b/Same.st", 9),
    ];
    for (game, sha1) in games.iter_mut().zip(["aa", "bb"]) {
        game.verified = vec![VerifiedEntry {
            source_id: "unlinked".into(),
            game_name: format!("Same {sha1}"),
            rom_name: None,
            sha1: Some(sha1.into()),
        }];
    }
    let on = suggested(&games, &Evidence::default());
    assert_eq!(evidence_of(&on, 1), FileEvidence::SuggestedName);
    assert_eq!(evidence_of(&on, 2), FileEvidence::SuggestedName);
}

#[test]
fn a_copy_of_a_verified_file_joins_it_by_name_and_size_only() {
    let names = ["Zed (USA, Europe)", "Zed (Japan)"];
    let mut games = all_verified(&names);
    games[0].file_stem = "Zed Classic (NA)".into();
    games[0].size = Some(50);
    games.push(sized(10, "Game Boy", "/m/Zed Classic (NA).gb", 50));
    games.push(sized(11, "Game Boy", "/m/x/Zed Classic (NA).gb", 51));
    games.push(sized(12, "Game Boy", "/n/Zed (NA).gb", 4));
    let on = suggested(&games, &family(&names));
    assert!(together(&on, 1, 10) && together(&on, 1, 12));
    assert!(!together(&on, 1, 11), "another size, and another title");
    assert_eq!(evidence_of(&on, 10), FileEvidence::SameNameAndSize);
    let work = on.work(1).unwrap();
    assert_eq!(work.edition_of(10), work.edition_of(1));
    assert_eq!(work.editions[work.edition_of(1).unwrap()].content.len(), 1);
    assert_eq!(work.kind, WorkKind::Catalogue);
}

#[test]
fn short_regions_and_copy_numbers_are_read() {
    let games = [
        sized(1, "N64", "/a/Worms (U) [!].z64", 1),
        sized(2, "N64", "/a/Worms (U) [!] (copy 1).z64", 1),
        sized(3, "N64", "/a/Worms (E) [!].z64", 2),
        sized(4, "N64", "/a/Worms 2 (JU).z64", 2),
        sized(5, "N64", "/a/Worms (copy that).z64", 2),
    ];
    let on = suggested(&games, &Evidence::default());
    assert!(together(&on, 1, 2) && together(&on, 1, 3));
    assert!(!together(&on, 1, 4) && !together(&on, 1, 5));
    assert_eq!(evidence_of(&on, 2), FileEvidence::SuspectedCopy);
    assert_eq!(shown_names(on.work(1).unwrap()), ["Worms (E) [!]"]);
    assert_eq!(edition_tokens("Zed (NA, Rev 1)").regions, ["North America"]);
    assert!(edition_tokens("Zed (NA)").languages.is_empty());
    assert_eq!(
        edition_tokens("Zed (English Translated)").class,
        EditionClass::Translation
    );
}

#[test]
fn whdload_names_group_variants_and_nothing_else() {
    let names = [
        "BaseJumpers_v2.1b_1799",
        "BaseJumpers_v2.1b_CD32",
        "BaseJumpers_v1.0_AGA_1MB_De_0012",
        "BaseJumpers2_v1.0_0013",
        "BaseJumpers_v1.0_DataDisk_0014",
        "BaseJumpers",
    ];
    let mut games: Vec<GameInput> = names
        .iter()
        .enumerate()
        .map(|(at, name)| sized(at as i64 + 1, "Amiga", &format!("/a/{name}.lha"), at as u64))
        .collect();
    games.push(sized(9, "Amiga", "/b/BaseJumpers_v2.1b_1799.hdf", 99));
    let on = suggested(&games, &Evidence::default());
    assert!(together(&on, 1, 2) && together(&on, 1, 3) && together(&on, 1, 9));
    for other in [4, 5, 6] {
        assert!(!together(&on, 1, other), "{other}");
    }
    assert_eq!(evidence_of(&on, 9), FileEvidence::SuspectedCopy);
}

#[test]
fn computer_sets_group_inside_their_game_folder_only() {
    let x = "Sharp X68000";
    let games = [
        sized(1, x, "/r/Ys (Falcom)/Ys [FD].zip", 1),
        sized(2, x, "/r/Ys (Falcom)/Ys [FD] [Set 1].zip", 2),
        sized(3, x, "/r/Ys (Falcom)/Ys (demo) [HD] [a].zip", 3),
        sized(4, x, "/r/Ys (Falcom)/Ys [extras].zip", 4),
        sized(5, x, "/r/Ys (Falcom)/Ys (Vol. 2) [FD].zip", 5),
        sized(6, x, "/r/Ys (Other)/Ys [CT].zip", 6),
        sized(7, x, "/other/Ys (Falcom)/Ys [FD].zip", 1),
    ];
    let on = suggested(&games, &Evidence::default());
    for same in [2, 3, 4, 7] {
        assert!(together(&on, 1, same), "{same}");
    }
    assert!(!together(&on, 1, 5) && !together(&on, 1, 6));
    assert_eq!(evidence_of(&on, 7), FileEvidence::SameNameAndSize);
    let work = on.work(1).unwrap();
    assert_eq!(shown_names(work), ["Ys [FD]"]);
    assert_eq!(
        work.not_chosen(work.edition_of(4).unwrap()),
        Some("Not shown first: extras, not the game itself")
    );
}

#[test]
fn catalogue_links_suggest_by_entry_name_and_contradictions_join_nothing() {
    let nes = "NES";
    let entries = [
        entry("Akumajou (Japan)", None),
        entry("Castle (USA)", Some("Akumajou (Japan)")),
        entry("Pocket GT (USA)", None),
        entry("Pocket GT (Japan)", None),
    ];
    let mut evidence = Evidence {
        name_catalogues: Some(HashMap::from([(
            nes.to_string(),
            vec![Catalogue::from_games("N".into(), &entries)],
        )])),
        ..Evidence::default()
    };
    let games = [
        sized(1, nes, "/a/Akumajou (Japan).zip", 1),
        sized(2, nes, "/a/Castle (USA).zip", 2),
        sized(3, nes, "/a/Castle (USA) (Beta).zip", 3),
        sized(4, nes, "/a/Pocket GT (USA).zip", 4),
        sized(5, nes, "/a/Pocket GT (Japan).zip", 5),
        sized(6, nes, "/a/Pocket GT (Europe).zip", 6),
    ];
    let on = suggested(&games, &evidence);
    assert!(together(&on, 1, 2) && together(&on, 1, 3));
    let work = on.work(1).unwrap();
    assert!(work.kind == WorkKind::Suggested && work.work_ref.is_none());
    assert_eq!(evidence_of(&on, 2), FileEvidence::SuggestedName);
    assert!(!together(&on, 4, 5));
    assert_eq!(on.alone_reason(6), Some(Alone::Ambiguous));
    // Two catalogues that disagree settle nothing.
    let other = [
        entry("Castle (USA)", None),
        entry("Castle (Alt)", Some("Castle (USA)")),
    ];
    evidence
        .name_catalogues
        .as_mut()
        .unwrap()
        .get_mut(nes)
        .unwrap()
        .push(Catalogue::from_games("M".into(), &other));
    let on = suggested(&games, &evidence);
    assert!(!together(&on, 1, 2));
    assert_eq!(on.alone_reason(2), Some(Alone::Ambiguous));
    // So does one catalogue with two entries of one name; a copy number is no
    // way round it.
    let twice = [
        entry("Akumajou (Japan)", None),
        entry("Castle (USA)", Some("Akumajou (Japan)")),
        entry("Castle (USA)", None),
    ];
    evidence.name_catalogues = Some(HashMap::from([(
        nes.to_string(),
        vec![Catalogue::from_games("N".into(), &twice)],
    )]));
    let mut games = games.to_vec();
    games[1].file_stem = "Castle (USA) (copy 2)".into();
    let on = suggested(&games, &evidence);
    assert!(!together(&on, 1, 2) && !together(&on, 2, 3));
}

#[test]
fn a_record_of_a_missing_file_is_never_the_version_shown_while_one_is_there() {
    let mut games = vec![
        sized(1, "PSX", "/a/Zed (Europe).chd", 1),
        sized(2, "PSX", "/a/Zed (Japan).chd", 2),
        sized(3, "PSX", "/a/Yak (NA) (Disc 1 of 2).chd", 3),
        sized(4, "PSX", "/b/Yak (NA) (Disc 1 of 2).chd", 3),
        sized(5, "PSX", "/a/Yak (NA) (Disc 2 of 2).chd", 4),
        sized(6, "PSX", "/a/Yak (JP).chd", 5),
        sized(7, "PSX", "/a/Gone (JP).chd", 5),
        sized(8, "PSX", "/a/Gone (NA).chd", 5),
    ];
    for at in [0, 6, 7] {
        games[at].missing = true;
    }
    let on = suggested(&games, &Evidence::default());
    assert_eq!(shown_names(on.work(1).unwrap()), ["Zed (Japan)"]);
    assert_eq!(on.work(1).unwrap().available_editions(), 1);
    // Two files of one name and size stand for one disc, not a conflict.
    let yak = on.work(3).unwrap();
    assert!(!yak.editions[yak.edition_of(3).unwrap()].duplicate_disc);
    assert_eq!(on.work(7).unwrap().available_editions(), 0);
}

#[test]
fn a_choice_waits_quietly_while_its_game_has_no_other_version() {
    let names = ["Zed (Europe)", "Zed (USA)"];
    let dat = family(&names);
    let all = all_verified(&names);
    let on = index_with(&all, &dat, Options::default());
    let work = on.work(1).unwrap();
    let (work_ref, edition) = pin_for(work, work.edition_of(2).unwrap()).unwrap();
    let pin = preferences::Pin {
        id: "pin-1".into(),
        work: work_ref,
        edition,
        created_at: String::new(),
    };
    let alone = build_index(
        &all[1..],
        &dat,
        Options::default(),
        std::slice::from_ref(&pin),
    );
    assert!(alone.pin_problems.is_empty());
    let gone = build_index(&all[..1], &dat, Options::default(), &[pin]);
    assert_eq!(gone.pin_problems.len(), 1);
}

#[test]
fn dependencies_that_were_not_settled_are_uncertain_not_missing() {
    let mut evidence = arcade_evidence();
    for file in evidence.arcade_files.values_mut() {
        file.dependencies = None;
    }
    let file = evidence
        .arcade_files
        .values()
        .find(|file| file.complete)
        .unwrap();
    assert_eq!(
        arcade_runs(&evidence, 1, file),
        Some(Playability::Uncertain)
    );
}

#[test]
fn installed_catalogues_are_read_for_names_by_the_system_their_header_names() {
    let folder = tempfile::tempdir().unwrap();
    let mut sources = HashMap::new();
    for (id, header, body) in [
        (
            "nes",
            "Nintendo - Nintendo Entertainment System",
            r#"<game name="A (Japan)"><rom name="a" size="1" crc="00000001"/></game><game name="B (USA)" cloneof="A (Japan)"><rom name="b" size="1" crc="00000002"/></game>"#,
        ),
        (
            "flat",
            "Nintendo - Game Boy",
            r#"<game name="C"><rom name="c" size="1" crc="00000003"/></game>"#,
        ),
        (
            "tosec",
            "Nintendo - Game Boy - TOSEC",
            r#"<game name="D"/><game name="E" cloneof="D"/>"#,
        ),
    ] {
        let path = folder.path().join(format!("{id}.dat"));
        std::fs::write(&path, format!(r#"<?xml version="1.0"?><datafile><header><name>{header}</name></header>{body}</datafile>"#)).unwrap();
        sources.insert(
            id.to_string(),
            crate::dat::configured_catalogues::ConfiguredCatalogue {
                reference: crate::dat::catalogue_selection::CatalogueRef::local(id),
                source_id: id.into(),
                display_name: id.into(),
                path,
                kind: crate::dat::sources::DatSourceKind::File,
                sha256: None,
                revision: None,
                needs_system: false,
                older_part: false,
                naming: Default::default(),
            },
        );
    }
    let systems = std::collections::HashSet::from(["NES".to_string(), "Game Boy".to_string()]);
    let mut notes = Vec::new();
    let found = load::load_name_catalogues(&sources, &systems, &mut notes, &|| false).unwrap();
    assert_eq!(found.keys().collect::<Vec<_>>(), ["NES"]);
    assert!(load::load_name_catalogues(&sources, &systems, &mut notes, &|| true).is_none());
    assert!(notes.is_empty());
}

#[test]
fn a_missing_verified_file_never_outranks_a_playable_copy_by_name() {
    let names = ["Zed (Europe)", "Zed (Japan)"];
    let mut games = all_verified(&names);
    games[0].missing = true;
    games[0].size = Some(50);
    games.push(sized(10, "Game Boy", "/m/Zed (USA).gb", 9));
    // Both checked files gone: the playable one by name is shown.
    games[1].missing = true;
    let on = suggested_only(&games, &family(&names));
    let work = on.work(1).unwrap();
    assert_eq!(shown_names(work), ["Zed (USA)"]);
    assert!(!work.editions[work.shown()[0]].files[0].missing);
    // A copy of a missing checked file leads its version, as a name only.
    games.push(sized(
        11,
        "Game Boy",
        &format!("/m/{}.gb", games[0].file_stem),
        50,
    ));
    let on = suggested_only(&games, &family(&names));
    let work = on.work(1).unwrap();
    let edition = &work.editions[work.edition_of(1).unwrap()];
    assert_eq!(edition.first_game(), 11);
    assert_eq!(edition.evidence, FileEvidence::SameNameAndSize);
    assert!(
        edition.content.is_empty(),
        "nothing to check a saved choice against"
    );
}

fn suggested_only(games: &[GameInput], evidence: &Evidence) -> EditionIndex {
    index_with(
        games,
        evidence,
        Options {
            suggested: true,
            ..Options::default()
        },
    )
}

#[test]
fn a_whdload_file_joins_the_checked_one_with_its_name() {
    let mut games = vec![
        verified(1, "Amiga", "w", "Base Jumpers"),
        verified(2, "Amiga", "w", "Base Jumpers 2.1"),
        sized(3, "Amiga", "/a/BaseJumpers_v1.0.hdf", 9),
        sized(4, "Amiga", "/a/BaseJumpers_v2.1.hdf", 9),
        sized(5, "Amiga", "/a/BaseJumpers_v3.0.hdf", 9),
    ];
    games[0].file_stem = "BaseJumpers_v1.0".into();
    games[1].file_stem = "BaseJumpers_v2.1".into();
    let flat = Evidence {
        catalogues: HashMap::from([(
            "w".to_string(),
            Catalogue::from_games(
                "W".into(),
                &[entry("Base Jumpers", None), entry("Base Jumpers 2.1", None)],
            ),
        )]),
        ..Evidence::default()
    };
    let on = suggested(&games, &flat);
    assert!(together(&on, 1, 3) && together(&on, 2, 4) && !together(&on, 1, 2));
    assert_eq!(on.alone_reason(5), Some(Alone::Ambiguous));
}

#[test]
fn a_copy_in_a_mounted_archive_is_never_shown_before_a_plain_one() {
    let mut games = vec![
        sized(1, "Atari ST", "/a/mount/Same.st", 9),
        sized(2, "Atari ST", "/b/Same.st", 9),
    ];
    games[0].virtual_path = true;
    let on = suggested(&games, &Evidence::default());
    let work = on.work(1).unwrap();
    assert_eq!(work.editions[0].first_game(), 2);
    assert_eq!(evidence_of(&on, 1), FileEvidence::SameNameAndSize);
}

fn with_serial(id: i64, platform: &str, stem: &str, serials: &[&str]) -> GameInput {
    let mut game = file(id, platform, stem);
    game.verified_serials = serials.iter().map(|serial| (*serial).to_string()).collect();
    game
}

fn same_serial_works(index: &EditionIndex) -> Vec<&Work> {
    index
        .works
        .iter()
        .filter(|work| work.kind == WorkKind::SameSerial)
        .collect()
}

#[test]
fn unplaced_files_with_the_same_verified_serial_are_one_release() {
    let games = [
        with_serial(1, "PS2", "Some Game", &["SLES-50001"]),
        with_serial(2, "PS2", "sg-backup", &["SLES-50001"]),
        with_serial(3, "PS2", "Other", &["SLUS-20001"]),
    ];
    let index = index_with(&games, &evidence(&[]), Options::default());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1);
    let files: Vec<i64> = works[0]
        .editions
        .iter()
        .flat_map(|edition| &edition.files)
        .map(|file| file.game)
        .collect();
    assert_eq!(files.len(), 2);
    assert!(files.contains(&1) && files.contains(&2));
    assert!(
        works[0]
            .editions
            .iter()
            .flat_map(|edition| &edition.files)
            .all(|file| file.evidence == FileEvidence::SameSerial)
    );
    assert!(index.alone_reason(3).is_some(), "a lone serial stays alone");
    assert_eq!(index.systems["PS2"].same_serial_groups, 1);
    // No revision was read from either file: two versions, not copies.
    assert!(works[0].revision_unverified);
    assert_eq!(works[0].editions.len(), 2);
}

#[test]
fn a_serial_never_groups_across_systems_or_with_several_serials() {
    let games = [
        with_serial(1, "PS2", "A", &["SLES-50001"]),
        with_serial(2, "PSX", "A", &["SLES-50001"]),
        with_serial(3, "PS2", "B", &["SLES-50001", "SLES-50002"]),
    ];
    let index = index_with(&games, &evidence(&[]), Options::default());
    assert!(same_serial_works(&index).is_empty());
    for id in 1..=3 {
        assert!(index.alone_reason(id).is_some(), "file {id} stays alone");
    }
}

#[test]
fn different_verified_serials_are_never_copies_by_name() {
    let left = with_serial(1, "PS2", "Same Name", &["SLES-50001"]);
    let right = with_serial(2, "PS2", "Same Name", &["SLUS-20001"]);
    assert!(known_different(&left, &right));
    let unknown = file(3, "PS2", "Same Name");
    assert!(!known_different(&left, &unknown));
}

#[test]
fn one_serial_with_different_revisions_is_two_editions_of_one_release() {
    let mut rev0 = with_serial(1, "GameCube", "Game", &["GALE01"]);
    rev0.release_qualifiers = vec!["DolphinRevision=0".into()];
    let mut rev1 = with_serial(2, "GameCube", "Game v1.1", &["GALE01"]);
    rev1.release_qualifiers = vec!["DolphinRevision=1".into()];
    let mut rev1_copy = with_serial(3, "GameCube", "game-copy", &["GALE01"]);
    rev1_copy.release_qualifiers = vec!["DolphinRevision=1".into()];
    let index = index_with(&[rev0, rev1, rev1_copy], &evidence(&[]), Options::default());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1, "one release by serial");
    assert_eq!(works[0].editions.len(), 2, "revisions stay apart");
    let mut sizes: Vec<usize> = works[0]
        .editions
        .iter()
        .map(|edition| edition.files.len())
        .collect();
    sizes.sort();
    assert_eq!(sizes, vec![1, 2], "only the same revision is a copy");
}

#[test]
fn name_suggestions_do_not_split_a_same_serial_release() {
    let games = [
        with_serial(1, "PS2", "Some Game", &["SLES-50001"]),
        with_serial(2, "PS2", "sg-backup", &["SLES-50001"]),
    ];
    let options = Options {
        suggested: true,
        ..Options::default()
    };
    let index = index_with(&games, &evidence(&[]), options);
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1, "grouped by serial with suggestions on too");
    let files = works[0]
        .editions
        .iter()
        .flat_map(|edition| &edition.files)
        .count();
    assert_eq!(files, 2);
}

#[test]
fn catalogue_checked_disc_sets_are_never_grouped_by_serial() {
    // TOSEC-style checked discs of one set (different hashes, one serial,
    // a catalogue that publishes no links) keep their catalogue handling:
    // a disc set never joins the serial pass, checked or not.
    let mut disc1 = verified(1, "PSX", "c", "Game (Disc 1)");
    disc1.verified_serials = vec!["SLUS-00001".into()];
    let mut disc2 = verified(2, "PSX", "c", "Game (Disc 2)");
    disc2.verified_serials = vec!["SLUS-00001".into()];
    let mut rev1 = verified(3, "PSX", "c", "Game (Rev 1)");
    rev1.verified_serials = vec!["SLUS-00001".into()];
    let index = index_with(&[disc1, disc2, rev1], &evidence(&[]), Options::default());
    assert!(same_serial_works(&index).is_empty());
    assert!(
        index
            .works
            .iter()
            .flat_map(|work| work.editions.iter().flat_map(|edition| &edition.files))
            .all(|file| file.evidence != FileEvidence::SameSerial)
    );
}

#[test]
fn same_serial_groups_take_session_choices_like_suggestions() {
    assert!(WorkKind::SameSerial.session_choice_only());
    assert!(WorkKind::Suggested.session_choice_only());
    assert!(!WorkKind::Catalogue.session_choice_only());
    assert!(!WorkKind::Arcade.session_choice_only());
}

/// One case: a platform and its files, each a name and release qualifiers.
type DiscSetCase = (
    &'static str,
    &'static [(&'static str, &'static [&'static str])],
);

#[test]
fn disc_sets_are_never_grouped_by_serial() {
    // Each row: files with one serial that belong to a disc set, by a disc
    // tag in the name (with or without a side) or a header disc number.
    let cases: [DiscSetCase; 5] = [
        (
            "Dreamcast",
            &[("Game (Disc 1)", &[]), ("Game (Disc 2)", &[])],
        ),
        (
            "Dreamcast",
            &[
                ("Game (Disc 1) (Side A)", &[]),
                ("Game (Disc 1) (Side B)", &[]),
            ],
        ),
        (
            "GameCube",
            &[
                ("backup-a", &["DolphinDiscNumber=1"]),
                ("backup-b", &["DolphinDiscNumber=1"]),
            ],
        ),
        (
            "GameCube",
            &[("Game", &[]), ("Game (Disc 2)", &["DolphinDiscNumber=1"])],
        ),
        // Disc 1 (header 0) beside disc 2 of the same serial: the whole
        // serial is a disc set, so disc 1 is not grouped either.
        (
            "GameCube",
            &[
                ("backup-a", &["DolphinDiscNumber=0"]),
                ("backup-b", &["DolphinDiscNumber=0"]),
                ("backup-c", &["DolphinDiscNumber=1"]),
            ],
        ),
    ];
    for (platform, files) in cases {
        let games: Vec<GameInput> = files
            .iter()
            .enumerate()
            .map(|(at, (name, qualifiers))| {
                let mut game = with_serial(at as i64 + 1, platform, name, &["T-0001"]);
                game.release_qualifiers = qualifiers.iter().map(|q| (*q).to_string()).collect();
                game
            })
            .collect();
        let index = index_with(&games, &evidence(&[]), Options::default());
        assert!(
            same_serial_works(&index).is_empty(),
            "{platform} {files:?}: disc sets keep the existing rules"
        );
    }
}

#[test]
fn single_disc_copies_with_one_serial_are_still_one_release() {
    // Every GameCube/Wii header has a disc number: 0 for a single-disc game.
    let mut copy_a = with_serial(1, "GameCube", "backup-a", &["GALE01"]);
    copy_a.release_qualifiers = vec!["DolphinRevision=0".into(), "DolphinDiscNumber=0".into()];
    let mut copy_b = with_serial(2, "GameCube", "Game", &["GALE01"]);
    copy_b.release_qualifiers = vec!["DolphinRevision=0".into(), "DolphinDiscNumber=0".into()];
    let index = index_with(&[copy_a, copy_b], &evidence(&[]), Options::default());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1);
    assert_eq!(works[0].editions.len(), 1);
    assert_eq!(works[0].editions[0].files.len(), 2);
    assert_eq!(works[0].editions[0].playability, Playability::Present);
}

#[test]
fn a_serial_alone_never_makes_two_revisions_one_version() {
    // PS1 Rev 0 and Rev 1 often share a serial and no revision fact is read
    // from the disc: each file stays its own choosable version, labelled.
    let games = [
        with_serial(1, "PSX", "Game (USA)", &["SLUS-00001"]),
        with_serial(2, "PSX", "Game (USA) (Rev 1)", &["SLUS-00001"]),
    ];
    let index = index_with(&games, &evidence(&[]), Options::default());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1);
    assert!(works[0].revision_unverified);
    assert_eq!(works[0].editions.len(), 2);
    assert!(
        works[0]
            .editions
            .iter()
            .all(|edition| edition.files.len() == 1)
    );
    assert!(WorkKind::SameSerial.session_choice_only());
}

#[test]
fn verified_revision_facts_make_copies_and_clear_the_label() {
    for qualifier in ["DolphinRevision=0", "Pcsx2ExecutableCrc=1a2b3c4d"] {
        let mut copy_a = with_serial(1, "GameCube", "backup-a", &["GALE01"]);
        copy_a.release_qualifiers = vec![qualifier.into()];
        let mut copy_b = with_serial(2, "GameCube", "Game", &["GALE01"]);
        copy_b.release_qualifiers = vec![qualifier.into()];
        let index = index_with(&[copy_a, copy_b], &evidence(&[]), Options::default());
        let works = same_serial_works(&index);
        assert!(!works[0].revision_unverified, "{qualifier}");
        assert_eq!(works[0].editions.len(), 1, "{qualifier}");
        assert_eq!(works[0].editions[0].files.len(), 2, "{qualifier}");
    }
}

fn checked(id: i64, platform: &str, name: &str, serial: &str) -> GameInput {
    let mut file = verified(id, platform, "redump", name);
    file.verified_serials = vec![serial.into()];
    file
}

/// B21 (owner 2026-12-03): checked files the catalogue placed nowhere
/// group by serial when their catalogue entries name one game. Each
/// catalogue entry (region, revision) stays a version of its own, copies of
/// one entry are copies, and the catalogue entry is the evidence, so
/// neither the revision nor the completeness is called unknown.
#[test]
fn checked_files_with_one_serial_and_one_title_are_one_game_with_distinct_versions() {
    let usa = checked(1, "PS2", "Game (USA)", "SLUS-20001");
    let rev = checked(2, "PS2", "Game (USA) (Rev 1)", "SLUS-20001");
    let mut copy = checked(3, "PS2", "Game (USA)", "SLUS-20001");
    copy.path = "/other/Game (USA).iso".into();
    let index = index_with(&[usa, rev, copy], &evidence(&[]), Options::default());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1, "one game");
    let work = works[0];
    assert_eq!(work.title, "Game");
    assert_eq!(
        work.editions.len(),
        2,
        "USA and Rev 1 stay distinct versions"
    );
    assert!(
        work.editions.iter().any(|edition| edition.files.len() == 2),
        "two copies of one entry are one version"
    );
    assert!(!work.revision_unverified);
    assert!(!work.completeness_unknown);
    assert!(
        work.editions
            .iter()
            .flat_map(|edition| &edition.files)
            .all(|file| file.evidence == FileEvidence::Verified)
    );
}

/// Codex on #702: renamed checked files whose catalogue entries say
/// "(Disc 2)" are discs of a set, so they never form a same-serial group,
/// even with no disc tag left in the file name.
#[test]
fn renamed_checked_discs_never_group_by_serial() {
    let mut first = checked(1, "PS1", "Game (USA) (Disc 2)", "SLUS-00002");
    first.file_stem = "Game".into();
    first.path = "/roms/Game.chd".into();
    let mut second = checked(2, "PS1", "Game (USA) (Disc 2)", "SLUS-00002");
    second.file_stem = "Game copy".into();
    second.path = "/other/Game copy.chd".into();
    let index = index_with(&[first, second], &evidence(&[]), Options::default());
    assert!(same_serial_works(&index).is_empty());
}

/// A shared serial alone never groups checked files: entries that name
/// different games keep every checked file on its own, while unchecked
/// files with that serial still group among themselves (#636).
#[test]
fn a_shared_serial_alone_never_groups_checked_files() {
    let a = checked(1, "PS2", "Alpha (USA)", "SLUS-20002");
    let b = checked(2, "PS2", "Beta (Japan)", "SLUS-20002");
    let mut x = file(3, "PS2", "Some dump");
    x.verified_serials = vec!["SLUS-20002".into()];
    let mut y = file(4, "PS2", "Other dump");
    y.verified_serials = vec!["SLUS-20002".into()];
    let index = index_with(&[a, b, x, y], &evidence(&[]), Options::default());
    assert!(index.work(1).is_none() && index.work(2).is_none());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1);
    assert!(works[0].completeness_unknown);
    assert!(index.work(3).is_some() && index.work(4).is_some());
}

/// ORACLE's addition: the same serial on two systems is two games.
#[test]
fn a_serial_reused_on_another_system_never_joins() {
    let ps2 = checked(1, "PS2", "Game (USA)", "SLUS-20003");
    let psp = checked(2, "PSP", "Game (USA)", "SLUS-20003");
    let index = index_with(&[ps2, psp], &evidence(&[]), Options::default());
    assert!(same_serial_works(&index).is_empty());
    assert!(index.work(1).is_none() && index.work(2).is_none());
}

/// A checked and an unchecked copy with one serial: one game; the
/// unchecked file has no revision fact, so the group says so and does not
/// call the release complete. Different revision facts split checked files
/// of one entry.
#[test]
fn a_mixed_group_says_what_was_not_checked() {
    let usa = checked(1, "PS2", "Game (USA)", "SLUS-20004");
    let mut loose = file(2, "PS2", "game backup");
    loose.verified_serials = vec!["SLUS-20004".into()];
    let index = index_with(&[usa, loose], &evidence(&[]), Options::default());
    let works = same_serial_works(&index);
    assert_eq!(works.len(), 1);
    assert_eq!(works[0].title, "Game", "the catalogue names the game");
    assert!(works[0].revision_unverified);
    assert!(works[0].completeness_unknown);
    assert_eq!(works[0].editions.len(), 2);

    let mut one = checked(3, "GameCube", "Cube (USA)", "GCUE01");
    one.release_qualifiers = vec!["DolphinRevision=0".into()];
    let mut two = checked(4, "GameCube", "Cube (USA)", "GCUE01");
    two.release_qualifiers = vec!["DolphinRevision=1".into()];
    let index = index_with(&[one, two], &evidence(&[]), Options::default());
    assert_eq!(same_serial_works(&index)[0].editions.len(), 2);
}

/// A file a linked catalogue placed never moves into a serial group.
#[test]
fn catalogue_placed_files_never_move_into_a_serial_group() {
    let catalogue = vec![
        entry("Game (USA)", None),
        entry("Game (Europe)", Some("Game (USA)")),
    ];
    let mut usa = verified(1, "SNES", "nointro", "Game (USA)");
    usa.verified_serials = vec!["SNS-XX".into()];
    let mut eur = verified(2, "SNES", "nointro", "Game (Europe)");
    eur.verified_serials = vec!["SNS-XX".into()];
    let loose = {
        let mut f = file(3, "SNES", "loose");
        f.verified_serials = vec!["SNS-XX".into()];
        f
    };
    let index = index_with(
        &[usa, eur, loose],
        &evidence(&[("nointro", catalogue)]),
        Options::default(),
    );
    assert_eq!(index.work(1).unwrap().kind, WorkKind::Catalogue);
    assert_eq!(index.work(2).unwrap().kind, WorkKind::Catalogue);
    assert!(same_serial_works(&index).is_empty());
}

#[test]
fn unverified_discs_of_one_game_are_one_work_without_the_suggested_switch() {
    let games = [
        file(2, "PSX", "In Cold Blood (USA) (Disc 2)"),
        file(1, "PSX", "In Cold Blood (USA) (Disc 1)"),
        file(3, "PSX", "Other Game (USA)"),
        file(4, "PSX", "Lone Game (USA) (Disc 1)"),
    ];
    let index = index_with(&games, &evidence(&[]), Options::default());
    assert_eq!(index.works.len(), 1, "one work: the two discs");
    let work = &index.works[0];
    assert_eq!(work.editions.len(), 1);
    let discs: Vec<u32> = work.editions[0]
        .files
        .iter()
        .map(|f| f.disc.as_ref().unwrap().number)
        .collect();
    assert_eq!(discs, [1, 2], "discs in order");
    assert!(index.work_index(1).is_some() && index.work_index(2).is_some());
    assert!(index.work_index(3).is_none(), "a plain file stays alone");
    assert!(
        index.work_index(4).is_none(),
        "a lone disc has nothing to group"
    );
}

#[test]
fn discs_of_different_games_or_systems_are_never_joined() {
    let games = [
        file(1, "PSX", "Zed (USA) (Disc 1)"),
        file(2, "PSX", "Yak (USA) (Disc 2)"),
        file(3, "SAT", "Zed (USA) (Disc 2)"),
    ];
    let index = index_with(&games, &evidence(&[]), Options::default());
    assert!(index.works.is_empty(), "{:?}", index.works.len());
}

#[test]
fn the_same_title_in_another_region_is_never_joined_as_one_disc_set() {
    let games = [
        file(1, "PSX", "Zed (USA) (Disc 1)"),
        file(2, "PSX", "Zed (Europe) (Disc 2)"),
        file(3, "PSX", "Zed (USA) (Disc 2)"),
    ];
    let index = index_with(&games, &evidence(&[]), Options::default());
    assert_eq!(index.works.len(), 1, "only the USA discs join");
    let work = &index.works[0];
    assert_eq!(work.editions.len(), 1);
    assert!(index.work_index(1).is_some() && index.work_index(3).is_some());
    assert!(index.work_index(2).is_none(), "the Europe disc stays alone");
}
