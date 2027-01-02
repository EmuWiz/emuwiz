//! Removing files in quarantine for good, on the player's own confirmation.
//!
//! The only place a duplicate is ever deleted, and never as part of a move. A
//! file goes only when its receipt says EmuWiz set it aside, it is still that
//! very file, and the copy that was kept is read and has the same contents at
//! that moment. What is about to happen is in the receipt before it happens,
//! so a cut-off run is told apart from a file that went missing.

use crate::dat::rename_apply::identity::{capture_identity, identity_matches};
use crate::dat::rename_apply::model::{
    EntryState, ObjectKind, RenameTransaction, TransactionEntry, TransactionOperation,
    TransactionState,
};
use crate::dat::rename_apply::rollback::VerifiedJournal;
use crate::dat::sources::now_unix;
use crate::safe_read::TrustedRoots;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::duplicate::{DuplicateHashCache, DuplicatePairClassification, prove_duplicate_content};
use super::quarantine::{QUARANTINE_DIRECTORY_NAME, kept_copy_of};

/// On a receipt's entry: the file was, or was about to be, removed for good.
pub const REMOVED_KEY: &str = "emuwiz_quarantine_removed_v1";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovalOutcome {
    pub removed: Vec<PathBuf>,
    /// Disk space the removed files really gave back.
    pub freed: u64,
    /// What was left in quarantine, and why.
    pub refused: Vec<(PathBuf, String)>,
    pub stopped: bool,
}

/// The space freed, when this entry's file was removed for good.
#[must_use]
pub fn removed_for_good(entry: &TransactionEntry) -> Option<u64> {
    let mark = entry.unknown.get(REMOVED_KEY)?;
    mark.get("removed_at")?.as_u64()?;
    mark.get("freed")?.as_u64()
}

fn mark(entry: &mut TransactionEntry, freed: u64, done: bool) {
    let mut mark = serde_json::json!({ "freed": freed });
    if done {
        mark["removed_at"] = now_unix().into();
        // Older versions do not know the mark. Every version's Undo passes
        // over a `Skipped` entry, and so still puts the other files back.
        entry.state = EntryState::Skipped;
    }
    entry.unknown.insert(REMOVED_KEY.to_owned(), mark);
}

/// Settles entries a cut-off run left marked: gone is removed, still there is
/// still in quarantine. Whether anything changed.
fn settle(transaction: &mut RenameTransaction) -> bool {
    let mut changed = false;
    for entry in &mut transaction.entries {
        let Some(begun) = entry.unknown.get(REMOVED_KEY) else {
            continue;
        };
        if begun.get("removed_at").is_some() {
            continue;
        }
        let freed = begun.get("freed").and_then(|freed| freed.as_u64());
        match std::fs::symlink_metadata(&entry.destination_path) {
            Ok(_) => {
                entry.unknown.remove(REMOVED_KEY);
                changed = true;
            }
            // Gone is only known where its folder can be looked into.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && entry
                        .destination_path
                        .parent()
                        .is_some_and(|folder| std::fs::read_dir(folder).is_ok()) =>
            {
                mark(entry, freed.unwrap_or(0), true);
                changed = true;
            }
            Err(_) => {}
        }
    }
    changed
}

/// Settles what a cut-off removal left open, so that Undo is not held up by it.
/// How many files turned out to be gone, and how many are still in quarantine;
/// `None` when nothing was open. Never call it while files are being removed.
pub fn settle_cut_off(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
) -> Result<Option<(usize, usize)>, String> {
    let open = |entry: &TransactionEntry| {
        entry.unknown.contains_key(REMOVED_KEY) && removed_for_good(entry).is_none()
    };
    let begun: Vec<usize> = (0..transaction.entries.len())
        .filter(|at| open(&transaction.entries[*at]))
        .collect();
    if begun.is_empty() {
        return Ok(None);
    }
    let mut journal = VerifiedJournal::open(transaction, journal_dir)?;
    if !settle(transaction) {
        return Ok(None);
    }
    journal.save(transaction)?;
    let gone = |at: &&usize| removed_for_good(&transaction.entries[**at]).is_some();
    let still = |at: &&usize| !transaction.entries[**at].unknown.contains_key(REMOVED_KEY);
    Ok(Some((
        begun.iter().filter(gone).count(),
        begun.iter().filter(still).count(),
    )))
}

