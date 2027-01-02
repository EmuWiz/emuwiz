use std::path::PathBuf;

use super::*;
use crate::dat::library_identity_summary::{
    ArchiveMemberProvenance, DatAuditCompleteness, DatCanonicalIdentity, DatHashEvidenceSummary,
    DatSetDependencySummary, DatSourceProvenance, DatVerificationState, DurableDatEntryRef,
    LibraryItemHashes, PersistedLibraryDatIdentity,
};
use crate::game_identity::{
    IdentityEvidence, IdentityImageFormat, IdentityPlatform, IdentityProvenance,
};

fn report(
    evidence: &[(IdentityKind, IdentityStatus, &str, IdentityConfidence)],
) -> GameIdentityReport {
    GameIdentityReport {
        archive_path: PathBuf::from("/scratch/game.iso"),
        platform: IdentityPlatform::PlayStation2,
        format: IdentityImageFormat::Iso,
        evidence: evidence
            .iter()
            .map(|(kind, status, value, confidence)| IdentityEvidence {
                kind: *kind,
                status: *status,
                value: Some((*value).to_owned()),
                confidence: *confidence,
                provenance: IdentityProvenance {
                    archive_path: PathBuf::from("/scratch/game.iso"),
                    member_path: None,
                    member_index: None,
                    method: "test".into(),
                },
                diagnostic: String::new(),
            })
            .collect(),
        warnings: Vec::new(),
        bytes_read: 0,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    }
}

fn verified(
    kind: IdentityKind,
    value: &str,
) -> (IdentityKind, IdentityStatus, &str, IdentityConfidence) {
    (
        kind,
        IdentityStatus::Verified,
        value,
        IdentityConfidence::StructuredMetadata,
    )
}

fn cached(
    kind: IdentityKind,
    value: &str,
    freshness: IdentityFactFreshness,
) -> (PersistedIdentityFact, IdentityFactFreshness) {
    (
        PersistedIdentityFact {
            archive_id: 1,
            kind,
            value: value.into(),
            confidence: IdentityConfidence::StructuredMetadata,
            method: None,
            member_path: None,
            observed_at: "2026-12-02T00:00:00Z".into(),
            file_device: 1,
            file_inode: 2,
            file_size_bytes: 3,
            file_modified_unix_seconds: Some(4),
        },
        freshness,
    )
}

fn dat(
    state: DatVerificationState,
    freshness: DatProvenanceFreshness,
    name: &str,
) -> LibraryDatIdentitySummary {
    LibraryDatIdentitySummary {
        cue_sheet_differs: false,
        person_choice: None,
        verification_state: state,
        source: DatSourceProvenance {
            source_id: "redump-ps2".into(),
            source_name: "Redump PS2".into(),
            ecosystem: None,
            variant: None,
            source_revision: None,
            catalogue_sha256: None,
            author: None,
            configured_platform: None,
            catalogue_names: Vec::new(),
            dat_path: String::new(),
        },
        canonical: DatCanonicalIdentity {
            canonical_dat_name: Some(name.into()),
            canonical_rom_name: Some(format!("{name}.iso")),
            region: Some("Europe".into()),
            revision: None,
        },
        hash_evidence: DatHashEvidenceSummary {
            matched_algorithm: Some("sha1".into()),
            matched_value: None,
            available_algorithms: Vec::new(),
        },
        provenance_freshness: freshness,
        ambiguous_candidates: Vec::new(),
        candidate_provenance: Vec::new(),
        set_dependency: DatSetDependencySummary::Pending {
            reason: String::new(),
        },
    }
}

fn sha1_match() -> DatVerificationState {
    DatVerificationState::VerifiedSingleMatch {
        algorithm: "sha1".into(),
    }
}

const SERIALS: &[IdentityKind] = &[IdentityKind::Ps1Serial, IdentityKind::Ps2Serial];

#[test]
fn a_finished_scan_gives_its_verified_serial() {
    let live = report(&[verified(IdentityKind::Ps2Serial, "SLES-50001")]);
    let view = GameIdentityView::build(Some(&live), true, &[], &[]);
    assert_eq!(view.verified_values(SERIALS), vec!["SLES-50001"]);
}

