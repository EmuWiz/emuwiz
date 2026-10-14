//! EXPERIMENTAL, test-only: the proposed compact `write_journal` connection.
//!
//! The first checkpoint of a transaction writes the complete legacy JSON once
//! (the immutable base). Every later checkpoint appends fixed 111-byte EWR2
//! frames for the entry-state changes instead of rewriting the JSON. The legacy
//! journal on disk therefore stays at the base state. Any change the frame
//! vocabulary cannot carry (transaction-level state, failure text, other
//! fields) is counted in `dropped_updates`; an entry transition with no frame
//! mapping is refused.
use super::{Authority, Error, FRAME_BYTES, Fact, MAGIC, VERSION};
use crate::dat::rename_apply::model::{EntryState, RenameTransaction, TransactionState};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct Connection {
    base: Authority,
    base_value: serde_json::Value,
    entries: Vec<EntryState>,
    previous: [u8; 32],
    seen: BTreeSet<(u64, u8)>,
    frames_path: PathBuf,
    sealed: bool,
    pub checkpoints: usize,
    pub frame_bytes: u64,
    pub dropped_updates: usize,
}

impl Connection {
    pub fn frames_path(&self) -> &Path {
        &self.frames_path
    }
    pub fn base(&self) -> &Authority {
        &self.base
    }

    fn open(dir: &Path, tx: &RenameTransaction) -> std::io::Result<Self> {
        crate::dat::rename_apply::journal::write_journal(dir, tx)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let name = crate::dat::rename_apply::journal::journal_file_name(&tx.transaction_id)
            .ok_or_else(|| std::io::Error::other("unnameable transaction"))?;
        let path = dir.join(&name);
        let bytes = std::fs::read(&path)?;
        let base = Authority::decode_legacy(&bytes, usize::MAX)
            .map_err(|e| std::io::Error::other(format!("base decode: {e:?}")))?;
        let frames_path = dir.join(format!("{name}.ewr2"));
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&frames_path)?
            .sync_all()?;
        Ok(Self {
            base_value: serde_json::to_value(&base.transaction).map_err(std::io::Error::other)?,
            entries: tx.entries.iter().map(|e| e.state).collect(),
            base,
            previous: [0; 32],
            seen: BTreeSet::new(),
            frames_path,
            sealed: false,
            checkpoints: 1,
            frame_bytes: 0,
            dropped_updates: 0,
        })
    }

    fn frame(&mut self, index: u64, fact: Fact) -> Option<Vec<u8>> {
        if !self.seen.insert((index, fact as u8)) {
            return None;
        }
        let mut f = Vec::with_capacity(FRAME_BYTES);
        f.extend_from_slice(MAGIC);
        f.extend_from_slice(&VERSION.to_le_bytes());
        f.extend_from_slice(&self.base.binding);
        f.extend_from_slice(&index.to_le_bytes());
        f.push(fact as u8);
        f.extend_from_slice(&self.previous);
        let digest: [u8; 32] = Sha256::digest(&f).into();
        f.extend_from_slice(&digest);
        self.previous = digest;
        Some(f)
    }

    fn checkpoint(&mut self, tx: &RenameTransaction) -> std::io::Result<()> {
        use EntryState::*;
        if tx.transaction_id != self.base.transaction.transaction_id
            || tx.entries.len() != self.entries.len()
        {
            return Err(std::io::Error::other("compact: foreign transaction"));
        }
        self.checkpoints += 1;
        let mut out = Vec::new();
        for (i, entry) in tx.entries.iter().enumerate() {
            let facts: &[Fact] = match (self.entries[i], entry.state) {
                (a, b) if a == b => &[],
                (Planned | PreflightPassed, Planned | PreflightPassed) => &[],
                (Planned | PreflightPassed, Applying) => &[Fact::ApplyIntent],
                (Planned | PreflightPassed, Applied) => &[Fact::ApplyIntent, Fact::ApplyComplete],
                (Planned | PreflightPassed | Applying | ApplyFailed, Skipped) => {
                    &[Fact::NoMutation]
                }
                (Applying, Applied) => &[Fact::ApplyComplete],
                (Applying, ApplyFailed) | (ApplyFailed, Applying) => &[Fact::ApplyFailure],
                (Applied, RollingBack) => &[Fact::UndoIntent],
                (Applied, RolledBack) => &[Fact::UndoIntent, Fact::UndoComplete],
                (RollingBack, RolledBack) | (RollbackFailed, RolledBack) => &[Fact::UndoComplete],
                (RollingBack, RollbackFailed) | (RollbackFailed, RollingBack) => {
                    &[Fact::UndoFailure]
                }
                (from, to) => {
                    return Err(std::io::Error::other(format!(
                        "compact: no frame for entry {i} {from:?} -> {to:?}"
                    )));
                }
            };
            for fact in facts {
                if let Some(f) = self.frame(i as u64, *fact) {
                    out.extend(f);
                }
            }
            self.entries[i] = entry.state;
        }
        if tx.state == TransactionState::RolledBack && !self.sealed {
            for d in 0..tx.created_directories.len() as u64 {
                for fact in [Fact::DirectoryIntent, Fact::DirectoryComplete] {
                    if let Some(f) = self.frame(d, fact) {
                        out.extend(f);
                    }
                }
            }
            if let Some(f) = self.frame(u64::MAX, Fact::RollbackSeal) {
                out.extend(f);
            }
            self.sealed = true;
        }
        // Everything except entry states must equal the base to be carried.
        let mut normalized = tx.clone();
        for (e, b) in normalized
            .entries
            .iter_mut()
            .zip(&self.base.transaction.entries)
        {
            e.state = b.state;
        }
        normalized.state = self.base.transaction.state;
        if serde_json::to_value(&normalized).map_err(std::io::Error::other)? != self.base_value {
            self.dropped_updates += 1;
        }
        if !out.is_empty() {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.frames_path)?;
            file.write_all(&out)?;
            file.sync_all()?;
            self.frame_bytes += out.len() as u64;
        }
        Ok(())
    }
}