/// Removes the files of this receipt lying at `only` for good.
///
/// `Err` when the receipt itself could not be trusted or written: what was
/// removed until then is in the receipt on disk.
pub fn remove_from_quarantine(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    trusted_root: &Path,
    only: &BTreeSet<PathBuf>,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> Result<RemovalOutcome, String> {
    let mut journal = VerifiedJournal::open(transaction, journal_dir)?;
    if settle(transaction) {
        journal.save(transaction)?;
    }
    if transaction.state == TransactionState::RolledBack {
        return Ok(RemovalOutcome::default());
    }
    if transaction.state != TransactionState::Applied {
        return Err(
            "this receipt was not finished, or an Undo of it was not: settle it in History first"
                .into(),
        );
    }
    let mut outcome = RemovalOutcome::default();
    for index in 0..transaction.entries.len() {
        let entry = &transaction.entries[index];
        let path = entry.destination_path.clone();
        if !only.contains(&path) || removed_for_good(entry).is_some() {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            outcome.stopped = true;
            break;
        }
        let proven = match kept_copy_of(entry)
            .ok_or_else(|| "its receipt does not say which copy was kept".to_string())
            .and_then(|kept| still_a_spare(entry, &kept, trusted_root, trusted, cancel))
        {
            Ok(proven) => proven,
            Err(_) if cancel.load(Ordering::Relaxed) => {
                outcome.stopped = true;
                break;
            }
            Err(why) => {
                outcome.refused.push((path, why));
                continue;
            }
        };
        mark(&mut transaction.entries[index], proven.freed, false);
        journal.save(transaction)?;
        match unlink_exactly(&path, proven.object) {
            Ok(()) => {
                mark(&mut transaction.entries[index], proven.freed, true);
                outcome.freed += proven.freed;
                outcome.removed.push(path);
            }
            Err(why) => {
                transaction.entries[index].unknown.remove(REMOVED_KEY);
                outcome.refused.push((path, why));
            }
        }
        journal.save(transaction)?;
    }
    super::quarantine::remove_empty_directories(transaction, trusted_root);
    Ok(outcome)
}

pub(super) struct Proven {
    /// Device and inode of the file that was compared.
    object: (u64, u64),
    freed: u64,
}

/// Proof, now, that this is the file EmuWiz set aside and that `kept` is there
/// with the same contents.
pub(super) fn still_a_spare(
    entry: &TransactionEntry,
    kept: &Path,
    trusted_root: &Path,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> Result<Proven, String> {
    use std::os::unix::fs::MetadataExt;
    let path = &entry.destination_path;
    let quarantine = trusted_root.join(QUARANTINE_DIRECTORY_NAME);
    let inside = path.strip_prefix(&quarantine).is_ok_and(|rest| {
        rest.components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    });
    if entry.state != EntryState::Applied
        || !matches!(entry.operation, TransactionOperation::RenameMove)
        || !inside
    {
        return Err("its receipt does not say EmuWiz moved it into quarantine".into());
    }
    let in_quarantine = kept
        .components()
        .any(|part| part.as_os_str() == QUARANTINE_DIRECTORY_NAME);
    if in_quarantine {
        return Err("the copy that was kept is in quarantine itself".into());
    }
    // Every folder on the way is a folder, not a link to somewhere else.
    let real = path.parent().and_then(|folder| folder.canonicalize().ok());
    let expected = trusted_root.canonicalize().ok().and_then(|root| {
        let rest = path.parent()?.strip_prefix(trusted_root).ok()?;
        Some(root.join(rest))
    });
    if real.is_none() || real != expected {
        return Err("its quarantine folder is not where it was".into());
    }
    let proof = prove_duplicate_content(
        kept,
        path,
        &mut DuplicateHashCache::new(),
        trusted,
        Some(cancel),
    )
    .map_err(|why| {
        format!(
            "the kept copy '{}' could not be proven identical: {why}",
            kept.display()
        )
    })?;
    if proof.classification != DuplicatePairClassification::DistinctObjects {
        return Err("it is the same file as the copy that was kept".into());
    }
    let now = capture_identity(path).map_err(|error| error.to_string())?;
    if now.kind != ObjectKind::RegularFile || !identity_matches(&entry.identity, &now) {
        return Err("it is not the file EmuWiz set aside any more".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if (metadata.dev(), metadata.ino()) != (now.dev, now.ino) {
        return Err("it was replaced while it was checked".into());
    }
    Ok(Proven {
        object: (now.dev, now.ino),
        // Another name of the same file keeps its space.
        freed: if metadata.nlink() == 1 {
            metadata.blocks() * 512
        } else {
            0
        },
    })
}

/// Unlinks `path` when its name still belongs to `object`.
fn unlink_exactly(path: &Path, object: (u64, u64)) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let folder = path.parent().ok_or("it has no folder")?;
    let name = path.file_name().ok_or("it has no name")?;
    let name = std::ffi::CString::new(name.as_bytes()).map_err(|error| error.to_string())?;
    let folder = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(folder)
        .map_err(|error| format!("its folder cannot be opened: {error}"))?;
    let mut found = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: an open folder, a terminated name and room for one `stat`.
    let looked = unsafe {
        libc::fstatat(
            folder.as_raw_fd(),
            name.as_ptr(),
            found.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if looked != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: `fstatat` succeeded, so it filled the structure in.
    let found = unsafe { found.assume_init() };
    if (found.st_dev, found.st_ino) != object || found.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err("it was replaced just before it would have gone".into());
    }
    // SAFETY: the same open folder and name.
    if unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), 0) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // The name is gone whatever this says; a folder that cannot be synced is
    // found again by the receipt after a cut.
    let _ = folder.sync_all();
    Ok(())
}

#[cfg(test)]
mod tests;
