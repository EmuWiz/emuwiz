#![cfg(target_os = "linux")]
archivefs_core::install_test_environment!();
use std::{
    fs,
    path::{Path, PathBuf},
};
mod review_ecd_r2_stress {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn now_ms() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    }
    pub(super) fn child_apply(root: &Path, journal: &Path, tag: &str) -> String {
        use archivefs_core::dat::classification::{
            ContentSelectionPolicy, DatContentClassification, DatOriginalMetadata,
        };
        use archivefs_core::dat::rename_apply::executor::{
            ApplyExecution, HardConflictMode, apply_transaction, build_transaction,
        };
        use archivefs_core::dat::rename_plan::{
            ProposalState, RenamePlan, RenamePlanCounts, RenameProposal, SourceObjectKind,
        };
        let source = root.join(format!("{tag}.original.hdf"));
        fs::write(&source, format!("bytes of {tag}")).unwrap();
        let proposals = vec![RenameProposal {
            source_path: source.clone(),
            current_basename: format!("{tag}.original.hdf"),
            proposed_basename: Some(format!("{tag} canonical.hdf")),
            platform: None,
            platform_display: None,
            source_id: "synthetic-dat".into(),
            source_display_name: "Synthetic DAT".into(),
            game_name: Some(format!("{tag} canonical")),
            rom_name: Some(format!("{tag} canonical.hdf")),
            verdict_label: "Exact".into(),
            match_confident: true,
            explanations: vec![],
            content_policy: ContentSelectionPolicy::AllEntries,
            content_classification: DatContentClassification::unknown(),
            original_metadata: DatOriginalMetadata::default(),
            state: ProposalState::Suggested,
            object_kind: SourceObjectKind::RegularFile,
            ambiguity_reason: None,
            collision: None,
            blockers: vec![],
            extension_status: None,
            sanitisation_notes: vec![],
            actionable: true,
            audited_identity: None,
            is_outer_archive: false,
        }];
        let counts = RenamePlanCounts::from_proposals(&proposals);
        let plan = RenamePlan {
            generation: 7,
            source_id: "synthetic-dat".into(),
            source_display_name: "Synthetic DAT".into(),
            scan_root: root.display().to_string(),
            platform: None,
            platform_display: None,
            content_policy: ContentSelectionPolicy::AllEntries,
            classifier_version: archivefs_core::dat::classification::CLASSIFIER_VERSION.into(),
            proposals,
            counts,
            audited_total: counts.total,
            verified_total: counts.total,
            truncated: false,
        };
        let approved = std::collections::BTreeSet::from([source.display().to_string()]);
        let mut tx = build_transaction(&plan, &approved, 7).unwrap();
        if let Ok(forced) = std::env::var("R2S_FORCE_ID") {
            tx.transaction_id = forced.clone();
            tx.unknown.get_mut("emuwiz_exact_resume_envelope").unwrap()["transaction_id"] =
                forced.into();
        }
        let id = tx.transaction_id.clone();
        let res = apply_transaction(&mut ApplyExecution {
            transaction: &mut tx,
            approved_paths: approved,
            current_generation: 7,
            trusted: archivefs_core::safe_read::TrustedRoots::from_paths([root]),
            journal_dir: journal.to_path_buf(),
            hard_conflict_mode: HardConflictMode::AbortAll,
            cancel: &std::sync::atomic::AtomicBool::new(false),
            directory_policy:
                archivefs_core::dat::rename_apply::preflight::DirectoryPolicy::SameFilesystem,
            allow_symlink_source: false,
        });
        format!(
            "{{\"tag\":\"{tag}\",\"id\":\"{id}\",\"ok\":{}}}",
            res.is_ok()
        )
    }
    #[test]
    fn r2_two_process_transaction_id_collision_stress() {
        if let Ok(role) = std::env::var("R2S_ROLE") {
            let root = PathBuf::from(std::env::var("R2S_ROOT").unwrap());
            let journal = PathBuf::from(std::env::var("R2S_JOURNAL").unwrap());
            let at: u128 = std::env::var("R2S_AT_MS").unwrap().parse().unwrap();
            while now_ms() < at {
                std::hint::spin_loop();
            }
            let line = child_apply(&root, &journal, &role);
            fs::write(root.join("report.json"), line).unwrap();
            return;
        }
        let iters: usize = std::env::var("R2S_ITERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4);
        if iters == 0 {
            eprintln!("R2S_ITERS unset; skipped");
            return;
        }
        let jitter: u128 = std::env::var("R2S_JITTER_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let exe = std::env::current_exe().unwrap();
        let name = "review_ecd_r2_stress::r2_two_process_transaction_id_collision_stress";
        let base = std::env::temp_dir().join(format!("r2s-{}", std::process::id()));
        let (mut same_id, mut lost_journal, mut both_ok) = (0, 0, 0);
        for i in 0..iters {
            let d = base.join(i.to_string());
            let j = d.join("journals");
            fs::create_dir_all(&j).unwrap();
            let (ra, rb) = (d.join("a"), d.join("b"));
            fs::create_dir_all(&ra).unwrap();
            fs::create_dir_all(&rb).unwrap();
            let t0 = now_ms() + 700;
            let spawn = |role: &str, root: &Path, at: u128| {
                std::process::Command::new(&exe)
                    .args(["--exact", name, "--nocapture", "--test-threads=1"])
                    .env("R2S_ROLE", role)
                    .env("R2S_ROOT", root)
                    .env("R2S_JOURNAL", &j)
                    .env("R2S_AT_MS", at.to_string())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            };
            let off = if jitter > 0 {
                (i as u128 * 37) % (jitter + 1)
            } else {
                0
            };
            let mut ca = spawn("A", &ra, t0);
            let mut cb = spawn("B", &rb, t0 + off);
            ca.wait().unwrap();
            cb.wait().unwrap();
            let rep = |r: &Path| fs::read_to_string(r.join("report.json")).unwrap_or_default();
            let (pa, pb) = (rep(&ra), rep(&rb));
            let id = |s: &str| {
                s.split("\"id\":\"")
                    .nth(1)
                    .and_then(|x| x.split('"').next())
                    .unwrap_or("")
                    .to_string()
            };
            let (ia, ib) = (id(&pa), id(&pb));
            let moved_a = ra.join("A canonical.hdf").exists();
            let moved_b = rb.join("B canonical.hdf").exists();
            let describes = |tid: &str, tag: &str| -> bool {
                let p = j.join(format!("{tid}.json"));
                fs::read_to_string(p)
                    .map(|t| {
                        t.contains(&format!("{tag} canonical.hdf"))
                            && t.contains("\"state\": \"applied\"")
                    })
                    .unwrap_or(false)
            };
            let ok_a = describes(&ia, "A");
            let ok_b = describes(&ib, "B");
            if moved_a && moved_b {
                both_ok += 1;
            }
            if !ia.is_empty() && ia == ib {
                same_id += 1;
            }
            if (moved_a && !ok_a) || (moved_b && !ok_b) {
                lost_journal += 1;
            }
            let mut undo_note = String::from("n/a");
            for undo_id in std::collections::BTreeSet::from([ia.clone(), ib.clone()]) {
                if let Ok(mut tx) = archivefs_core::dat::rename_apply::read_journal(
                    &j.join(format!("{undo_id}.json")),
                ) {
                    let r =
                        archivefs_core::dat::rename_apply::rollback::rollback_transaction_confined(
                            &mut tx,
                            &j,
                            &std::sync::atomic::AtomicBool::new(false),
                            &archivefs_core::safe_read::TrustedRoots::from_paths([d.clone()]),
                        );
                    let a_back = ra.join("A.original.hdf").exists();
                    let b_back = rb.join("B.original.hdf").exists();
                    undo_note = format!(
                        "undo_ok={} A_restored={a_back} B_restored={b_back} orphan_renamed_rom_without_record={}",
                        r.is_ok(),
                        (moved_a && !a_back) || (moved_b && !b_back)
                    );
                }
            }
            assert!(
                ra.join("A.original.hdf").exists() && rb.join("B.original.hdf").exists(),
                "both operations must undo independently: {undo_note}"
            );
            eprintln!("R2S_UNDO iter={i} {undo_note}");
            eprintln!(
                "R2S iter={i} idA={ia} idB={ib} same={} movedA={moved_a} movedB={moved_b} journalDescribesA={ok_a} journalDescribesB={ok_b}",
                ia == ib
            );
        }
        assert_eq!(same_id, 0);
        assert_eq!(lost_journal, 0);
        assert_eq!(both_ok, iters);
        eprintln!(
            "R2S_SUMMARY iters={iters} jitter_ms={jitter} both_moved={both_ok} same_id={same_id} moved_without_matching_applied_journal={lost_journal}"
        );
    }
}

use archivefs_core::dat::rename_apply::{self as journal, RenameTransaction, TransactionState};
fn fixture(id: &str) -> RenameTransaction {
    serde_json::from_value(serde_json::json!({
        "transaction_id": id, "plan_generation": 1, "created_at_unix": 1,
        "source_scan_root": "/synthetic", "state": "planned", "entries": []
    }))
    .unwrap()
}
#[test]
fn exclusive_creation_rejects_forced_id_collision_and_preserves_first() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = fixture("forced-collision");
    journal::write_journal(dir.path(), &mut first).unwrap();
    let before = fs::read(dir.path().join("forced-collision.json")).unwrap();
    let mut second = fixture("forced-collision");
    second.source_scan_root = "/other".into();
    assert!(journal::write_journal(dir.path(), &mut second).is_err());
    assert_eq!(
        fs::read(dir.path().join("forced-collision.json")).unwrap(),
        before
    );
}
#[test]
fn stale_revision_cannot_replace_a_newer_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = fixture("revision");
    journal::write_journal(dir.path(), &mut tx).unwrap();
    let mut stale = tx.clone();
    tx.state = TransactionState::Applying;
    journal::write_journal(dir.path(), &mut tx).unwrap();
    stale.state = TransactionState::ApplyFailed;
    assert!(journal::write_journal(dir.path(), &mut stale).is_err());
    assert_eq!(
        journal::read_journal(&dir.path().join("revision.json")).unwrap(),
        tx
    );
}
#[test]
fn legacy_journal_upgrades_without_losing_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = fixture("legacy");
    tx.unknown
        .insert("future".into(), serde_json::json!({"preserve":42}));
    let path = dir.path().join("legacy.json");
    fs::write(&path, serde_json::to_vec(&tx).unwrap()).unwrap();
    let mut loaded = journal::read_journal(&path).unwrap();
    loaded.state = TransactionState::Applying;
    journal::write_journal(dir.path(), &mut loaded).unwrap();
    assert_eq!(journal::read_journal(&path).unwrap(), loaded);
    assert_eq!(loaded.unknown["future"], tx.unknown["future"]);
}
#[test]
fn missing_publication_is_discovered_and_can_be_republished() {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = fixture("gap");
    journal::write_journal(dir.path(), &mut tx).unwrap();
    fs::rename(
        dir.path().join("gap.json"),
        dir.path().join("simulated-crash-preserved"),
    )
    .unwrap();
    let (mut found, problems) = journal::list_journals(dir.path());
    assert_eq!(found.len(), 1);
    assert!(!problems.is_empty());
    journal::write_journal(dir.path(), &mut found[0]).unwrap();
    assert_eq!(
        journal::read_journal(&dir.path().join("gap.json")).unwrap(),
        found[0]
    );
}
#[test]
fn dismissal_does_not_rediscover_or_reuse_the_id() {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = fixture("dismiss");
    journal::write_journal(dir.path(), &mut tx).unwrap();
    journal::remove_journal(dir.path(), "dismiss").unwrap();
    let (found, problems) = journal::list_journals(dir.path());
    assert!(found.is_empty());
    assert!(problems.is_empty(), "{problems:?}");
    assert!(journal::write_journal(dir.path(), &mut fixture("dismiss")).is_err());
}
#[test]
fn checkpoint_cannot_follow_a_foreign_symlink() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let mut tx = fixture("symlink");
    journal::write_journal(dir.path(), &mut tx).unwrap();
    let path = dir.path().join("symlink.json");
    fs::rename(&path, dir.path().join("saved")).unwrap();
    let foreign = dir.path().join("foreign");
    fs::write(&foreign, b"foreign bytes").unwrap();
    symlink(&foreign, &path).unwrap();
    assert!(journal::write_journal(dir.path(), &mut tx).is_err());
    assert_eq!(fs::read(foreign).unwrap(), b"foreign bytes");
}

