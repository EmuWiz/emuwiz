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
//! When the person combines, the caller takes one verified database backup
//! first and it is named in the receipt. EmuWiz's own combining after a scan
//! takes none: the receipt alone puts back exactly what it changed, and it
//! names the clean-up it is part of instead.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::dat::rename_apply::applied_moves::RecordedFile;
use crate::library_cleanup::one_copy;
use crate::library_cleanup::relocation::Basis;
use crate::library_cleanup::romm_checksums::RommChecksums;

use super::folder_cleanup_reads::KNOWN_ON_ITS_OWN;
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
/// Of those, what EmuWiz found in the old file's contents. Carried only when
/// the move is proven: a game of the same name and size may be another dump,
/// and must not show as verified on the word of the old one (owner,
/// 2027-01-02). The rows stay in the receipt, so Undo restores them.
const ABOUT_THE_CONTENTS: [&str; 5] = [
    "library_dat_identities",
    "library_dat_identity_history",
    "verified_identity_facts",
    "dat_set_audit_results",
    "discovery_import_records",
];
/// The system of a game is carried for such a pair only where the person
/// chose it: one read from the old file's header or from a catalogue match
/// counts as verified ([`super::PlatformProvenanceClass`]).
const PERSONS_CHOICE: (&str, &str) = (
    "platform_assignments",
    " AND source='manual' AND is_current=1",
);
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
    /// Why the two are one game: what is checked again when combining.
    pub basis: Basis,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombineResult {
    pub combined: usize,
    /// Pairs left as they were: a record changed since they were shown.
    pub changed: usize,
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
    /// The full backup taken first, when one was (never by EmuWiz's own
    /// combining after a scan: the receipt alone is enough to undo it).
    #[serde(default)]
    backup_path: Option<PathBuf>,
    /// The folder clean-up this combine is part of, when it is.
    #[serde(default)]
    part_of: Option<String>,
    pairs: Vec<(i64, i64)>,
    /// What proved each move, by old record. For the person who reads it:
    /// Undo does not need it.
    #[serde(default)]
    proofs: Vec<(i64, String)>,
    tables: Vec<TableSnapshot>,
    /// `(table, rowid)` of every row copied to a twin.
    copied: Vec<(String, i64)>,
    /// The chunk being applied when the receipt was last written. If the
    /// program stopped between the commit and the next write, Undo uses this
    /// to find the copies without a list of them.
    #[serde(default)]
    pending: Option<PendingChunk>,
    /// Titles the person set on an old record, given to its twin. Written
    /// before the chunk is applied, so Undo finds them after any stop.
    #[serde(default)]
    titles: Vec<TitleCarry>,
}

/// A title the person set, carried from an old record to its twin: the
/// twin's title and search form before, and the ones carried.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TitleCarry {
    old: i64,
    twin: i64,
    before: (String, String),
    carried: (String, String),
}

