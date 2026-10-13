//! R2: exclusive publication, revision ownership and retained recovery snapshots.
//!
//! No journal leaf is ever overwritten. Checkpoint publication first preserves
//! the old leaf, verifies what was moved, then publishes with NOREPLACE. Complete
//! independent snapshots survive a crash in that gap. Pending/displaced files
//! are evidence and are never automatically deleted.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::model::RenameTransaction;
use crate::ArchiveFsError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[path = "journal_capacity.rs"]
mod capacity;

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn compact_legacy_limit() -> u64 {
    capacity::MAX_RETAINED
}

// Synthetic compact-continuation admission reuses the existing retained and
// free-space limits. It does not enable a production migration entry point.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn compact_legacy_budget(root: &Path, retained: u64, growth: u64) -> io::Result<()> {
    capacity::require_budget(&Directory::open(root)?, retained, growth)
}

const RECEIPT: &str = "_emuwiz_journal_receipt";
const PREFIX: &str = ".r2-journal-";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Receipt {
    owner: String,
    revision: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    legacy: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    bounded: bool,
}

fn failure(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}
fn receipt(tx: &RenameTransaction) -> io::Result<Option<Receipt>> {
    tx.unknown
        .get(RECEIPT)
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| failure(format!("invalid journal ownership receipt: {e}")))
}
fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn decode(bytes: &[u8]) -> io::Result<RenameTransaction> {
    let mut tx: RenameTransaction = serde_json::from_slice(bytes).map_err(failure)?;
    if receipt(&tx)?.is_none() {
        tx.unknown.insert(
            RECEIPT.into(),
            serde_json::to_value(Receipt {
                owner: hash(bytes),
                revision: 0,
                legacy: true,
                bounded: false,
            })
            .map_err(failure)?,
        );
    }
    Ok(tx)
}

// Retaining the descriptor makes all /proc/self/fd operations refer to the
// original directory even if its public pathname is rebound. Linux-only;
// other platforms refuse writes rather than using a pathname fallback.
struct Directory {
    file: File,
    path: PathBuf,
    process: u32,
}
impl Directory {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        Ok(Self {
            file,
            path: path.into(),
            process: std::process::id(),
        })
    }
    fn at(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd())).join(name)
    }
    fn bound(&self) -> io::Result<()> {
        process_bound(self.process)?;
        let named = fs::symlink_metadata(&self.path)?;
        let held = self.file.metadata()?;
        if !named.is_dir() || (named.dev(), named.ino()) != (held.dev(), held.ino()) {
            return Err(failure(
                "journal parent directory binding changed; pathname binding was lost; retained snapshots require inspection",
            ));
        }
        Ok(())
    }
    fn lock(&self) -> io::Result<()> {
        process_bound(self.process)?;
        // SAFETY: the directory fd remains owned by self. Nonblocking flock
        // serializes processes/threads. Inherited descriptors can outlive a killed owner.
        if unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(failure("journal is owned by another active writer"));
        }
        self.bound()
    }
    fn sync(&self) -> io::Result<()> {
        process_bound(self.process)?;
        self.file.sync_all()
    }
}

// Explicit unlock prevents an unrelated fork/exec child that inherited an
// open description from extending the parent's lease until its exec completes.
fn process_bound(process: u32) -> io::Result<()> {
    if process != std::process::id() {
        return Err(failure(
            "inherited transaction authority refused after fork",
        ));
    }
    Ok(())
}
fn unlock(file: &File, process: u32) {
    if process != std::process::id() {
        return;
    }
    // SAFETY: file owns a live descriptor; LOCK_UN changes only its flock.
    unsafe {
        libc::flock(file.as_raw_fd(), libc::LOCK_UN);
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        unlock(&self.file, self.process);
    }
}
struct LeaseFile {
    file: File,
    process: u32,
    recovery_checkpoints: std::cell::Cell<Option<u64>>,
}
impl Drop for LeaseFile {
    fn drop(&mut self) {
        unlock(&self.file, self.process);
    }
}

