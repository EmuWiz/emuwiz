use super::*;

const SAME_BYTES: &str = r#"{
  "verification_state": {"state": "ambiguous_multiple_candidates", "algorithm": "SHA-1", "candidate_count": 2},
  "source": {"source_id": "msx2", "source_name": "MSX2", "ecosystem": "tosec", "variant": null,
             "source_revision": "2025-01-15", "author": null, "catalogue_names": ["MSX MSX2 - Games - [DSK]"],
             "dat_path": "/dats/msx2.dat"},
  "canonical": {"canonical_dat_name": null, "canonical_rom_name": null, "region": null, "revision": null},
  "hash_evidence": {"matched_algorithm": "SHA-1", "matched_value": "b30746e7fe256ddef2d2f1cad8a57aea86a4c478",
                    "available_algorithms": ["SHA-1", "MD5", "CRC32"]},
  "ambiguous_candidates": [
    "Middogarutsu. Mid-Garts Side A (1989)(Wolfteam)(JP)(Disk 3 of 3)",
    "Middogarutsu. Mid-Garts Dual Side (1989)(Wolfteam)(JP)(Disk 3 of 6)"],
  "matched_entries": [
    {"source_id": "msx2", "game_name": "Middogarutsu. Mid-Garts Side A (1989)(Wolfteam)(JP)(Disk 3 of 3)", "rom_name": null, "checksums": []},
    {"source_id": "msx2", "game_name": "Middogarutsu. Mid-Garts Dual Side (1989)(Wolfteam)(JP)(Disk 3 of 6)", "rom_name": null, "checksums": []}],
  "audited_hashes": {"size_bytes": 737280, "crc32": "5611fda7", "md5": null, "sha1": "b30746e7fe256ddef2d2f1cad8a57aea86a4c478", "sha256": null},
  "audited_at": "2026-11-28T19:10:40Z",
  "completeness": "exhaustive"
}"#;

const DUAL: &str = "Middogarutsu. Mid-Garts Dual Side (1989)(Wolfteam)(JP)(Disk 3 of 6)";
const SIDE_A: &str = "Middogarutsu. Mid-Garts Side A (1989)(Wolfteam)(JP)(Disk 3 of 3)";

fn same_bytes() -> PersistedLibraryDatIdentity {
    serde_json::from_str(SAME_BYTES).expect("the saved shape reads")
}

fn only_resembling() -> PersistedLibraryDatIdentity {
    let mut identity = same_bytes();
    identity.verification_state = DatVerificationState::AmbiguousMultipleCandidates {
        algorithm: "CRC32".into(),
        candidate_count: 2,
    };
    identity.hash_evidence.matched_algorithm = Some("CRC32".into());
    identity
}

#[test]
fn the_same_bytes_under_two_entries_is_a_choice_of_title() {
    let case = match_case(&same_bytes(), "Unrelated name.dsk").expect("a case");
    assert!(case.can_choose());
    // Nothing in the name decides it: the catalogue's order is kept.
    assert_eq!(
        case,
        MatchCase::SameBytes {
            entries: vec![SIDE_A.into(), DUAL.into()],
            name_agrees: None
        }
    );
}

#[test]
fn the_entry_the_file_name_agrees_with_comes_first_and_is_named() {
    let case = match_case(
        &same_bytes(),
        "Mid-Garts Dual Side (Japan)(Disk 3 of 6).dsk",
    )
    .expect("a case");
    assert_eq!(
        case,
        MatchCase::SameBytes {
            entries: vec![DUAL.into(), SIDE_A.into()],
            name_agrees: Some(DUAL.into())
        }
    );
}

#[test]
fn a_name_that_fits_both_entries_is_not_taken_for_either() {
    let case = match_case(&same_bytes(), "Mid-Garts.dsk").expect("a case");
    assert!(matches!(
        case,
        MatchCase::SameBytes {
            name_agrees: None,
            ..
        }
    ));
}

#[test]
fn entries_that_only_resemble_the_file_offer_no_choice() {
    let case = match_case(&only_resembling(), "Mid-Garts Dual Side.dsk").expect("a case");
    assert!(!case.can_choose());
    assert_eq!(case.entries().len(), 2);
    assert_eq!(
        only_resembling().with_title_chosen(DUAL, "now"),
        Err(ChoiceRefusal::NotSameBytes)
    );
}

#[test]
fn a_single_match_or_a_no_match_is_not_a_choice() {
    let mut identity = same_bytes();
    identity.verification_state = DatVerificationState::NoMatch;
    assert!(match_case(&identity, "x.dsk").is_none());
}

#[test]
fn choosing_a_title_makes_a_single_match_that_says_it_is_the_persons() {
    let chosen = same_bytes()
        .with_title_chosen(DUAL, "2026-12-23T10:00:00Z")
        .unwrap();
    assert_eq!(
        chosen.verification_state,
        DatVerificationState::VerifiedSingleMatch {
            algorithm: "SHA-1".into()
        }
    );
    assert_eq!(chosen.canonical.canonical_dat_name.as_deref(), Some(DUAL));
    assert!(chosen.ambiguous_candidates.is_empty());
    assert_eq!(chosen.matched_entries.len(), 1);
    assert_eq!(chosen.matched_entries[0].game_name, DUAL);
    let choice = chosen.person_choice.as_ref().expect("recorded");
    assert_eq!(choice.title, DUAL);
    assert_eq!(choice.offered, vec![SIDE_A.to_string(), DUAL.to_string()]);
    // The audit's own evidence is untouched, so a changed file still shows.
    assert_eq!(chosen.audited_hashes, same_bytes().audited_hashes);
    assert_eq!(chosen.hash_evidence, same_bytes().hash_evidence);
}

