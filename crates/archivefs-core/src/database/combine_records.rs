//! Combine Records: an old catalogue record whose file was moved is merged
//! into the record that lists the file now.
//!
//! The pairs come from the read-only classification in
//! `library_cleanup::relocation` and are confirmed by the person for the
//! whole batch. Nothing here reads or writes a game file or a save.
//!
//! Merge, not delete. For each pair what the old record holds and the twin
//! lacks is *copied* to the twin (identities, verified facts, metadata,
//! collection membership, import and check history, platform choice); where
//! the twin already has its own of a kind, the twin's is kept and the old
//! one is not copied, so a verified identity is never overwritten. Then the
//! old record and its child rows are removed. Before each chunk the old
//! rows are written to a receipt, and the copies made are listed in it, so
//! Undo puts the old records back exactly and removes only the copies.
//! One verified database backup is taken by the caller and named in the
//! receipt.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use super::forget_missing::{ReceiptState, TableSnapshot, decode_blob, dump, to_sql};
use super::{ArchiveFsError, Database, Result, db_error, now_utc_string};

/// Pairs applied per transaction.
const CHUNK: usize = 500;

/// Tables whose rows belong to one archive and are copied to the twin when
/// it has none of its own.
const COPIED_WHEN_TWIN_LACKS: [&str; 7] = [
    "library_dat_identities",
    "library_dat_identity_history",
    "verified_identity_facts",
    "screenscraper_enrichments",
    "discovery_import_records",
    "platform_assignments",
    "dat_set_audit_results",
];
/// Membership is a union: each collection the old record is in that the twin
/// is not in is added.
const UNION: &str = "game_collection_items";
/// Rows of the old record that are not copied (history of the old file, and
/// two caches kept without a row id); they are in the receipt, so Undo
/// restores them.
const DROPPED: [&str; 3] = [
    "archive_scan_observations",
    "dat_recheck_attempts",
    "dat_catalogue_set_no_matches",
];

/// Every table with an `archive_id` that is snapshotted and removed.
fn child_tables() -> impl Iterator<Item = &'static str> {
    COPIED_WHEN_TWIN_LACKS
        .into_iter()
        .chain([UNION])
        .chain(DROPPED)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CombinePair {
    pub old: i64,
    pub twin: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombineResult {
    pub combined: usize,
    /// Child rows copied to a twin.
    pub carried: usize,
    /// Stopped between chunks by the caller; what was applied is in the receipt.
    pub cancelled: bool,
    /// A later chunk failed after earlier ones were applied: why. The receipt
    /// covers what was applied, so Undo stays possible.
    pub failed: Option<String>,
    pub receipt_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CombineReceipt {
    version: u32,
    state: ReceiptState,
    database_path: PathBuf,
    created_at: String,
    backup_path: PathBuf,
    pairs: Vec<(i64, i64)>,
    tables: Vec<TableSnapshot>,
    /// `(table, rowid)` of every row copied to a twin.
    copied: Vec<(String, i64)>,
    /// The chunk being applied when the receipt was last written. If the
    /// program stopped between the commit and the next write, Undo uses this
    /// to find the copies without a list of them.
    #[serde(default)]
    pending: Option<PendingChunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingChunk {
    olds: Vec<i64>,
    twins: Vec<i64>,
    /// `(table, rowid)` of the twins' own rows before the chunk.
    twin_rows: Vec<(String, i64)>,
}

fn error(what: &str, detail: impl std::fmt::Display) -> ArchiveFsError {
    ArchiveFsError::Database(format!("combine records: could not {what}: {detail}"))
}

fn write_receipt(path: &Path, receipt: &CombineReceipt) -> Result<()> {
    let bytes = serde_json::to_vec(receipt).map_err(|e| error("encode the receipt", e))?;
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| error("write the receipt", e))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| error("write the receipt", e))?;
    }
    fs::rename(&tmp, path).map_err(|e| error("write the receipt", e))
}

fn read_receipt(path: &Path) -> Result<CombineReceipt> {
    let bytes = fs::read(path).map_err(|e| error("read the receipt", e))?;
    serde_json::from_slice(&bytes).map_err(|e| error("parse the receipt", e))
}

