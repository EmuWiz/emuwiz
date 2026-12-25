//! One durable RetroDECK operation, using the existing link executor and guarded
//! ES-DE publisher. The immutable receipt precedes mutation; mutable checkpoints
//! describe progress, never cross-file atomicity. Child journals remain intact.
use super::*;
use crate::dat::rename_apply::{
    executor::{ApplyExecution, apply_retrodeck_transaction},
    journal::journal_path,
    model::{EntryState, RenameTransaction, RollbackResult, TransactionState},
    rollback::{rollback_retrodeck_links, rollback_retrodeck_links_keeping},
};
use crate::safe_read::TrustedRoots;
use std::io::Write;
use std::sync::atomic::AtomicBool;

const LIMIT: u64 = MAX_RECOVERY_RECORD_BYTES + 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Prepared,
    LinksApplying,
    MetadataPublishing,
    Completed,
    MetadataRestoring,
    LinksRestoring,
    Restored,
    RecoveryRequired,
}

/// Immutable approval evidence; fields cannot be replaced by a later preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    schema: u32,
    links: RenameTransaction,
    metadata: EsDeGamelistRecoveryRecord,
    link_namespace: Vec<(PathBuf, DestinationEvidence)>,
    digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    receipt_digest: String,
    phase: Phase,
    detail: Option<String>,
}

#[derive(Debug, Clone)]
pub struct OperationOutcome {
    pub transaction: RenameTransaction,
    pub phase: Phase,
    pub detail: Option<String>,
}

fn paths(dir: &Path, id: &str) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let journal = journal_path(dir, id).ok_or("invalid transaction identifier")?;
    Ok((
        journal.with_extension("retrodeck-receipt"),
        journal.with_extension("retrodeck-state"),
        journal,
    ))
}
fn digest(receipt: &Receipt) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut copy = receipt.clone();
    copy.digest.clear();
    Ok(
        Sha256::digest(serde_json::to_vec(&copy).map_err(|e| e.to_string())?)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}
fn checkpoint(
    dir: &Path,
    receipt: &Receipt,
    phase: Phase,
    detail: Option<String>,
) -> Result<(), String> {
    let (_, path, _) = paths(dir, &receipt.links.transaction_id)?;
    // Refuse symlinks or an unavailable ancestor before invoking the shared writer.
    DestinationEvidence::capture(&path).map_err(|e| e.to_string())?;
    let state = Checkpoint {
        receipt_digest: receipt.digest.clone(),
        phase,
        detail,
    };
    crate::atomic_write_text(
        &path,
        &serde_json::to_string(&state).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let mut transaction = bound_transaction(dir, receipt)?;
    transaction.unknown.insert(
        "retrodeck_gamelist_path".into(),
        serde_json::to_value(&receipt.metadata.gamelist_path).map_err(|e| e.to_string())?,
    );
    let (receipt_path, checkpoint_path, link_journal) = paths(dir, &receipt.links.transaction_id)?;
    transaction.unknown.insert(
        "retrodeck_child_evidence".into(),
        serde_json::to_value([receipt_path, checkpoint_path, link_journal])
            .map_err(|e| e.to_string())?,
    );
    transaction.unknown.insert(
        "retrodeck_operation_phase".into(),
        serde_json::to_value(phase).map_err(|e| e.to_string())?,
    );
    transaction.unknown.insert(
        "retrodeck_operation_detail".into(),
        serde_json::to_value(&state.detail).map_err(|e| e.to_string())?,
    );
    crate::dat::rename_apply::journal::write_journal(dir, &transaction).map_err(|e| e.to_string())
}

pub fn load(dir: &Path, id: &str) -> Result<(Receipt, Phase, Option<String>), String> {
    let (path, state_path, _) = paths(dir, id)?;
    let receipt: Receipt =
        serde_json::from_str(&bounded_text(&path, LIMIT).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if receipt.schema != 1
        || receipt.links.transaction_id != id
        || digest(&receipt)? != receipt.digest
        || receipt.metadata.schema_version != RECOVERY_SCHEMA_VERSION
        || receipt.metadata.after_content.is_none()
        || receipt.metadata.destination_evidence.is_none()
        || receipt.metadata.digest.as_deref()
            != Some(
                record_digest(&receipt.metadata)
                    .map_err(|e| e.to_string())?
                    .as_str(),
            )
    {
        return Err("invalid RetroDECK receipt; manual review required".into());
    }
    match bounded_text(&state_path, 64 * 1024) {
        Ok(body) => {
            let state: Checkpoint = serde_json::from_str(&body).map_err(|e| e.to_string())?;
            if state.receipt_digest != receipt.digest {
                return Err("mismatched RetroDECK checkpoint".into());
            }
            Ok((receipt, state.phase, state.detail))
        }
        Err(_) => Ok((
            receipt,
            Phase::RecoveryRequired,
            Some("checkpoint unavailable; operation interrupted".into()),
        )),
    }
}

/// Read-only restart discovery. Invalid receipts are reported, never discarded.
pub fn discover(dir: &Path) -> (Vec<OperationOutcome>, Vec<String>) {
    let mut outcomes = Vec::new();
    let mut errors = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (outcomes, errors),
        Err(e) => {
            return (
                outcomes,
                vec![format!("RetroDECK recovery storage unavailable: {e}")],
            );
        }
    };
    let mut ids = Vec::new();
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
        if index == 1000 {
            errors.push("RetroDECK recovery discovery reached its 1000-entry bound; further receipts require review".into());
            break;
        }
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.extension().is_some_and(|x| x == "retrodeck-receipt") {
                    if let Some(id) = path.file_stem().and_then(|x| x.to_str()) {
                        ids.push(id.to_owned());
                    } else {
                        errors.push(
                            "RetroDECK receipt has an unsupported name; preserve for review".into(),
                        );
                    }
                }
            }
            Err(e) => errors.push(format!("RetroDECK recovery entry unavailable: {e}")),
        }
    }
    ids.sort();
    for id in ids {
        match inspect(dir, &id) {
            Ok(value) => outcomes.push(value),
            Err(error) => errors.push(format!("{id}: {error}")),
        }
    }
    (outcomes, errors)
}

