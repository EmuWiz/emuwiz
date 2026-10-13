use archivefs_core::dat::rename_apply::{TransactionState, journal};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
fn apply_batch(
    root: &Path,
    journal: &Path,
    count: usize,
) -> archivefs_core::dat::rename_apply::RenameTransaction {
    use archivefs_core::dat::classification::{
        ContentSelectionPolicy, DatContentClassification, DatOriginalMetadata,
    };
    use archivefs_core::dat::rename_apply::executor::{
        ApplyExecution, HardConflictMode, apply_transaction, build_transaction,
    };
    use archivefs_core::dat::rename_plan::{
        ProposalState, RenamePlan, RenamePlanCounts, RenameProposal, SourceObjectKind,
    };
    let proposals: Vec<_> = (0..count)
        .map(|i| {
            let tag = format!("item{i}");
            let source = root.join(format!("{tag}.original.hdf"));
            fs::write(&source, format!("bytes of {tag}")).unwrap();
            RenameProposal {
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
            }
        })
        .collect();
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
    let approved = plan
        .proposals
        .iter()
        .map(|p| p.source_path.display().to_string())
        .collect();
    let mut tx = build_transaction(&plan, &approved, 7).unwrap();
    if let Ok(forced) = std::env::var("R2S_FORCE_ID") {
        tx.transaction_id = forced.clone();
        tx.unknown.get_mut("emuwiz_exact_resume_envelope").unwrap()["transaction_id"] =
            forced.into();
    }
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
    res.expect("Apply failed");
    assert_eq!(
        tx.state,
        archivefs_core::dat::rename_apply::TransactionState::Applied
    );
    assert!(
        tx.entries
            .iter()
            .all(|e| e.state == archivefs_core::dat::rename_apply::EntryState::Applied)
    );
    tx
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    let mode = &args[1];
    let base = PathBuf::from(&args[2]);
    let root = base.join("roms");
    let journals = base.join("journals");
    fs::create_dir_all(&root).unwrap();
    if mode == "apply" {
        let n = args.get(3).map(|s| s.parse().unwrap()).unwrap_or(1);
        let tx = apply_batch(&root, &journals, n);
        fs::write(base.join("id.txt"), &tx.transaction_id).unwrap();
        println!("APPLIED id={} entries={}", tx.transaction_id, n);
        return;
    }
    let (transactions, problems) = journal::list_journals(&journals);
    println!(
        "DISCOVERY transactions={} problems={:?}",
        transactions.len(),
        problems
    );
    let id = fs::read_to_string(base.join("id.txt")).ok();
    let mut tx = transactions
        .into_iter()
        .find(|t| id.as_ref().is_none_or(|id| id == &t.transaction_id))
        .expect("Missing recovery transaction");
    if mode == "inspect" {
        println!(
            "INSPECT id={} state={:?} entries={:?}",
            tx.transaction_id,
            tx.state,
            tx.entries.iter().map(|e| e.state).collect::<Vec<_>>()
        );
        return;
    }
    if mode == "checkpoint" {
        journal::write_journal(&journals, &mut tx).expect("checkpoint failed");
        println!("CHECKPOINT success");
        return;
    }
    if mode == "undo" {
        let outcome = archivefs_core::dat::rename_apply::rollback_transaction_confined(
            &mut tx,
            &journals,
            &AtomicBool::new(false),
            &archivefs_core::safe_read::TrustedRoots::from_paths([&root]),
        )
        .expect("Undo error");
        assert_eq!(
            outcome.result,
            archivefs_core::dat::rename_apply::RollbackResult::FullyRolledBack
        );
        assert_eq!(tx.state, TransactionState::RolledBack);
        for e in &tx.entries {
            assert_eq!(
                fs::read(&e.source_path).unwrap(),
                format!(
                    "bytes of {}",
                    e.source_path
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .strip_suffix(".original.hdf")
                        .unwrap()
                )
                .as_bytes()
            );
            assert!(!e.destination_path.exists());
            assert!(!e.blocks_full_rollback());
        }
        println!(
            "UNDO_VERIFIED id={} entries={}",
            tx.transaction_id,
            tx.entries.len()
        );
        return;
    }
    panic!("unknown mode");
}
#[unsafe(no_mangle)]
pub extern "C" fn r2_fork_child_action() {
    let base = PathBuf::from(std::env::var("R2_FORK_BASE").unwrap());
    let journals = base.join("journals");
    let root = base.join("roms");
    let (mut txs, problems) = journal::list_journals(&journals);
    eprintln!(
        "FORK_FRESH_UNDO_DISCOVERY txs={} problems={:?}",
        txs.len(),
        problems
    );
    let tx = &mut txs[0];
    let result = archivefs_core::dat::rename_apply::rollback_transaction_confined(
        tx,
        &journals,
        &AtomicBool::new(false),
        &archivefs_core::safe_read::TrustedRoots::from_paths([&root]),
    );
    eprintln!(
        "FORK_FRESH_UNDO_RESULT ok={} result={:?}",
        result.is_ok(),
        result.as_ref().map(|o| &o.result)
    );
}