fn read_file(path: &Path) -> io::Result<(File, Vec<u8>)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(failure("journal is not a regular file"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((file, bytes))
}
fn create_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
fn move_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    super::noclobber::rename_noreplace(from, to).map_err(failure)
}
fn snapshot_name(revision: u64) -> String {
    format!("{revision:016x}.json")
}
fn latest(dir: &Directory) -> io::Result<Option<(Receipt, Vec<u8>)>> {
    let mut names = fs::read_dir(dir.at("."))?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.retain(|n| {
        n.to_str().is_some_and(|n| {
            n.len() == 21 && n.ends_with(".json") && n[..16].bytes().all(|b| b.is_ascii_hexdigit())
        })
    });
    names.sort();
    let Some(name) = names.last() else {
        return Ok(None);
    };
    let (_, bytes) = read_file(&dir.at(name.to_str().unwrap()))?;
    let tx = decode(&bytes)?;
    let r = receipt(&tx)?.ok_or_else(|| failure("snapshot lacks ownership"))?;
    if snapshot_name(r.revision) != name.to_str().unwrap() {
        return Err(failure("snapshot revision mismatch"));
    }
    Ok(Some((r, bytes)))
}

pub(super) fn write(dir: &Path, tx: &mut RenameTransaction) -> Result<(), ArchiveFsError> {
    write_inner(dir, tx).map_err(|e| ArchiveFsError::io(dir, e))
}
fn write_inner(dir: &Path, tx: &mut RenameTransaction) -> io::Result<()> {
    if !cfg!(target_os = "linux") {
        return Err(failure("safe journal publication requires Linux"));
    }
    let _lease = lease(dir, &tx.transaction_id).map_err(failure)?;
    // A recovery pass holds the existing process-bound operation lease. Only
    // that pass may spend the headroom withheld from ordinary checkpoints.
    let reserved = match _lease._file.recovery_checkpoints.get() {
        Some(left) => {
            process_bound(_lease._file.process)?;
            _lease._file.recovery_checkpoints.set(Some(left.checked_sub(1)
                .ok_or_else(|| failure("journal capacity: recovery pass checkpoint allowance exhausted; preserve evidence and retry explicitly"))?));
            0
        }
        None => capacity::allowance(capacity::recovery_checkpoints(tx)?)?,
    };
    let name = super::journal::journal_file_name(&tx.transaction_id)
        .ok_or_else(|| failure("unsafe transaction id"))?;
    fs::create_dir_all(dir)?;
    let root = Directory::open(dir)?;
    let expected = receipt(tx)?;
    let store_name = format!("{PREFIX}{}", tx.transaction_id);
    let store_path = root.at(&store_name);
    if expected.as_ref().is_some_and(|r| r.bounded) {
        capacity::check_entries(tx.entries.len())?;
    }
    let initial = expected.as_ref().is_none_or(|r| r.legacy);
    if expected.is_none() {
        capacity::admit(&root, tx.entries.len())?;
    }
    if initial {
        match fs::create_dir(&store_path) {
            Ok(()) => root.sync()?,
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && expected.as_ref().is_some_and(|r| r.legacy) =>
            {
                ()
            }
            Err(e) => return Err(e),
        }
    }
    let store = Directory::open(&store_path)?;
    store.lock()?;
    if store.at("dismissed").exists() {
        return Err(failure("journal was dismissed; id cannot be reused"));
    }
    root.bound()?;
    let current = match read_file(&root.at(&name)) {
        Ok(value) => Some(value),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let next = match &expected {
        None => {
            if current.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "initial journal already exists; exclusive creation refused",
                ));
            }
            Receipt {
                owner: super::journal::new_transaction_id(0),
                revision: 0,
                legacy: false,
                bounded: true,
            }
        }
        Some(r) if r.legacy => {
            let saved = latest(&store)?;
            let bytes = current
                .as_ref()
                .map(|(_, bytes)| bytes)
                .or_else(|| saved.as_ref().map(|(_, bytes)| bytes))
                .ok_or_else(|| failure("legacy journal and recovery snapshot disappeared"))?;
            if hash(bytes) != r.owner {
                return Err(failure("legacy journal changed since it was read"));
            }
            // The first snapshot preserves the exact old bytes for a crash
            // before migration finishes. The following revision owns the new schema.
            match &saved {
                Some((saved, saved_bytes)) if saved == r && saved_bytes == bytes => (),
                Some(_) => {
                    return Err(failure("legacy migration conflicts with retained evidence"));
                }
                None => {
                    capacity::checkpoint(
                        &root,
                        &store,
                        &name,
                        &format!(".r2-stage-{}-", tx.transaction_id),
                        bytes.len(),
                        reserved,
                    )?;
                    let pending = store.at(&format!(
                        "pending-legacy-{}",
                        super::journal::new_transaction_id(0)
                    ));
                    create_file(&pending, bytes)?;
                    move_exclusive(&pending, &store.at(&snapshot_name(0)))?;
                    store.sync()?;
                }
            }
            Receipt {
                owner: super::journal::new_transaction_id(0),
                revision: 1,
                legacy: false,
                bounded: false,
            }
        }
        Some(r) => {
            let (saved, bytes) =
                latest(&store)?.ok_or_else(|| failure("owned recovery snapshot missing"))?;
            if &saved != r {
                return Err(failure("stale or foreign journal checkpoint receipt"));
            }
            if current
                .as_ref()
                .is_some_and(|(_, named_bytes)| named_bytes != &bytes)
            {
                return Err(failure("journal leaf no longer matches its owned snapshot"));
            }
            Receipt {
                owner: r.owner.clone(),
                revision: r
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| failure("journal revision exhausted"))?,
                legacy: false,
                bounded: r.bounded,
            }
        }
    };
    let mut updated = tx.clone();
    updated.unknown.insert(
        RECEIPT.into(),
        serde_json::to_value(&next).map_err(failure)?,
    );
    let bytes = format!(
        "{}\n",
        serde_json::to_string_pretty(&updated).map_err(failure)?
    )
    .into_bytes();
    let nonce = super::journal::new_transaction_id(0);
    let stage_prefix = format!(".r2-stage-{}-", tx.transaction_id);
    capacity::checkpoint(&root, &store, &name, &stage_prefix, bytes.len(), reserved)?;
    let stage = root.at(&format!("{stage_prefix}{nonce}"));
    create_file(&stage, &bytes)?;
    #[cfg(test)]
    crate::atomic_text::journal_publication_test_hook(&stage)?;
    root.bound()?;
    store.bound()?;
    if let Some((held, previous)) = current {
        let displaced = store.at(&format!("displaced-{nonce}.json"));
        move_exclusive(&root.at(&name), &displaced)?;
        root.sync()?;
        store.sync()?;
        let moved_matches = (|| -> io::Result<bool> {
            let (moved, moved_bytes) = read_file(&displaced)?;
            let before = held.metadata()?;
            let after = moved.metadata()?;
            Ok((before.dev(), before.ino()) == (after.dev(), after.ino())
                && moved_bytes == previous)
        })();
        if !matches!(moved_matches, Ok(true)) {
            // A noncooperating writer won the leaf race. Restore only into a
            // vacant name. If that is impossible, both copies remain evidence.
            let restored = move_exclusive(&displaced, &root.at(&name));
            root.sync()?;
            store.sync()?;
            return Err(failure(format!(
                "foreign journal moved during publication; restore={restored:?}; inspect {}",
                dir.display()
            )));
        }
    }
    let pending = store.at(&format!("pending-{nonce}"));
    create_file(&pending, &bytes)?;
    move_exclusive(&pending, &store.at(&snapshot_name(next.revision)))?;
    store.sync()?;
    root.bound()?;
    store.bound()?;
    // This syscall cannot replace a competing leaf, including one inserted
    // after the final eligibility check by the paused-writer interposer.
    move_exclusive(&stage, &root.at(&name))?;
    root.sync()?;
    root.bound()?;
    store.bound()?;
    let (_, published) = read_file(&root.at(&name))?;
    if published != bytes {
        return Err(failure(
            "journal publication ownership lost; retained snapshot preserved",
        ));
    }
    *tx = updated;
    Ok(())
}