fn bound_transaction(dir: &Path, receipt: &Receipt) -> Result<RenameTransaction, String> {
    let (_, _, path) = paths(dir, &receipt.links.transaction_id)?;
    let transaction: RenameTransaction =
        serde_json::from_str(&bounded_text(&path, 16 * 1024 * 1024).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let a = &receipt.links;
    if transaction.transaction_id != a.transaction_id
        || transaction.plan_generation != a.plan_generation
        || transaction.classifier_version != a.classifier_version
        || transaction.source_scan_root != a.source_scan_root
        || transaction.entries.len() != a.entries.len()
        || transaction.entries.iter().zip(&a.entries).any(|(x, y)| {
            x.source_path != y.source_path
                || x.destination_path != y.destination_path
                || x.operation != y.operation
                || x.identity != y.identity
        })
        || transaction.unknown.get("retrodeck_operation_receipt")
            != Some(&serde_json::Value::String(receipt.digest.clone()))
    {
        return Err("link journal does not match immutable RetroDECK receipt".into());
    }
    Ok(transaction)
}

pub fn inspect(dir: &Path, id: &str) -> Result<OperationOutcome, String> {
    let (receipt, mut phase, mut detail) = load(dir, id)?;
    let transaction = bound_transaction(dir, &receipt)?;
    let settled = match phase {
        Phase::Completed => {
            transaction.state == TransactionState::Applied
                && transaction
                    .entries
                    .iter()
                    .all(|e| e.state == EntryState::Applied)
        }
        Phase::Restored => transaction.is_fully_rolled_back(),
        _ => true,
    };
    if !settled
        || transaction.unknown.get("retrodeck_operation_phase")
            != Some(&serde_json::to_value(phase).map_err(|e| e.to_string())?)
    {
        phase = Phase::RecoveryRequired;
        detail =
            Some("operation checkpoint and link journal disagree; review recovery evidence".into());
    }
    Ok(OperationOutcome {
        transaction,
        phase,
        detail,
    })
}

fn lock_output(transaction: &RenameTransaction) -> Result<PublicationLock, String> {
    use crate::dat::rename_apply::model::TransactionOperation;
    let Some(TransactionOperation::CreateSymlink {
        destination_root: root,
        ..
    }) = transaction.entries.first().map(|e| &e.operation)
    else {
        return Err("missing link destination root".into());
    };
    if transaction.entries.iter().any(|e| !matches!(&e.operation, TransactionOperation::CreateSymlink { destination_root, .. } if destination_root == root)) { return Err("mixed RetroDECK output roots are unsupported".into()); }
    let path = root.join(".retrodeck-operation");
    DestinationEvidence::capture(&path).map_err(|e| e.to_string())?;
    PublicationLock::acquire(&path).map_err(|e| e.to_string())
}

/// A failed link apply never publishes metadata. A failed stage attempts the
/// guarded inverse; conflicts retain both receipts for explicit recovery.
pub fn apply(
    publication: &EsDeGamelistPublication,
    execution: &mut ApplyExecution<'_>,
) -> Result<OperationOutcome, String> {
    let journal = journal_path(
        &execution.journal_dir,
        &execution.transaction.transaction_id,
    )
    .ok_or("invalid transaction identifier")?;
    if execution
        .transaction
        .unknown
        .get("retrodeck_operation_intent")
        != Some(&serde_json::Value::Bool(true))
        || crate::dat::rename_apply::journal::read_journal(&journal).map_err(|e| e.to_string())?
            != *execution.transaction
    {
        return Err("RetroDECK requires its original prepared intent receipt".into());
    }

    if execution.transaction.entries.iter().any(|e| {
        !matches!(
            e.operation,
            crate::dat::rename_apply::model::TransactionOperation::CreateSymlink { .. }
        )
    }) {
        return Err("RetroDECK publication requires a symlink-only transaction".into());
    }
    if !publication.refused.is_empty() {
        return Err(
            "RetroDECK metadata contains refused elections; resolve them before Apply".into(),
        );
    }
    if publication
        .added
        .iter()
        .chain(&publication.already_present)
        .any(|entry| {
            !execution
                .transaction
                .entries
                .iter()
                .any(|link| link.destination_path == entry.destination_path)
        })
    {
        return Err("publication includes a game outside the applied link transaction".into());
    }
    let _output_lock = lock_output(execution.transaction)?;
    for entry in &execution.transaction.entries {
        match fs::symlink_metadata(&entry.destination_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            _ => return Err("destination link already exists or is unavailable; review its ownership before applying".into()),
        }
    }
    publication
        .destination_evidence
        .verify_before(&publication.gamelist_path, &publication.previous_content)
        .map_err(|e| e.to_string())?;
    if let Some(parent) = publication.gamelist_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    publication
        .destination_evidence
        .verify_before(&publication.gamelist_path, &publication.previous_content)
        .map_err(|e| e.to_string())?;
    let mut receipt = Receipt {
        schema: 1,
        links: execution.transaction.clone(),
        metadata: publication_record(publication).map_err(|e| e.to_string())?,
        link_namespace: execution
            .transaction
            .entries
            .iter()
            .flat_map(|e| [&e.source_path, &e.destination_path])
            .map(|path| {
                // Namespace evidence must not inspect the resulting symlink as
                // though it were a gamelist. This probe path is never created.
                let probe = path.with_file_name(".emuwiz-retrodeck-namespace");
                DestinationEvidence::capture(&probe)
                    .map(|evidence| (probe, evidence))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<_, _>>()?,
        digest: String::new(),
    };
    receipt.digest = digest(&receipt)?;
    let (path, _, _) = paths(&execution.journal_dir, &receipt.links.transaction_id)?;
    DestinationEvidence::capture(&path).map_err(|e| e.to_string())?;
    let _lock = PublicationLock::acquire(&path).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&receipt).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("RetroDECK receipt too large".into());
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&path).map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        fs::File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
    }
    execution.transaction.unknown.insert(
        "retrodeck_operation_receipt".into(),
        serde_json::Value::String(receipt.digest.clone()),
    );
    crate::dat::rename_apply::journal::write_journal(&execution.journal_dir, execution.transaction)
        .map_err(|e| e.to_string())?;
    checkpoint(&execution.journal_dir, &receipt, Phase::LinksApplying, None)?;
    *execution.transaction = bound_transaction(&execution.journal_dir, &receipt)?;
    operation_hook("before_links", &publication.gamelist_path);
    let applied = apply_retrodeck_transaction(execution);
    let complete = applied.as_ref().is_ok_and(|o| {
        o.transaction.state == TransactionState::Applied
            && o.transaction
                .entries
                .iter()
                .all(|e| e.state == EntryState::Applied)
    });
    if !complete {
        let detail = Some(match applied {
            Err(e) => e.to_string(),
            Ok(o) => format!("link application incomplete: {:?}", o.transaction.state),
        });
        checkpoint(
            &execution.journal_dir,
            &receipt,
            Phase::RecoveryRequired,
            detail.clone(),
        )?;
        drop(_lock);
        drop(_output_lock);
        return restore_inner(
            &execution.journal_dir,
            &receipt.links.transaction_id,
            &AtomicBool::new(false),
            detail,
            &DirectReader,
            &Default::default(),
        );
    }
    checkpoint(
        &execution.journal_dir,
        &receipt,
        Phase::MetadataPublishing,
        None,
    )?;
    let result = operation_fault("before_metadata")
        .and_then(|_| apply_es_de_gamelist_publication(publication).map_err(|e| e.to_string()));
    let (phase, detail) = match result {
        Ok(()) => (Phase::Completed, None),
        Err(e) => (Phase::RecoveryRequired, Some(e.to_string())),
    };
    operation_fault("before_completion")?;
    checkpoint(&execution.journal_dir, &receipt, phase, detail.clone())?;
    if phase == Phase::RecoveryRequired {
        drop(_lock);
        drop(_output_lock);
        return restore_inner(
            &execution.journal_dir,
            &receipt.links.transaction_id,
            &AtomicBool::new(false),
            detail,
            &DirectReader,
            &Default::default(),
        );
    }
    Ok(OperationOutcome {
        transaction: bound_transaction(&execution.journal_dir, &receipt)?,
        phase,
        detail,
    })
}