/// The titles of `chunk` to carry: an old record whose title is one the
/// person set (and still in place) gives it to a twin that has a different
/// title it was not given by the person. A twin with a title of the
/// person's own keeps it; the old record's is kept in the receipt.
fn title_carries(
    connection: &rusqlite::Connection,
    chunk: &[CombinePair],
    set_by_the_person: &HashMap<i64, String>,
) -> Result<Vec<TitleCarry>> {
    let read = |id: i64| -> Result<Option<(String, String)>> {
        connection
            .query_row(
                "SELECT display_name, normalized_name FROM archives WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| db_error("read a title", e))
    };
    let mut carries = Vec::new();
    for pair in chunk {
        let Some(custom) = set_by_the_person.get(&pair.old) else {
            continue;
        };
        let (Some(old), Some(twin)) = (read(pair.old)?, read(pair.twin)?) else {
            continue;
        };
        if old.0 != *custom || old.0 == twin.0 {
            continue;
        }
        if set_by_the_person.get(&pair.twin) == Some(&twin.0) {
            continue;
        }
        // Of several files of one game, the first title the person set.
        if carries
            .iter()
            .any(|known: &TitleCarry| known.twin == pair.twin)
        {
            continue;
        }
        carries.push(TitleCarry {
            old: pair.old,
            twin: pair.twin,
            before: twin,
            carried: old,
        });
    }
    Ok(carries)
}

/// Sets a record's title while it is still `from`, with the scan cache, as
/// the person's own title change does. Returns how many records changed.
fn put_title(
    connection: &rusqlite::Connection,
    id: i64,
    from: &str,
    to: &(String, String),
) -> Result<usize> {
    let changed = connection
        .execute(
            "UPDATE archives SET display_name=?1, normalized_name=?2 WHERE id=?3 AND display_name=?4",
            rusqlite::params![to.0, to.1, id, from],
        )
        .map_err(|e| db_error("set a title", e))?;
    if changed == 1 {
        connection
            .execute(
                "UPDATE scan_fingerprints SET display_name=?1, normalized_name=?2 \
                 WHERE (source_folder_id, relative_path) = \
                     (SELECT source_folder_id, relative_path FROM archives WHERE id=?3) \
                 AND display_name=?4",
                rusqlite::params![to.0, to.1, id, from],
            )
            .map_err(|e| db_error("set a title", e))?;
    }
    Ok(changed)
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
/// the same file name and size. `Some`: why the pair no longer holds.
fn still_a_pair(
    tx: &Transaction<'_>,
    pair: CombinePair,
    moves: &crate::catalogue_supersession::RenameMoves<'_>,
    files: &HashMap<PathBuf, RecordedFile>,
    read: &RommChecksums,
) -> Result<Option<&'static str>> {
    if pair.basis == Basis::PartOfScummVmGame {
        let found = tx
            .query_row(
                &format!(
                    "SELECT o.absolute_path_cached, g.absolute_path_cached, {KNOWN_ON_ITS_OWN} \
                 FROM archives o JOIN archives g ON g.source_folder_id=o.source_folder_id \
                 JOIN source_folders s ON s.id=g.source_folder_id \
                 WHERE o.id=?1 AND g.id=?2 AND g.archive_kind='scummvm_directory' \
                 AND o.archive_kind NOT IN ('scummvm_directory','installed_game') \
                 AND g.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL"
                ),
                [pair.old, pair.twin],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| db_error("revalidate a file of a game", e))?;
        return Ok(match found {
            Some((_, _, true)) => Some("it is known as a game of its own now"),
            Some((file, game, false))
                if file
                    .strip_prefix(game.as_slice())
                    .is_some_and(|rest| rest.len() > 1 && rest[0] == b'/') =>
            {
                None
            }
            _ => Some("the game it is part of is not listed any more"),
        });
    }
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
        return Ok(Some("the two have different stored checksums"));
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
    let (Some(old), Some(twin)) = (row(pair.old)?, row(pair.twin)?) else {
        return Ok(Some("a record is gone"));
    };
    // No scan looks for the files of a folder taken out of the settings: the
    // look just before this one did.
    if old.0.is_none() && old.3 {
        return Ok(Some("an old record is no longer marked missing"));
    }
    if twin.0.is_some() {
        return Ok(Some("a twin is no longer present"));
    }
    if !twin.3 {
        return Ok(Some("a source was taken out of the library"));
    }
    let path = |id: i64| -> Result<PathBuf> {
        tx.query_row(
            "SELECT absolute_path_cached FROM archives WHERE id=?1",
            [id],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .map(|bytes| {
            PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&bytes))
        })
        .map_err(|e| db_error("read a record's path", e))
    };
    let modified = |id: i64| -> Result<Option<i64>> {
        tx.query_row(
            "SELECT modified_time_unix_seconds FROM archives WHERE id=?1",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| db_error("read a modification date", e))
    };
    if old.1 != twin.1 {
        return Ok(Some("a pair no longer has the same size"));
    }
    let same_date = || Ok::<bool, ArchiveFsError>(modified(pair.old)? == modified(pair.twin)?);
    // The history is about this record's file only when the size and date it
    // recorded are those of both records.
    let described = || -> Result<bool> {
        let size = old.1.and_then(|size| u64::try_from(size).ok());
        let date = modified(pair.old)?;
        Ok(same_date()?
            && files.get(&path(pair.old)?).is_some_and(|file| {
                crate::library_cleanup::describes_recorded_file(file, size, date)
            }))
    };
    match pair.basis {
        Basis::RenamedByEmuWiz => {
            if !moves.leads_to(&path(pair.old)?, &path(pair.twin)?) || !described()? {
                return Ok(Some("EmuWiz's rename history no longer records that move"));
            }
        }
        // Settled above.
        Basis::PartOfScummVmGame => {}
        Basis::SameRecordedFile => {
            if !described()? {
                return Ok(Some(
                    "EmuWiz's rename history no longer describes that file",
                ));
            }
        }
        Basis::SameContentsByRomm => {
            let size = old.1.and_then(|size| u64::try_from(size).ok());
            let audited = super::reconciliation::row_hashes_where(tx, "= ?1", &[pair.twin])?
                .remove(&pair.twin)
                .unwrap_or_default();
            let (was, now) = (path(pair.old)?, path(pair.twin)?);
            if !same_date()?
                || !size.is_some_and(|size| read.same_contents(&was, &now, size, &audited))
            {
                return Ok(Some("RomM's checksums no longer show the same contents"));
            }
        }
        // That the contents match, and that no other copy has them, is
        // looked at for the whole chunk (`still_one_copy`).
        Basis::SameChecksum | Basis::NameSizeSystem | Basis::NameSizeDate => {
            if old.2 != twin.2 {
                return Ok(Some("a pair no longer has the same name and size"));
            }
            if pair.basis == Basis::NameSizeDate && !same_date()? {
                return Ok(Some("a pair no longer has the same date"));
            }
        }
    }
    if old.4 == "installed_game" || twin.4 == "installed_game" {
        return Ok(Some("an installed game is never combined"));
    }
    Ok(None)
}