#[test]
fn an_unfinished_scan_is_history_and_is_ignored() {
    let live = report(&[verified(IdentityKind::Ps2Serial, "SLES-50001")]);
    let view = GameIdentityView::build(Some(&live), false, &[], &[]);
    assert!(view.verified_values(SERIALS).is_empty());
}

#[test]
fn candidate_and_filename_only_evidence_never_counts() {
    let live = report(&[
        (
            IdentityKind::Ps2Serial,
            IdentityStatus::Candidate,
            "SLES-50001",
            IdentityConfidence::StructuredMetadata,
        ),
        (
            IdentityKind::Ps1Serial,
            IdentityStatus::Verified,
            "SLUS-00001",
            IdentityConfidence::FilenameOnly,
        ),
    ]);
    let view = GameIdentityView::build(Some(&live), true, &[], &[]);
    assert!(view.facts.is_empty());
}

#[test]
fn a_current_cached_serial_counts_when_there_is_no_live_report() {
    let facts = [cached(
        IdentityKind::Ps2Serial,
        "SLES-50001",
        IdentityFactFreshness::Current,
    )];
    let view = GameIdentityView::build(None, false, &facts, &[]);
    assert_eq!(view.verified_values(SERIALS), vec!["SLES-50001"]);
}

#[test]
fn a_stale_cached_fact_is_dropped_and_an_unknown_one_is_not_verified() {
    let facts = [
        cached(
            IdentityKind::Ps2Serial,
            "SLES-50001",
            IdentityFactFreshness::Stale,
        ),
        cached(
            IdentityKind::Ps1Serial,
            "SLUS-00001",
            IdentityFactFreshness::Unknown,
        ),
    ];
    let view = GameIdentityView::build(None, false, &facts, &[]);
    assert_eq!(view.facts.len(), 1);
    assert_eq!(view.facts[0].freshness, ViewFreshness::NotRechecked);
    assert!(view.verified_values(SERIALS).is_empty());
}

#[test]
fn a_finished_scan_replaces_the_cache_for_the_kinds_it_reports() {
    let live = report(&[verified(IdentityKind::Ps2Serial, "SLES-50002")]);
    let facts = [cached(
        IdentityKind::Ps2Serial,
        "SLES-50001",
        IdentityFactFreshness::Current,
    )];
    let view = GameIdentityView::build(Some(&live), true, &facts, &[]);
    assert!(view.conflicts.is_empty());
    assert_eq!(view.verified_values(SERIALS), vec!["SLES-50002"]);
}

#[test]
fn two_different_verified_values_are_a_conflict_and_neither_is_returned() {
    let live = report(&[
        verified(IdentityKind::Ps2Serial, "SLES-50001"),
        verified(IdentityKind::Ps2Serial, "SLUS-20001"),
    ]);
    let view = GameIdentityView::build(Some(&live), true, &[], &[]);
    assert!(view.verified_values(SERIALS).is_empty());
    assert_eq!(
        view.conflicts,
        vec![ViewConflict {
            kind: IdentityKind::Ps2Serial,
            values: vec!["SLES-50001".into(), "SLUS-20001".into()],
        }]
    );
}

#[test]
fn only_current_single_hash_dat_matches_count() {
    let summaries = [
        dat(sha1_match(), DatProvenanceFreshness::Current, "Kept"),
        dat(sha1_match(), DatProvenanceFreshness::Stale, "Stale"),
        dat(sha1_match(), DatProvenanceFreshness::Unknown, "Unknown"),
        dat(
            DatVerificationState::Probable,
            DatProvenanceFreshness::Current,
            "CrcOnly",
        ),
    ];
    let view = GameIdentityView::build(None, false, &[], &summaries);
    assert_eq!(view.dat_matches.len(), 1);
    assert_eq!(view.dat_matches[0].canonical_name.as_deref(), Some("Kept"));
    assert_eq!(view.dat_matches[0].source_id, "redump-ps2");
    assert_eq!(view.dat_matches[0].region.as_deref(), Some("Europe"));
}

