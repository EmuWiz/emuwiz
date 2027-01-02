//! Copies an older EmuWiz moved to quarantine, whose belongings stayed with
//! them: what each still has, which identical copies are in the library, and
//! handing over what a person chooses. The handover itself is [`super::settle`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{Record, bring_in_line, load, one_at_a_time, record_path, save};
use crate::Database;
use crate::dat::rename_apply::journal::{is_transaction_live, journal_path, read_journal};
use crate::dat::rename_apply::model::{EntryState, RenameTransaction, TransactionEntry};
use crate::database::quarantined_copies::SizedFile;
use crate::repair::quarantine::{QUARANTINE_DIRECTORY_NAME, kept_copy_of};
use crate::repair::quarantine_removal::{removed_for_good, still_a_spare};
use crate::safe_read::TrustedRoots;

/// One copy an older EmuWiz moved to quarantine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earlier {
    pub receipt: String,
    /// Where the file was before, which names it in the receipt.
    pub was_at: PathBuf,
    /// Its library record, if there still is one.
    pub record: Option<i64>,
    /// Favourites and collections it is in, by name.
    pub collections: Vec<String>,
    /// It has accepted game details.
    pub details: bool,
    /// Copies the library knows to have the same contents. Only the proof in
    /// [`pass_on`] decides that they do.
    pub kept: Vec<PathBuf>,
    /// The copy it was already handed over to.
    pub passed_to: Option<PathBuf>,
}

/// One copy whose belongings a person wants shown with `kept`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub receipt: String,
    pub was_at: PathBuf,
    pub kept: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Passed {
    pub done: usize,
    /// What was left as it is, and why.
    pub refused: Vec<(PathBuf, String)>,
    pub stopped: bool,
}

fn words(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn is_aside(entry: &TransactionEntry) -> bool {
    entry.state == EntryState::Applied
        && removed_for_good(entry).is_none()
        && in_quarantine(&entry.destination_path)
}

fn in_quarantine(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str() == QUARANTINE_DIRECTORY_NAME)
}

/// The record of a receipt: `Err` when the receipt is one this EmuWiz made,
/// which hands over by itself.
fn earlier_record(path: &Path) -> Result<Option<Record>, String> {
    match load(path)? {
        Some(record) if record.earlier.is_none() => {
            Err("its favourites and history are passed on already".into())
        }
        record => Ok(record),
    }
}

/// The copies in quarantine from before belongings were handed over. Reads
/// the library and the receipts, no game file, and changes nothing.
pub fn earlier(
    journal_dir: &Path,
    library: &Path,
    receipts: &[RenameTransaction],
) -> Result<Vec<Earlier>, String> {
    let mut found: Vec<(&TransactionEntry, Earlier)> = Vec::new();
    for receipt in receipts {
        let Some(path) = record_path(journal_dir, &receipt.transaction_id) else {
            continue;
        };
        let Ok(record) = earlier_record(&path) else {
            continue;
        };
        for entry in receipt.entries.iter().filter(|entry| is_aside(entry)) {
            let passed_to = record.as_ref().and_then(|record| record.heir_of(entry));
            let one = Earlier {
                receipt: receipt.transaction_id.clone(),
                was_at: entry.source_path.clone(),
                record: None,
                collections: Vec::new(),
                details: false,
                kept: Vec::new(),
                passed_to,
            };
            found.push((entry, one));
        }
    }
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let database = Database::open_read_only(library).map_err(words)?;
    let gone: HashSet<&Path> = receipts
        .iter()
        .flat_map(|receipt| &receipt.entries)
        .filter(|entry| is_aside(entry))
        .map(|entry| entry.source_path.as_path())
        .collect();
    let sizes: HashSet<u64> = found
        .iter()
        .map(|(entry, _)| entry.identity.size_bytes)
        .collect();
    let present: Vec<SizedFile> = database
        .present_files_of_sizes(&sizes)
        .map_err(words)?
        .into_iter()
        .filter(|one| !gone.contains(one.path.as_path()) && !in_quarantine(&one.path))
        .collect();
    for (entry, one) in &mut found {
        // Two records of one path are left alone.
        one.record = database
            .find_archive_id_by_absolute_path(&entry.source_path)
            .unwrap_or_default();
        if let Some(id) = one.record {
            (one.collections, one.details) = database.belongings_of(id).map_err(words)?;
        }
        if one.passed_to.is_none() {
            one.kept = copies_of(&database, entry, one.record, &present).map_err(words)?;
        }
    }
    Ok(found.into_iter().map(|(_, one)| one).collect())
}

/// The copy the receipt names as kept, if it is still there; else every copy
/// whose saved checksum is that of the quarantined file.
fn copies_of(
    database: &Database,
    entry: &TransactionEntry,
    record: Option<i64>,
    present: &[SizedFile],
) -> crate::Result<Vec<PathBuf>> {
    let size = entry.identity.size_bytes;
    let named = kept_copy_of(entry);
    if let Some(named) = named
        && present.iter().any(|one| one.path == named)
    {
        return Ok(vec![named]);
    }
    let sha256 = entry.identity.freshness.as_ref().map(|freshness| {
        freshness
            .sha256
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    });
    let sha1 = match record {
        Some(id) => database.checked_sha1_of(id, size)?,
        None => None,
    };
    let mut same = BTreeSet::new();
    for one in present.iter().filter(|one| one.size == size) {
        let by_sha256 = one
            .sha256
            .as_ref()
            .zip(sha256.as_ref())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
        let by_sha1 = || -> crate::Result<bool> {
            let Some(sha1) = &sha1 else {
                return Ok(false);
            };
            Ok(database
                .checked_sha1_of(one.id, size)?
                .is_some_and(|other| other.eq_ignore_ascii_case(sha1)))
        };
        if by_sha256 || by_sha1()? {
            same.insert(one.path.clone());
        }
    }
    Ok(same.into_iter().collect())
}