/// Which present records have the contents of the old records matched by
/// contents, as the library was at `version` ([`Database::data_version`]).
struct OneCopy {
    version: i64,
    holders: HashMap<i64, one_copy::Holders>,
}

/// Looks for a second copy again inside the transaction: the look before it
/// was made before the backup, and a scan may have added one since. The
/// library is read again only when somebody else has written to it. Returns
/// the old records of `chunk` that are not one game that moved any more.
fn still_one_copy(
    tx: &Transaction<'_>,
    pairs: &[CombinePair],
    chunk: &[CombinePair],
    read: &RommChecksums,
    known: &mut Option<OneCopy>,
) -> Result<HashSet<i64>> {
    let by_contents =
        |pair: &&CombinePair| matches!(pair.basis, Basis::SameChecksum | Basis::SameContentsByRomm);
    if !chunk.iter().any(|pair| by_contents(&pair)) {
        return Ok(HashSet::new());
    }
    let version = tx
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .map_err(|e| db_error("look whether the library changed", e))?;
    if known.as_ref().is_none_or(|known| known.version != version) {
        let mut hashes = super::reconciliation::row_hashes_where(tx, "", &[])?;
        let olds: HashSet<i64> = pairs.iter().filter(by_contents).map(|p| p.old).collect();
        let (mut old_hashes, mut present) = (Vec::new(), Vec::new());
        let mut stmt = tx
            .prepare(
                "SELECT a.id, a.absolute_path_cached, a.size_bytes, \
                 a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                 AND lower(s.source_role)='games' AND a.archive_kind <> 'installed_game' \
                 FROM archives a JOIN source_folders s ON s.id=a.source_folder_id",
            )
            .map_err(|e| db_error("look for a second copy", e))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            })
            .map_err(|e| db_error("look for a second copy", e))?;
        for row in rows {
            let (id, path, size, is_present) =
                row.map_err(|e| db_error("look for a second copy", e))?;
            let path = PathBuf::from(
                <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(path),
            );
            let size = size.and_then(|size| u64::try_from(size).ok());
            let stored = hashes.remove(&id).unwrap_or_default();
            if olds.contains(&id) {
                let was = size.and_then(|size| read.at_old_place(&path, size));
                old_hashes.push((id, size, one_copy::with_romm(stored, was)));
            } else if is_present {
                present.push((id, path, size, stored));
            }
        }
        let present = present
            .iter()
            .map(|(id, path, size, stored)| (*id, path.as_path(), *size, stored.clone()));
        let holders = one_copy::holders(&old_hashes, present, read);
        *known = Some(OneCopy { version, holders });
    }
    let holders = known.as_ref().map(|known| &known.holders);
    let only_the_twin = |pair: &CombinePair| {
        holders
            .and_then(|holders| holders.get(&pair.old))
            .is_some_and(|held| {
                held.same.len() == 1 && held.same.contains(&pair.twin) && !held.unread
            })
    };
    Ok(chunk
        .iter()
        .filter(|pair| by_contents(pair) && !only_the_twin(pair))
        .map(|pair| pair.old)
        .collect())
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
                "INSERT OR IGNORE INTO {table} ({}) SELECT {} FROM {table} WHERE archive_id=?2{}{}",
                names.join(","),
                values.join(","),
                if !pair.basis.is_proof() && table == PERSONS_CHOICE.0 {
                    PERSONS_CHOICE.1
                } else {
                    ""
                },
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
    /// Records whose current system was taken from the folder name alone.
    pub(crate) fn folder_guessed_platform_ids(&self) -> Result<HashSet<i64>> {
        self.id_set(
            "SELECT archive_id FROM platform_assignments \
             WHERE is_current=1 AND source='folder_alias'",
            [],
        )
    }

    /// Whether the two records hold information that disagrees, so that
    /// merging them would have to pick one: a different system chosen by the
    /// person, a different DAT identification, or imported facts on both.
    pub(crate) fn combine_conflicts(&self, pair: CombinePair) -> Result<bool> {
        let found = self.id_set(
            "SELECT 1 FROM platform_assignments o \
               LEFT JOIN platform_assignments t ON t.archive_id=?2 AND t.is_current=1 \
              WHERE o.archive_id=?1 AND o.is_current=1 AND o.source='manual' \
                AND o.platform IS NOT t.platform \
             UNION ALL SELECT 1 FROM library_dat_identities o \
               JOIN library_dat_identities t ON t.archive_id=?2 AND t.dat_source_id=o.dat_source_id \
              WHERE o.archive_id=?1 AND json_extract(CAST(o.facts_json AS TEXT),'$.canonical') \
                 IS NOT json_extract(CAST(t.facts_json AS TEXT),'$.canonical') \
             UNION ALL SELECT 1 FROM screenscraper_enrichments \
              WHERE archive_id=?1 AND EXISTS (SELECT 1 FROM screenscraper_enrichments WHERE archive_id=?2) \
             UNION ALL SELECT 1 FROM verified_identity_facts \
              WHERE archive_id=?1 AND EXISTS (SELECT 1 FROM verified_identity_facts WHERE archive_id=?2) \
             UNION ALL SELECT 1 FROM discovery_import_records \
              WHERE archive_id=?1 AND EXISTS (SELECT 1 FROM discovery_import_records WHERE archive_id=?2)",
            [pair.old, pair.twin],
        )?;
        Ok(!found.is_empty())
    }

    fn id_set<P: rusqlite::Params>(&self, sql: &str, params: P) -> Result<HashSet<i64>> {
        let mut stmt = self
            .connection
            .prepare(sql)
            .map_err(|e| db_error("check combine evidence", e))?;
        stmt.query_map(params, |r| r.get(0))
            .and_then(|rows| rows.collect())
            .map_err(|e| db_error("check combine evidence", e))
    }

    /// Combines `pairs` (old record, twin). `backup` is the verified backup
    /// the caller took first. Chunks of pairs are applied one transaction
    /// each; `cancel` is looked at between chunks. Every pair is proven again
    /// inside the transaction that changes it: one that no longer holds is
    /// left as it is and counted, and the others go on.
    pub fn combine_records(
        &mut self,
        pairs: &[CombinePair],
        backup: &Path,
        progress: &mut dyn FnMut(usize, usize),
        cancel: &AtomicBool,
    ) -> Result<CombineResult> {
        self.combine_records_in_chunks(pairs, Some(backup), None, progress, cancel, CHUNK)
    }

    /// [`Self::combine_records`] without a full backup, for EmuWiz's own
    /// combining of proven moves after a scan: the receipt holds every row
    /// it removes and every copy it makes, so Undo puts back exactly what it
    /// changed. `part_of` names the clean-up it belongs to.
    pub fn combine_records_part_of(
        &mut self,
        pairs: &[CombinePair],
        part_of: &str,
        progress: &mut dyn FnMut(usize, usize),
        cancel: &AtomicBool,
    ) -> Result<CombineResult> {
        self.combine_records_in_chunks(pairs, None, Some(part_of), progress, cancel, CHUNK)
    }

    fn combine_records_in_chunks(
        &mut self,
        pairs: &[CombinePair],
        backup: Option<&Path>,
        part_of: Option<&str>,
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
            backup_path: backup.map(Path::to_path_buf),
            part_of: part_of.map(str::to_string),
            pairs: Vec::new(),
            proofs: Vec::new(),
            tables: Vec::new(),
            copied: Vec::new(),
            pending: None,
            titles: Vec::new(),
        };
        let set_by_the_person = super::library_titles::titles_set_by_the_person(&self.path);
        let renames = crate::catalogue_supersession::rename_history(&self.path);
        let moves = crate::catalogue_supersession::RenameMoves::new(&renames);
        let files = crate::catalogue_supersession::recorded_files(&self.path);
        let by_contents = pairs
            .iter()
            .any(|pair| matches!(pair.basis, Basis::SameChecksum | Basis::SameContentsByRomm));
        let read = RommChecksums::load(&self.path, None, |_| by_contents);
        let mut one_copy = None;
        let (mut combined, mut changed, mut carried, mut cancelled) = (0, 0, 0, false);
        for chunk in pairs.chunks(chunk_size) {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            let kept = receipt.clone();
            let outcome = (|| -> Result<(Vec<(String, i64)>, usize)> {
                let tx = self
                    .connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(|e| db_error("begin combine records", e))?;
                let copied_since = still_one_copy(&tx, pairs, chunk, &read, &mut one_copy)?;
                let mut holds = Vec::with_capacity(chunk.len());
                for pair in chunk {
                    let why = if copied_since.contains(&pair.old) {
                        Some("the game has another copy now, so it did not simply move")
                    } else {
                        still_a_pair(&tx, *pair, &moves, &files, &read)?
                    };
                    match why {
                        Some(why) => log::info!("combine: record {} is left: {why}", pair.old),
                        None => holds.push(*pair),
                    }
                }
                let chunk = holds.as_slice();
                if chunk.is_empty() {
                    return Ok((Vec::new(), 0));
                }
                // The old rows go to the receipt before they are touched.
                let ids = chunk
                    .iter()
                    .map(|p| p.old.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                let mut snapshot = vec![dump(&tx, "archives", "id", &ids)?];
                for table in child_tables() {
                    snapshot.push(dump(&tx, table, "archive_id", &ids)?);
                }
                for table in snapshot {
                    match receipt.tables.iter_mut().find(|t| t.table == table.table) {
                        Some(existing) => existing.rows.extend(table.rows),
                        None => receipt.tables.push(table),
                    }
                }
                receipt.pairs.extend(chunk.iter().map(|p| (p.old, p.twin)));
                let proof = |p: &CombinePair| (p.old, p.basis.label().to_string());
                receipt.proofs.extend(chunk.iter().map(proof));
                let titles = title_carries(&tx, chunk, &set_by_the_person)?;
                receipt.titles.extend(titles.iter().cloned());
                receipt.pending = Some(PendingChunk {
                    olds: chunk.iter().map(|p| p.old).collect(),
                    twins: chunk.iter().map(|p| p.twin).collect(),
                    twin_rows: twin_rows_before(&tx, chunk)?,
                });
                write_receipt(&receipt_path, &receipt)?;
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
                    for table in COPIED_WHEN_TWIN_LACKS {
                        if !pair.basis.is_proof() && ABOUT_THE_CONTENTS.contains(&table) {
                            continue;
                        }
                        for rowid in copy_rows(&tx, table, *pair, false, &mut has)? {
                            copied.push((table.to_string(), rowid));
                        }
                    }
                    for rowid in copy_rows(&tx, UNION, *pair, true, &mut has)? {
                        copied.push((UNION.to_string(), rowid));
                    }
                    for title in titles.iter().filter(|title| title.old == pair.old) {
                        if put_title(&tx, title.twin, &title.before.0, &title.carried)? != 1 {
                            return Err(error(
                                "combine",
                                "the library changed: a title changed since the preview; preview again",
                            ));
                        }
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
                Ok((copied, chunk.len()))
            })();
            match outcome {
                Ok((copied, held)) => {
                    carried += copied.len();
                    combined += held;
                    changed += chunk.len() - held;
                    if held == 0 {
                        receipt = kept;
                        progress(combined, pairs.len());
                        continue;
                    }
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
                        changed,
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
            changed,
            carried,
            cancelled,
            failed: None,
            receipt_path,
        })
    }

    /// When each record was made: with its id, what tells a record from a
    /// later one.
    pub(crate) fn record_creation_times(&self) -> Result<HashMap<i64, String>> {
        self.connection
            .prepare("SELECT id, created_at FROM archives")
            .and_then(|mut statement| {
                statement
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect()
            })
            .map_err(|e| db_error("read when the records were made", e))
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
        // A carried title goes back only while it is still the one carried:
        // a title changed since stays as it is.
        for title in &receipt.titles {
            if !skip.contains(&title.old) {
                put_title(&tx, title.twin, &title.carried.0, &title.before)?;
            }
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

/// One Combine Records run kept beside the library database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombineRun {
    pub receipt: PathBuf,
    /// The full backup taken first, when one was.
    pub backup: Option<PathBuf>,
    /// The folder clean-up it is part of, when it is.
    pub part_of: Option<String>,
    pub created_at: String,
    pub records: usize,
    pub undone: bool,
}

/// Every Combine Records run for the library at `database`, newest first, so
/// Undo is still offered after a restart. Unreadable receipts are left out.
pub fn combine_runs(database: &Path) -> Vec<CombineRun> {
    let (Some(folder), Some(name)) = (database.parent(), database.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}.combine-records-", name.to_string_lossy());
    let mut runs: Vec<CombineRun> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(&prefix) && name.ends_with(".json")
        })
        .filter_map(|entry| {
            let receipt = read_receipt(&entry.path()).ok()?;
            (receipt.database_path == database).then(|| CombineRun {
                receipt: entry.path(),
                records: receipt.pairs.len(),
                undone: receipt.state == ReceiptState::Undone,
                backup: receipt.backup_path,
                part_of: receipt.part_of,
                created_at: receipt.created_at,
            })
        })
        .collect();
    runs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    runs
}

/// Files of ScummVM games that the person put back as entries of their own:
/// they are not joined with their game again.
pub(crate) fn parts_put_back(database: &Path) -> HashSet<i64> {
    let (Some(folder), Some(name)) = (database.parent(), database.file_name()) else {
        return HashSet::new();
    };
    let prefix = format!("{}.combine-records-", name.to_string_lossy());
    let part = Basis::PartOfScummVmGame.label();
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&prefix) && name.ends_with(".json")
        })
        .filter_map(|entry| read_receipt(&entry.path()).ok())
        .filter(|receipt| {
            receipt.database_path == database && receipt.state == ReceiptState::Undone
        })
        .flat_map(|receipt| receipt.proofs)
        .filter(|(_, proof)| proof == part)
        .map(|(old, _)| old)
        .collect()
}