/// The twins' own rows (table, rowid) in the tables a combine copies into,
/// before a chunk.
fn twin_rows_before(
    connection: &rusqlite::Connection,
    chunk: &[CombinePair],
) -> Result<Vec<(String, i64)>> {
    let ids = chunk
        .iter()
        .map(|p| p.twin.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut out = Vec::new();
    for table in COPIED_WHEN_TWIN_LACKS.into_iter().chain([UNION]) {
        let mut stmt = connection
            .prepare(&format!(
                "SELECT rowid FROM {table} WHERE archive_id IN ({ids})"
            ))
            .map_err(|e| db_error("note the twins' rows", e))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, i64>(0))
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
            .map_err(|e| db_error("note the twins' rows", e))?;
        out.extend(rows.into_iter().map(|rowid| (table.to_string(), rowid)));
    }
    Ok(out)
}

/// What `still_a_pair` reads of one record: missing stamp, size, file name, source in the
/// library, kind.
type PairRow = (Option<String>, Option<i64>, Vec<u8>, bool, String);

/// Re-reads both records inside the transaction: the old one still marked
/// missing, the twin present, both in a source that is in the library, with
/// the same file name and size.
fn still_a_pair(tx: &Transaction<'_>, pair: CombinePair) -> Result<()> {
    // A stored checksum that differs shows two different files: never combine.
    let hashes = |id: i64| -> Result<(String, String)> {
        tx.query_row(
            "SELECT coalesce(content_hash,''), coalesce(archive_hash,'') FROM archives WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| db_error("read stored checksums", e))
    };
    let (old_hashes, twin_hashes) = (hashes(pair.old)?, hashes(pair.twin)?);
    let differs = |a: &str, b: &str| !a.is_empty() && !b.is_empty() && a != b;
    if differs(&old_hashes.0, &twin_hashes.0) || differs(&old_hashes.1, &twin_hashes.1) {
        return Err(error(
            "combine",
            "a pair has different stored checksums, so it is not the same file; preview again",
        ));
    }
    let row = |id: i64| -> Result<Option<PairRow>> {
        tx.query_row(
            "SELECT a.last_verified_missing_at, a.size_bytes, a.file_name_cached, \
             s.removed_from_config_at IS NULL, a.archive_kind \
             FROM archives a JOIN source_folders s ON s.id=a.source_folder_id WHERE a.id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|e| db_error("revalidate a combine pair", e))
    };
    let stale = |what: &str| {
        error(
            "combine",
            format!("the library changed: {what}; preview again"),
        )
    };
    let (Some(old), Some(twin)) = (row(pair.old)?, row(pair.twin)?) else {
        return Err(stale("a record is gone"));
    };
    if old.0.is_none() {
        return Err(stale("an old record is no longer marked missing"));
    }
    if twin.0.is_some() {
        return Err(stale("a twin is no longer present"));
    }
    if !old.3 || !twin.3 {
        return Err(stale("a source was taken out of the library"));
    }
    if old.1 != twin.1 || old.2 != twin.2 {
        return Err(stale("a pair no longer has the same name and size"));
    }
    let modified = |id: i64| -> Result<Option<i64>> {
        tx.query_row(
            "SELECT modified_time_unix_seconds FROM archives WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| db_error("read a modification date", e))
    };
    if modified(pair.old)? != modified(pair.twin)? {
        return Err(stale("a pair no longer has the same date"));
    }
    if old.4 == "installed_game" || twin.4 == "installed_game" {
        return Err(stale("an installed game is never combined"));
    }
    Ok(())
}

/// Copies `table`'s rows of `old` to `twin`. Returns the new rowids.
fn copy_rows(
    tx: &Transaction<'_>,
    table: &'static str,
    pair: CombinePair,
    union: bool,
    has: &mut HashMap<&'static str, HashSet<i64>>,
) -> Result<Vec<i64>> {
    let rows_of = |id: i64, has: &HashMap<&'static str, HashSet<i64>>| {
        has.get(table).is_some_and(|set| set.contains(&id))
    };
    if !rows_of(pair.old, has) {
        return Ok(Vec::new());
    }
    if !union && rows_of(pair.twin, has) {
        return Ok(Vec::new());
    }
    let columns: Vec<(String, bool)> = {
        let mut stmt = tx
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|e| db_error("read table layout", e))?;
        stmt.query_map([], |r| {
            Ok((r.get::<_, String>(1)?, r.get::<_, i64>(5)? > 0))
        })
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(|e| db_error("read table layout", e))?
    };
    let mut names = Vec::new();
    let mut values = Vec::new();
    for (name, primary_key) in &columns {
        if *primary_key && name == "id" {
            continue; // a surrogate key: the new row gets its own
        }
        names.push(name.clone());
        values.push(match name.as_str() {
            "archive_id" => "?1".to_string(),
            "archive_path" | "absolute_path" => {
                "(SELECT absolute_path_cached FROM archives WHERE id=?1)".to_string()
            }
            "relative_path" => "(SELECT relative_path FROM archives WHERE id=?1)".to_string(),
            "source_folder_id" => "(SELECT source_folder_id FROM archives WHERE id=?1)".to_string(),
            "archive_created_at" => "(SELECT created_at FROM archives WHERE id=?1)".to_string(),
            other => other.to_string(),
        });
    }
    // A table keyed by archive_id alone: the new row's rowid is the twin's id.
    let keyed_by_archive = {
        let keys: Vec<&str> = columns
            .iter()
            .filter(|(_, pk)| *pk)
            .map(|(n, _)| n.as_str())
            .collect();
        keys == ["archive_id"]
    };
    let before: i64 = tx
        .query_row(
            &format!("SELECT coalesce(max(rowid),0) FROM {table}"),
            [],
            |r| r.get(0),
        )
        .map_err(|e| db_error("note the last row", e))?;
    let inserted = tx
        .execute(
            &format!(
                "INSERT OR IGNORE INTO {table} ({}) SELECT {} FROM {table} WHERE archive_id=?2{}",
                names.join(","),
                values.join(","),
                if union {
                    // Only collections the twin is not already in.
                    " AND NOT EXISTS (SELECT 1 FROM game_collection_items g \
                 WHERE g.archive_id=?1 AND g.collection_id=game_collection_items.collection_id)"
                } else {
                    ""
                }
            ),
            rusqlite::params![pair.twin, pair.old],
        )
        .map_err(|e| db_error("carry rows to the twin", e))?;
    if inserted == 0 {
        return Ok(Vec::new());
    }
    has.entry(table).or_default().insert(pair.twin);
    if keyed_by_archive {
        return Ok(vec![pair.twin]);
    }
    let mut stmt = tx
        .prepare(&format!(
            "SELECT rowid FROM {table} WHERE rowid>?1 ORDER BY rowid"
        ))
        .map_err(|e| db_error("list carried rows", e))?;
    stmt.query_map([before], |r| r.get(0))
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<i64>>>())
        .map_err(|e| db_error("list carried rows", e))
}