/// Add retained snapshots only when the public leaf is absent or conflicting.
/// Never silently substitute recovery evidence for a foreign public journal.
pub(super) fn recover(
    dir: &Path,
    transactions: &mut Vec<RenameTransaction>,
    problems: &mut Vec<String>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_prefix(PREFIX) else {
            continue;
        };
        let result = (|| -> io::Result<()> {
            // History polling must not take the checkpoint lock away from an
            // active Apply/Undo. Acquire the operation lease first, in the same
            // order as writers; active operations remain authoritative.
            let _lease = lease(dir, id).map_err(failure)?;
            let store = Directory::open(&entry.path())?;
            store.lock()?;
            if store.at("dismissed").exists() {
                return Ok(());
            }
            let Some((_, bytes)) = latest(&store)? else {
                return Err(failure(
                    "incomplete journal reservation; preserve the public journal and inspect recovery evidence",
                ));
            };
            let tx = decode(&bytes)?;
            if tx.transaction_id != id {
                return Err(failure("retained snapshot transaction id mismatch"));
            }
            let public = dir.join(format!("{id}.json"));
            match read_file(&public) {
                Ok((_, current)) if current == bytes => (),
                _ => {
                    transactions.retain(|t| t.transaction_id != id);
                    transactions.push(tx);
                    problems.push(format!("{}: interrupted or conflicting publication; retained recovery snapshot available at {}", public.display(), entry.path().display()));
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            problems.push(format!("{}: {e}", entry.path().display()));
        }
    }
}

// A transaction lease covers ROM mutations as well as journal writes. Nested
// orchestration on the same thread shares it; other threads/processes refuse.
thread_local! {
    static LEASES: std::cell::RefCell<std::collections::BTreeMap<(u64,u64,String), std::rc::Weak<LeaseFile>>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}
pub(crate) struct OperationLease {
    _file: std::rc::Rc<LeaseFile>,
}
pub(crate) fn lease(dir: &Path, id: &str) -> Result<OperationLease, ArchiveFsError> {
    let acquire = || -> io::Result<OperationLease> {
        if super::journal::journal_file_name(id).is_none() {
            return Err(failure("unsafe transaction id"));
        }
        fs::create_dir_all(dir)?;
        let root = Directory::open(dir)?;
        let md = root.file.metadata()?;
        let key = (md.dev(), md.ino(), id.to_owned());
        if let Some(file) =
            LEASES.with(|leases| leases.borrow().get(&key).and_then(std::rc::Weak::upgrade))
        {
            process_bound(file.process)?;
            return Ok(OperationLease { _file: file });
        }
        let path = root.at(&format!(".r2-lease-{id}"));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        let md = file.metadata()?;
        if !md.is_file() || md.nlink() != 1 {
            return Err(failure("unsafe journal lease file"));
        }
        // SAFETY: live owned fd. Lease files are never unlinked or replaced by
        // this protocol, so all cooperating processes lock the same object.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(failure(
                "transaction is active in another process or thread",
            ));
        }
        let named = fs::symlink_metadata(path)?;
        if (md.dev(), md.ino()) != (named.dev(), named.ino()) {
            return Err(failure("journal lease identity changed"));
        }
        root.bound()?;
        let file = std::rc::Rc::new(LeaseFile {
            file,
            process: std::process::id(),
            recovery_checkpoints: std::cell::Cell::new(None),
        });
        LEASES.with(|leases| {
            leases.borrow_mut().retain(|_, v| v.strong_count() != 0);
            leases
                .borrow_mut()
                .insert(key, std::rc::Rc::downgrade(&file));
        });
        Ok(OperationLease { _file: file })
    };
    acquire().map_err(|e| ArchiveFsError::io(dir, e))
}