#[test]
fn load_reads_cached_facts_through_the_existing_store() {
    let directory = tempfile::tempdir().expect("scratch directory");
    let database = crate::database::Database::open_or_create(directory.path().join("view.sqlite3"))
        .expect("scratch database");
    // Nothing cached for an unknown archive: the view is empty, not an error.
    let view = GameIdentityView::load(&database, 999_999, None, false, None, &[])
        .expect("load an empty view");
    assert_eq!(view, GameIdentityView::default());
}

#[test]
fn a_finished_scan_that_rejects_a_serial_suppresses_the_cached_one() {
    for status in [
        IdentityStatus::Missing,
        IdentityStatus::Invalid,
        IdentityStatus::Ambiguous,
        IdentityStatus::Candidate,
    ] {
        let live = report(&[(
            IdentityKind::Ps2Serial,
            status,
            "SLES-50001",
            IdentityConfidence::StructuredMetadata,
        )]);
        let facts = [cached(
            IdentityKind::Ps2Serial,
            "SLES-50001",
            IdentityFactFreshness::Current,
        )];
        let view = GameIdentityView::build(Some(&live), true, &facts, &[]);
        assert!(
            view.verified_values(SERIALS).is_empty(),
            "{status:?} from a finished scan must suppress the cached serial"
        );
        assert!(view.facts.is_empty(), "{status:?}");
    }
}

#[test]
fn a_finished_scan_that_did_not_check_a_kind_keeps_the_cached_fact() {
    for status in [
        IdentityStatus::Deferred,
        IdentityStatus::Unsupported,
        IdentityStatus::ResourceLimitReached,
    ] {
        let live = report(&[(
            IdentityKind::Ps2Serial,
            status,
            "",
            IdentityConfidence::Unavailable,
        )]);
        let facts = [cached(
            IdentityKind::Ps2Serial,
            "SLES-50001",
            IdentityFactFreshness::Current,
        )];
        let view = GameIdentityView::build(Some(&live), true, &facts, &[]);
        assert_eq!(
            view.verified_values(SERIALS),
            vec!["SLES-50001"],
            "{status:?}"
        );
    }
}

#[test]
fn an_unfinished_scan_does_not_suppress_the_cache() {
    let live = report(&[(
        IdentityKind::Ps2Serial,
        IdentityStatus::Missing,
        "",
        IdentityConfidence::Unavailable,
    )]);
    let facts = [cached(
        IdentityKind::Ps2Serial,
        "SLES-50001",
        IdentityFactFreshness::Current,
    )];
    let view = GameIdentityView::build(Some(&live), false, &facts, &[]);
    assert_eq!(view.verified_values(SERIALS), vec!["SLES-50001"]);
}

#[test]
fn release_qualifiers_are_current_stable_and_skip_conflicts() {
    let live = report(&[
        verified(IdentityKind::DolphinGameId, "GALE01"),
        verified(IdentityKind::DolphinRevision, "1"),
        verified(IdentityKind::DolphinDiscNumber, "0"),
        verified(IdentityKind::DolphinRegion, "NTSC-U"),
        verified(IdentityKind::DolphinRegion, "PAL"),
    ]);
    let view = GameIdentityView::build(Some(&live), true, &[], &[]);
    assert_eq!(
        view.release_qualifiers(),
        vec!["DolphinRevision=1", "DolphinDiscNumber=0"],
        "conflicting regions are left out; order is fixed"
    );
    assert_eq!(view.verified_values(RELEASE_SERIAL_KINDS), vec!["GALE01"]);
}