// Reuses the review's exact syscall pause: a second process inserts a foreign
// journal after final eligibility checks, before publication. The interposer
// has only been extended to cover the new NOREPLACE syscall.
#[test]
fn paused_writer_preserves_foreign_leaf_and_own_undo_evidence() {
    if let Ok(path) = std::env::var("R2_PAUSED_CHILD") {
        let path = PathBuf::from(path);
        let mut tx = journal::read_journal(&path).unwrap();
        let result = archivefs_core::dat::rename_apply::rollback::rollback_transaction_confined(
            &mut tx,
            path.parent().unwrap(),
            &std::sync::atomic::AtomicBool::new(false),
            &archivefs_core::safe_read::TrustedRoots::from_paths([path
                .parent()
                .unwrap()
                .parent()
                .unwrap()]),
        );
        assert!(result.is_err(), "foreign publication must stop Undo");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("roms");
    let journals = dir.path().join("journals");
    fs::create_dir(&root).unwrap();
    let report = review_ecd_r2_stress::child_apply(&root, &journals, "A");
    let report: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(report["ok"], true);
    let id = report["id"].as_str().unwrap();
    let path = journals.join(format!("{id}.json"));
    let other_root = dir.path().join("other-roms");
    fs::create_dir(&other_root).unwrap();
    let other: serde_json::Value = serde_json::from_str(&review_ecd_r2_stress::child_apply(
        &other_root,
        &journals,
        "B",
    ))
    .unwrap();
    assert_eq!(other["ok"], true);
    let foreign =
        fs::read(journals.join(format!("{}.json", other["id"].as_str().unwrap()))).unwrap();
    let library = dir.path().join("gate.so");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/r2_journal_gate.c");
    assert!(
        std::process::Command::new("cc")
            .args(["-shared", "-fPIC", "-O2"])
            .arg(source)
            .arg("-ldl")
            .arg("-o")
            .arg(&library)
            .status()
            .unwrap()
            .success()
    );
    for crash in [false, true] {
        // Restore from owned recovery evidence between the two independent cases.
        if crash {
            fs::remove_file(&path).unwrap();
            let (mut recovered, _) = journal::list_journals(&journals);
            let own = recovered
                .iter_mut()
                .find(|t| t.transaction_id == id)
                .unwrap();
            journal::write_journal(&journals, own).unwrap();
        }
        let ready = dir.path().join(format!("ready-{crash}"));
        let release = dir.path().join(format!("release-{crash}"));
        let mut held_before_pause = journal::read_journal(&path).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "paused_writer_preserves_foreign_leaf_and_own_undo_evidence",
                "--nocapture",
            ])
            .env("R2_PAUSED_CHILD", &path)
            .env("LD_PRELOAD", &library)
            .env("ORG_REVIEW_GATE_DIR", &journals)
            .env("ORG_REVIEW_GATE_LEAF", path.file_name().unwrap())
            .env("ORG_REVIEW_GATE_READY", &ready)
            .env("ORG_REVIEW_GATE_RELEASE", &release)
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while !ready.exists() {
            assert!(start.elapsed().as_secs() < 15, "gate did not fire");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            journal::write_journal(&journals, &mut held_before_pause).is_err(),
            "the live operation lease must exclude another writer"
        );
        assert!(other_root.join("B canonical.hdf").exists());
        assert!(!other_root.join("B.original.hdf").exists());
        if crash {
            child.kill().unwrap();
            child.wait().unwrap();
        } else {
            let stage = dir.path().join("foreign-stage");
            fs::write(&stage, &foreign).unwrap();
            fs::rename(stage, &path).unwrap();
            fs::write(&release, b"release").unwrap();
            assert!(child.wait().unwrap().success());
            assert_eq!(fs::read(&path).unwrap(), foreign);
        }
        assert!(root.join("A canonical.hdf").exists());
        assert!(!root.join("A.original.hdf").exists());
        let (found, problems) = journal::list_journals(&journals);
        assert!(found.iter().any(|t| t.transaction_id == id
            && t.entries[0].destination_path == root.join("A canonical.hdf")));
        assert!(!problems.is_empty());
        if crash {
            let mut own = found.into_iter().find(|t| t.transaction_id == id).unwrap();
            let result =
                archivefs_core::dat::rename_apply::rollback::rollback_transaction_confined(
                    &mut own,
                    &journals,
                    &std::sync::atomic::AtomicBool::new(false),
                    &archivefs_core::safe_read::TrustedRoots::from_paths([&root]),
                )
                .unwrap();
            assert!(matches!(
                result.result,
                archivefs_core::dat::rename_apply::RollbackResult::FullyRolledBack
            ));
            assert!(root.join("A.original.hdf").exists());
        }
    }
}

