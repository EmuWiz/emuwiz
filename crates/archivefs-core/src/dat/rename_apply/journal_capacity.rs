//! Conservative admission for the retained full-snapshot protocol. No reclamation.
use super::{Directory, failure};
use crate::dat::rename_apply::model::{EntryState, RenameTransaction, TransactionState};
use std::{fs, io, os::fd::AsRawFd, os::unix::fs::MetadataExt};

pub(super) const MAX_ENTRIES: usize = 50;
pub(super) const MAX_SNAPSHOT: u64 = 256 * 1024;
const FILE_OVERHEAD: u64 = 8 * 1024;
pub(super) const MAX_RETAINED: u64 = 128 * 1024 * 1024;
const FREE_MARGIN: u64 = 32 * 1024 * 1024;

// Two full files per checkpoint (public/stage and snapshot). Ordinary Apply
// and Undo need 4*N + 5 checkpoints; allow 27 extra for reconciliation and
// orchestration. This is an admission envelope, not an unlimited retry promise.
pub(super) fn check_entries(entries: usize) -> io::Result<()> {
    if entries > MAX_ENTRIES {
        return Err(failure(format!(
            "journal capacity: at most {MAX_ENTRIES} entries per new transaction; split the reviewed batch"
        )));
    }
    Ok(())
}
fn admission_bytes(entries: usize) -> io::Result<u64> {
    check_entries(entries)?;
    Ok((4 * entries as u64 + 32) * 2 * (MAX_SNAPSHOT + FILE_OVERHEAD))
}

fn available(root: &Directory) -> io::Result<u64> {
    #[cfg(test)]
    if let Some(bytes) = FREE_BYTES.with(|v| v.get()) {
        return Ok(bytes);
    }
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: retained live fd and valid writable statvfs output.
    if unsafe { libc::fstatvfs(root.file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}
fn require_free(root: &Directory, needed: u64) -> io::Result<()> {
    let available = available(root)?;
    let required = needed.saturating_add(FREE_MARGIN);
    if available < required {
        return Err(failure(format!(
            "journal capacity: insufficient free space ({available} bytes available, {required} required including recovery margin); preserve existing evidence"
        )));
    }
    Ok(())
}
pub(super) fn admit(root: &Directory, entries: usize) -> io::Result<()> {
    require_free(root, admission_bytes(entries)?)
}
fn charge(path: &std::path::Path) -> io::Result<u64> {
    let md = fs::symlink_metadata(path)?;
    if !md.is_file() {
        return Err(failure(
            "journal capacity: unexpected recovery object; preserve evidence",
        ));
    }
    // Charge at least allocation, round logical bytes to 4KiB, and include a
    // metadata allowance. Sparse files must not bypass the logical-size bound.
    let logical = md.len().saturating_add(4095) / 4096 * 4096;
    Ok(logical
        .max(md.blocks().saturating_mul(512))
        .saturating_add(FILE_OVERHEAD))
}
// Headroom is an accounting hold, NOT a durable free-space reservation. A pass
// checks the whole allowance before reconciliation or filesystem mutation.
// Six extra checkpoints cover reconciliation, migration, begin/end and failure.
// Retries reacquire the allowance; no unbounded promise is made for repeated I/O
// failure. A refusal preserves every earlier record and changes no ROM object.
pub(super) fn recovery_checkpoints(tx: &RenameTransaction) -> io::Result<u64> {
    if tx.state == TransactionState::RolledBack
        && !tx.entries.iter().any(|e| e.blocks_full_rollback())
    {
        return Ok(0);
    }
    let count = tx
        .entries
        .iter()
        .filter(|e| !matches!(e.state, EntryState::RolledBack | EntryState::Skipped))
        .count();
    u64::try_from(count)
        .ok()
        .and_then(|n| n.checked_mul(2))
        .and_then(|n| n.checked_add(6))
        .ok_or_else(|| failure("journal capacity: recovery checkpoint count overflow"))
}
pub(super) fn allowance(checkpoints: u64) -> io::Result<u64> {
    checkpoints
        .checked_mul(2 * (MAX_SNAPSHOT + FILE_OVERHEAD))
        .ok_or_else(|| failure("journal capacity: recovery allowance overflow"))
}
pub(super) fn retained(
    root: &Directory,
    store: Option<&Directory>,
    public_name: &str,
    stage_prefix: &str,
) -> io::Result<u64> {
    let mut retained = 0u64;
    if let Some(store) = store {
        for entry in fs::read_dir(store.at("."))? {
            retained = retained.saturating_add(charge(&entry?.path())?);
        }
    }
    for entry in fs::read_dir(root.at("."))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == public_name || name.starts_with(stage_prefix) {
            retained = retained.saturating_add(charge(&entry.path())?);
        }
    }
    Ok(retained)
}
pub(super) fn require_budget(root: &Directory, retained: u64, growth: u64) -> io::Result<()> {
    if retained
        .checked_add(growth)
        .is_none_or(|total| total > MAX_RETAINED)
    {
        return Err(failure(
            "journal capacity: retained evidence plus complete recovery allowance exceeds the bounded budget; recovery refused before further file mutation; preserve all evidence, do not delete snapshots or split an existing transaction",
        ));
    }
    require_free(root, growth)
}
pub(super) fn checkpoint(
    root: &Directory,
    store: &Directory,
    public_name: &str,
    stage_prefix: &str,
    bytes: usize,
    reserved: u64,
) -> io::Result<()> {
    if bytes as u64 > MAX_SNAPSHOT {
        return Err(failure(format!(
            "journal capacity: snapshot exceeds {MAX_SNAPSHOT} bytes; preserve existing evidence"
        )));
    }
    let retained = retained(root, Some(store), public_name, stage_prefix)?;
    let growth = 2 * ((bytes as u64 + 4095) / 4096 * 4096 + FILE_OVERHEAD);
    let required = growth
        .checked_add(reserved)
        .ok_or_else(|| failure("journal capacity: checkpoint allowance overflow"))?;
    require_budget(root, retained, required)
}

#[cfg(test)]
thread_local! {
    pub(super) static FREE_BYTES: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
