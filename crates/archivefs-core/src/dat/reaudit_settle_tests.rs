//! Check Games (`settle`): a MAME software list only supports. It never names
//! a file and never makes catalogues "disagree".

use super::*;
use crate::dat::library_identity_summary::{
    DatAuditCompleteness, DatCanonicalIdentity, DatHashEvidenceSummary, DatSourceProvenance,
    LibraryItemHashes,
};
use crate::dat::model::DatEcosystem;
use crate::dat::release_names::naming_rank;

const SHA1: &str = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3";

fn verified(ecosystem: DatEcosystem, name: &str) -> Seen {
    Seen::Verified(Box::new(PersistedLibraryDatIdentity {
        verification_state: DatVerificationState::VerifiedSingleMatch {
            algorithm: "SHA-1".into(),
        },
        source: DatSourceProvenance {
            source_id: "src".into(),
            source_name: "src".into(),
            ecosystem: Some(ecosystem),
            variant: None,
            source_revision: None,
            catalogue_sha256: None,
            author: None,
            configured_platform: None,
            catalogue_names: Vec::new(),
            dat_path: "/dats/src.dat".into(),
        },
        canonical: DatCanonicalIdentity {
            canonical_dat_name: Some(name.into()),
            canonical_rom_name: Some(format!("{name}.bin")),
            region: None,
            revision: None,
        },
        hash_evidence: DatHashEvidenceSummary {
            matched_algorithm: Some("SHA-1".into()),
            matched_value: Some(SHA1.into()),
            available_algorithms: vec!["SHA-1".into()],
        },
        ambiguous_candidates: Vec::new(),
        candidate_provenance: Vec::new(),
        matched_entries: Vec::new(),
        audited_hashes: LibraryItemHashes {
            size_bytes: Some(4),
            crc32: None,
            md5: None,
            sha1: Some(SHA1.into()),
            sha256: None,
        },
        audited_at: "2026-06-01T00:00:00Z".into(),
        completeness: DatAuditCompleteness::Exhaustive,
        archive_member: None,
        disc_members: Vec::new(),
        disc_member_hashes: Vec::new(),
        audit_file: None,
        raw_disks_as_dim: false,
        saved_without_read_at: None,
        also_listed_as: Vec::new(),
        person_choice: None,
    }))
}

/// Each answer with the kind of catalogue that gave it (software lists rank last).
fn settle_of(seen: &[(Seen, DatEcosystem)]) -> Settled {
    let answers: Vec<Seen> = seen.iter().map(|(answer, _)| answer.clone()).collect();
    let names: Vec<String> = (0..seen.len()).map(|n| format!("catalogue {n}")).collect();
    let ranks: Vec<u8> = seen
        .iter()
        .map(|(answer, ecosystem)| match answer {
            // The list's name decides a rank, never the game's: here only
            // whether the list is a variant, taken from a bracket in the game.
            Seen::Verified(identity) => {
                let game = identity.canonical.canonical_dat_name.as_deref().unwrap();
                let variant = if game.contains('(') { "(Variant)" } else { "" };
                naming_rank(*ecosystem, variant)
            }
            _ => naming_rank(*ecosystem, ""),
        })
        .collect();
    settle(&answers, &names, &ranks)
}

fn v(ecosystem: DatEcosystem, name: &str) -> (Seen, DatEcosystem) {
    (verified(ecosystem, name), ecosystem)
}

#[test]
fn a_software_list_next_to_a_named_catalogue_neither_names_nor_disagrees() {
    let seen = [
        v(DatEcosystem::MAMESoftwareList, "barb2"),
        v(DatEcosystem::NoIntro, "Barbarian II"),
    ];
    match settle_of(&seen) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![0, 1]),
        other => panic!("expected a match, got {:?}", describe(&other)),
    }
}

#[test]
fn a_software_list_alone_still_verifies() {
    let seen = [v(DatEcosystem::MAMESoftwareList, "barb2")];
    assert!(matches!(settle_of(&seen), Settled::Match(_)));
}

#[test]
fn two_ordinary_catalogues_that_really_disagree_still_disagree() {
    let seen = [
        v(DatEcosystem::NoIntro, "Barbarian II"),
        v(DatEcosystem::Redump, "Something Else Entirely"),
        v(DatEcosystem::MAMESoftwareList, "barb2"),
    ];
    assert!(matches!(settle_of(&seen), Settled::Ambiguous(_)));
}

