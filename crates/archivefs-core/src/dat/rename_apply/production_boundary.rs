//! Production writes remain on the legacy single-checkpoint protocol.
//!
//! R2 retained snapshots and compact V2 evidence must never select that writer:
//! doing so would bypass their ownership/capacity/restart contracts. This is a
//! protocol refusal, not authority to migrate or a concurrent-writer lock.
use super::{journal::journal_path, model::RenameTransaction};
use crate::ArchiveFsError;
use std::path::Path;

const RECEIPT: &str = "_emuwiz_journal_receipt";

fn refused() -> ArchiveFsError {
    ArchiveFsError::Config(
        "R2-owned or compact V2 recovery evidence cannot use legacy Apply/Undo or journal publication; production V2 recovery is disabled; preserve all evidence for an approved recovery path".into(),
    )
}

/// Reserved protocol metadata is not an ignorable future annotation.
pub(super) fn require_legacy_record(tx: &RenameTransaction) -> Result<(), ArchiveFsError> {
    if tx.unknown.contains_key(RECEIPT) {
        return Err(refused());
    }
    Ok(())
}

/// Refuse a downgrade even when a caller supplies an in-memory legacy record
/// without the on-disk ownership receipt, or public publication was interrupted.
/// Do not impose the donor snapshot protocol's count/size/retention limits on
/// this protocol: it replaces one checkpoint and does not retain snapshots.
pub(super) fn require_legacy(dir: &Path, tx: &RenameTransaction) -> Result<(), ArchiveFsError> {
    require_legacy_record(tx)?;
    let path = journal_path(dir, &tx.transaction_id)
        .ok_or_else(|| ArchiveFsError::Config("invalid legacy transaction id".into()))?;
    require_legacy_path(&path)
}

pub(super) fn require_legacy_path(path: &Path) -> Result<(), ArchiveFsError> {
    let dir = path
        .parent()
        .ok_or_else(|| ArchiveFsError::Config("journal parent missing".into()))?;
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| ArchiveFsError::Config("invalid legacy journal name".into()))?;
    // Include pending publication and lease evidence, not just a surviving
    // public receipt. Even a dangling symlink is evidence, never permission.
    let store = format!(".r2-journal-{id}");
    let lease = format!(".r2-lease-{id}");
    let stage = format!(".r2-stage-{id}-");
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.map_err(|e| ArchiveFsError::io(dir, e))?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == store
                    || name == lease
                    || name.starts_with(&stage)
                    || name == "container.v2"
                    || name == "emuwiz-synthetic-recovery-v2"
                {
                    return Err(refused());
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(ArchiveFsError::io(dir, e)),
    }
    match std::fs::read(path) {
        Ok(bytes) => {
            let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
                ArchiveFsError::Config(format!(
                    "existing journal cannot be classified as legacy; preserve evidence: {e}"
                ))
            })?;
            if !value.is_object() || value.get(RECEIPT).is_some() {
                return Err(refused());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(ArchiveFsError::io(path, e)),
    }
    Ok(())
}
