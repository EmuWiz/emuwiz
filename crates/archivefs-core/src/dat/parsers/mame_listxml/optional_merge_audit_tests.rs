//! Both parsers -> actual file audit -> unchanged native MAME command planning.

use super::*;
use crate::dat::dependency::{DependencyKind, DependencyOutcome};
use crate::dat::set::SetResolution;
use crate::launch::mame_command::{MameCommandPlan, build_mame_command_plan};
use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use crate::launch::readiness::LaunchBlockerKind;

fn node(name: &str, attributes: &str, disks: &str) -> String {
    let bytes = payload(name);
    let sha1 = Sha1::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    format!(
        r#"<machine name="{name}" {attributes}><rom name="{name}.bin" size="{}" sha1="{sha1}"/>{disks}</machine>"#,
        bytes.len()
    )
}

fn disk_xml(name: &str, identity: Option<u8>, attributes: &str) -> String {
    let hash = identity.map_or(String::new(), |b| {
        format!(r#"sha1="{}""#, format!("{b:02x}").repeat(20))
    });
    format!(r#"<disk name="{name}" {hash} {attributes}/>"#)
}

fn document(format: &str, machines: &str) -> String {
    if format == "listxml" {
        format!("<mame>{machines}</mame>")
    } else {
        format!(
            "<datafile><header><name>MAME</name></header>{}</datafile>",
            machines
                .replace("<machine ", "<game ")
                .replace("</machine>", "</game>")
        )
    }
}

fn image(dir: &Path, name: &str, identity: u8) {
    let scan = dir.join("collection");
    std::fs::create_dir_all(&scan).unwrap();
    let mut header = [0; 124];
    header[..8].copy_from_slice(b"MComprHD");
    header[8..12].copy_from_slice(&124_u32.to_be_bytes());
    header[12..16].copy_from_slice(&5_u32.to_be_bytes());
    header[32..40].copy_from_slice(&4096_u64.to_be_bytes());
    header[56..60].copy_from_slice(&4096_u32.to_be_bytes());
    header[60..64].copy_from_slice(&512_u32.to_be_bytes());
    header[84..104].fill(identity);
    // Existing storage evidence reads only this header. This fixture does
    // not establish or add CHD content verification.
    std::fs::write(scan.join(format!("{name}.chd")), header).unwrap();
}

fn set<'a>(outcome: &'a DatAuditOutcome, name: &str) -> &'a SetResolution {
    outcome
        .sets
        .iter()
        .find(|s| s.identity.game_name == name)
        .unwrap()
}

fn launch(set: &SetResolution) -> MameCommandPlan {
    build_mame_command_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Arcade".into(),
            game_key: set.identity.game_name.clone(),
        }),
        std::slice::from_ref(set),
        Some(Path::new("/synthetic/mame")),
        set.archive_path.parent(),
    )
}

fn merge_outcome(set: &SetResolution) -> DependencyOutcome {
    let merged = set
        .dependencies
        .requirements
        .iter()
        .filter(|r| r.kind == DependencyKind::MergedDisk)
        .collect::<Vec<_>>();
    assert_eq!(merged.len(), 1);
    merged[0].outcome
}