/// A list that is itself unsure (the same bytes under two entries, or maybe
/// not the whole game) never blocks a match another catalogue verified; alone
/// it still does.
#[test]
fn a_lists_own_doubts_never_block_a_match_another_catalogue_verified() {
    for doubt in [Seen::Ambiguous, Seen::NotWhole] {
        let named = [
            v(DatEcosystem::NoIntro, "Barbarian II"),
            (doubt.clone(), DatEcosystem::MAMESoftwareList),
        ];
        match settle_of(&named) {
            Settled::Match(indexes) => assert_eq!(indexes, vec![0]),
            other => panic!(
                "the doubt of a list blocked the match: {}",
                describe(&other)
            ),
        }
        let alone = [(doubt, DatEcosystem::MAMESoftwareList)];
        assert!(matches!(settle_of(&alone), Settled::Ambiguous(_)));
    }
}

/// Release numbers in front of a name do not make catalogues disagree, and a
/// software list's short code does not either.
#[test]
fn a_list_code_does_not_spoil_the_one_release_of_two_catalogues() {
    let seen = [
        v(DatEcosystem::NoIntro, "MySims (World)"),
        v(DatEcosystem::Redump, "z017 - MySims (World)"),
        v(DatEcosystem::MAMESoftwareList, "mysims"),
    ];
    assert!(
        matches!(settle_of(&seen), Settled::Match(_)),
        "{}",
        describe(&settle_of(&seen))
    );
}

/// The list verified by SHA-1; an ordinary catalogue has the file only by CRC.
/// The probable answer neither names nor contradicts: the list decides.
#[test]
fn a_crc_only_answer_does_not_mask_a_list_that_verified_by_sha1() {
    let seen = [
        (
            Seen::Probable(Some("Barbarian II".into())),
            DatEcosystem::NoIntro,
        ),
        v(DatEcosystem::MAMESoftwareList, "barb2"),
    ];
    match settle_of(&seen) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![1]),
        other => panic!("the list should decide: {}", describe(&other)),
    }
}

fn describe(settled: &Settled) -> String {
    match settled {
        Settled::Match(_) => "match".into(),
        Settled::Ambiguous(why) => format!("ambiguous: {why}"),
        Settled::NotListed(_) => "not listed".into(),
        Settled::Unsettled(why) => format!("unsettled: {why}"),
    }
}

/// Two lists of one provider, one with its release number in front, beside a
/// list of the year-and-publisher convention that has the number at the end:
/// one exact file, so the plain name counts, in whatever order they come.
#[test]
fn a_release_number_in_one_list_of_a_provider_never_leaves_a_game_unconfirmed() {
    let plain = v(DatEcosystem::NoIntro, "Star Miner (Europe)");
    let numbered = v(DatEcosystem::NoIntro, "0123 - Star Miner (Europe)");
    let tosec = v(DatEcosystem::Tosec, "Star Miner (1988)(Acme)[0123]");
    for (seen, named) in [
        ([plain.clone(), numbered.clone(), tosec.clone()], [0, 1]),
        ([tosec.clone(), numbered.clone(), plain.clone()], [1, 2]),
        ([numbered.clone(), plain.clone(), tosec.clone()], [0, 1]),
    ] {
        match settle_of(&seen) {
            Settled::Match(indexes) => assert_eq!(indexes, named, "the number stays on record"),
            other => panic!("expected a match, got {:?}", describe(&other)),
        }
    }
    // Every other list's own name is kept with the result, word for word.
    let lists: Vec<String> = ["Plain", "Numbered", "Years"].map(String::from).into();
    let listed = listed_elsewhere(
        &[plain.0.clone(), numbered.0.clone(), tosec.0.clone()],
        &lists,
        &[0; 3],
        0,
    );
    let listed: Vec<_> = listed
        .iter()
        .map(|one| (one.catalogue.as_str(), one.name.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            ("Numbered", "0123 - Star Miner (Europe)"),
            ("Years", "Star Miner (1988)(Acme)[0123]"),
        ]
    );
    // Two numbers beside the plain name: every list matched the same bytes and
    // agrees on the name without its number, and no number is claimed.
    let another_number = v(DatEcosystem::NoIntro, "0124 - Star Miner (Europe)");
    match settle_of(&[numbered.clone(), another_number, plain.clone()]) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![0, 1, 2]),
        other => panic!("expected a match, got {:?}", describe(&other)),
    }
    // Two numbers without it, or another edition: still two names.
    for other in ["0124 - Star Miner (Europe)", "Star Miner (Europe) (Rev 1)"] {
        let seen = [
            numbered.clone(),
            v(DatEcosystem::NoIntro, other),
            tosec.clone(),
        ];
        assert!(matches!(settle_of(&seen), Settled::Ambiguous(_)), "{other}");
    }
}