#[test]
fn only_an_offered_title_can_be_chosen() {
    assert_eq!(
        same_bytes().with_title_chosen("Some Other Game (USA)", "now"),
        Err(ChoiceRefusal::NotOffered)
    );
}

#[test]
fn a_chosen_title_is_not_offered_again_and_survives_the_same_check() {
    let chosen = same_bytes().with_title_chosen(DUAL, "now").unwrap();
    assert!(match_case(&chosen, "x.dsk").is_none());
    assert!(chosen.keeps_choice_over(&same_bytes()));
}

#[test]
fn a_different_result_replaces_the_choice() {
    let chosen = same_bytes().with_title_chosen(DUAL, "now").unwrap();
    let mut other_bytes = same_bytes();
    other_bytes.hash_evidence.matched_value = Some("0000".into());
    assert!(!chosen.keeps_choice_over(&other_bytes));
    let mut entry_gone = same_bytes();
    entry_gone.ambiguous_candidates = vec![SIDE_A.into(), "Something Else".into()];
    assert!(!chosen.keeps_choice_over(&entry_gone));
    let mut now_single = same_bytes();
    now_single.verification_state = DatVerificationState::VerifiedSingleMatch {
        algorithm: "SHA-1".into(),
    };
    assert!(!chosen.keeps_choice_over(&now_single));
    // No choice, nothing to keep.
    assert!(!same_bytes().keeps_choice_over(&same_bytes()));
}

#[test]
fn undo_finds_the_result_the_choice_replaced() {
    let chosen = same_bytes().with_title_chosen(DUAL, "now").unwrap();
    let choice = chosen.person_choice.clone().unwrap();
    assert!(same_bytes().is_what_choice_replaced(&choice));
    assert!(!chosen.is_what_choice_replaced(&choice));
}

#[test]
fn results_saved_before_this_existed_still_read_and_write_without_a_choice() {
    let identity = same_bytes();
    assert!(identity.person_choice.is_none());
    let written = serde_json::to_string(&identity).unwrap();
    assert!(!written.contains("person_choice"));
}

#[test]
fn the_choice_stays_when_another_catalogue_lists_the_same_bytes_under_a_third_title() {
    let chosen = same_bytes().with_title_chosen(DUAL, "now").unwrap();
    let mut grown = same_bytes();
    grown.ambiguous_candidates.push("Mid-Garts (Korea)".into());
    assert!(chosen.keeps_choice_over(&grown));
}

fn conflicting(detail: &str) -> PersistedLibraryDatIdentity {
    let mut identity = same_bytes();
    identity.verification_state = DatVerificationState::Conflicting {
        detail: detail.to_string(),
    };
    identity
}

#[test]
fn a_bad_dump_or_a_part_of_a_disc_offers_no_choice_and_says_why() {
    // The wording the audits really save.
    let bad = conflicting(&format!(
        "the only catalogue record(s) matching this file's cryptographic hash are {}: Driv3r [b]",
        crate::dat::audit::UNVERIFIABLE_MARK
    ));
    assert_eq!(no_choice_kind(&bad), Some(NoChoiceKind::BadDump));
    assert!(no_choice_sentence(&bad).unwrap().contains("bad dump"));
    let disc = conflicting(crate::dat::chd_track_audit::FIRST_TRACK_ONLY);
    assert_eq!(no_choice_kind(&disc), Some(NoChoiceKind::PartOfDisc));
    assert!(no_choice_sentence(&disc).unwrap().contains("first track"));
    let other = conflicting("sizes differ");
    assert_eq!(no_choice_kind(&other), Some(NoChoiceKind::Other));
    // Never a decision, and nothing for a result that is not a disagreement.
    assert!(!no_choice_sentence(&bad).unwrap().contains("choose"));
    assert_eq!(no_choice_kind(&same_bytes()), None);
    assert!(match_case(&bad, "x.gba").is_none());
}

#[test]
fn results_saved_by_dev_10_5_are_recognised_and_nodump_gets_its_own_sentence() {
    // A detail text exactly as dev.10.5 saved it (taken from a real library).
    let saved = "the only catalogue record(s) matching this file's cryptographic hash are marked unverifiable: Advanced Music Player (USA) (Unl) [b] / Advanced Music Player (USA) (Unl) [b].gba (baddump); a bad dump or a missing dump is never a verified identity";
    assert_eq!(
        no_choice_kind(&conflicting(saved)),
        Some(NoChoiceKind::BadDump)
    );
    let placeholder = saved.replace("(baddump)", "(nodump)");
    let kind = no_choice_kind(&conflicting(&placeholder));
    assert_eq!(kind, Some(NoChoiceKind::NoDump));
    let sentence = no_choice_sentence(&conflicting(&placeholder)).unwrap();
    assert!(!sentence.contains("bad dump") && sentence.contains("placeholder"));
    let disc = "The first track matches a catalogue disc, but the disc's other tracks do not";
    assert_eq!(
        no_choice_kind(&conflicting(disc)),
        Some(NoChoiceKind::PartOfDisc)
    );
}
