//! What a person gave a copy that goes to quarantine passes to the identical
//! copy that stays: its favourite and collection memberships, its accepted
//! game details, and the play history shown for it. Putting the copy back
//! returns each to exactly where it was.
//!
//! One record per quarantine receipt, beside the journals
//! (`<receipt>.handover`), written before the first file moves. It holds
//! every library row taken from the quarantined copy's record, whole, and
//! says which rows were made for the staying copy. [`settle`] then makes the
//! library agree with the receipt: run again after a stop, it goes on from
//! what the record and the receipt say. Play history itself is never
//! rewritten: [`stands_for`] says which record a quarantined one is shown as.
//!
//! A receipt of an older EmuWiz has no such record. [`earlier`] lists its
//! copies, and [`pass_on`] hands over those a person chooses, each to a copy
//! proven identical at that moment; [`take_back`] undoes it while the file
//! stays in quarantine.
//!
//! Only the library is changed here, never a game file, save or cheat. The
//! two files hold the same bytes, proven just before the move.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};

use super::quarantine::kept_copy_of;
use crate::Database;
use crate::dat::rename_apply::model::{EntryState, RenameTransaction, TransactionEntry};
use crate::database::collections::{
    HandedMembership, hand_over_memberships, return_memberships, still_with_the_old_record,
};

const ENDING: &str = "handover";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Record {
    /// Settled for the receipt as it is now; `false` from before the first
    /// file moves until the library was brought in line.
    settled: bool,
    database: PathBuf,
    copies: Vec<Copy>,
    /// For a receipt of an older EmuWiz: the copies a person chose to hand
    /// over (where each was, and the copy it goes to). Only these then are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    earlier: Option<Vec<(PathBuf, PathBuf)>>,
}

impl Record {
    /// The copy the belongings of this entry go to.
    fn heir_of(&self, entry: &TransactionEntry) -> Option<PathBuf> {
        match &self.earlier {
            None => kept_copy_of(entry),
            Some(chosen) => chosen
                .iter()
                .find(|(was_at, _)| *was_at == entry.source_path)
                .map(|(_, kept)| kept.clone()),
        }
    }
}

/// One copy in quarantine whose belongings are with the copy that stays.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Copy {
    /// Where the file was before, which names it in the receipt.
    was_at: PathBuf,
    /// Library records: of the quarantined copy, and of the one that stays.
    from: i64,
    to: i64,
    /// The library change was completed. `false`: written down just before
    /// it, so it is looked at again whether it happened.
    done: bool,
    memberships: Vec<HandedMembership>,
    /// Accepted game details copied to the staying record, which had none.
    #[serde(default)]
    details: Option<Details>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Details {
    values: Vec<u8>,
    receipt: Vec<u8>,
    updated_at: String,
}

fn record_path(journal_dir: &Path, receipt: &str) -> Option<PathBuf> {
    crate::dat::rename_apply::journal::journal_path(journal_dir, receipt)
        .map(|path| path.with_extension(ENDING))
}

fn load(path: &Path) -> Result<Option<Record>, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn save(path: &Path, record: &Record) -> Result<(), String> {
    let text = serde_json::to_string(record).map_err(|error| error.to_string())?;
    crate::atomic_write_text(path, &text).map_err(|error| error.to_string())
}

/// Every handover record in `journal_dir`.
fn records(journal_dir: &Path) -> Vec<(PathBuf, Record)> {
    let mut all: Vec<(PathBuf, Record)> = std::fs::read_dir(journal_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ending| ending == ENDING))
        .filter_map(|path| Some((path.clone(), load(&path).ok()??)))
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// Notes, before the first file of `transaction` moves, that its copies'
/// belongings are to be handed over. Without this note [`settle`] does
/// nothing, so a receipt of an older EmuWiz is left as it is.
pub fn note_before_moving(
    database: &Path,
    journal_dir: &Path,
    transaction: &RenameTransaction,
) -> Result<(), String> {
    let path = record_path(journal_dir, &transaction.transaction_id)
        .ok_or("the receipt has no usable name")?;
    std::fs::create_dir_all(journal_dir).map_err(|error| error.to_string())?;
    save(
        &path,
        &Record {
            settled: false,
            database: database.to_path_buf(),
            copies: Vec::new(),
            earlier: None,
        },
    )
}