fn with_algorithm(mut answer: (Seen, DatEcosystem), algorithm: &str) -> (Seen, DatEcosystem) {
    if let Seen::Verified(identity) = &mut answer.0 {
        identity.verification_state = DatVerificationState::VerifiedSingleMatch {
            algorithm: algorithm.into(),
        };
    }
    answer
}

/// X68000: No-Intro and TOSEC both match the raw disk as the DIM image they
/// list (the whole image's SHA-1 with its DIM header) and name it in their
/// own styles. One exact file: No-Intro names it, as for SHA-1 matches; it
/// is not "the catalogues disagree" (1,214 X68000 games in the owner's
/// library). A CRC-only match still decides nothing.
#[test]
fn a_dim_image_matched_exactly_by_two_lists_is_named_by_the_primary_one() {
    let dim = crate::dat::dim_contents::ALGORITHM;
    let seen = [
        with_algorithm(v(DatEcosystem::Tosec, "Santakun (199x)(Active)"), dim),
        with_algorithm(v(DatEcosystem::NoIntro, "Santakun"), dim),
    ];
    match settle_of(&seen) {
        Settled::Match(verified) => assert_eq!(verified, vec![1]),
        other => panic!("{other:?}"),
    }
    let weak = [
        with_algorithm(v(DatEcosystem::Tosec, "Santakun (199x)(Active)"), "CRC32"),
        with_algorithm(v(DatEcosystem::NoIntro, "Santakun"), dim),
    ];
    assert!(
        !matches!(settle_of(&weak), Settled::Match(_)),
        "{:?}",
        settle_of(&weak)
    );
}

/// An X68000 "catalogues disagree" saved before a DIM image matched exactly
/// by two lists was named by the primary one is asked again (as a failure
/// that can pass, after the usual wait); nothing else is: the same note for
/// another system, and an X68000 "no catalogue lists it", stay settled.
#[test]
fn only_x68000_disagreements_saved_before_the_dim_naming_rule_are_asked_again() {
    let catalogue = "c".repeat(64);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.zip");
    std::fs::write(&path, b"zip").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        .unwrap();
    let written =
        crate::format_unix_timestamp_utc(crate::retroachievements::now_unix_seconds() + 3600);
    let note = |platform: &str, reason: String| crate::database::DatRecheckAttempt {
        archive_id: 1,
        dat_source_id: catalogue_set_key(platform),
        path: path.clone(),
        // After the file's change time (setting its date just now changed
        // it), so the file counts as unchanged since the note.
        attempted_at: written.clone(),
        reason,
        catalogue_sha256: Some(catalogue.clone()),
    };
    let later = 2_000_000_000;
    let unmarked = format!("{CATALOGUES_DISAGREE}A says x; B says y");
    let disagree = format!("{unmarked}{NAMES_NOTED}");
    // Written by the old code after any date: still asked again.
    let mut late = note(crate::dat::dim_contents::PLATFORM, disagree.clone());
    late.attempted_at = "2030-02-01T00:00:00Z".into();
    assert_eq!(
        prior_attempt(&late, Some(&catalogue), &path, later),
        Some(PriorAttempt::RetryDue)
    );
    // Written by the new code: settled.
    let marked = note(
        crate::dat::dim_contents::PLATFORM,
        format!("{disagree}{DIM_IMAGES_COMPARED}"),
    );
    assert_eq!(
        prior_attempt(&marked, Some(&catalogue), &path, later),
        Some(PriorAttempt::Settled)
    );
    let ask =
        |n: &crate::database::DatRecheckAttempt| prior_attempt(n, Some(&catalogue), &path, later);
    assert_eq!(
        ask(&note(crate::dat::dim_contents::PLATFORM, disagree.clone())),
        Some(PriorAttempt::RetryDue)
    );
    assert_eq!(ask(&note("N64", disagree)), Some(PriorAttempt::Settled));
    // Any system: a disagreement whose names were not kept (written before
    // they were saved for the person's choice) is asked again once, so the
    // names get saved; the note that leaves is marked and settles it.
    assert_eq!(ask(&note("N64", unmarked)), Some(PriorAttempt::RetryDue));
    assert_eq!(
        ask(&note(
            crate::dat::dim_contents::PLATFORM,
            NO_CATALOGUE_DEFINITIVE.into()
        )),
        Some(PriorAttempt::Settled)
    );
}