fn receipt_now(journal_dir: &Path, receipt: &str) -> Result<RenameTransaction, String> {
    if is_transaction_live(journal_dir, receipt) {
        return Err("its files are being moved just now".into());
    }
    let path = journal_path(journal_dir, receipt).ok_or("the receipt has no usable name")?;
    read_journal(&path).map_err(words)
}

/// Hands over what the chosen copies have, each after both files were read
/// and have the same contents. No game file, save or cheat is changed.
/// `looked_at` hears how many are behind it.
pub fn pass_on(
    journal_dir: &Path,
    library: &Path,
    choices: &[Choice],
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    looked_at: &mut dyn FnMut(usize),
) -> Passed {
    let mut all = Passed::default();
    for (index, choice) in choices.iter().enumerate() {
        looked_at(index);
        if cancel.load(Ordering::Relaxed) {
            all.stopped = true;
            break;
        }
        match pass_one_on(journal_dir, library, choice, trusted, cancel) {
            Ok(()) => all.done += 1,
            Err(_) if cancel.load(Ordering::Relaxed) => {
                all.stopped = true;
                break;
            }
            Err(why) => all.refused.push((choice.was_at.clone(), why)),
        }
    }
    all
}

fn pass_one_on(
    journal_dir: &Path,
    library: &Path,
    choice: &Choice,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let receipt = receipt_now(journal_dir, &choice.receipt)?;
    let entry = receipt
        .entries
        .iter()
        .find(|entry| entry.source_path == choice.was_at && is_aside(entry))
        .ok_or("it is not in quarantine any more")?;
    let root = PathBuf::from(&receipt.source_scan_root);
    still_a_spare(entry, &choice.kept, &root, trusted, cancel)?;
    let path = record_path(journal_dir, &choice.receipt).ok_or("the receipt has no usable name")?;
    let _one = one_at_a_time();
    // As it is now: the proof may have taken a while.
    let receipt = receipt_now(journal_dir, &choice.receipt)?;
    let mut record = earlier_record(&path)?.unwrap_or_else(|| Record {
        database: library.to_path_buf(),
        earlier: Some(Vec::new()),
        ..Record::default()
    });
    if record.copies.is_empty() {
        record.database = library.to_path_buf();
    }
    let chosen = record.earlier.get_or_insert_default();
    if chosen.iter().any(|(was_at, _)| *was_at == choice.was_at) {
        return Err("its favourites and history are passed on already".into());
    }
    chosen.push((choice.was_at.clone(), choice.kept.clone()));
    record.settled = false;
    save(&path, &record)?;
    let outcome = bring_in_line(journal_dir, &receipt);
    let Some(mut record) = load(&path)? else {
        return Err("its record is gone".into());
    };
    // Of this copy: another one of the receipt may have been finished too.
    match record.copies.iter().find(|one| one.was_at == choice.was_at) {
        Some(copy) if copy.done => return Ok(()),
        // Begun and not known to be complete: the next start settles it.
        Some(_) => {
            return Err(format!(
                "{}. EmuWiz finishes it the next time it starts",
                outcome.err().unwrap_or_else(|| "it was cut short".into())
            ));
        }
        None => {}
    }
    // Nothing of it was handed over, so the choice does not stand either.
    if let Some(chosen) = &mut record.earlier {
        chosen.retain(|(was_at, _)| *was_at != choice.was_at);
    }
    save(&path, &record)?;
    outcome?;
    Err("the library has no record of one of the two copies any more".into())
}

/// Undo of [`pass_on`] for the copies named (receipt, and where each was):
/// everything is with them again, and they stay in quarantine.
pub fn take_back(journal_dir: &Path, copies: &[(String, PathBuf)]) -> Passed {
    let mut receipts: BTreeMap<&str, Vec<&Path>> = BTreeMap::new();
    for (receipt, was_at) in copies {
        receipts.entry(receipt).or_default().push(was_at);
    }
    let mut all = Passed::default();
    for (receipt, copies) in receipts {
        let back = || -> Result<usize, String> {
            let path = record_path(journal_dir, receipt).ok_or("the receipt has no usable name")?;
            let _one = one_at_a_time();
            let transaction = receipt_now(journal_dir, receipt)?;
            let Some(mut record) = earlier_record(&path)? else {
                return Ok(0);
            };
            if let Some(chosen) = &mut record.earlier {
                chosen.retain(|(was_at, _)| !copies.contains(&was_at.as_path()));
            }
            record.settled = false;
            save(&path, &record)?;
            bring_in_line(journal_dir, &transaction)
        };
        match back() {
            Ok(done) => all.done += done,
            Err(why) => all
                .refused
                .extend(copies.iter().map(|copy| (copy.to_path_buf(), why.clone()))),
        }
    }
    all
}