/// One at a time: the catch-up at start runs beside a move or an Undo, and
/// the later of two would find the rows gone and write that down.
fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static SETTLING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SETTLING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Brings the library in line with the receipt as it is now: copies in
/// quarantine have handed theirs over, copies put back have them again.
/// Returns how many copies changed hands.
pub fn settle(journal_dir: &Path, transaction: &RenameTransaction) -> Result<usize, String> {
    let _one = one_at_a_time();
    bring_in_line(journal_dir, transaction)
}

/// [`settle`], for a caller that holds [`one_at_a_time`].
fn bring_in_line(journal_dir: &Path, transaction: &RenameTransaction) -> Result<usize, String> {
    let Some(path) = record_path(journal_dir, &transaction.transaction_id) else {
        return Ok(0);
    };
    let Some(mut record) = load(&path)? else {
        return Ok(0);
    };
    let words = |error: crate::ArchiveFsError| error.to_string();
    // Never made here: without its library there is nothing to hand over.
    if !record.database.is_file() {
        return Err("the library is not there".into());
    }
    let mut database = Database::open_or_create(&record.database).map_err(words)?;
    // Copies other receipts moved: read once, no other receipt is settled
    // meanwhile.
    let elsewhere: Vec<Copy> = records(journal_dir)
        .into_iter()
        .filter(|(other, _)| *other != path)
        .flat_map(|(_, other)| other.copies)
        .collect();
    let mut changed = 0;
    let mut undecided = false;
    for copy in &mut record.copies {
        if copy.done {
            continue;
        }
        let tx = database.writing().map_err(words)?;
        let details_arrived = match &copy.details {
            Some(details) => {
                read_details(&tx, copy.to)
                    .map_err(|error| error.to_string())?
                    .as_ref()
                    == Some(details)
            }
            None => true,
        };
        copy.done =
            details_arrived && !still_with_the_old_record(&tx, &copy.memberships).map_err(words)?;
        undecided = true;
    }
    if undecided {
        // Those that did not happen are done from the start below.
        record.copies.retain(|copy| copy.done);
        save(&path, &record)?;
    }
    for entry in &transaction.entries {
        let known = record
            .copies
            .iter()
            .position(|copy| copy.was_at == entry.source_path);
        let heir = record.heir_of(entry);
        // A person took back what they had chosen to hand over.
        let taken_back = record.earlier.is_some() && heir.is_none();
        match (entry.state, known) {
            (EntryState::Applied | EntryState::RollbackFailed, None) => {
                let Some(kept) = heir else {
                    continue;
                };
                let find = |path: &Path| database.find_archive_id_by_absolute_path(path);
                let (Some(from), Some(to)) = (
                    find(&entry.source_path).map_err(words)?,
                    find(&kept).map_err(words)?,
                ) else {
                    continue;
                };
                if from == to {
                    continue;
                }
                // Read, written down, then changed: after a stop in between,
                // the same rows are found and written down again.
                let standing: Vec<HandedMembership> = elsewhere
                    .iter()
                    .chain(&record.copies)
                    .flat_map(|copy| copy.memberships.iter().cloned())
                    .collect();
                let tx = database.writing().map_err(words)?;
                let memberships = hand_over_memberships(&tx, from, to, &standing).map_err(words)?;
                let details = copy_details(&tx, from, to).map_err(|error| error.to_string())?;
                record.copies.push(Copy {
                    was_at: entry.source_path.clone(),
                    from,
                    to,
                    done: false,
                    memberships,
                    details,
                });
                record.settled = false;
                save(&path, &record)?;
                tx.commit().map_err(|error| error.to_string())?;
                if let Some(copy) = record.copies.last_mut() {
                    copy.done = true;
                }
                save(&path, &record)?;
                changed += 1;
            }
            (state, Some(at)) if state == EntryState::RolledBack || taken_back => {
                let copy = record.copies[at].clone();
                // Another copy still in quarantine that had the same
                // membership keeps the staying copy in that collection.
                let others: Vec<&Copy> = elsewhere
                    .iter()
                    .chain(
                        record
                            .copies
                            .iter()
                            .enumerate()
                            .filter(|(index, _)| *index != at)
                            .map(|(_, other)| other),
                    )
                    .filter(|other| other.to == copy.to)
                    .collect();
                let still_wanted = |collection: i64| {
                    others
                        .iter()
                        .flat_map(|other| &other.memberships)
                        .any(|one| one.collection_id == collection)
                };
                let tx = database.writing().map_err(words)?;
                return_memberships(&tx, &copy.memberships, &still_wanted).map_err(words)?;
                if let Some(details) = &copy.details
                    && others.iter().all(|other| other.details.is_none())
                {
                    // Only while they are still exactly those handed over.
                    tx.execute(
                        "DELETE FROM screenscraper_enrichments WHERE archive_id=?1 \
                         AND values_json=?2 AND receipt_json=?3",
                        rusqlite::params![copy.to, details.values, details.receipt],
                    )
                    .map_err(|error| error.to_string())?;
                }
                tx.commit().map_err(|error| error.to_string())?;
                record.copies.remove(at);
                record.settled = false;
                save(&path, &record)?;
                changed += 1;
            }
            _ => (),
        }
    }
    if !record.settled {
        record.settled = true;
        save(&path, &record)?;
    }
    Ok(changed)
}

