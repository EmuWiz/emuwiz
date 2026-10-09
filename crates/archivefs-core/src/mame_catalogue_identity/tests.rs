use std::path::PathBuf;

use super::*;
use crate::dat::dependency::DependencyState;
use crate::dat::mame_arcade_join::{MAME_0174_SHA256, MAME_0174_VERSION};
use crate::dat::set::SetState;

/// Synthetic hashes: 64 hex digits, unrelated to any real catalogue.
const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn row(
    source_id: &str,
    ecosystem: Option<DatEcosystem>,
    dat_revision: Option<&str>,
) -> PersistedSetAuditResult {
    PersistedSetAuditResult {
        id: 1,
        archive_id: None,
        archive_path: PathBuf::from("/synthetic/roms/set.zip"),
        source_id: source_id.to_string(),
        game_name: "set".to_string(),
        platform: Some("arcade".to_string()),
        state: SetState::Complete,
        dependency_state: DependencyState::NotApplicable,
        ecosystem,
        dat_revision: dat_revision.map(str::to_string),
        audited_at: "2026-01-01T00:00:00Z".to_string(),
        stale: false,
        exhaustive: true,
    }
}

/// A row shaped exactly as the scan-time join persists it.
fn join_row(version: &str, hash: &str) -> PersistedSetAuditResult {
    row(
        &format!("mame-arcade:{version}:{hash}"),
        Some(DatEcosystem::MAMEArcade),
        Some(hash),
    )
}

/// A row shaped as a Verify Games audit persists it: opaque registry source
/// id, header version in `dat_revision`, no hash anywhere.
fn audit_row(source_id: &str, version: Option<&str>) -> PersistedSetAuditResult {
    row(source_id, Some(DatEcosystem::MAMEArcade), version)
}

fn explicit(version: Option<&str>, hash: Option<&str>) -> CatalogueClaim {
    CatalogueClaim::new(
        CatalogueEvidenceOrigin::Other,
        "synthetic",
        Some(DatEcosystem::MAMEArcade),
        version,
        hash,
    )
}

fn judge_rows(rows: &[PersistedSetAuditResult]) -> CatalogueIdentityVerdict {
    judge_catalogue_identity(&claims_from_persisted(rows))
}

fn gaps_of(verdict: &CatalogueIdentityVerdict) -> Vec<Vec<ProvenanceGap>> {
    match verdict {
        CatalogueIdentityVerdict::InsufficientProvenance { insufficient } => {
            insufficient.iter().map(|item| item.gaps.clone()).collect()
        }
        other => panic!("expected insufficient provenance, got {other:?}"),
    }
}

#[test]
fn same_catalogue_version_and_hash_is_trusted() {
    let verdict = judge_rows(&[join_row("0.264", HASH_A), join_row("0.264", HASH_A)]);
    assert_eq!(
        verdict.trusted(),
        Some(&MameCatalogueIdentity {
            version: "0.264".to_string(),
            sha256: HASH_A.to_string(),
        })
    );
    assert!(verdict.allows_combining());
}

#[test]
fn persisted_join_row_and_in_process_verified_claim_agree() {
    let persisted = CatalogueClaim::from_persisted(&join_row("0.264 (mame0264)", HASH_A));
    let live = CatalogueClaim::new(
        CatalogueEvidenceOrigin::VerifiedCatalogue,
        "live",
        Some(DatEcosystem::MAMEArcade),
        Some("mame0264"),
        Some(&HASH_A.to_ascii_uppercase()),
    );
    let verdict = judge_catalogue_identity(&[persisted, live]);
    assert!(verdict.allows_combining(), "{verdict:?}");
}

#[test]
fn different_versions_are_mismatched() {
    let verdict = judge_rows(&[join_row("0.264", HASH_A), join_row("0.265", HASH_B)]);
    assert!(matches!(
        verdict,
        CatalogueIdentityVerdict::Mismatched { ref claims } if claims.len() == 2
    ));
    assert!(!verdict.allows_combining());
}

#[test]
fn same_claimed_version_with_different_hashes_is_mismatched() {
    let verdict = judge_rows(&[join_row("0.264", HASH_A), join_row("0.264", HASH_B)]);
    assert!(matches!(
        verdict,
        CatalogueIdentityVerdict::Mismatched { .. }
    ));
    assert!(!verdict.allows_combining());
}

#[test]
fn historical_0174_and_a_newer_catalogue_are_never_combined() {
    let verdict = judge_rows(&[
        join_row(MAME_0174_VERSION, MAME_0174_SHA256),
        join_row("0.264", HASH_A),
    ]);
    assert!(matches!(
        verdict,
        CatalogueIdentityVerdict::Mismatched { .. }
    ));
}