/// Accounting permission only: never grants receipt, filesystem or mutation
/// authority. The existing lease and per-checkpoint ownership checks still run.
pub(super) struct RecoveryCapacity(OperationLease);
impl Drop for RecoveryCapacity {
    fn drop(&mut self) {
        if self.0._file.process == std::process::id() {
            self.0._file.recovery_checkpoints.set(None);
        }
    }
}
pub(super) fn recovery_capacity(
    dir: &Path,
    tx: &RenameTransaction,
) -> Result<Option<RecoveryCapacity>, String> {
    // The isolated V2 harness reserves its own fixed container, and never
    // writes this legacy store. This branch is absent from production builds.
    #[cfg(all(test, target_os = "linux"))]
    if super::compact_recovery::synthetic_storage_installed() {
        return Ok(None);
    }
    let run = || -> io::Result<RecoveryCapacity> {
        let lease = lease(dir, &tx.transaction_id).map_err(failure)?;
        if lease._file.recovery_checkpoints.get().is_some() {
            return Err(failure("nested recovery capacity pass refused"));
        }
        let root = Directory::open(dir)?;
        let name = super::journal::journal_file_name(&tx.transaction_id)
            .ok_or_else(|| failure("unsafe transaction id"))?;
        // Validate ownership before capacity inspection. Preserve the existing
        // semantics for stale in-memory state: the ownership receipt must match
        // the latest durable revision, while reconciliation checks file facts.
        let expected =
            receipt(tx)?.ok_or_else(|| failure("recovery requires an existing journal receipt"))?;
        let store_path = root.at(&format!("{PREFIX}{}", tx.transaction_id));
        let store = match Directory::open(&store_path) {
            Ok(store) => {
                store.lock()?;
                Some(store)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && expected.legacy => None,
            Err(e) => return Err(e),
        };
        let current = match read_file(&root.at(&name)) {
            Ok((_, bytes)) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let saved = store.as_ref().map(latest).transpose()?.flatten();
        let bytes = current
            .as_ref()
            .or_else(|| saved.as_ref().map(|(_, b)| b))
            .ok_or_else(|| failure("recovery evidence missing"))?;
        if expected.legacy {
            if hash(bytes) != expected.owner {
                return Err(failure("legacy journal changed since it was read"));
            }
        } else {
            let (saved_receipt, saved_bytes) = saved
                .as_ref()
                .ok_or_else(|| failure("owned recovery snapshot missing"))?;
            if saved_receipt != &expected || bytes != saved_bytes {
                return Err(failure("stale or foreign journal checkpoint receipt"));
            }
        }
        if bytes.len() as u64 > capacity::MAX_SNAPSHOT {
            return Err(failure(
                "journal capacity: snapshot exceeds bounded checkpoint size; recovery refused before further file mutation; preserve evidence",
            ));
        }
        let count = capacity::recovery_checkpoints(tx)?;
        let retained = capacity::retained(
            &root,
            store.as_ref(),
            &name,
            &format!(".r2-stage-{}-", tx.transaction_id),
        )?;
        capacity::require_budget(&root, retained, capacity::allowance(count)?)?;
        root.bound()?;
        if let Some(store) = &store {
            store.bound()?;
        }
        lease._file.recovery_checkpoints.set(Some(count));
        Ok(RecoveryCapacity(lease))
    };
    run().map(Some).map_err(|e| e.to_string())
}

pub(super) fn dismiss(dir: &Path, id: &str) -> Result<(), ArchiveFsError> {
    let run = || -> io::Result<()> {
        let Some(name) = super::journal::journal_file_name(id) else {
            return Ok(());
        };
        if !dir.exists() {
            return Ok(());
        }
        let _lease = lease(dir, id).map_err(failure)?;
        let root = Directory::open(dir)?;
        let store_path = root.at(&format!("{PREFIX}{id}"));
        if !store_path.exists() {
            let (_, bytes) = match read_file(&root.at(&name)) {
                Ok(v) => v,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
            let mut tx = decode(&bytes)?;
            if tx.transaction_id != id {
                return Err(failure("foreign journal cannot be dismissed"));
            }
            write_inner(dir, &mut tx)?;
        }
        let store = Directory::open(&store_path)?;
        store.lock()?;
        if store.at("dismissed").exists() {
            return Ok(());
        }
        if let Ok((held, bytes)) = read_file(&root.at(&name)) {
            let (_, expected) =
                latest(&store)?.ok_or_else(|| failure("missing recovery evidence"))?;
            if bytes != expected {
                return Err(failure("foreign journal cannot be dismissed"));
            }
            let preserved = store.at(&format!(
                "dismissed-{}.json",
                super::journal::new_transaction_id(0)
            ));
            move_exclusive(&root.at(&name), &preserved)?;
            store.sync()?;
            root.sync()?;
            let (moved, actual) = read_file(&preserved)?;
            let a = held.metadata()?;
            let b = moved.metadata()?;
            if actual != bytes || (a.dev(), a.ino()) != (b.dev(), b.ino()) {
                let _ = move_exclusive(&preserved, &root.at(&name));
                store.sync()?;
                root.sync()?;
                return Err(failure(
                    "foreign journal raced dismissal; evidence retained",
                ));
            }
        } else if fs::symlink_metadata(root.at(&name)).is_ok() {
            return Err(failure("unreadable journal cannot be dismissed"));
        }
        root.bound()?;
        store.bound()?;
        create_file(&store.at("dismissed"), b"dismissed; evidence retained\n")?;
        store.sync()
    };
    run().map_err(|e| ArchiveFsError::io(dir, e))
}

pub(super) fn read(path: &Path) -> Result<RenameTransaction, ArchiveFsError> {
    let result = (|| -> io::Result<RenameTransaction> {
        let (_, bytes) = read_file(path)?;
        let tx = decode(&bytes)?;
        if path.file_name().and_then(|n| n.to_str())
            != super::journal::journal_file_name(&tx.transaction_id).as_deref()
        {
            return Err(failure(
                "journal filename and transaction identity disagree",
            ));
        }
        Ok(tx)
    })();
    result.map_err(|e| ArchiveFsError::io(path, e))
}

#[cfg(all(test, target_os = "linux"))]
#[path = "journal_store_tests.rs"]
mod tests;

#[cfg(test)]
pub(super) fn with_test_free_bytes<T>(bytes: u64, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<u64>);
    impl Drop for Reset {
        fn drop(&mut self) {
            capacity::FREE_BYTES.with(|v| v.set(self.0));
        }
    }
    let _reset = Reset(capacity::FREE_BYTES.with(|v| v.replace(Some(bytes))));
    run()
}
