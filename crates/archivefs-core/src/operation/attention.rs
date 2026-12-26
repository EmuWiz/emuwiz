//! Bounded background receipt ingestion, separate from page rendering. Reuses
//! the registry's projections; never previews rollback, hashes backups, walks
//! library roots. Compact receipts use the canonical reader, including bounded
//! terminal identity verification; all payload reads share this index's budget.
use super::saved_attention::FileStamp;
use super::*;
use crate::attention::{AttentionSnapshot, operation_attention};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;

#[derive(Clone, Debug, Default)]
pub struct AttentionReceiptPaths {
    pub rename: Option<PathBuf>,
    pub library_views: Option<PathBuf>,
    pub shared_apply: Option<PathBuf>,
    pub database: Option<PathBuf>,
}

const MAX_DIRECTORY_ENTRIES: usize = 4096;
const MAX_RECEIPT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

fn note(snapshot: &mut AttentionSnapshot, message: String) {
    snapshot.limited = true;
    if snapshot.coverage_notes.len() < 20 {
        snapshot.coverage_notes.push(message);
    }
}

/// Only four known, flat application receipt directories are read. Limits are
/// explicit coverage gaps, never a claim that an omitted source is healthy.
pub fn attention_receipt_snapshot(paths: &AttentionReceiptPaths) -> AttentionSnapshot {
    read_receipts(paths).0
}