/// Owner, 2027-01-01: "Distinguish unsupported formats from genuinely
/// unchecked games." A file of a kind no catalogue of the system names (an
/// Amiga hard-disk image beside lists of floppy images and packages) is set
/// aside by each before anything is read. That is its answer, in words a
/// page shows as "its format is not covered": not the general "could not
/// give a definitive result", which sent it round again for ever. One list
/// that did compare it decides as before.
#[test]
fn a_format_no_catalogue_of_the_system_names_is_said_to_be_that() {
    use crate::dat::collection_counts::{REASON_FORMAT_NOT_COVERED, plain_unsettled_reason};
    use crate::dat::library_verification::{MEMBERS_WITHOUT_RESULT, NOT_IN_CATALOGUE_FORMATS};
    let aside = || {
        (
            Seen::of_reason(NOT_IN_CATALOGUE_FORMATS),
            DatEcosystem::Tosec,
        )
    };
    let none = settle_of(&[aside(), aside(), aside()]);
    let Settled::Unsettled(why) = &none else {
        panic!("{}", describe(&none));
    };
    assert_eq!(why, NO_LIST_NAMES_FORMAT);
    assert!(reason_is_definitive(why), "not tried again day after day");
    assert_eq!(plain_unsettled_reason(why), REASON_FORMAT_NOT_COVERED);
    // A list that looked inside and found nothing to compare is another
    // matter: the general answer stays.
    let mixed = settle_of(&[
        aside(),
        (Seen::of_reason(MEMBERS_WITHOUT_RESULT), DatEcosystem::Tosec),
    ]);
    let Settled::Unsettled(why) = &mixed else {
        panic!("{}", describe(&mixed));
    };
    assert_eq!(why, NO_CATALOGUE_DEFINITIVE);
    // And a list that names it verifies it, whatever the others cover.
    let named = settle_of(&[aside(), v(DatEcosystem::NoIntro, "Game (Europe)")]);
    assert!(matches!(named, Settled::Match(_)), "{}", describe(&named));
}

/// One file, matched by No-Intro without its header and by TOSEC with it.
#[test]
fn a_header_one_list_leaves_out_does_not_make_the_lists_disagree() {
    let plain = with_algorithm(
        v(DatEcosystem::NoIntro, "Rampage (USA)"),
        "SHA-1 after header removal",
    );
    let seen = [
        v(DatEcosystem::Tosec, "Rampage (1989)(Activision)(NTSC)"),
        plain.clone(),
    ];
    match settle_of(&seen) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![1]),
        other => panic!("expected a match, got {}", describe(&other)),
    }
    // Another title for the same bytes does not undo what the full hash of the
    // game itself proves: the best ranked list names it.
    let titled = [
        v(DatEcosystem::Tosec, "Xenophobe (1989)(Activision)(NTSC)"),
        plain.clone(),
    ];
    match settle_of(&titled) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![1]),
        other => panic!("expected a match, got {}", describe(&other)),
    }
    // Two regions stay a question, also when the first name states none.
    let three = [
        v(DatEcosystem::Tosec, "Rampage (1989)(Activision)"),
        plain.clone(),
        v(DatEcosystem::Tosec, "Rampage (1989)(Activision)(EU)"),
    ];
    assert!(matches!(settle_of(&three), Settled::Ambiguous(_)));
    // `[a]` only says that TOSEC lists another file of the release too.
    for other in [
        "Rampage (1989)(Activision)(NTSC)[a]",
        "Rampage (1989)(Activision)(NTSC)[a2]",
    ] {
        match settle_of(&[v(DatEcosystem::Tosec, other), plain.clone()]) {
            Settled::Match(indexes) => assert_eq!(indexes, vec![1], "{other}"),
            settled => panic!("{other}: {}", describe(&settled)),
        }
    }
    // The marked name is never the one chosen, whichever list ranks first.
    let marked = [
        v(DatEcosystem::NoIntro, "Rampage (USA)[a]"),
        with_algorithm(
            v(DatEcosystem::Tosec, "Rampage (1989)(Activision)(NTSC)"),
            "SHA-1 after header removal",
        ),
    ];
    match settle_of(&marked) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![1]),
        other => panic!("expected the unmarked name, got {}", describe(&other)),
    }
    // A bad dump flag, another region, or a match by MD5 alone is not settled,
    // nor is any other flag beside the `[a]`.
    for (other, algorithm) in [
        ("Rampage (1989)(Activision)(NTSC)[a][b]", "SHA-1"),
        ("Rampage (1989)(Activision)(NTSC)[a][h Crew]", "SHA-1"),
        ("Rampage (1989)(Activision)(EU)[a]", "SHA-1"),
        ("Rampage (1989)(Activision)(NTSC)[aftermarket]", "SHA-1"),
        ("Rampage (1989)(Activision)(NTSC)[b]", "SHA-1"),
        ("Rampage (1989)(Activision)(EU)", "SHA-1"),
        ("Rampage (1989)(Activision)(NTSC)", "MD5"),
    ] {
        let seen = [
            plain.clone(),
            with_algorithm(v(DatEcosystem::Tosec, other), algorithm),
        ];
        assert!(
            matches!(settle_of(&seen), Settled::Ambiguous(_)),
            "{other} {algorithm}"
        );
    }
}

