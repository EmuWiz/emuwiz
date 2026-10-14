use dat::rename_apply::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn load(path: &Path) -> RenameTransaction {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}
fn save(path: &Path, tx: &RenameTransaction) {
    std::fs::write(path, serde_json::to_vec_pretty(tx).unwrap()).unwrap();
}
fn observe(path: &Path) -> serde_json::Value {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::Value::Null,
        Err(e) => serde_json::json!({"error":e.to_string()}),
        Ok(_) => match identity::capture_identity(path) {
            Ok(v) => serde_json::to_value(v).unwrap(),
            Err(e) => serde_json::json!({"error":e.to_string()}),
        },
    }
}
fn main() {
    let a: Vec<_> = std::env::args().collect();
    let mode = a[1].as_str();
    if mode == "id" {
        println!("{}", new_transaction_id(123456));
        return;
    }
    let root = PathBuf::from(&a[2]);
    assert!(root.is_absolute());
    if mode == "prepare" {
        let source = root.join(&a[4]);
        let destination = root.join(&a[5]);
        let mut tx = RenameTransaction {
            transaction_id: a[3].clone(),
            plan_generation: 1,
            classifier_version: Some(dat::classification::CLASSIFIER_VERSION.to_string()),
            created_at_unix: 1,
            source_scan_root: root.to_string_lossy().into_owned(),
            state: TransactionState::Planned,
            entries: vec![TransactionEntry {
                source_path: source.clone(),
                destination_path: destination.clone(),
                original_basename: source.file_name().unwrap().to_string_lossy().into_owned(),
                proposed_basename: destination
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                identity: identity::capture_identity(&source).unwrap(),
                operation: Default::default(),
                preflight_passed: false,
                preflight_failures: vec![],
                state: EntryState::Planned,
                failure_reason: None,
                applied_at_unix: None,
                rolled_back_at_unix: None,
                unknown: Default::default(),
            }],
            created_directories: vec![],
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        };
        if let Some(count) = a.get(7) {
            let template = tx.entries[0].clone();
            tx.entries = (0..count.parse::<usize>().unwrap())
                .map(|i| {
                    let mut e = template.clone();
                    e.source_path = root.join(format!("s{i:03}.bin"));
                    e.destination_path = root.join(format!("d{i:03}.bin"));
                    e.original_basename = e
                        .source_path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    e.proposed_basename = e
                        .destination_path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    e.identity = identity::capture_identity(&e.source_path).unwrap();
                    e
                })
                .collect();
            tx.unknown.insert(
                "opaque_preserved".into(),
                serde_json::json!("x".repeat(a[8].parse().unwrap())),
            );
        }
        save(Path::new(&a[6]), &tx);
        println!("prepared");
        return;
    }
    if mode == "discover" {
        let (r, p) = find_recovery_transactions(&root);
        let (u, q) = find_rollbackable_transactions(&root);
        println!(
            "{}",
            serde_json::json!({"recovery":r.iter().map(|t|&t.transaction_id).collect::<Vec<_>>(),"rollbackable":u.iter().map(|t|&t.transaction_id).collect::<Vec<_>>(),"problems":p,"rollback_problems":q})
        );
        return;
    }
    let path = PathBuf::from(&a[3]);
    let mut tx = load(&path);
    if mode == "write" {
        if let Some(s) = a.get(4) {
            tx.unknown
                .insert("probe_generation".into(), serde_json::json!(s));
        }
        journal::write_journal(&root, &tx).unwrap();
        println!("written");
        return;
    }
    if mode == "read" {
        let tx = journal::read_journal(&path).unwrap();
        println!(
            "{}",
            serde_json::json!({"id":tx.transaction_id,"state":format!("{:?}",tx.state),"entry":format!("{:?}",tx.entries[0].state),"unknown":tx.unknown})
        );
        return;
    }
    if mode == "probe" {
        let observations: Vec<_> = tx
            .entries
            .iter()
            .map(|e| {
                serde_json::json!({
                 "source":observe(&e.source_path),
                 "destination":observe(&e.destination_path)
                })
            })
            .collect();
        println!("{}", serde_json::json!({"objects":observations}));
        return;
    }
    let mut operation_success = false;
    let cancel = AtomicBool::new(false);
    let outcome = match mode {
        "apply" => {
            let approved = tx
                .entries
                .iter()
                .map(|e| e.source_path.to_string_lossy().into_owned())
                .collect();
            let scan = PathBuf::from(&tx.source_scan_root);
            let result = executor::apply_transaction(&mut ApplyExecution {
                transaction: &mut tx,
                approved_paths: approved,
                current_generation: 1,
                trusted: safe_read::TrustedRoots::from_paths([scan]),
                journal_dir: root.clone(),
                hard_conflict_mode: HardConflictMode::AbortAll,
                cancel: &cancel,
                directory_policy: DirectoryPolicy::SameDirectory,
                allow_symlink_source: false,
            });
            operation_success = result
                .as_ref()
                .is_ok_and(|o| o.transaction.state == TransactionState::Applied);
            format!("{result:?}")
        }
        "undo" | "undo-confined" => {
            let trusted =
                safe_read::TrustedRoots::from_paths([PathBuf::from(&tx.source_scan_root)]);
            let result = if mode == "undo-confined" {
                rollback::rollback_transaction_confined(&mut tx, &root, &cancel, &trusted)
            } else {
                rollback::rollback_transaction(&mut tx, &root, &cancel)
            };
            operation_success = result
                .as_ref()
                .is_ok_and(|o| matches!(o.result, RollbackResult::FullyRolledBack));
            format!("{result:?}")
        }
        "reconcile" => {
            let result = reconcile::reconcile_recovery(&mut tx, &root);
            operation_success = result.is_ok();
            format!("{result:?}")
        }
        other => panic!("unsupported mode {other}"),
    };
    save(&path, &tx);
    println!(
        "{}",
        serde_json::json!({"operation_success":operation_success,"outcome":outcome,"state":format!("{:?}",tx.state),"entry":format!("{:?}",tx.entries[0].state)})
    );
}