/// The snapshot, and whether it rests on nothing but the receipt files that
/// [`receipt_stamps`] looks at. A compact receipt is checked against recovery
/// state kept elsewhere, so a result with one in it is never "unchanged".
pub(super) fn read_receipts(paths: &AttentionReceiptPaths) -> (AttentionSnapshot, bool) {
    let mut only_files = true;
    let mut snapshot = AttentionSnapshot::default();
    let mut budget = MAX_TOTAL_BYTES;
    let mut views = BTreeMap::<String, (String, crate::attention::AttentionItem)>::new();
    let mut shared_records = BTreeMap::new();
    let mut rollbacks = BTreeMap::new();
    let database_parent = paths
        .database
        .as_ref()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf);
    for (kind, directory) in [
        ("rename", &paths.rename),
        ("library-view", &paths.library_views),
        ("shared", &paths.shared_apply),
        ("restore", &database_parent),
    ] {
        let Some(directory) = directory else {
            note(
                &mut snapshot,
                format!("{kind} receipt location is unavailable."),
            );
            continue;
        };
        #[cfg(target_os = "linux")]
        if kind == "rename"
            && let Some(result) = crate::dat::rename_apply::compact_recovery::discovery_bounded(
                directory,
                &mut budget,
            )
        {
            only_files = false;
            match result {
                Ok(path) if path.is_file() => (),
                Ok(path) => note(
                    &mut snapshot,
                    format!("Missing compact receipt: {}", path.display()),
                ),
                Err(e) => note(
                    &mut snapshot,
                    format!("Cannot inspect compact receipt evidence: {e}"),
                ),
            }
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                note(&mut snapshot, format!("Cannot read {kind} receipts: {e}"));
                continue;
            }
        };
        for (index, entry) in entries
            // Lock files beside rename journals (`<id>.live`) are not receipts
            // and never count towards the bound.
            .filter(|entry| {
                !entry.as_ref().is_ok_and(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(crate::dat::rename_apply::journal::LIVE_LOCK_SUFFIX)
                })
            })
            .enumerate()
        {
            if index == MAX_DIRECTORY_ENTRIES {
                note(
                    &mut snapshot,
                    format!(
                        "{kind} receipt directory exceeded {MAX_DIRECTORY_ENTRIES} entries. Review complete history in its workflow."
                    ),
                );
                break;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    note(
                        &mut snapshot,
                        format!("Cannot enumerate {kind} receipt: {e}"),
                    );
                    continue;
                }
            };
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".json") {
                continue;
            }
            if kind == "restore"
                && !paths
                    .database
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .is_some_and(|db| {
                        name.starts_with(&format!("{}.restore-", db.to_string_lossy()))
                    })
            {
                continue;
            }
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                note(
                    &mut snapshot,
                    format!(
                        "Non-regular {kind} receipt was not read: {}",
                        path.display()
                    ),
                );
                continue;
            }
            if budget == 0 {
                note(
                    &mut snapshot,
                    "Receipt byte budget reached; history coverage is partial.".into(),
                );
                break;
            }
            let bytes = (|| -> std::io::Result<Vec<u8>> {
                let mut bytes = Vec::new();
                fs::File::open(&path)?
                    .take(MAX_RECEIPT_BYTES.min(budget) + 1)
                    .read_to_end(&mut bytes)?;
                Ok(bytes)
            })();
            let allowance = MAX_RECEIPT_BYTES.min(budget);
            match &bytes {
                Ok(bytes) => budget = budget.saturating_sub(bytes.len() as u64),
                // It may be readable at the next look without having changed.
                Err(_) => only_files = false,
            }
            let bytes = match bytes {
                Ok(bytes) if bytes.len() as u64 <= allowance => bytes,
                _ => {
                    note(
                        &mut snapshot,
                        format!("Unreadable or oversized {kind} receipt: {}", path.display()),
                    );
                    continue;
                }
            };
            snapshot.source_rows += 1;
            let reference = Some(path.display().to_string());
            if kind == "shared" && name.ends_with(".rollback.json") {
                match serde_json::from_slice::<SharedRollbackPreview>(&bytes) {
                    Ok(receipt) if receipt.schema_version == 1 => {
                        rollbacks.insert(receipt.original_operation_id.clone(), receipt);
                    }
                    _ => note(
                        &mut snapshot,
                        format!(
                            "Unsupported or malformed rollback receipt: {}",
                            path.display()
                        ),
                    ),
                }
                continue;
            }
            let record = match kind {
                "rename" => saved_rename_receipt(&path, &bytes, &mut budget, &mut only_files)
                    .map_err(|e| {
                        note(
                            &mut snapshot,
                            format!("Cannot read rename receipt {}: {e}", path.display()),
                        )
                    })
                    .ok()
                    .map(|transaction| {
                        let kind = if transaction.entries.iter().any(|e| {
                            matches!(e.operation, TransactionOperation::CreateSymlink { .. })
                        }) {
                            OperationKind::PlayingLibrary
                        } else if disc_conversion_role(&transaction).is_some() {
                            OperationKind::DiscConversion
                        } else if transaction.entries.iter().any(|e| {
                            e.destination_path
                                .components()
                                .any(|c| c.as_os_str() == QUARANTINE_DIRECTORY_NAME)
                        }) {
                            OperationKind::DuplicateQuarantine
                        } else {
                            OperationKind::DatRename
                        };
                        // No live disc-output verification in a saved-state index.
                        operation_from_transaction(&transaction, kind, reference)
                    }),
                "shared" => serde_json::from_slice::<SharedApplyJournal>(&bytes)
                    .ok()
                    .filter(|j| j.schema_version == 1)
                    .map(|journal| shared_apply_operation(&journal, reference, None)),
                "restore" => serde_json::from_slice::<crate::DatabaseRestoreReceipt>(&bytes)
                    .ok()
                    .filter(|r| r.schema_version == 1)
                    .map(|receipt| database_restore_receipt_operation(&receipt, reference)),
                "library-view" => {
                    if let Ok(history) = serde_json::from_slice::<LibraryViewHistoryRecord>(&bytes)
                    {
                        if history.schema_version != 1 {
                            note(
                                &mut snapshot,
                                format!(
                                    "Unsupported Library View receipt version: {}",
                                    path.display()
                                ),
                            );
                            continue;
                        }
                        let Some(observed) =
                            crate::attention::receipt_utc_seconds(&history.timestamp)
                        else {
                            note(
                                &mut snapshot,
                                format!(
                                    "Invalid Library View receipt timestamp: {}",
                                    path.display()
                                ),
                            );
                            continue;
                        };
                        let mut record = library_view_history_operation(&history, reference);
                        record.kind = match history.profile_kind {
                            crate::FrontendProfileKind::Romm => OperationKind::RommPublish,
                            crate::FrontendProfileKind::EsDe => OperationKind::EsDePublish,
                            crate::FrontendProfileKind::Generic => {
                                OperationKind::LibraryViewPublish
                            }
                        };
                        if let Some(mut item) = operation_attention(&record) {
                            // One current outcome per view/destination. A successful
                            // later apply/remove replaces an older failure, not a
                            // manually managed resolved marker.
                            let key =
                                format!("view:{}:{}", history.view_id, history.destination_root);
                            item.id.clone_from(&key);
                            item.last_observed = Some(observed);
                            item.provenance = format!(
                                "Library View history at {}; profile {:?}",
                                history.timestamp, history.profile_kind
                            );
                            if views
                                .get(&key)
                                .is_none_or(|(time, _)| time < &history.timestamp)
                            {
                                views.insert(key, (history.timestamp, item));
                            }
                        }
                        continue;
                    }
                    None
                }
                _ => unreachable!(),
            };
            match record {
                Some(mut record) if kind == "shared" => {
                    record.input.freshness_evidence.clear();
                    shared_records.insert(record.operation_id.clone(), record);
                }
                Some(record) => {
                    if let Some(item) = operation_attention(&record) {
                        snapshot.insert(item);
                    }
                }
                None => note(
                    &mut snapshot,
                    format!(
                        "Unsupported or malformed {kind} receipt: {}",
                        path.display()
                    ),
                ),
            }
        }
    }
    for (_, item) in views.into_values() {
        snapshot.insert(item);
    }
    for mut record in shared_records.into_values() {
        if let Some(receipt) = rollbacks.get(&record.operation_id) {
            project_completed_shared_rollback(&mut record, receipt);
        }
        if let Some(item) = operation_attention(&record) {
            snapshot.insert(item);
        }
    }
    snapshot.coverage_notes.push("Saved operation outcomes only. Destination drift, rollback safety and missing tools are checked in their existing workflows, not on page load. Legacy generic rename receipts cannot identify RomM/ES-DE targets.".into());
    (snapshot, only_files)
}