/// A list of unofficial releases is asked like any other, and its name is kept
/// beside the match, but an official list names the game, in either order.
#[test]
fn an_aftermarket_homebrew_or_translation_list_never_goes_before_an_official_one() {
    use DatEcosystem::{NoIntro, Tosec};
    for (unofficial, by) in [
        ("Synthetic System (Aftermarket)", NoIntro),
        ("Synthetic System - Aftermarket", NoIntro),
        ("Synthetic System - Homebrew - Games", Tosec),
        ("Synthetic System [T-En] Translations", Tosec),
    ] {
        for (official, from) in [
            ("Synthetic System", NoIntro),
            ("Synthetic System (Headered)", NoIntro),
            ("Synthetic System - Games", Tosec),
            ("Synthetic System - Games (Flux)", Tosec),
        ] {
            let low = naming_rank(by, unofficial);
            let high = naming_rank(from, official);
            assert!(high < low, "{official} goes before {unofficial}");
            let official_answer = || verified(from, "Official Name (Europe)");
            let other = || verified(by, "Another Name (World) (Aftermarket)");
            let names = ["one".to_string(), "two".to_string()];
            for (seen, ranks, first) in [
                ([official_answer(), other()], [high, low], 0),
                ([other(), official_answer()], [low, high], 1),
            ] {
                match settle(&seen, &names, &ranks) {
                    Settled::Match(indexes) => assert_eq!(indexes[0], first, "{unofficial}"),
                    other => panic!("{unofficial}: {}", describe(&other)),
                }
            }
        }
    }
}

/// List names as No-Intro and TOSEC publish them. No installed list or pack
/// says "translation"; that one name is made up.
#[test]
fn published_list_names_are_told_apart_as_official_or_not() {
    use crate::dat::release_names::lists_unofficial_releases;
    for unofficial in [
        "Atari - Atari 7800 (A78) (Aftermarket)",
        "Amstrad - CPC (Flux) (Aftermarket)",
        "NEC - PC Engine - TurboGrafx-16 (Aftermarket)",
        "Atari Lynx - Homebrew - Games - [LNX]",
        "SNK Neo-Geo CD - Homebrew - Games",
        "Commodore Amiga - Games - [Unofficial IPF]",
        "Unofficial - Sony - PlayStation 4 (PSN)",
        "Synthetic System - Translations",
        "Non-Redump - Sega - Dreamcast",
        "Unofficial - Nintendo - Wii (Digital) (Deprecated) (WAD)",
    ] {
        assert!(lists_unofficial_releases(unofficial), "{unofficial}");
    }
    for official in [
        // "Shack" is no hack.
        "Tandy Radio Shack TRS-80 Model III - Applications - [DCT]",
        "Tandy Radio Shack TRS-80 Model 4 - Applications - [FIX]",
        "Commodore C64 - Public Domain - [G64]",
        "Atari - Atari 7800 (A78)",
        "NEC - PC Engine - TurboGrafx-16",
        "Commodore - Amiga CD - Datfile (607)",
        "Sega - Dreamcast",
        "Nintendo - GameCube - NKit RVZ [zstd-19-128k]",
    ] {
        assert!(!lists_unofficial_releases(official), "{official}");
    }
}