fn row(
    summary: &LibraryDatIdentitySummary,
    entry_checksums: &[(&str, &str)],
    member: Option<&str>,
) -> PersistedLibraryDatIdentity {
    PersistedLibraryDatIdentity {
        verification_state: summary.verification_state.clone(),
        source: summary.source.clone(),
        canonical: summary.canonical.clone(),
        hash_evidence: summary.hash_evidence.clone(),
        ambiguous_candidates: Vec::new(),
        candidate_provenance: Vec::new(),
        matched_entries: vec![DurableDatEntryRef {
            source_id: summary.source.source_id.clone(),
            game_name: "Game".into(),
            rom_name: Some("Game.pce".into()),
            checksums: entry_checksums
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
        }],
        // The outer file's hashes (the archive's, for a member).
        audited_hashes: LibraryItemHashes {
            size_bytes: Some(219_241),
            crc32: Some("81D3EB3C".into()),
            md5: None,
            sha1: Some("c0ffee".into()),
            sha256: None,
        },
        audited_at: "2026-12-02T00:00:00Z".into(),
        completeness: DatAuditCompleteness::Exhaustive,
        archive_member: member.map(|name| ArchiveMemberProvenance {
            member_name: name.into(),
            member_index: 0,
            archive_format: "zip".into(),
            algorithm: "SHA-256".into(),
            cue_sheet_differs: false,
        }),
        disc_members: Vec::new(),
        disc_member_hashes: Vec::new(),
        audit_file: None,
        raw_disks_as_dim: false,
        saved_without_read_at: None,
        also_listed_as: Vec::new(),
        person_choice: None,
    }
}

fn current() -> LibraryDatIdentitySummary {
    let mut summary = dat(sha1_match(), DatProvenanceFreshness::Current, "Kept");
    summary.hash_evidence.matched_value = Some("aa".into());
    summary
}

#[test]
fn a_current_match_records_its_matched_hash() {
    let view = GameIdentityView::build(None, false, &[], &[current()]);
    assert_eq!(
        view.dat_matches[0].matched_hash,
        Some(("sha1".to_string(), "aa".to_string()))
    );
}

#[test]
fn an_archive_member_looks_up_by_the_dat_entry_checksums_never_the_archive() {
    let summary = current();
    let saved = row(
        &summary,
        &[("CRC32", "4a3df3ca"), ("SHA-1", "beef")],
        Some("Barunba (Japan).pce"),
    );
    let view =
        GameIdentityView::build(None, false, &[], &[]).with_lookup_hashes(&[(summary, saved)]);
    let lookup = view.lookup_hashes().expect("lookup hashes");
    assert_eq!(lookup.value("crc32"), Some("4a3df3ca"));
    assert_eq!(lookup.value("SHA-1"), Some("beef"));
    assert_eq!(lookup.size_bytes, None, "never the archive's size");
    assert_eq!(
        lookup.scope,
        LookupScope::ArchiveMember {
            member_name: "Barunba (Japan).pce".into()
        }
    );
}

#[test]
fn an_archive_member_without_entry_checksums_offers_nothing() {
    let summary = current();
    let saved = row(&summary, &[], Some("Barunba (Japan).pce"));
    let view =
        GameIdentityView::build(None, false, &[], &[]).with_lookup_hashes(&[(summary, saved)]);
    assert_eq!(
        view.lookup_hashes(),
        None,
        "the archive's own hashes are never offered"
    );
}

#[test]
fn a_whole_file_falls_back_to_its_audited_hashes() {
    let summary = current();
    let saved = row(&summary, &[], None);
    let view =
        GameIdentityView::build(None, false, &[], &[]).with_lookup_hashes(&[(summary, saved)]);
    let lookup = view.lookup_hashes().expect("lookup hashes");
    assert_eq!(lookup.scope, LookupScope::WholeFile);
    assert_eq!(lookup.value("CRC32"), Some("81d3eb3c"));
    assert_eq!(lookup.value("SHA-1"), Some("c0ffee"));
    assert_eq!(lookup.value("MD5"), None);
    assert_eq!(lookup.size_bytes, Some(219_241));
}

#[test]
fn stale_unknown_or_probable_matches_give_no_lookup_hashes() {
    for summary in [
        dat(sha1_match(), DatProvenanceFreshness::Stale, "Stale"),
        dat(sha1_match(), DatProvenanceFreshness::Unknown, "Unknown"),
        dat(
            DatVerificationState::Probable,
            DatProvenanceFreshness::Current,
            "Crc",
        ),
    ] {
        let saved = row(&summary, &[("SHA-1", "beef")], None);
        let view =
            GameIdentityView::build(None, false, &[], &[]).with_lookup_hashes(&[(summary, saved)]);
        assert_eq!(view.lookup_hashes(), None);
    }
}