#[test]
fn partial_pending_snapshot_never_replaces_complete_recovery_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let mut tx = fixture("partial");
    journal::write_journal(dir.path(), &mut tx).unwrap();
    let store = dir.path().join(".r2-journal-partial");
    fs::write(
        store.join("pending-crashed-writer"),
        b"{\"transaction_id\":",
    )
    .unwrap();
    fs::rename(
        dir.path().join("partial.json"),
        store.join("displaced-crashed.json"),
    )
    .unwrap();
    let (found, problems) = journal::list_journals(dir.path());
    assert_eq!(found, vec![tx]);
    assert_eq!(problems.len(), 1);
    assert_eq!(
        fs::read(store.join("pending-crashed-writer")).unwrap(),
        b"{\"transaction_id\":"
    );
}

#[test]
fn interrupted_legacy_migration_retains_and_can_recover_the_original_journal() {
    for crash_stage in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let tx = fixture("legacy-crash");
        let original = serde_json::to_vec(&tx).unwrap();
        let path = dir.path().join("legacy-crash.json");
        fs::write(&path, &original).unwrap();
        let store = dir.path().join(".r2-journal-legacy-crash");
        fs::create_dir(&store).unwrap();
        fs::write(store.join("pending-legacy-crashed"), b"partial").unwrap();
        if crash_stage > 0 {
            fs::write(store.join("0000000000000000.json"), &original).unwrap();
        }
        let mut recovered = if crash_stage == 2 {
            fs::rename(&path, store.join("displaced-crashed.json")).unwrap();
            let (mut transactions, problems) = journal::list_journals(dir.path());
            assert_eq!(transactions.len(), 1);
            assert!(!problems.is_empty());
            transactions.pop().unwrap()
        } else {
            journal::read_journal(&path).unwrap()
        };
        recovered.state = TransactionState::Applying;
        journal::write_journal(dir.path(), &mut recovered).unwrap();
        assert_eq!(journal::read_journal(&path).unwrap(), recovered);
        assert_eq!(
            fs::read(store.join("0000000000000000.json")).unwrap(),
            original
        );
        assert_eq!(
            fs::read(store.join("pending-legacy-crashed")).unwrap(),
            b"partial"
        );
    }
}