/// An official match by full checksum stands, whatever an unofficial list is
/// unsure of: the same bytes twice, a part of the game, a CRC under another
/// name, or another name for a file matched without its header.
#[test]
fn an_unofficial_list_never_makes_an_official_match_doubtful() {
    let official = naming_rank(DatEcosystem::NoIntro, "Synthetic System (Headered)");
    let low = naming_rank(DatEcosystem::NoIntro, "Synthetic System (Aftermarket)");
    let names = ["official".to_string(), "aftermarket".to_string()];
    let good = || verified(DatEcosystem::NoIntro, "Real Game (Europe)");
    let other = || verified(DatEcosystem::NoIntro, "Other Game (World) (Aftermarket)");
    let crc = || Seen::Probable(Some("Other Game (World) (Aftermarket)".into()));
    for doubt in [Seen::Ambiguous, Seen::NotWhole, crc(), other()] {
        match settle(&[good(), doubt.clone()], &names, &[official, low]) {
            Settled::Match(indexes) => assert_eq!(indexes, vec![0]),
            settled => panic!("{}", describe(&settled)),
        }
        // Between two official lists nothing changes, and an unofficial list
        // on its own is as unsure as any other.
        if !matches!(doubt, Seen::Verified(_)) {
            let both = settle(&[good(), doubt.clone()], &names, &[official, official]);
            assert!(!matches!(both, Settled::Match(_)), "{}", describe(&both));
            let alone = settle(&[doubt], &names[1..], &[low]);
            assert!(!matches!(alone, Settled::Match(_)), "{}", describe(&alone));
        }
    }
    // Without its header: names that differ in region blocked each other.
    let header = super::super::header_match::FULL_HASHES_AFTER_HEADER_REMOVAL[0];
    let (real, _) = with_algorithm((good(), DatEcosystem::NoIntro), header);
    let (after, _) = with_algorithm((other(), DatEcosystem::NoIntro), header);
    match settle(&[real, after], &names, &[official, low]) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![0]),
        settled => panic!("{}", describe(&settled)),
    }
    // An official CRC match is no proof: it sets nothing aside.
    let guess = Seen::Probable(Some("Real Game (Europe)".into()));
    let unsure = settle(&[guess, Seen::Ambiguous], &names, &[official, low]);
    assert!(
        !matches!(unsure, Settled::Match(_)),
        "{}",
        describe(&unsure)
    );
}

/// What is left of an older revision speaks where the newest lists prove
/// nothing. A disc whose second track was corrected shares its first with the
/// old one: each is verified by the revision that has it.
#[test]
fn an_older_revision_and_a_newer_one_never_make_each_others_discs_doubtful() {
    use super::super::release_names::rank_of_older_part;
    let newest = naming_rank(DatEcosystem::Redump, "Synthetic System");
    let low = naming_rank(DatEcosystem::NoIntro, "Synthetic System (Aftermarket)");
    let older = rank_of_older_part(newest);
    let names = ["newest".to_string(), "older".to_string()];
    let disc = || verified(DatEcosystem::Redump, "Disc (Europe)");
    let other = || verified(DatEcosystem::Redump, "Other Name (Europe)");
    let verified_by = |seen: &[Seen], ranks: &[u8]| match settle(seen, &names, ranks) {
        Settled::Match(indexes) => indexes,
        settled => panic!("{}", describe(&settled)),
    };
    for doubt in [Seen::SomeOfIt, Seen::Ambiguous, Seen::NotWhole, other()] {
        assert_eq!(verified_by(&[disc(), doubt], &[newest, older]), [0]);
    }
    assert_eq!(
        verified_by(&[Seen::SomeOfIt, disc()], &[newest, older]),
        [1]
    );
    assert_eq!(
        verified_by(&[Seen::NotWhole, disc()], &[newest, older]),
        [1]
    );
    assert_eq!(verified_by(&[Seen::NoEntry, disc()], &[newest, older]), [1]);
    // An unofficial list does not take the name from an official one's past.
    assert_eq!(verified_by(&[other(), disc()], &[low, older]), [1]);
    // Between two lists in their newest form nothing changes, and a newer list
    // that has the file twice still says so.
    for (seen, ranks) in [
        ([disc(), Seen::SomeOfIt], [newest, newest]),
        ([Seen::SomeOfIt, disc()], [newest, newest]),
        ([Seen::Ambiguous, disc()], [newest, older]),
        ([Seen::SomeOfIt, Seen::SomeOfIt], [newest, older]),
    ] {
        let settled = settle(&seen, &names, &ranks);
        assert!(
            !matches!(settled, Settled::Match(_)),
            "{}",
            describe(&settled)
        );
    }
}

