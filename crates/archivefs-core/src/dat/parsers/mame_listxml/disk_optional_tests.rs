//! Synthetic listxml regressions through the production parser and audit pipeline.

#[path = "optional_merge_audit_tests.rs"]
mod optional_merge_audit_tests;

use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use sha1::{Digest, Sha1};
use zip::write::SimpleFileOptions;

use super::*;
use crate::dat::dependency::DependencyState;
use crate::dat::disk_audit::{DiskAuditVerdict, audit_chd_disk};
use crate::dat::index::{DatDiskIndex, DatDiskRef};
use crate::dat::parsers::{parse_dat_file, visit_dat_file_raw};
use crate::dat::set::{
    BadMetadataReason, MemberClass, NeedsReviewReason, SetState, classify_disk_member,
};
use crate::dat::sources::DatSourceKind;
use crate::dat::sources::audit_cache::AuditCacheConfig;
use crate::dat::sources::audit_run::{DatAuditOutcome, DatAuditRequest, run_dat_audit_with_cache};
use crate::safe_read::TrustedRoots;

const DISK_SHA1: &str = "4242424242424242424242424242424242424242";

fn payload(name: &str) -> Vec<u8> {
    format!("synthetic ROM for {name}").into_bytes()
}

fn machine(name: &str, attributes: &str, disk_attributes: &str) -> String {
    let bytes = payload(name);
    let sha1: String = Sha1::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        r#"<machine name="{name}" {attributes}><rom name="{name}.bin" size="{}" sha1="{sha1}"/><disk name="disc" sha1="{DISK_SHA1}" {disk_attributes}/></machine>"#,
        bytes.len()
    )
}

fn parse(dir: &Path, xml: &str) -> ParsedDat {
    let path = dir.join("catalogue.xml");
    std::fs::write(&path, xml).unwrap();
    parse_dat_file(&path, DatLimits::default()).unwrap().dat
}

fn audit(dir: &Path, xml: &str, present_roms: &[&str]) -> DatAuditOutcome {
    let dat_path = dir.join("catalogue.xml");
    std::fs::write(&dat_path, xml).unwrap();
    let scan_root = dir.join("collection");
    std::fs::create_dir_all(&scan_root).unwrap();
    for name in present_roms {
        let file = File::create(scan_root.join(format!("{name}.zip"))).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        writer
            .start_file(format!("{name}.bin"), SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&payload(name)).unwrap();
        writer.finish().unwrap();
    }
    run_dat_audit_with_cache(
        &DatAuditRequest {
            source_id: "synthetic-mame".into(),
            source_display_name: "Synthetic MAME".into(),
            dat_path,
            dat_kind: DatSourceKind::File,
            scan_root,
            limits: DatLimits::default(),
            policy: None,
            platform: None,
        },
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
    )
    .unwrap()
}