#[test]
fn forced_two_process_identity_collision_authorizes_only_one_apply() {
    for _ in 0..12 {
        let dir = tempfile::tempdir().unwrap();
        let journals = dir.path().join("journals");
        fs::create_dir(&journals).unwrap();
        let roots = [dir.path().join("A"), dir.path().join("B")];
        for root in &roots {
            fs::create_dir(root).unwrap();
        }
        let deadline = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
            + 200;
        let spawn = |i: usize| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "review_ecd_r2_stress::r2_two_process_transaction_id_collision_stress",
                ])
                .env("R2S_ROLE", if i == 0 { "A" } else { "B" })
                .env("R2S_ROOT", &roots[i])
                .env("R2S_JOURNAL", &journals)
                .env("R2S_AT_MS", deadline.to_string())
                .env("R2S_FORCE_ID", "forced-process-id")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut a = spawn(0);
        let mut b = spawn(1);
        assert!(a.wait().unwrap().success());
        assert!(b.wait().unwrap().success());
        let reports: Vec<serde_json::Value> = roots
            .iter()
            .map(|r| serde_json::from_slice(&fs::read(r.join("report.json")).unwrap()).unwrap())
            .collect();
        assert_eq!(reports.iter().filter(|r| r["ok"] == true).count(), 1);
        let (mut records, problems) = journal::list_journals(&journals);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(records.len(), 1);
        for (i, tag) in ["A", "B"].iter().enumerate() {
            let applied = reports[i]["ok"] == true;
            assert_eq!(
                roots[i].join(format!("{tag} canonical.hdf")).exists(),
                applied
            );
            assert_eq!(
                roots[i].join(format!("{tag}.original.hdf")).exists(),
                !applied
            );
            if applied {
                assert_eq!(
                    records[0].entries[0].destination_path,
                    roots[i].join(format!("{tag} canonical.hdf"))
                );
            }
        }
        let result = archivefs_core::dat::rename_apply::rollback::rollback_transaction_confined(
            &mut records[0],
            &journals,
            &std::sync::atomic::AtomicBool::new(false),
            &archivefs_core::safe_read::TrustedRoots::from_paths([dir.path()]),
        )
        .unwrap();
        assert!(matches!(
            result.result,
            archivefs_core::dat::rename_apply::RollbackResult::FullyRolledBack
        ));
        assert!(roots[0].join("A.original.hdf").exists());
        assert!(roots[1].join("B.original.hdf").exists());
    }
}