/// How an entry of the catalogue list is known to be such a part.
#[test]
fn what_is_left_of_an_older_revision_is_told_by_its_origin() {
    use super::super::older_entries::{is_from_pack, is_older_part, pack_origin};
    for older in [true, false] {
        let origin = pack_origin(older);
        assert!(is_from_pack(Some(&origin)));
        assert_eq!(is_older_part(Some(&origin)), older);
    }
    let beside = super::super::catalogue_import::older_origin("some-list", "1");
    assert!(is_older_part(Some(&beside)) && !is_from_pack(Some(&beside)));
    assert!(!is_older_part(None) && !is_from_pack(Some("added via GUI")));
}

/// How an older revision's part, a list of a part of the system, one of
/// unofficial releases and a MAME software list stand to each other.
#[test]
fn an_older_revisions_part_keeps_the_weight_of_its_list() {
    use super::super::release_names::{rank_of_older_part, ranks_as_older_part, weight_of};
    use DatEcosystem::{MAMESoftwareList, Tosec};
    let games = naming_rank(Tosec, "Synthetic System - Games - [ADF] (TOSEC-v1)");
    let disks = naming_rank(Tosec, "Synthetic System - Coverdisks - [ADF] (TOSEC-v1)");
    let free = naming_rank(Tosec, "Synthetic System - Homebrew - Games (TOSEC-v1)");
    let mame = naming_rank(MAMESoftwareList, "Synthetic System");
    for rank in [games, disks, free, mame] {
        assert!(!ranks_as_older_part(rank));
        let older = rank_of_older_part(rank);
        assert_eq!(weight_of(older), weight_of(rank));
        assert_eq!(ranks_as_older_part(older), rank != mame);
        assert!(older == mame || [games, disks, free].iter().all(|newest| *newest < older));
    }
    let old = rank_of_older_part;
    let names = ["first".to_string(), "second".to_string()];
    let one = || verified(Tosec, "Real Game (1990)(Maker)");
    let other = || verified(Tosec, "Cover Disk 12 (1991)(Magazine)");
    let doubts = || [Seen::SomeOfIt, Seen::Ambiguous, Seen::NotWhole];
    let by = |seen: [Seen; 2], ranks: [u8; 2]| match settle(&seen, &names, &ranks) {
        Settled::Match(indexes) => indexes,
        settled => panic!("{ranks:?}: {}", describe(&settled)),
    };
    // Whatever list the part is from, its doubts never stand against a proof
    // by a list in its newest form, a software list included.
    for newest in [games, disks, free, mame] {
        for part in [games, disks, free] {
            for doubt in doubts() {
                assert_eq!(by([one(), doubt], [newest, old(part)]), [0]);
            }
        }
    }
    // Its own proof stands against a lesser list, and gives way to one of the
    // same weight or a better one.
    for lesser in [disks, free] {
        assert_eq!(by([one(), other()], [old(games), lesser]), [0]);
        for doubt in doubts() {
            assert_eq!(by([one(), doubt], [old(games), lesser]), [0]);
        }
    }
    assert_eq!(by([one(), other()], [old(disks), free]), [0]);
    for (newest, part) in [(free, free), (disks, free), (games, disks), (games, games)] {
        assert_eq!(by([other(), one()], [newest, old(part)]), [0]);
    }
    // Alone, each says what it has.
    for part in [games, disks, free] {
        assert_eq!(by([Seen::NoEntry, one()], [games, old(part)]), [1]);
    }
    // A software list names nothing beside it.
    assert!(by([other(), one()], [mame, old(games)]).contains(&1));
    // A better list that knows some of the tracks is not overruled by what an
    // unofficial one had before; one of the same weight is.
    let unsure = settle(&[Seen::SomeOfIt, one()], &names, &[games, old(free)]);
    assert!(
        !matches!(unsure, Settled::Match(_)),
        "{}",
        describe(&unsure)
    );
    assert_eq!(by([Seen::SomeOfIt, one()], [free, old(free)]), [1]);
}