#[test]
fn historical_0174_alone_is_a_legitimate_trusted_catalogue() {
    let verdict = judge_rows(&[join_row(MAME_0174_VERSION, MAME_0174_SHA256)]);
    let identity = verdict.trusted().expect("0.174 is a valid catalogue");
    assert_eq!(identity.version, "0.174");
    assert_eq!(identity.sha256, MAME_0174_SHA256);
    // Trusted as a catalogue, but that says nothing about the installed build.
    assert_eq!(
        relate_to_installed_mame(&verdict, Some("0.264 (mame0264)")),
        InstalledMameRelation::DifferentBuild {
            catalogue: "0.174".to_string(),
            installed: "0.264".to_string(),
        }
    );
}

#[test]
fn a_newer_catalogue_is_not_judged_against_0174() {
    // 0.174 is not an implicit authority: a different, fully identified
    // catalogue is trusted on its own evidence.
    let verdict = judge_rows(&[join_row("0.264", HASH_A)]);
    assert_eq!(
        verdict.trusted().map(|id| id.version.as_str()),
        Some("0.264")
    );
}

#[test]
fn missing_hash_is_insufficient_provenance() {
    let verdict = judge_catalogue_identity(&[explicit(Some("0.264"), None)]);
    assert_eq!(gaps_of(&verdict), vec![vec![ProvenanceGap::MissingHash]]);
    assert!(!verdict.allows_combining());
}

#[test]
fn missing_version_is_insufficient_provenance() {
    let verdict = judge_catalogue_identity(&[explicit(None, Some(HASH_A))]);
    assert_eq!(gaps_of(&verdict), vec![vec![ProvenanceGap::MissingVersion]]);
    assert!(!verdict.allows_combining());
}

#[test]
fn malformed_hash_and_unreadable_version_are_treated_as_absent() {
    let claim = explicit(Some("latest"), Some("not-a-hash"));
    assert_eq!(claim.version, None);
    assert_eq!(claim.sha256, None);
    let truncated = explicit(Some("0.264"), Some(&HASH_A[..63]));
    assert_eq!(truncated.sha256, None);
}

#[test]
fn unknown_source_is_insufficient_even_with_version_and_hash() {
    for ecosystem in [
        None,
        Some(DatEcosystem::GenericLogiqx),
        Some(DatEcosystem::NoIntro),
    ] {
        let claim = CatalogueClaim::new(
            CatalogueEvidenceOrigin::Other,
            "unknown",
            ecosystem,
            Some("0.264"),
            Some(HASH_A),
        );
        let verdict = judge_catalogue_identity(&[claim]);
        assert_eq!(
            gaps_of(&verdict),
            vec![vec![ProvenanceGap::UnknownSource]],
            "{ecosystem:?}"
        );
    }
}

#[test]
fn set_audit_rows_carry_no_hash_and_cannot_be_trusted_alone() {
    let verdict = judge_rows(&[audit_row("registry-mame-0264", Some("0.264"))]);
    assert_eq!(gaps_of(&verdict), vec![vec![ProvenanceGap::MissingHash]]);
}

#[test]
fn set_audit_row_without_a_header_version_misses_both() {
    let verdict = judge_rows(&[audit_row("registry-mame", None)]);
    assert_eq!(
        gaps_of(&verdict),
        vec![vec![
            ProvenanceGap::MissingVersion,
            ProvenanceGap::MissingHash
        ]]
    );
}

#[test]
fn a_filename_like_source_id_never_supplies_identity() {
    // The source id looks like it names a build and even embeds a hash, but
    // it is not the exact join shape, so nothing is read out of it.
    for source_id in [
        "MAME 0.264 ROMs (merged).dat",
        "mame-0-174-arcade-xml",
        &format!("mame-0264-{HASH_A}"),
        &format!("other:0.264:{HASH_A}"),
        "mame-arcade:0.264:deadbeef",
    ] {
        let claim = CatalogueClaim::from_persisted(&audit_row(source_id, None));
        assert_eq!(
            claim.origin,
            CatalogueEvidenceOrigin::SetAudit,
            "{source_id}"
        );
        assert_eq!(claim.version, None, "{source_id}");
        assert_eq!(claim.sha256, None, "{source_id}");
    }
}

#[test]
fn join_row_whose_revision_disagrees_with_its_source_id_has_no_hash() {
    let mut tampered = join_row("0.264", HASH_A);
    tampered.dat_revision = Some(HASH_B.to_string());
    let claim = CatalogueClaim::from_persisted(&tampered);
    assert_eq!(claim.origin, CatalogueEvidenceOrigin::ScanTimeJoin);
    assert_eq!(claim.sha256, None);

    let mut absent = join_row("0.264", HASH_A);
    absent.dat_revision = None;
    assert_eq!(CatalogueClaim::from_persisted(&absent).sha256, None);
}