fn assert_valid_root_audit(format: &str) {
    {
        for intermediaries in [1, 3] {
            let dir = tempfile::tempdir().unwrap();
            let mut machines = node("root", "", &disk_xml("root-image", Some(0x42), ""));
            let mut present = vec!["root".to_string()];
            let mut provider = "root".to_string();
            let mut member = "root-image".to_string();
            for i in 1..=intermediaries {
                let name = format!("middle{i}");
                machines.push_str(&node(
                    &name,
                    &format!(r#"romof="{provider}""#),
                    &disk_xml(
                        "alias",
                        None,
                        &format!(r#"optional="yes" merge="{member}""#),
                    ),
                ));
                present.push(name.clone());
                provider = name;
                member = "alias".into();
            }
            machines.push_str(&node(
                "child",
                &format!(r#"romof="{provider}""#),
                &disk_xml("child-image", None, r#"merge="alias""#),
            ));
            present.push("child".into());
            image(dir.path(), "root", 0x42);
            let outcome = audit(
                dir.path(),
                &document(format, &machines),
                &present.iter().map(String::as_str).collect::<Vec<_>>(),
            );
            let child = set(&outcome, "child");
            println!(
                "{format}/{intermediaries}: {:?}/{:?}",
                child.state, child.dependencies.state
            );
            assert_eq!(child.state, SetState::Complete);
            assert_eq!(merge_outcome(child), DependencyOutcome::Satisfied);
            let plan = launch(child);
            assert!(plan.blockers.is_empty(), "{plan:?}");
            assert!(plan.command.is_some());
        }
    }
}

fn assert_undeclared_member_audit(format: &str) {
    {
        let dir = tempfile::tempdir().unwrap();
        let machines = node("root", "", &disk_xml("root-image", Some(0x43), ""))
            + &node(
                "middle",
                r#"romof="root""#,
                &disk_xml(
                    "middle-image",
                    Some(0x42),
                    r#"optional="yes" merge="undeclared-image""#,
                ),
            )
            + &node(
                "child",
                r#"romof="middle""#,
                &disk_xml("child-image", None, r#"merge="middle-image""#),
            );
        image(dir.path(), "root", 0x43);
        image(dir.path(), "middle", 0x42);
        let outcome = audit(
            dir.path(),
            &document(format, &machines),
            &["root", "middle", "child"],
        );
        let child = set(&outcome, "child");
        let plan = launch(child);
        println!(
            "{format}: {:?}/{:?}, blockers={:?}",
            child.state, child.dependencies.state, plan.blockers
        );
        assert_eq!(
            child.state,
            SetState::NeedsReview(NeedsReviewReason::ContradictoryDependencyMetadata)
        );
        assert_eq!(merge_outcome(child), DependencyOutcome::Contradictory);
        assert!(plan.command.is_none());
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::MameDependencyBlocked)
        );
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::MameSetVerdictUnavailable)
        );
    }
}

#[test]
fn optional_merge_fault_audits_never_authorize_required_launch() {
    for format in ["listxml", "logiqx"] {
        for (fault, expected) in [
            ("missing-root-content", DependencyOutcome::Missing),
            ("undeclared-provider", DependencyOutcome::Contradictory),
            ("wrong-identity", DependencyOutcome::Contradictory),
            ("duplicate-member", DependencyOutcome::Ambiguous),
            ("duplicate-provider", DependencyOutcome::Ambiguous),
            ("cycle", DependencyOutcome::Cycle),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut root_disks = disk_xml("root-image", Some(0x43), "");
            let mut provider = "root";
            let mut middle_hash = None;
            let mut root_attributes = "";
            if fault == "undeclared-provider" {
                provider = "undeclared";
            }
            if fault == "wrong-identity" {
                middle_hash = Some(0x42);
            }
            if fault == "duplicate-member" {
                root_disks.push_str(&disk_xml("root-image", Some(0x44), ""));
            }
            if fault == "cycle" {
                root_disks = disk_xml("root-image", None, r#"optional="yes" merge="middle-image""#);
                root_attributes = r#"romof="middle""#;
            }
            let mut machines = node("root", root_attributes, &root_disks)
                + &node(
                    "middle",
                    &format!(r#"romof="{provider}""#),
                    &disk_xml(
                        "middle-image",
                        middle_hash,
                        r#"optional="yes" merge="root-image""#,
                    ),
                )
                + &node(
                    "child",
                    r#"romof="middle""#,
                    &disk_xml("child-image", None, r#"merge="middle-image""#),
                );
            if fault == "duplicate-provider" {
                machines.push_str(&node("root", "", &root_disks));
            }
            if fault != "missing-root-content" && fault != "cycle" {
                image(dir.path(), "root", 0x43);
            }
            // Evidence at the intermediary must not mask wrong metadata.
            if middle_hash.is_some() {
                image(dir.path(), "middle", 0x42);
            }
            let outcome = audit(
                dir.path(),
                &document(format, &machines),
                &["root", "middle", "child"],
            );
            let child = set(&outcome, "child");
            assert_eq!(
                merge_outcome(child),
                expected,
                "{format}/{fault}: {child:?}"
            );
            assert_ne!(child.state, SetState::Complete, "{format}/{fault}");
            let plan = launch(child);
            assert!(plan.command.is_none(), "{format}/{fault}");
            assert!(
                plan.blockers
                    .iter()
                    .any(|b| b.kind == LaunchBlockerKind::MameDependencyBlocked),
                "{format}/{fault}: {plan:?}"
            );
        }
    }
}

#[test]
fn optional_merge_owner_stays_optional_when_another_set_requires_it() {
    for format in ["listxml", "logiqx"] {
        let dir = tempfile::tempdir().unwrap();
        let machines = node("root", "", &disk_xml("root-image", Some(0x42), ""))
            + &node(
                "middle",
                r#"romof="root""#,
                &disk_xml(
                    "middle-image",
                    Some(0x42),
                    r#"optional="yes" merge="root-image""#,
                ),
            )
            + &node(
                "child",
                r#"romof="middle""#,
                &disk_xml("child-image", None, r#"merge="middle-image""#),
            );
        let outcome = audit(
            dir.path(),
            &document(format, &machines),
            &["root", "middle", "child"],
        );
        let middle = set(&outcome, "middle");
        assert_eq!(middle.state, SetState::Complete);
        assert!(middle.disks_required.is_empty());
        assert!(
            middle
                .dependencies
                .requirements
                .iter()
                .all(|r| r.kind != DependencyKind::MergedDisk)
        );
        assert!(launch(middle).blockers.is_empty());
        let child = set(&outcome, "child");
        assert_eq!(child.state, SetState::Incomplete);
        assert_eq!(merge_outcome(child), DependencyOutcome::Missing);
        assert!(launch(child).command.is_none());
    }
}

#[test]
fn optional_merge_correction_preserves_verified_rom_only_launches() {
    for format in ["listxml", "logiqx"] {
        let dir = tempfile::tempdir().unwrap();
        let outcome = audit(
            dir.path(),
            &document(format, &node("control", "", "")),
            &["control"],
        );
        let control = set(&outcome, "control");
        assert_eq!(control.state, SetState::Complete);
        assert_eq!(control.dependencies.state, DependencyState::NotApplicable);
        assert!(launch(control).blockers.is_empty());
        assert!(launch(control).command.is_some());
    }
}

#[test]
fn optional_merge_required_bios_and_device_consumers_retain_launch_blockers() {
    for format in ["listxml", "logiqx"] {
        for kind in ["bios", "device"] {
            let dir = tempfile::tempdir().unwrap();
            let flags = if kind == "bios" {
                r#"isbios="yes" romof="middle""#
            } else {
                r#"isdevice="yes" runnable="no" romof="middle""#
            };
            let host_attributes = if kind == "bios" {
                r#"romof="consumer""#
            } else {
                ""
            };
            let host = if kind == "device" {
                r#"<device_ref name="consumer"/>"#
            } else {
                ""
            };
            let machines = node("root", "", &disk_xml("root-image", Some(0x43), ""))
                + &node(
                    "middle",
                    r#"romof="root""#,
                    &disk_xml(
                        "middle-image",
                        Some(0x42),
                        r#"optional="yes" merge="undeclared-image""#,
                    ),
                )
                + &node(
                    "consumer",
                    flags,
                    &disk_xml("consumer-image", None, r#"merge="middle-image""#),
                )
                + &node("host", host_attributes, host);
            image(dir.path(), "root", 0x43);
            image(dir.path(), "middle", 0x42);
            let outcome = audit(
                dir.path(),
                &document(format, &machines),
                &["root", "middle", "consumer", "host"],
            );
            let host = set(&outcome, "host");
            let dependency_kind = if kind == "bios" {
                DependencyKind::Bios
            } else {
                DependencyKind::Device
            };
            assert!(
                host.dependencies
                    .requirements
                    .iter()
                    .any(|r| r.kind == dependency_kind
                        && r.outcome == DependencyOutcome::Contradictory),
                "{format}/{kind}: {host:?}"
            );
            let plan = launch(host);
            assert!(plan.command.is_none());
            assert!(
                plan.blockers
                    .iter()
                    .any(|b| b.kind == LaunchBlockerKind::MameDependencyBlocked),
                "{format}/{kind}: {plan:?}"
            );
        }
    }
}

#[test]
fn optional_merge_valid_root_listxml_audit_authorizes_required_borrower() {
    assert_valid_root_audit("listxml");
}
#[test]
fn optional_merge_valid_root_logiqx_audit_authorizes_required_borrower() {
    assert_valid_root_audit("logiqx");
}
#[test]
fn optional_merge_undeclared_member_listxml_audit_retains_launch_blockers() {
    assert_undeclared_member_audit("listxml");
}
#[test]
fn optional_merge_undeclared_member_logiqx_audit_retains_launch_blockers() {
    assert_undeclared_member_audit("logiqx");
}