fn read_details(tx: &rusqlite::Transaction<'_>, id: i64) -> rusqlite::Result<Option<Details>> {
    tx.query_row(
        "SELECT values_json, receipt_json, updated_at FROM screenscraper_enrichments \
         WHERE archive_id=?1",
        [id],
        |row| {
            Ok(Details {
                values: row.get(0)?,
                receipt: row.get(1)?,
                updated_at: row.get(2)?,
            })
        },
    )
    .optional()
}

/// Gives the staying record the accepted details of the other, when it has
/// none of its own. They stay with the quarantined record as well.
fn copy_details(
    tx: &rusqlite::Transaction<'_>,
    from: i64,
    to: i64,
) -> rusqlite::Result<Option<Details>> {
    let (Some(details), None) = (read_details(tx, from)?, read_details(tx, to)?) else {
        return Ok(None);
    };
    tx.execute(
        "INSERT INTO screenscraper_enrichments (archive_id, values_json, receipt_json, updated_at) \
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![to, details.values, details.receipt, details.updated_at],
    )?;
    Ok(Some(details))
}

/// Receipts whose handover is not finished either way, as the receipts say:
/// EmuWiz stopped in between, or the library could not be changed then. The
/// record alone cannot tell after an Undo, which moves the files first.
#[must_use]
pub fn unsettled(journal_dir: &Path) -> Vec<String> {
    unfinished(journal_dir)
        .into_iter()
        .map(|transaction| transaction.transaction_id)
        .collect()
}

fn unfinished(journal_dir: &Path) -> Vec<RenameTransaction> {
    use crate::dat::rename_apply::journal::{is_transaction_live, journal_path, read_journal};
    records(journal_dir)
        .into_iter()
        .filter(|(_, record)| !record.settled || !record.copies.is_empty())
        .filter_map(|(path, record)| {
            let receipt = path.file_stem()?.to_str()?;
            if is_transaction_live(journal_dir, receipt) {
                return None;
            }
            let transaction = read_journal(&journal_path(journal_dir, receipt)?).ok()?;
            let is_back = |copy: &Copy| {
                transaction.entries.iter().any(|entry| {
                    entry.source_path == copy.was_at && entry.state == EntryState::RolledBack
                })
            };
            (!record.settled || record.copies.iter().any(is_back)).then_some(transaction)
        })
        .collect()
}

/// Finishes every handover that was cut short, from the receipts as they are.
/// Returns how many copies changed hands.
pub fn catch_up(journal_dir: &Path) -> usize {
    let mut changed = 0;
    for transaction in unfinished(journal_dir) {
        match settle(journal_dir, &transaction) {
            Ok(copies) => changed += copies,
            Err(why) => log::warn!(
                "quarantine handover of {} is not finished: {why}",
                transaction.transaction_id
            ),
        }
    }
    changed
}

/// Library record of each copy in quarantine, to the record it is shown as
/// while it is there.
#[must_use]
pub fn stands_for(journal_dir: &Path, database: &Path) -> HashMap<i64, i64> {
    records(journal_dir)
        .into_iter()
        .filter(|(_, record)| record.database == database)
        .flat_map(|(_, record)| record.copies)
        .map(|copy| (copy.from, copy.to))
        .collect()
}

/// The record `id` is shown as now, along `map`.
#[must_use]
pub fn shown_as(map: &HashMap<i64, i64>, mut id: i64) -> i64 {
    for _ in 0..map.len() {
        match map.get(&id) {
            Some(next) => id = *next,
            None => break,
        }
    }
    id
}

mod earlier;
pub use earlier::{Choice, Earlier, Passed, earlier, pass_on, take_back};

#[cfg(test)]
#[path = "quarantine_handover_tests.rs"]
mod tests;