/// What the receipt files [`read_receipts`] would read look like right now:
/// the same folders, entries and limits, but nothing is opened. `None` when
/// that cannot be told.
pub(super) fn receipt_stamps(paths: &AttentionReceiptPaths) -> Option<Vec<FileStamp>> {
    let mut stamps = Vec::new();
    let database_parent = paths.database.as_ref().and_then(|p| p.parent());
    let restore_prefix = paths
        .database
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|name| format!("{}.restore-", name.to_string_lossy()));
    for (restore, directory) in [
        (false, paths.rename.as_deref()),
        (false, paths.library_views.as_deref()),
        (false, paths.shared_apply.as_deref()),
        (true, database_parent),
    ] {
        let Some(directory) = directory else { continue };
        // The library's own folder changes for reasons that have nothing to
        // do with receipts; there only the restore receipts count.
        if !restore {
            stamps.push(FileStamp::of(directory)?);
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries
            // Lock files beside rename journals (`<id>.live`) are not receipts
            // and never count towards the bound.
            .filter(|entry| {
                !entry.as_ref().is_ok_and(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(crate::dat::rename_apply::journal::LIVE_LOCK_SUFFIX)
                })
            })
            .take(MAX_DIRECTORY_ENTRIES)
        {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".json")
                && (!restore
                    || restore_prefix
                        .as_ref()
                        .is_some_and(|prefix| name.starts_with(prefix)))
            {
                stamps.push(FileStamp::of(&entry.path())?);
            }
        }
    }
    Some(stamps)
}

#[cfg(test)]
mod tests;

// Bounded legacy JSON retains its established behavior. Compact evidence must
// materialize the current checkpoint or report a coverage gap; never its base.
fn saved_rename_receipt(
    path: &Path,
    bytes: &[u8],
    budget: &mut u64,
    only_files: &mut bool,
) -> std::io::Result<RenameTransaction> {
    #[cfg(target_os = "linux")]
    if let Some(result) =
        crate::dat::rename_apply::compact_recovery::read_bounded(path, bytes, budget)
    {
        *only_files = false;
        return result;
    }
    let _ = (path, budget, only_files);
    serde_json::from_slice(bytes).map_err(std::io::Error::other)
}