/// Explicit Undo/recovery: metadata first, then confined link rollback. Never
/// proceeds past a metadata conflict. Interrupted reverse stages are retryable.
pub fn restore(dir: &Path, id: &str, cancel: &AtomicBool) -> Result<OperationOutcome, String> {
    restore_inner(dir, id, cancel, None, &DirectReader, &Default::default())
}

/// [`restore`] reading game lists and sheets through `reader` (the GUI's
/// bounded reader), and keeping `also_keep` too: the links the person's
/// preview said would stay, so a preview that is out of date can never lead
/// to removing more than it showed. Everything is checked again here.
pub fn restore_with(
    dir: &Path,
    id: &str,
    cancel: &AtomicBool,
    reader: &dyn GameFileReader,
    also_keep: &std::collections::BTreeSet<PathBuf>,
) -> Result<OperationOutcome, String> {
    restore_inner(dir, id, cancel, None, reader, also_keep)
}

fn restore_inner(
    dir: &Path,
    id: &str,
    cancel: &AtomicBool,
    failure_detail: Option<String>,
    reader: &dyn GameFileReader,
    also_keep: &std::collections::BTreeSet<PathBuf>,
) -> Result<OperationOutcome, String> {
    let (receipt, _, _) = load(dir, id)?;
    let (path, _, _) = paths(dir, id)?;
    let _lock = PublicationLock::acquire(&path).map_err(|e| e.to_string())?;
    let mut transaction = bound_transaction(dir, &receipt)?;
    for (path, evidence) in &receipt.link_namespace {
        evidence
            .verify_directories(path)
            .map_err(|e| e.to_string())?;
    }
    let _output_lock = lock_output(&transaction)?;
    let issues = crate::dat::rename_apply::reconcile::reconcile_retrodeck(&mut transaction, dir)?;
    if issues.iter().any(|issue| {
        !matches!(
            issue.kind,
            crate::dat::rename_apply::reconcile::RecoveryIssueKind::RenameDidNotHappen
                | crate::dat::rename_apply::reconcile::RecoveryIssueKind::RenameConfirmed
        )
    }) {
        return Err("Recovery required: unresolved link journal entries".into());
    }
    for entry in &transaction.entries {
        if entry.state == EntryState::Applied {
            if fs::read_link(&entry.destination_path).ok().as_ref() != Some(&entry.source_path) {
                let detail = Some("link output changed; metadata and links left untouched".into());
                checkpoint(dir, &receipt, Phase::RecoveryRequired, detail.clone())?;
                return Ok(OperationOutcome {
                    transaction: bound_transaction(dir, &receipt)?,
                    phase: Phase::RecoveryRequired,
                    detail,
                });
            }
        }
    }
    checkpoint(dir, &receipt, Phase::MetadataRestoring, None)?;
    let metadata = &receipt.metadata;
    // ES-DE's list exactly as published (or already back as it was): the
    // whole list is put back, as before. Changed since, by ES-DE or by the
    // person: only the entries EmuWiz added and nobody changed are taken
    // out, and every link the list still points at stays (owner 2026-12-04).
    let selective = match selective_metadata_undo(dir, &receipt, &transaction, true, reader) {
        Ok(selective) => selective,
        Err(error) => {
            let detail = Some(error.to_string());
            checkpoint(dir, &receipt, Phase::RecoveryRequired, detail.clone())?;
            return Ok(OperationOutcome {
                transaction: bound_transaction(dir, &receipt)?,
                phase: Phase::RecoveryRequired,
                detail,
            });
        }
    };
    let restore = if selective
        .as_ref()
        .is_some_and(|selective| selective.list != OwnList::PutBack)
    {
        Ok(())
    } else {
        (|| {
            let _metadata_lock = PublicationLock::acquire(&metadata.gamelist_path)?;
            if has_unresolved_es_de_gamelist_recovery(&metadata.gamelist_path) {
                let current = read_recovery_record(
                    &es_de_gamelist_recovery_path(&metadata.gamelist_path),
                    &metadata.gamelist_path,
                )?;
                if current != *metadata {
                    return Err(conflict(
                        &metadata.gamelist_path,
                        "recovery evidence belongs to another publication",
                    ));
                }
                guarded_restore(
                    &metadata.gamelist_path,
                    &metadata.previous_content,
                    metadata.after_content.as_ref().unwrap(),
                    metadata.destination_evidence.as_ref().unwrap(),
                )?;
                clear_record(&metadata.gamelist_path, &current)?;
            } else {
                guarded_restore(
                    &metadata.gamelist_path,
                    &metadata.previous_content,
                    metadata.after_content.as_ref().unwrap(),
                    metadata.destination_evidence.as_ref().unwrap(),
                )?;
            }
            Ok::<_, EsDePublicationError>(())
        })()
    };
    if let Err(error) = restore {
        let detail = Some(error.to_string());
        checkpoint(dir, &receipt, Phase::RecoveryRequired, detail.clone())?;
        return Ok(OperationOutcome {
            transaction: bound_transaction(dir, &receipt)?,
            phase: Phase::RecoveryRequired,
            detail,
        });
    }
    checkpoint(dir, &receipt, Phase::LinksRestoring, None)?;
    transaction = bound_transaction(dir, &receipt)?;
    let trusted = TrustedRoots::from_paths(transaction.entries.iter().flat_map(|e| {
        [
            e.source_path.parent().unwrap().to_path_buf(),
            e.destination_path.parent().unwrap().to_path_buf(),
        ]
    }));
    operation_hook("before_link_rollback", &metadata.gamelist_path);
    // Whatever the preview kept is kept, whatever this check now finds
    // (review of #779: an Undo never removes more than its preview showed).
    let mut keep = also_keep.clone();
    if let Some(selective) = &selective {
        keep.extend(selective.keep.iter().cloned());
    }
    let result = if keep.is_empty() {
        rollback_retrodeck_links(&mut transaction, dir, cancel, &trusted)
    } else {
        rollback_retrodeck_links_keeping(&mut transaction, dir, cancel, &trusted, &keep)
    };
    let partial = match &selective {
        Some(selective) => Some(selective.describe(true)),
        // Only the preview's own answer kept them: say so, and that Undo
        // again checks afresh.
        None if !keep.is_empty() => Some(format!(
            "ES-DE's game list was put back exactly as it was before this export; {} kept because the preview showed {} as kept. Undo again checks afresh",
            if keep.len() == 1 {
                "1 link was".to_string()
            } else {
                format!("{} links were", keep.len())
            },
            if keep.len() == 1 { "it" } else { "them" },
        )),
        None => None,
    };
    let (phase, detail) = match result {
        Ok(outcome)
            if matches!(outcome.result, RollbackResult::FullyRolledBack)
                && outcome.transaction.state == TransactionState::RolledBack =>
        {
            (
                Phase::Restored,
                match (failure_detail, partial) {
                    (Some(failure), Some(partial)) => Some(format!("{failure}; {partial}")),
                    (failure, partial) => failure.or(partial),
                },
            )
        }
        // Links ES-DE still lists were kept: the operation stays in place
        // (Completed), so a later Undo can finish once they are free.
        Ok(outcome)
            if !keep.is_empty()
                && matches!(outcome.result, RollbackResult::FullyRolledBack)
                && outcome.transaction.state == TransactionState::Applied =>
        {
            (Phase::Completed, partial)
        }
        // Say what already happened to the list, never only the failure.
        Ok(outcome) => (
            Phase::RecoveryRequired,
            Some(match &partial {
                Some(partial) => format!(
                    "link rollback incomplete: {:?}. Before that: {partial}",
                    outcome.result
                ),
                None => format!("link rollback incomplete: {:?}", outcome.result),
            }),
        ),
        Err(error) => (
            Phase::RecoveryRequired,
            Some(match &partial {
                Some(partial) => format!("{error}. Before that: {partial}"),
                None => error,
            }),
        ),
    };
    checkpoint(dir, &receipt, phase, detail.clone())?;
    Ok(OperationOutcome {
        transaction: bound_transaction(dir, &receipt)?,
        phase,
        detail,
    })
}