/// A list of cover disks or collections names a game no game list has, and
/// says so by its own name; beside a game list that proves the file it never
/// takes the name and never makes the match doubtful, whatever it says.
#[test]
fn a_list_of_a_part_of_the_system_never_contests_a_game_list() {
    use DatEcosystem::Tosec;
    let game_list = naming_rank(Tosec, "Synthetic System - Games - [ADF] (TOSEC-v1)");
    let names = ["games".to_string(), "part".to_string()];
    let good = || verified(Tosec, "Real Game (1990)(Maker)");
    let other = || verified(Tosec, "Cover Disk 12 (1991)(Magazine)");
    for list in [
        "Synthetic System - Coverdisks - [ADF] (TOSEC-v1)",
        "Synthetic System - Collections - Made Up Club (TOSEC-v1)",
        "Synthetic System - Demos - [ADF] (TOSEC-v1)",
        "Synthetic System - Compilations - Games (TOSEC-v1)",
    ] {
        let part = naming_rank(Tosec, list);
        assert!(game_list < part, "{list}");
        for doubt in [
            Seen::Ambiguous,
            Seen::NotWhole,
            Seen::Probable(Some("Cover Disk 12 (1991)(Magazine)".into())),
            other(),
        ] {
            match settle(&[good(), doubt], &names, &[game_list, part]) {
                Settled::Match(indexes) => assert_eq!(indexes, vec![0], "{list}"),
                settled => panic!("{list}: {}", describe(&settled)),
            }
        }
        // Where no game list has the file, the part list names it.
        match settle(&[Seen::NoEntry, other()], &names, &[game_list, part]) {
            Settled::Match(indexes) => assert_eq!(indexes, vec![1], "{list}"),
            settled => panic!("{list}: {}", describe(&settled)),
        }
        // A doubt of the game list is not settled by a part list.
        let doubtful = settle(&[Seen::Ambiguous, other()], &names, &[game_list, part]);
        assert!(matches!(doubtful, Settled::Ambiguous(_)), "{list}");
        // An unofficial list still weighs less than a part list.
        let unofficial = naming_rank(Tosec, "Synthetic System - Homebrew - Games (TOSEC-v1)");
        assert!(part < unofficial, "{list}");
    }
}

/// Found in review: a game only a MAME software list proves is not lost to
/// the doubts of a list of a part of the system, or of unofficial releases.
/// A game list's doubt, and another list's own match, still count.
#[test]
fn doubts_of_a_lesser_list_do_not_stand_against_a_software_list() {
    use DatEcosystem::Tosec;
    let names = ["software list".to_string(), "other".to_string()];
    let good = || verified(Tosec, "shortname");
    let rank = |list: &str| naming_rank(Tosec, list);
    let part = rank("Synthetic System - Coverdisks - [ADF] (TOSEC-v1)");
    let unofficial = rank("Synthetic System - Homebrew - Games (TOSEC-v1)");
    let game_list = rank("Synthetic System - Games - [ADF] (TOSEC-v1)");
    for lesser in [part, unofficial] {
        for doubt in [Seen::Ambiguous, Seen::NotWhole] {
            match settle(&[good(), doubt], &names, &[u8::MAX, lesser]) {
                Settled::Match(indexes) => assert_eq!(indexes, vec![0]),
                settled => panic!("{lesser}: {}", describe(&settled)),
            }
        }
        let named = [good(), verified(Tosec, "Cover Disk 12 (1991)(Magazine)")];
        match settle(&named, &names, &[u8::MAX, lesser]) {
            Settled::Match(indexes) => assert!(indexes.contains(&1), "{lesser}"),
            settled => panic!("{lesser}: {}", describe(&settled)),
        }
    }
    let doubted = settle(&[good(), Seen::Ambiguous], &names, &[u8::MAX, game_list]);
    assert!(matches!(doubted, Settled::Ambiguous(_)));
}

/// A laserdisc game is looked up in Arcade's lists, also when there are two
/// of them (MAME's and FinalBurn Neo's): that used to be "no catalogue".
#[test]
fn laserdisc_games_use_the_arcade_lists_when_there_are_several() {
    let none = |platform: &str| {
        Err(CatalogueResolveError::NoCatalogueForPlatform {
            platform: platform.into(),
        })
    };
    let several = |platform: &str| match platform {
        "Arcade" => Err(CatalogueResolveError::MultipleCandidates {
            platform: platform.into(),
            candidates: Vec::new(),
        }),
        _ => none(platform),
    };
    assert!(matches!(
        with_the_arcade_lists("Daphne", &several),
        Err(CatalogueResolveError::MultipleCandidates { .. })
    ));
    // Not for other systems, and nothing is made up without any list.
    for (platform, lists) in [
        ("SNES", &several as &dyn Fn(&str) -> _),
        ("Daphne", &none as &dyn Fn(&str) -> _),
    ] {
        assert!(
            matches!(
                with_the_arcade_lists(platform, lists),
                Err(CatalogueResolveError::NoCatalogueForPlatform { platform: of }) if of == platform
            ),
            "{platform}"
        );
    }
}