/// Old record to the one it was combined into, over every combine that still
/// stands. Receipts can be large, so they are read again only when one was
/// added or changed.
pub(crate) fn combined_into(database: &Path) -> Arc<HashMap<i64, i64>> {
    type Seen = Vec<(PathBuf, Option<std::time::SystemTime>, u64)>;
    type Known = HashMap<PathBuf, (Seen, Arc<HashMap<i64, i64>>)>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

    let (Some(folder), Some(name)) = (database.parent(), database.file_name()) else {
        return Arc::default();
    };
    let prefix = format!("{}.combine-records-", name.to_string_lossy());
    let mut seen: Seen = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(&prefix) && name.ends_with(".json")
        })
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            Some((entry.path(), metadata.modified().ok(), metadata.len()))
        })
        .collect();
    seen.sort();
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let known = known.get_or_insert_default();
    if let Some((then, pairs)) = known.get(database)
        && *then == seen
    {
        return pairs.clone();
    }
    let mut receipts: Vec<CombineReceipt> = seen
        .iter()
        .filter_map(|(path, ..)| read_receipt(path).ok())
        .filter(|receipt| {
            receipt.database_path == database && receipt.state != ReceiptState::Undone
        })
        .collect();
    receipts.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    let pairs: Arc<HashMap<i64, i64>> = Arc::new(
        receipts
            .into_iter()
            .flat_map(|receipt| {
                // A file of a ScummVM game was never that game: what is known
                // about playing the one says nothing about the other.
                let part = Basis::PartOfScummVmGame.label();
                let parts: HashSet<i64> = receipt
                    .proofs
                    .iter()
                    .filter(|(_, proof)| proof == part)
                    .map(|(old, _)| *old)
                    .collect();
                receipt
                    .pairs
                    .into_iter()
                    .filter(move |(old, _)| !parts.contains(old))
            })
            .collect(),
    );
    known.insert(database.to_path_buf(), (seen, pairs.clone()));
    pairs
}

#[cfg(test)]
#[path = "combine_records_tests.rs"]
pub(crate) mod tests;