impl Database {
    /// Combines `pairs` (old record, twin). `backup` is the verified backup
    /// the caller took first. Chunks of pairs are applied one transaction
    /// each; `cancel` is looked at between chunks. A pair that no longer
    /// holds refuses its whole chunk (everything before it stays applied and
    /// is in the receipt).
    pub fn combine_records(
        &mut self,
        pairs: &[CombinePair],
        backup: &Path,
        progress: &mut dyn FnMut(usize, usize),
        cancel: &AtomicBool,
    ) -> Result<CombineResult> {
        self.combine_records_in_chunks(pairs, backup, progress, cancel, CHUNK)
    }

    fn combine_records_in_chunks(
        &mut self,
        pairs: &[CombinePair],
        backup: &Path,
        progress: &mut dyn FnMut(usize, usize),
        cancel: &AtomicBool,
        chunk_size: usize,
    ) -> Result<CombineResult> {
        let name = self
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let stamp = now_utc_string().replace([':', '-'], "");
        let receipt_path = self.path.with_file_name(format!(
            "{name}.combine-records-{stamp}-{}.json",
            pairs.len()
        ));
        if receipt_path.exists() {
            return Err(error("start", "a receipt with that name already exists"));
        }
        let mut receipt = CombineReceipt {
            version: 1,
            state: ReceiptState::Pending,
            database_path: self.path.clone(),
            created_at: now_utc_string(),
            backup_path: backup.to_path_buf(),
            pairs: Vec::new(),
            tables: Vec::new(),
            copied: Vec::new(),
            pending: None,
        };
        let (mut combined, mut carried, mut cancelled) = (0, 0, false);
        for chunk in pairs.chunks(chunk_size) {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            // The old rows go to the receipt before they are touched.
            let ids = chunk
                .iter()
                .map(|p| p.old.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let mut snapshot = vec![dump(&self.connection, "archives", "id", &ids)?];
            for table in child_tables() {
                snapshot.push(dump(&self.connection, table, "archive_id", &ids)?);
            }
            let kept = receipt.clone();
            for table in snapshot {
                match receipt.tables.iter_mut().find(|t| t.table == table.table) {
                    Some(existing) => existing.rows.extend(table.rows),
                    None => receipt.tables.push(table),
                }
            }
            receipt.pairs.extend(chunk.iter().map(|p| (p.old, p.twin)));
            receipt.pending = Some(PendingChunk {
                olds: chunk.iter().map(|p| p.old).collect(),
                twins: chunk.iter().map(|p| p.twin).collect(),
                twin_rows: twin_rows_before(&self.connection, chunk)?,
            });
            write_receipt(&receipt_path, &receipt)?;

            let outcome = (|| -> Result<Vec<(String, i64)>> {
                let tx = self
                    .connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(|e| db_error("begin combine records", e))?;
                let mut copied = Vec::new();
                // Which records have rows in each table, read once for the chunk.
                let mut has: HashMap<&'static str, HashSet<i64>> = HashMap::new();
                for table in child_tables() {
                    let mut stmt = tx
                        .prepare(&format!("SELECT DISTINCT archive_id FROM {table}"))
                        .map_err(|e| db_error("list records with rows", e))?;
                    let ids = stmt
                        .query_map([], |r| r.get::<_, i64>(0))
                        .and_then(|rows| rows.collect::<rusqlite::Result<HashSet<_>>>())
                        .map_err(|e| db_error("list records with rows", e))?;
                    has.insert(table, ids);
                }
                for pair in chunk {
                    still_a_pair(&tx, *pair)?;
                    for table in COPIED_WHEN_TWIN_LACKS {
                        for rowid in copy_rows(&tx, table, *pair, false, &mut has)? {
                            copied.push((table.to_string(), rowid));
                        }
                    }
                    for rowid in copy_rows(&tx, UNION, *pair, true, &mut has)? {
                        copied.push((UNION.to_string(), rowid));
                    }
                    for table in child_tables() {
                        if !has.get(table).is_some_and(|set| set.contains(&pair.old)) {
                            continue;
                        }
                        tx.execute(
                            &format!("DELETE FROM {table} WHERE archive_id=?1"),
                            [pair.old],
                        )
                        .map_err(|e| db_error("remove the old record's rows", e))?;
                    }
                    let removed = tx
                        .execute("DELETE FROM archives WHERE id=?1", [pair.old])
                        .map_err(|e| db_error("remove the old record", e))?;
                    if removed != 1 {
                        return Err(error("combine", "an old record changed during removal"));
                    }
                }
                tx.commit()
                    .map_err(|e| db_error("commit combine records", e))?;
                Ok(copied)
            })();
            match outcome {
                Ok(copied) => {
                    carried += copied.len();
                    combined += chunk.len();
                    receipt.copied.extend(copied);
                    receipt.pending = None;
                    receipt.state = ReceiptState::Applied;
                    // Committed already: a failure to write the update must not hide
                    // the receipt. The pre-chunk receipt still lets Undo find the copies.
                    let _ = write_receipt(&receipt_path, &receipt);
                    progress(combined, pairs.len());
                }
                Err(failure) => {
                    // Rolled back: this chunk changed nothing. Keep the
                    // receipt for what was applied before it, or drop it.
                    if combined == 0 {
                        let _ = fs::remove_file(&receipt_path);
                        return Err(failure);
                    }
                    write_receipt(&receipt_path, &kept)?;
                    return Ok(CombineResult {
                        combined,
                        carried,
                        cancelled: false,
                        failed: Some(format!(
                            "Stopped early after {combined} of {} pairs: {failure}",
                            pairs.len()
                        )),
                        receipt_path,
                    });
                }
            }
        }
        if combined == 0 {
            let _ = fs::remove_file(&receipt_path);
        }
        Ok(CombineResult {
            combined,
            carried,
            cancelled,
            failed: None,
            receipt_path,
        })
    }

    /// Puts the old records back exactly as they were and removes only the
    /// rows that were copied to their twins. All or nothing.
    pub fn undo_combine_records(
        &mut self,
        receipt_path: &Path,
        cancel: &AtomicBool,
    ) -> Result<usize> {
        if cancel.load(Ordering::Relaxed) {
            return Err(error(
                "undo",
                "it was cancelled before anything was put back",
            ));
        }
        let mut receipt = read_receipt(receipt_path)?;
        if receipt.database_path != self.path {
            return Err(error("undo", "the receipt belongs to another database"));
        }
        if receipt.state == ReceiptState::Undone {
            return Err(error("undo", "this was already undone"));
        }
        // The receipt is data on disk, not trusted SQL: every table and column
        // name in it must be one this feature writes, and a real column.
        let allowed: HashSet<&str> = ["archives"].into_iter().chain(child_tables()).collect();
        let named = |table: &str| -> Result<()> {
            if allowed.contains(table) {
                Ok(())
            } else {
                Err(error("undo", "the receipt names a table it must not touch"))
            }
        };
        for (table, _) in &receipt.copied {
            named(table)?;
        }
        if let Some(pending) = &receipt.pending {
            for (table, _) in &pending.twin_rows {
                named(table)?;
            }
        }
        for table in &receipt.tables {
            named(&table.table)?;
            let real: HashSet<String> = {
                let mut stmt = self
                    .connection
                    .prepare(&format!("PRAGMA table_info({})", table.table))
                    .map_err(|e| db_error("read table layout", e))?;
                stmt.query_map([], |r| r.get::<_, String>(1))
                    .and_then(|rows| rows.collect::<rusqlite::Result<HashSet<_>>>())
                    .map_err(|e| db_error("read table layout", e))?
            };
            if table.columns.iter().any(|c| !real.contains(c))
                || table
                    .rows
                    .iter()
                    .any(|row| row.len() != table.columns.len())
            {
                return Err(error(
                    "undo",
                    "the receipt does not match the library layout",
                ));
            }
        }
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| db_error("begin undo combine records", e))?;
        let archives = receipt
            .tables
            .iter()
            .find(|t| t.table == "archives")
            .ok_or_else(|| error("undo", "the receipt has no records"))?;
        let col = |name: &str| archives.columns.iter().position(|c| c == name);
        let (Some(id_i), Some(src_i), Some(rel_i), Some(abs_i)) = (
            col("id"),
            col("source_folder_id"),
            col("relative_path"),
            col("absolute_path_cached"),
        ) else {
            return Err(error("undo", "the receipt is malformed"));
        };
        // A chunk that was being applied when the program stopped: if its old
        // records are still there it never committed (nothing to put back);
        // if they are gone it did, and the twins' new rows are found by
        // comparing with the twins' own rows noted before it.
        let mut skip: HashSet<i64> = HashSet::new();
        if let Some(pending) = &receipt.pending {
            let still_there = match pending.olds.first() {
                Some(id) => tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM archives WHERE id=?1)",
                        [id],
                        |r| r.get::<_, bool>(0),
                    )
                    .map_err(|e| db_error("check the pending chunk", e))?,
                None => false,
            };
            if still_there {
                skip.extend(pending.olds.iter().copied());
            } else {
                let keep: HashSet<(&str, i64)> = pending
                    .twin_rows
                    .iter()
                    .map(|(t, r)| (t.as_str(), *r))
                    .collect();
                let twins = pending
                    .twins
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                for table in COPIED_WHEN_TWIN_LACKS.into_iter().chain([UNION]) {
                    let rowids: Vec<i64> = {
                        let mut stmt = tx
                            .prepare(&format!(
                                "SELECT rowid FROM {table} WHERE archive_id IN ({twins})"
                            ))
                            .map_err(|e| db_error("find the carried rows", e))?;
                        stmt.query_map([], |r| r.get(0))
                            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                            .map_err(|e| db_error("find the carried rows", e))?
                    };
                    for rowid in rowids.into_iter().filter(|r| !keep.contains(&(table, *r))) {
                        tx.execute(&format!("DELETE FROM {table} WHERE rowid=?1"), [rowid])
                            .map_err(|e| db_error("remove a carried row", e))?;
                    }
                }
            }
        }
        let mut restored = 0;
        for row in &archives.rows {
            let id = row[id_i].as_i64().unwrap_or(-1);
            if skip.contains(&id) {
                continue;
            }
            let source = row[src_i].as_i64().unwrap_or(-1);
            let (rel, abs) = (decode_blob(&row[rel_i]), decode_blob(&row[abs_i]));
            let taken: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM archives WHERE id=?1) \
                     OR EXISTS(SELECT 1 FROM archives WHERE (source_folder_id=?2 AND relative_path=?3) OR absolute_path_cached=?4) \
                     OR NOT EXISTS(SELECT 1 FROM source_folders WHERE id=?2)",
                    rusqlite::params![id, source, rel, abs],
                    |r| r.get(0),
                )
                .map_err(|e| db_error("check undo collision", e))?;
            if taken {
                return Err(error(
                    "undo",
                    format!(
                        "record {id} cannot be put back (its place or source changed); nothing was restored"
                    ),
                ));
            }
            restored += 1;
        }
        for (table, rowid) in &receipt.copied {
            tx.execute(&format!("DELETE FROM {table} WHERE rowid=?1"), [rowid])
                .map_err(|e| db_error("remove a carried row", e))?;
        }
        for table in &receipt.tables {
            let owner = table.columns.iter().position(|c| {
                c == if table.table == "archives" {
                    "id"
                } else {
                    "archive_id"
                }
            });
            let marks = vec!["?"; table.columns.len()].join(",");
            let sql = format!(
                "INSERT INTO {} ({}) VALUES ({marks})",
                table.table,
                table.columns.join(",")
            );
            for row in &table.rows {
                if owner.is_some_and(|i| row[i].as_i64().is_some_and(|id| skip.contains(&id))) {
                    continue;
                }
                let values: Vec<rusqlite::types::Value> = row.iter().map(to_sql).collect();
                tx.execute(&sql, rusqlite::params_from_iter(values))
                    .map_err(|e| db_error("restore the old records", e))?;
            }
        }
        tx.commit()
            .map_err(|e| db_error("commit undo combine records", e))?;
        receipt.state = ReceiptState::Undone;
        let _ = write_receipt(receipt_path, &receipt);
        Ok(restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, scan_and_persist};

    fn meta_of(db: &Database, id: i64) -> Option<String> {
        db.connection
            .query_row(
                "SELECT CAST(values_json AS TEXT) FROM screenscraper_enrichments WHERE archive_id=?1",
                [id],
                |r| r.get::<_, String>(0),
            )
            .ok()
    }

    fn count(db: &Database, sql: &str) -> i64 {
        db.connection.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// A folder is renamed (old rows go missing, new rows appear), the old rows
    /// carry a favourite and metadata, one twin already has its own metadata.
    fn moved_library() -> (tempfile::TempDir, Database, Vec<CombinePair>, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        std::fs::create_dir_all(games.join("old")).unwrap();
        for n in 0..3 {
            std::fs::write(
                games.join("old").join(format!("g{n}.zip")),
                format!("game {n}"),
            )
            .unwrap();
        }
        let db_path = root.join("library.sqlite3");
        let mut db = Database::open_or_create(&db_path).unwrap();
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![games.clone()],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        scan_and_persist(&mut db, &config, "first").unwrap();
        std::fs::rename(games.join("old"), games.join("new")).unwrap();
        scan_and_persist(&mut db, &config, "second").unwrap();
        let ids = |missing: bool| -> Vec<(i64, String)> {
            let sql = format!(
                "SELECT id, file_name_cached FROM archives WHERE last_verified_missing_at IS {} NULL ORDER BY file_name_cached",
                if missing { "NOT" } else { "" }
            );
            let mut stmt = db.connection.prepare(&sql).unwrap();
            stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, Vec<u8>>(1)
                        .map(|b| String::from_utf8_lossy(&b).into_owned())?,
                ))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
        };
        let (old, new) = (ids(true), ids(false));
        assert_eq!((old.len(), new.len()), (3, 3));
        let pairs = old
            .iter()
            .zip(&new)
            .map(|(o, n)| {
                assert_eq!(o.1, n.1);
                CombinePair {
                    old: o.0,
                    twin: n.0,
                }
            })
            .collect();
        (dir, db, pairs, db_path)
    }

    #[test]
    fn combining_carries_the_old_records_data_to_the_twin_and_undo_restores_exactly() {
        let (_dir, mut db, pairs, _path) = moved_library();
        let c = &db.connection;
        c.execute(
            "INSERT OR IGNORE INTO game_collections (id,kind,name,name_key,created_at,updated_at) VALUES (1,'favourites','Favourites','favourites','t','t')",
            [],
        )
        .unwrap();
        for p in &pairs {
            c.execute(
                "INSERT INTO game_collection_items (collection_id,archive_id,archive_created_at,source_folder_id,relative_path,absolute_path,size_bytes,title,platform,added_at) \
                 SELECT 1,id,created_at,source_folder_id,relative_path,absolute_path_cached,size_bytes,'T',NULL,'t' FROM archives WHERE id=?1",
                [p.old],
            )
            .unwrap();
        }
        // Old records 0 and 1 have metadata; twin 1 has its own already.
        for (i, p) in pairs.iter().enumerate().take(2) {
            c.execute("INSERT INTO screenscraper_enrichments (archive_id,values_json,receipt_json,updated_at) VALUES (?1,'old','r','t')", [p.old]).unwrap();
            if i == 1 {
                c.execute("INSERT INTO screenscraper_enrichments (archive_id,values_json,receipt_json,updated_at) VALUES (?1,'twin own','r','t')", [p.twin]).unwrap();
            }
        }
        let before_archives = count(&db, "SELECT count(*) FROM archives");
        let backup = Path::new("backup-placeholder");
        let cancel = AtomicBool::new(false);
        let result = db
            .combine_records(&pairs, backup, &mut |_, _| {}, &cancel)
            .unwrap();
        assert_eq!(result.combined, 3);
        assert_eq!(
            count(&db, "SELECT count(*) FROM archives"),
            before_archives - 3
        );
        // The favourite moved to every twin; the old records are gone.
        for p in &pairs {
            assert_eq!(
                count(
                    &db,
                    &format!(
                        "SELECT count(*) FROM game_collection_items WHERE archive_id={} AND collection_id=1",
                        p.twin
                    )
                ),
                1
            );
        }
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM game_collection_items WHERE archive_id NOT IN (SELECT id FROM archives)"
            ),
            0
        );
        // Metadata: carried where the twin lacked it, never over the twin's own.

        assert_eq!(meta_of(&db, pairs[0].twin).as_deref(), Some("old"));
        assert_eq!(meta_of(&db, pairs[1].twin).as_deref(), Some("twin own"));
        assert_eq!(meta_of(&db, pairs[2].twin), None);

        // Undo puts the old records back and removes only the copies.
        assert_eq!(
            db.undo_combine_records(&result.receipt_path, &cancel)
                .unwrap(),
            3
        );
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before_archives);
        assert_eq!(count(&db, "SELECT count(*) FROM game_collection_items"), 3);
        for p in &pairs {
            assert_eq!(
                count(
                    &db,
                    &format!(
                        "SELECT count(*) FROM game_collection_items WHERE archive_id={}",
                        p.old
                    )
                ),
                1
            );
            assert_eq!(
                count(
                    &db,
                    &format!(
                        "SELECT count(*) FROM game_collection_items WHERE archive_id={}",
                        p.twin
                    )
                ),
                0
            );
        }
        assert_eq!(meta_of(&db, pairs[0].twin), None);
        assert_eq!(meta_of(&db, pairs[1].twin).as_deref(), Some("twin own"));
        assert_eq!(meta_of(&db, pairs[0].old).as_deref(), Some("old"));
        // A second undo is refused.
        assert!(
            db.undo_combine_records(&result.receipt_path, &cancel)
                .is_err()
        );
    }

    #[test]
    fn a_stored_checksum_that_differs_blocks_the_pair_and_changes_nothing() {
        let (_dir, mut db, pairs, _path) = moved_library();
        db.connection
            .execute(
                "UPDATE archives SET content_hash='sha256:aa' WHERE id=?1",
                [pairs[0].old],
            )
            .unwrap();
        db.connection
            .execute(
                "UPDATE archives SET content_hash='sha256:bb' WHERE id=?1",
                [pairs[0].twin],
            )
            .unwrap();
        let before = count(&db, "SELECT count(*) FROM archives");
        let cancel = AtomicBool::new(false);
        let err = db
            .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
            .unwrap_err();
        assert!(
            err.to_string().contains("different stored checksums"),
            "{err}"
        );
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
    }

    #[test]
    fn a_failure_after_earlier_chunks_returns_the_receipt_so_undo_stays_possible() {
        let (_dir, mut db, mut pairs, _path) = moved_library();
        let other = pairs[1].twin;
        pairs[2].twin = other; // the third pair no longer holds
        let before = count(&db, "SELECT count(*) FROM archives");
        let cancel = AtomicBool::new(false);
        let result = db
            .combine_records_in_chunks(&pairs, Path::new("b"), &mut |_, _| {}, &cancel, 1)
            .unwrap();
        assert_eq!(result.combined, 2);
        assert!(result.failed.as_deref().unwrap().contains("Stopped early"));
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before - 2);
        assert_eq!(
            db.undo_combine_records(&result.receipt_path, &cancel)
                .unwrap(),
            2
        );
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
    }

    #[test]
    fn undo_finds_the_copies_even_if_the_receipt_was_never_updated_after_the_commit() {
        let (_dir, mut db, pairs, _path) = moved_library();
        for (i, p) in pairs.iter().enumerate() {
            for (id, text) in [(p.old, "old"), (p.twin, "twin own")] {
                if id == p.old || i == 1 {
                    db.connection
                        .execute(
                            "INSERT INTO screenscraper_enrichments (archive_id,values_json,receipt_json,updated_at) VALUES (?1,?2,'r','t')",
                            rusqlite::params![id, text],
                        )
                        .unwrap();
                }
            }
        }
        let before = count(&db, "SELECT count(*) FROM archives");
        let cancel = AtomicBool::new(false);
        let result = db
            .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
            .unwrap();
        // As if the program stopped right after the commit: the receipt still
        // says "pending" and lists no copies.
        let mut receipt = read_receipt(&result.receipt_path).unwrap();
        receipt.copied.clear();
        receipt.pending = Some(PendingChunk {
            olds: pairs.iter().map(|p| p.old).collect(),
            twins: pairs.iter().map(|p| p.twin).collect(),
            twin_rows: vec![("screenscraper_enrichments".into(), pairs[1].twin)],
        });
        write_receipt(&result.receipt_path, &receipt).unwrap();
        assert_eq!(
            db.undo_combine_records(&result.receipt_path, &cancel)
                .unwrap(),
            3
        );
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
        assert_eq!(
            meta_of(&db, pairs[0].twin),
            None,
            "the carried copy is gone"
        );
        assert_eq!(meta_of(&db, pairs[1].twin).as_deref(), Some("twin own"));
        assert_eq!(meta_of(&db, pairs[0].old).as_deref(), Some("old"));
    }

    #[test]
    fn a_receipt_that_names_another_table_is_refused() {
        let (_dir, mut db, pairs, _path) = moved_library();
        let cancel = AtomicBool::new(false);
        let result = db
            .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
            .unwrap();
        let mut receipt = read_receipt(&result.receipt_path).unwrap();
        receipt.tables[0].table = "source_folders".into();
        write_receipt(&result.receipt_path, &receipt).unwrap();
        let before = count(&db, "SELECT count(*) FROM archives");
        let err = db
            .undo_combine_records(&result.receipt_path, &cancel)
            .unwrap_err();
        assert!(err.to_string().contains("must not touch"), "{err}");
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
    }

    #[test]
    fn a_pair_that_no_longer_holds_changes_nothing() {
        let (_dir, mut db, mut pairs, _path) = moved_library();
        // Pair the first old record with a twin of another name.
        let other = pairs[1].twin;
        pairs[0].twin = other;
        let before = count(&db, "SELECT count(*) FROM archives");
        let cancel = AtomicBool::new(false);
        let err = db
            .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
            .unwrap_err();
        assert!(err.to_string().contains("preview again"), "{err}");
        assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
    }
}