#[test]
fn unrelated_sources_are_not_silently_combined() {
    // A hash-pinned join and a set audit that merely states the same version:
    // no contradiction, but the audit's catalogue bytes are unproven.
    let same_version = judge_rows(&[
        join_row("0.264", HASH_A),
        audit_row("registry-mame-0264", Some("0.264")),
    ]);
    assert_eq!(
        gaps_of(&same_version),
        vec![vec![ProvenanceGap::MissingHash]]
    );
    assert!(!same_version.allows_combining());

    // The same pair naming different versions is an outright contradiction.
    let different = judge_rows(&[
        join_row(MAME_0174_VERSION, MAME_0174_SHA256),
        audit_row("registry-mame-0264", Some("0.264")),
    ]);
    assert!(matches!(
        different,
        CatalogueIdentityVerdict::Mismatched { .. }
    ));

    // A non-MAME row beside a fully identified join stays unknown.
    let foreign = judge_rows(&[
        join_row("0.264", HASH_A),
        row(
            "no-intro-snes",
            Some(DatEcosystem::NoIntro),
            Some("20260101"),
        ),
    ]);
    assert!(!foreign.allows_combining());
}

#[test]
fn a_contradiction_is_reported_ahead_of_a_gap() {
    let verdict =
        judge_catalogue_identity(&[explicit(Some("0.264"), None), explicit(Some("0.265"), None)]);
    assert!(matches!(
        verdict,
        CatalogueIdentityVerdict::Mismatched { .. }
    ));
}

#[test]
fn no_evidence_is_missing_evidence() {
    assert_eq!(
        judge_catalogue_identity(&[]),
        CatalogueIdentityVerdict::MissingEvidence
    );
    assert_eq!(judge_rows(&[]), CatalogueIdentityVerdict::MissingEvidence);
}

#[test]
fn stale_rows_are_not_evidence() {
    let mut stale = join_row("0.264", HASH_A);
    stale.stale = true;
    assert_eq!(
        judge_rows(std::slice::from_ref(&stale)),
        CatalogueIdentityVerdict::MissingEvidence
    );
    // A stale row for another catalogue does not poison current evidence.
    let verdict = judge_rows(&[stale, join_row("0.265", HASH_B)]);
    assert_eq!(
        verdict.trusted().map(|id| id.version.as_str()),
        Some("0.265")
    );
}

#[test]
fn installed_version_relation_is_explicit_and_fails_closed() {
    let trusted = judge_rows(&[join_row("0.264", HASH_A)]);
    assert_eq!(
        relate_to_installed_mame(&trusted, Some("mame0264")),
        InstalledMameRelation::SameBuild {
            version: "0.264".to_string()
        }
    );
    for unavailable in [None, Some(""), Some("unknown")] {
        let relation = relate_to_installed_mame(&trusted, unavailable);
        assert_eq!(
            relation,
            InstalledMameRelation::InstalledVersionUnavailable,
            "{unavailable:?}"
        );
        assert!(!relation.describes_installed_mame());
    }
    assert!(!relate_to_installed_mame(&trusted, Some("0.265")).describes_installed_mame());
}

#[test]
fn insufficient_evidence_stays_unknown_and_never_reads_as_a_match() {
    let untrusted = [
        CatalogueIdentityVerdict::MissingEvidence,
        judge_catalogue_identity(&[explicit(Some("0.264"), None)]),
        judge_catalogue_identity(&[explicit(None, Some(HASH_A))]),
        judge_rows(&[audit_row("registry-mame-0264", Some("0.264"))]),
        judge_rows(&[join_row("0.264", HASH_A), join_row("0.264", HASH_B)]),
    ];
    for verdict in untrusted {
        assert!(!verdict.allows_combining(), "{verdict:?}");
        assert_eq!(verdict.trusted(), None, "{verdict:?}");
        // Even an installed build that "matches" the claimed version cannot
        // promote an untrusted catalogue to describing the installed MAME.
        let relation = relate_to_installed_mame(&verdict, Some("0.264"));
        assert_eq!(relation, InstalledMameRelation::CatalogueNotTrusted);
        assert!(!relation.describes_installed_mame());
    }
}

#[test]
fn verdicts_serialise_with_a_stable_kind_tag() {
    let trusted = serde_json::to_value(judge_rows(&[join_row("0.264", HASH_A)])).unwrap();
    assert_eq!(trusted["kind"], "trusted");
    assert_eq!(trusted["identity"]["version"], "0.264");
    let missing = serde_json::to_value(CatalogueIdentityVerdict::MissingEvidence).unwrap();
    assert_eq!(missing["kind"], "missing_evidence");
}