/// What a partial Undo of the game list did; see [`selective_metadata_undo`].
struct SelectiveUndo {
    removed: usize,
    changed: usize,
    keep: std::collections::BTreeSet<PathBuf>,
    /// Kept sheets that could not be read (and why): their whole folder was
    /// kept.
    unreadable_sheets: Vec<(PathBuf, String)>,
    /// Game lists that could not be checked: every link was kept.
    unchecked: Vec<PathBuf>,
    list: OwnList,
}

/// What a partial Undo does with the export's own game list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnList {
    /// Changed since: only the entries EmuWiz added are taken out.
    EntriesRemoved,
    /// Unchanged since: it goes back whole, exactly as it was before.
    PutBack,
    /// Incomplete, malformed or unreadable: not touched.
    LeftAsIs,
}

impl SelectiveUndo {
    fn describe(&self, done: bool) -> String {
        let entries = |count: usize| {
            if count == 1 {
                "1 entry".to_string()
            } else {
                format!("{count} entries")
            }
        };
        let mut text = if self.list == OwnList::PutBack {
            if done {
                "ES-DE's game list was put back exactly as it was before this export".to_string()
            } else {
                "ES-DE's game list goes back to exactly how it was before this export".to_string()
            }
        } else if self.list == OwnList::LeftAsIs {
            if done {
                "ES-DE's game list was left exactly as it is".to_string()
            } else {
                "ES-DE's game list will be left exactly as it is".to_string()
            }
        } else if done {
            format!(
                "ES-DE's list had changed since, so only what EmuWiz added was taken out: {} removed with {} links",
                entries(self.removed),
                if self.removed == 1 { "its" } else { "their" },
            )
        } else {
            format!(
                "ES-DE's list has changed since, so only what EmuWiz added will be taken out: {} to be removed with {} links",
                entries(self.removed),
                if self.removed == 1 { "its" } else { "their" },
            )
        };
        if self.changed > 0 {
            text.push_str(&format!(
                "; {} changed since (by you or by ES-DE) kept",
                entries(self.changed)
            ));
        }
        if !self.keep.is_empty() {
            let names: Vec<String> = self
                .keep
                .iter()
                .take(8)
                .map(|link| {
                    link.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
                .collect();
            text.push_str(&format!(
                "; {} kept because ES-DE still lists {}: {}{}",
                if self.keep.len() == 1 {
                    "1 link".to_string()
                } else {
                    format!("{} links", self.keep.len())
                },
                if self.keep.len() == 1 { "it" } else { "them" },
                names.join(", "),
                if self.keep.len() > 8 {
                    format!(" and {} more", self.keep.len() - 8)
                } else {
                    String::new()
                }
            ));
        }
        if !self.unreadable_sheets.is_empty() {
            text.push_str(&format!(
                "; every link beside {} kept too, because it could not be read to see which files it needs",
                self.unreadable_sheets
                    .iter()
                    .map(|(sheet, _)| {
                        sheet
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for list in &self.unchecked {
            text.push_str(&format!(
                "; ES-DE's list {} could not be checked, so links it could point at {} kept until it can be",
                list.display(),
                if done { "were" } else { "will be" },
            ));
        }
        text.push_str(match (self.list, done) {
            (OwnList::EntriesRemoved, true) => ". Nothing else in the list was touched.",
            (OwnList::EntriesRemoved, false) => ". Nothing else in the list will be touched.",
            _ => ".",
        });
        text
    }
}

/// What Undo would do with this RetroDECK operation's game list and links,
/// read-only: the same plan the Undo carries out. `Err` when the list
/// cannot be checked safely, in which case Undo is not offered.
pub fn restore_preview(dir: &Path, id: &str) -> Result<String, String> {
    restore_preview_with(dir, id, &DirectReader).map(|plan| plan.text)
}

/// What a RetroDECK Undo would do, from [`restore_preview_with`].
#[derive(Debug, Clone)]
pub struct RestorePlan {
    pub text: String,
    /// The links it would keep: passed back to [`restore_with`] so Undo
    /// keeps at least these.
    pub keep: std::collections::BTreeSet<PathBuf>,
    /// Something could not be checked (its links are kept): a Recheck may
    /// free more.
    pub not_checked: bool,
}

/// [`restore_preview`] through `reader`.
pub fn restore_preview_with(
    dir: &Path,
    id: &str,
    reader: &dyn GameFileReader,
) -> Result<RestorePlan, String> {
    let (receipt, _, _) = load(dir, id)?;
    let transaction = bound_transaction(dir, &receipt)?;
    match selective_metadata_undo(dir, &receipt, &transaction, false, reader) {
        Ok(Some(selective)) => Ok(RestorePlan {
            text: selective.describe(false),
            not_checked: !selective.unreadable_sheets.is_empty()
                || !selective.unchecked.is_empty(),
            keep: selective.keep,
        }),
        Ok(None) => Ok(RestorePlan {
            text: "ES-DE's game list has not been changed since this export, so it goes back to exactly how it was before, and the export's links are removed."
                .into(),
            keep: Default::default(),
            not_checked: false,
        }),
        Err(error) => Err(format!(
            "ES-DE's game list cannot be checked safely ({error}). Undo is not offered; nothing has been changed."
        )),
    }
}

/// The game-list half of undoing a RetroDECK operation when ES-DE's list
/// is no longer exactly as published. `Ok(None)`: it is as published, or
/// already as it was before, or a publication of it was interrupted; the
/// whole-list restore then decides as before. Otherwise the entries this
/// operation added and nobody changed are removed through the shared
/// removal (the list as it was is copied beside the link journal first),
/// and the links the list still points at, with the tracks or discs their
/// sheets name, are returned to be kept.
fn selective_metadata_undo(
    dir: &Path,
    receipt: &Receipt,
    transaction: &RenameTransaction,
    apply: bool,
    reader: &dyn GameFileReader,
) -> Result<Option<SelectiveUndo>, EsDePublicationError> {
    let metadata = &receipt.metadata;
    let path = &metadata.gamelist_path;
    let Some(after) = metadata.after_content.as_ref() else {
        return Ok(None);
    };
    if has_unresolved_es_de_gamelist_recovery(path) {
        return Ok(None);
    }
    // Every link that may still exist, so a retried Undo (a link left
    // RollbackFailed) is checked against the lists like any other.
    let live: Vec<&Path> = transaction
        .entries
        .iter()
        .filter(|entry| {
            !matches!(
                entry.state,
                EntryState::Planned
                    | EntryState::PreflightPassed
                    | EntryState::Skipped
                    | EntryState::RolledBack
            )
        })
        .map(|entry| entry.destination_path.as_path())
        .collect();
    // The other system lists of the same ES-DE (RetroDECK's) can list the
    // same links, by an absolute path too; one that cannot be checked keeps
    // every link.
    let with_siblings = |mut references: super::removal::EsDeGamelistReferences| {
        let (siblings, linked) = super::removal::sibling_gamelists(path)?;
        for sibling in siblings {
            references.extend(es_de_gamelist_references(&sibling, None, reader)?);
        }
        // A sibling system folder that is a link: ES-DE follows it and
        // EmuWiz does not, so its list is unchecked and every link is kept.
        for sibling in linked {
            references.extend(super::removal::EsDeGamelistReferences::unchecked(sibling));
        }
        Ok::<_, EsDePublicationError>(references)
    };
    let finish = |references: super::removal::EsDeGamelistReferences,
                  removed: usize,
                  changed: usize,
                  list: OwnList| {
        let (keep, unreadable_sheets) = with_companions(
            live.iter()
                .filter(|link| references.references(link))
                .map(|link| link.to_path_buf())
                .collect(),
            &live,
            reader,
        );
        SelectiveUndo {
            removed,
            changed,
            keep,
            unreadable_sheets,
            unchecked: references.unchecked_lists(),
            list,
        }
    };
    // This export's own list first, through the bounded reader. Content
    // that cannot be read at all: the list is left exactly as it is and
    // every link is kept, to be undone once it can be read.
    let own = es_de_gamelist_references(path, None, reader)?;
    if !own.unchecked_lists().is_empty() {
        return Ok(Some(finish(with_siblings(own)?, 0, 0, OwnList::LeftAsIs)));
    }
    let current = read_current(path)?;
    if current == metadata.previous_content || current.as_deref() == Some(after.as_str()) {
        // As published (or already back): the whole list goes back as
        // before. What it then lists, and what the other lists point at,
        // still keeps its links.
        let before = metadata
            .previous_content
            .as_deref()
            .map_or_else(super::removal::EsDeGamelistReferences::default, |text| {
                super::removal::references_of_text(text, path, None)
            });
        let undo = finish(with_siblings(before)?, 0, 0, OwnList::PutBack);
        return Ok((!undo.keep.is_empty()).then_some(undo));
    }
    metadata
        .destination_evidence
        .as_ref()
        .ok_or_else(|| conflict(path, "missing destination evidence"))?
        .verify_directories(path)?;
    let added = super::removal::entries_added(metadata.previous_content.as_deref(), after, path)?;
    let removal = plan_es_de_gamelist_removal(path, &added)?;
    let (_, _, link_journal) =
        paths(dir, &receipt.links.transaction_id).map_err(|error| conflict(path, error))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    // Everything that can fail by reading comes before the list is
    // written (review of #779): a failure after the write would report
    // recovery without saying the list had already changed.
    let references = with_siblings(removal.references_after(None)?)?;
    if apply && removal.changes_the_list() {
        apply_es_de_gamelist_removal(
            &removal,
            &link_journal.with_extension(format!("retrodeck-gamelist-before-undo-{stamp}")),
        )?;
    }
    Ok(Some(finish(
        references,
        removal.removed.len(),
        removal.changed_since.len(),
        OwnList::EntriesRemoved,
    )))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! { pub(super) static OPERATION_FAULT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) }; }
/// Synthetic GUI tests interrupt after metadata publication, before completion.
/// Unavailable in ordinary application builds.
#[cfg(feature = "test-support")]
pub fn set_test_fault(stage: Option<&'static str>) {
    assert!(matches!(
        stage,
        None | Some("before_completion") | Some("before_metadata")
    ));
    OPERATION_FAULT.with(|fault| fault.set(stage));
}
fn operation_fault(stage: &str) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    if OPERATION_FAULT.with(|f| f.get() == Some(stage)) {
        return Err(format!("injected {stage} interruption"));
    }
    let _ = stage;
    Ok(())
}

#[cfg(test)]
thread_local! { pub(super) static OPERATION_HOOK: std::cell::RefCell<Option<Box<dyn Fn(&str, &Path)>>> = const { std::cell::RefCell::new(None) }; }
fn operation_hook(stage: &str, path: &Path) {
    #[cfg(test)]
    OPERATION_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow().as_ref() {
            hook(stage, path);
        }
    });
    let _ = (stage, path);
}

/// Any parent reservation OR coordinator field prevents an independent child action.
/// This deliberately checks presence rather than trusting a mutable child marker.
pub fn is_coordinated(dir: &Path, child: &RenameTransaction) -> Result<bool, String> {
    // A redirected or unavailable journal namespace cannot prove that its
    // parent receipt is absent. The probe is inspected, never created.
    DestinationEvidence::capture(&dir.join(".emuwiz-retrodeck-ownership-probe"))
        .map_err(|e| format!("RetroDECK ownership namespace unavailable: {e}"))?;
    let (receipt, state, _) = paths(dir, &child.transaction_id)?;
    let mut owned = child.unknown.keys().any(|k| k.starts_with("retrodeck_"));
    for path in [receipt, state] {
        match fs::symlink_metadata(path) {
            Ok(_) => owned = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("RetroDECK ownership unavailable: {e}")),
        }
    }
    Ok(owned)
}

pub fn require_independent(dir: &Path, child: &RenameTransaction) -> Result<(), String> {
    if is_coordinated(dir, child)? {
        return Err("RetroDECK requires coordinated metadata/link rollback or recovery from Build Playing Library; preserve its receipts".into());
    }
    Ok(())
}

pub(crate) fn validate_child(dir: &Path, child: &RenameTransaction) -> Result<(), String> {
    let (receipt, _, _) = load(dir, &child.transaction_id)?;
    let current = bound_transaction(dir, &receipt)?;
    if current != *child {
        return Err("RetroDECK child changed; recovery review required".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;

/// Reserve the child as RetroDECK-owned before its first journal becomes visible.
/// No source proof is recaptured and no game/media output is changed.
pub fn prepare(dir: &Path, child: &mut RenameTransaction) -> Result<(), String> {
    require_independent(dir, child)?;
    if child.state != TransactionState::Planned
        || child.entries.iter().any(|e| {
            e.state != EntryState::Planned
                || !matches!(
                    e.operation,
                    crate::dat::rename_apply::model::TransactionOperation::CreateSymlink { .. }
                )
        })
    {
        return Err("RetroDECK preparation requires a fresh symlink-only preview".into());
    }
    let path = journal_path(dir, &child.transaction_id).ok_or("invalid transaction identifier")?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let old = crate::dat::rename_apply::journal::read_journal(&path)
                .map_err(|e| e.to_string())?;
            if old != *child {
                return Err("transaction journal already belongs to another attempt".into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    child.unknown.insert(
        "retrodeck_operation_intent".into(),
        serde_json::Value::Bool(true),
    );
    crate::dat::rename_apply::journal::write_journal(dir, child).map_err(|e| e.to_string())
}