#[test]
fn disk_optional_markers_survive_collect_visit_index_and_json() {
    // MAME's listxml DTD specifies (yes|no), default "no". Preserve the
    // explicit marker, including invalid values, for the shared classifier.
    for (marker, expected_class) in [
        (None, MemberClass::PhysicalRequired),
        (Some("yes"), MemberClass::OptionalPhysical),
        (Some("no"), MemberClass::PhysicalRequired),
        (Some("maybe"), MemberClass::Contradictory),
        (Some(""), MemberClass::Contradictory),
        (Some("   "), MemberClass::Contradictory),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let attributes = marker.map_or(String::new(), |v| format!(r#"optional="{v}""#));
        let xml = format!("<mame>{}</mame>", machine("game", "", &attributes));
        let dat = parse(dir.path(), &xml);
        let disk = &dat.games[0].disks[0];
        assert_eq!(disk.optional.as_deref(), marker);
        assert_eq!(classify_disk_member(disk), expected_class);

        let mut visited = Vec::new();
        visit_dat_file_raw(
            &dir.path().join("catalogue.xml"),
            DatLimits::default(),
            &mut |game| {
                visited.push(game);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(visited[0].disks[0], *disk);

        let index = DatDiskIndex::build(&dat);
        let disk_ref = &index.lookup_disk_sha1(DISK_SHA1)[0];
        assert_eq!(disk_ref.optional.as_deref(), marker);
        let restored: ParsedDat =
            serde_json::from_str(&serde_json::to_string(&dat).unwrap()).unwrap();
        assert_eq!(restored, dat);
        let restored_ref: DatDiskRef =
            serde_json::from_str(&serde_json::to_string(disk_ref).unwrap()).unwrap();
        assert_eq!(restored_ref, *disk_ref);
    }
    // Older persisted declarations without the existing optional field still load.
    let legacy: DatDiskEntry = serde_json::from_str(
        r#"{"name":"disc","sha1":"4242424242424242424242424242424242424242"}"#,
    )
    .unwrap();
    assert_eq!(legacy.optional, None);
    assert_eq!(classify_disk_member(&legacy), MemberClass::PhysicalRequired);
}

#[test]
fn absent_optional_chd_does_not_block_verified_roms_but_required_chds_do() {
    for (attributes, expected) in [
        (r#"optional="yes""#, SetState::Complete),
        (r#"optional="no""#, SetState::Incomplete),
        ("", SetState::Incomplete),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let xml = format!("<mame>{}</mame>", machine("game", "", attributes));
        let outcome = audit(dir.path(), &xml, &["game"]);
        assert_eq!(outcome.sets.len(), 1);
        let set = &outcome.sets[0];
        assert_eq!(set.state, expected, "disk attributes: {attributes}");
        assert_eq!(set.members_verified, ["game.bin"]);
        assert!(set.disks_verified.is_empty());
        if expected == SetState::Complete {
            assert!(set.disks_required.is_empty());
        } else {
            assert_eq!(set.disks_required, ["disc"]);
        }
    }
}

#[test]
fn malformed_optional_values_cannot_claim_complete_or_missing_required() {
    for marker in ["", "true", "maybe", "   "] {
        let dir = tempfile::tempdir().unwrap();
        let attributes = format!(r#"optional="{marker}""#);
        let xml = format!("<mame>{}</mame>", machine("game", "", &attributes));
        let outcome = audit(dir.path(), &xml, &["game"]);
        assert_eq!(
            outcome.sets[0].state,
            SetState::NeedsReview(NeedsReviewReason::ContradictoryMemberFlags),
            "optional={marker:?}"
        );
        assert!(outcome.sets[0].disks_required.is_empty());
    }
}

#[test]
fn undecodable_optional_attributes_fail_parsing() {
    let dir = tempfile::tempdir().unwrap();
    for attributes in [r#"optional="&unknown;""#, r#"optional="yes" optional="no""#] {
        let path = dir.path().join("malformed.xml");
        let xml = format!("<mame>{}</mame>", machine("game", "", attributes));
        std::fs::write(&path, xml).unwrap();
        assert!(matches!(
            parse_mame_listxml(&path, DatLimits::default()),
            Err(ParseError::MalformedXml { .. })
        ));
    }
}

#[test]
fn optional_disks_retain_nodump_and_baddump_evidence() {
    for (status, class, reason) in [
        (
            "nodump",
            MemberClass::UnverifiableNodump,
            BadMetadataReason::NoDump,
        ),
        ("baddump", MemberClass::KnownBad, BadMetadataReason::BadDump),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let attributes = format!(r#"optional="yes" status="{status}""#);
        let xml = format!("<mame>{}</mame>", machine("game", "", &attributes));
        let xml = if status == "nodump" {
            // MAME omits the disk hash when no dump exists.
            xml.replace(&format!(r#" sha1="{DISK_SHA1}""#), "")
        } else {
            xml
        };
        let dat = parse(dir.path(), &xml);
        assert_eq!(dat.games[0].disks[0].status.as_deref(), Some(status));
        assert_eq!(dat.games[0].disks[0].optional.as_deref(), Some("yes"));
        assert_eq!(classify_disk_member(&dat.games[0].disks[0]), class);
        let outcome = audit(dir.path(), &xml, &["game"]);
        assert_eq!(outcome.sets[0].state, SetState::BadMetadata(reason));
        assert_eq!(outcome.sets[0].members_bad[0].rom_name, "disc");
        assert_eq!(outcome.sets[0].members_bad[0].reason, reason);
    }
}

#[test]
fn optional_disks_propagate_through_parent_bios_and_device_proof() {
    for (optional, present_device, expected_dependency) in [
        ("yes", true, DependencyState::Satisfied),
        ("no", true, DependencyState::Missing),
        ("yes", false, DependencyState::Missing),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let disk_attributes = format!(r#"optional="{optional}""#);
        let mut clone = machine(
            "clone",
            r#"cloneof="parent" romof="bios""#,
            r#"optional="yes""#,
        );
        clone = clone.replace("</machine>", r#"<device_ref name="device"/></machine>"#);
        let xml = format!(
            "<mame>{}{}{}{clone}</mame>",
            machine("parent", "", &disk_attributes),
            machine("bios", r#"isbios="yes""#, &disk_attributes),
            machine(
                "device",
                r#"isdevice="yes" runnable="no""#,
                &disk_attributes
            ),
        );
        let dat = parse(dir.path(), &xml);
        assert_eq!(dat.games[3].clone_of.as_deref(), Some("parent"));
        assert_eq!(dat.games[3].rom_of.as_deref(), Some("bios"));
        assert_eq!(dat.games[3].device_refs[0].name.as_deref(), Some("device"));
        assert_eq!(dat.games[1].is_bios.as_deref(), Some("yes"));
        assert_eq!(dat.games[2].is_device.as_deref(), Some("yes"));
        assert_eq!(dat.games[2].runnable.as_deref(), Some("no"));
        let present = if present_device {
            vec!["parent", "bios", "device", "clone"]
        } else {
            vec!["parent", "bios", "clone"]
        };
        let outcome = audit(dir.path(), &xml, &present);
        let clone = outcome
            .sets
            .iter()
            .find(|s| s.identity.game_name == "clone")
            .unwrap();
        assert_eq!(clone.dependencies.state, expected_dependency);
        assert_eq!(clone.dependencies.requirements.len(), 4);
        assert_eq!(
            clone.state,
            if expected_dependency == DependencyState::Satisfied {
                SetState::Complete
            } else {
                SetState::Incomplete
            }
        );
    }
}

#[test]
fn optional_merged_disk_is_not_required_but_required_borrow_still_is() {
    for optional in ["yes", "no"] {
        let dir = tempfile::tempdir().unwrap();
        let xml = format!(
            "<mame>{}{}</mame>",
            machine("parent", "", r#"optional="yes""#),
            machine(
                "clone",
                r#"cloneof="parent" romof="parent""#,
                &format!(r#"optional="{optional}" merge="disc""#)
            ),
        );
        let dat = parse(dir.path(), &xml);
        let borrowed = &dat.games[1].disks[0];
        assert_eq!(borrowed.optional.as_deref(), Some(optional));
        assert_eq!(borrowed.merge.as_deref(), Some("disc"));
        let outcome = audit(dir.path(), &xml, &["parent", "clone"]);
        let clone = outcome
            .sets
            .iter()
            .find(|s| s.identity.game_name == "clone")
            .unwrap();
        if optional == "yes" {
            assert_eq!(clone.state, SetState::Complete);
            assert_eq!(clone.dependencies.state, DependencyState::Satisfied);
            assert_eq!(
                classify_disk_member(borrowed),
                MemberClass::OptionalPhysical
            );
        } else {
            assert_eq!(clone.state, SetState::Incomplete);
            assert_eq!(clone.dependencies.state, DependencyState::Missing);
            assert_eq!(classify_disk_member(borrowed), MemberClass::Borrowed);
        }
    }
}

#[test]
fn equivalent_logiqx_disk_markers_classify_the_same() {
    // Compare meaningful nonempty Logiqx markers. Its pre-existing parser
    // drops empty attribute values; changing that parser is outside this fix.
    for (attributes, expected) in [
        ("", MemberClass::PhysicalRequired),
        (r#"optional="yes""#, MemberClass::OptionalPhysical),
        (r#"optional="no""#, MemberClass::PhysicalRequired),
        (r#"optional="maybe""#, MemberClass::Contradictory),
        (
            r#"optional="yes" merge="disc""#,
            MemberClass::OptionalPhysical,
        ),
        (r#"optional="no" merge="disc""#, MemberClass::Borrowed),
        (
            r#"optional="maybe" merge="disc""#,
            MemberClass::Contradictory,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mame = parse(
            dir.path(),
            &format!("<mame>{}</mame>", machine("game", "", attributes)),
        );
        let logiqx = parse(
            dir.path(),
            &format!(
                r#"<datafile><game name="game"><disk name="disc" sha1="{DISK_SHA1}" {attributes}/></game></datafile>"#
            ),
        );
        assert_eq!(mame.games[0].disks[0], logiqx.games[0].disks[0]);
        assert_eq!(classify_disk_member(&mame.games[0].disks[0]), expected);
        assert_eq!(
            classify_disk_member(&mame.games[0].disks[0]),
            classify_disk_member(&logiqx.games[0].disks[0])
        );
    }
}

#[test]
fn present_chd_keeps_optional_evidence_and_satisfies_required_disk() {
    for (optional, parent_required, expected) in [
        ("yes", false, SetState::Complete),
        ("no", false, SetState::Complete),
        ("yes", true, SetState::Complete),
        ("no", true, SetState::Incomplete),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let xml = format!(
            "<mame>{}</mame>",
            machine("game", "", &format!(r#"optional="{optional}""#))
        );
        let dat = parse(dir.path(), &xml);
        let scan = dir.path().join("collection");
        std::fs::create_dir(&scan).unwrap();
        // Header identity evidence only, matching the existing disk auditor's scope.
        let mut header = [0u8; 124];
        header[..8].copy_from_slice(b"MComprHD");
        header[8..12].copy_from_slice(&124u32.to_be_bytes());
        header[12..16].copy_from_slice(&5u32.to_be_bytes());
        header[32..40].copy_from_slice(&4096u64.to_be_bytes());
        header[56..60].copy_from_slice(&4096u32.to_be_bytes());
        header[60..64].copy_from_slice(&512u32.to_be_bytes());
        header[64..84].fill(0x11);
        header[84..104].fill(0x42);
        if parent_required {
            header[104..124].fill(0x43);
        }
        let path = scan.join("disc.chd");
        std::fs::write(&path, header).unwrap();
        let evidence = audit_chd_disk(&path, &TrustedRoots::none(), &DatDiskIndex::build(&dat));
        assert!(matches!(
            evidence.verdict,
            Some(DiskAuditVerdict::Exact { .. })
        ));
        assert_eq!(evidence.matched_refs[0].optional.as_deref(), Some(optional));
        assert_eq!(evidence.parent_required, parent_required);
        let outcome = audit(dir.path(), &xml, &["game"]);
        assert_eq!(
            outcome.sets[0].state, expected,
            "optional={optional}, parent_required={parent_required}"
        );
        if optional == "no" {
            assert_eq!(outcome.sets[0].disks_required, ["disc"]);
            assert_eq!(outcome.sets[0].disks_verified, ["disc"]);
        } else {
            assert!(outcome.sets[0].disks_required.is_empty());
            assert!(outcome.sets[0].dependencies.requirements.is_empty());
        }
    }
}