thread_local! {
    static CONNECTIONS: std::cell::RefCell<BTreeMap<(PathBuf, String), Connection>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

/// Compact checkpoint for `dir`. Always `Some`: this connection owns the write.
pub fn checkpoint(dir: &Path, tx: &RenameTransaction) -> std::io::Result<()> {
    CONNECTIONS.with(|c| {
        let mut map = c.borrow_mut();
        let key = (dir.to_path_buf(), tx.transaction_id.clone());
        match map.get_mut(&key) {
            Some(conn) => conn.checkpoint(tx),
            None => {
                map.insert(key, Connection::open(dir, tx)?);
                Ok(())
            }
        }
    })
}

/// Removes and returns the connection state for inspection by a test.
pub fn take(dir: &Path, transaction_id: &str) -> Option<Connection> {
    CONNECTIONS.with(|c| {
        c.borrow_mut()
            .remove(&(dir.to_path_buf(), transaction_id.to_string()))
    })
}

/// Materializes the frames on disk against the immutable base.
pub fn observe(conn: &Connection) -> Result<super::Observation, Error> {
    let bytes = std::fs::read(&conn.frames_path).map_err(|_| Error::Truncated)?;
    super::materialize(&conn.base, &bytes, usize::MAX)
}

/// Process-wide opt-in so the unchanged legacy test suite can be run with the
/// connection enabled: `EMUWIZ_R2_COMPACT_JOURNAL=1 cargo test`.
pub fn enabled_by_env() -> bool {
    std::env::var_os("EMUWIZ_R2_COMPACT_JOURNAL").is_some_and(|v| v == "1")
}

/// Reinstates a connection previously removed with [`take`].
pub fn put(dir: &Path, transaction_id: &str, conn: Connection) {
    CONNECTIONS.with(|c| {
        c.borrow_mut()
            .insert((dir.to_path_buf(), transaction_id.to_string()), conn);
    });
}
