//! Check Games (`settle`): a MAME software list only supports. It never names
//! a file and never makes catalogues "disagree".

use super::*;
use crate::dat::library_identity_summary::{
    DatAuditCompleteness, DatCanonicalIdentity, DatHashEvidenceSummary, DatSourceProvenance,
    LibraryItemHashes,
};
use crate::dat::model::DatEcosystem;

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
        person_choice: None,
    }))
}

fn settle_of(seen: &[Seen]) -> Settled {
    let names: Vec<String> = (0..seen.len()).map(|n| format!("catalogue {n}")).collect();
    let ranks: Vec<u8> = seen
        .iter()
        .map(|answer| match answer {
            Seen::Verified(identity) => naming_rank(
                identity.source.ecosystem.unwrap(),
                identity.canonical.canonical_dat_name.as_deref().unwrap(),
            ),
            _ => 0,
        })
        .collect();
    settle(seen, &names, &ranks)
}

#[test]
fn a_software_list_next_to_a_named_catalogue_neither_names_nor_disagrees() {
    let seen = [
        verified(DatEcosystem::MAMESoftwareList, "barb2"),
        verified(DatEcosystem::NoIntro, "Barbarian II"),
    ];
    match settle_of(&seen) {
        Settled::Match(indexes) => assert_eq!(indexes, vec![0, 1]),
        other => panic!("expected a match, got {:?}", describe(&other)),
    }
}

#[test]
fn a_software_list_alone_still_verifies() {
    let seen = [verified(DatEcosystem::MAMESoftwareList, "barb2")];
    assert!(matches!(settle_of(&seen), Settled::Match(_)));
}

#[test]
fn two_ordinary_catalogues_that_really_disagree_still_disagree() {
    let seen = [
        verified(DatEcosystem::NoIntro, "Barbarian II"),
        verified(DatEcosystem::Redump, "Something Else Entirely"),
        verified(DatEcosystem::MAMESoftwareList, "barb2"),
    ];
    assert!(matches!(settle_of(&seen), Settled::Ambiguous(_)));
}

fn describe(settled: &Settled) -> String {
    match settled {
        Settled::Match(_) => "match".into(),
        Settled::Ambiguous(why) => format!("ambiguous: {why}"),
        Settled::NotListed(_) => "not listed".into(),
        Settled::Unsettled(why) => format!("unsettled: {why}"),
    }
}
