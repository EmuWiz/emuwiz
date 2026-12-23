//! A restart, or plugging a drive in again, may give a drive another device
//! number. Journals record files by that number, so an Undo from before would
//! find every file on the drive "changed".
//!
//! The one rule: files recorded with the same number in one transaction were
//! on the same filesystem then. When a source folder recorded with one of them
//! is still on that filesystem (by the filesystem's own identity, which the
//! journal records too), the recorded number means the number the filesystem
//! has now, for all of them: a game's saves have no record of their own.
//! Nothing else is decided here: inode, size, time and SHA-256 are compared by
//! the same checks as ever. No game or save is looked at, let alone read.
use std::borrow::Cow;
use std::collections::BTreeMap;

use super::model::{ObjectIdentity, RenameTransaction, TransactionEntry, TransactionOperation};
use crate::database::organisation_paths;

/// Said when only the number differs and nothing recorded proves the drive.
macro_rules! drive_unproven {
    ($advice:literal) => {
        concat!(
            "the drive this file is on has another number than at the rename, and the record of \
             the rename does not prove that it is the same drive, so EmuWiz leaves the file \
             where it is. ",
            $advice
        )
    };
}
/// The part every such refusal has, whatever it advises.
#[cfg(test)]
pub(crate) const UNPROVEN: &str = drive_unproven!("");

/// Why the file at `path` is left where it is, and what can be done. A 7z or
/// RAR file is never renamed by hand, so that is not advised.
pub(crate) fn unproven(path: &std::path::Path) -> &'static str {
    use crate::dat::rename_policy::{content_says_7z_or_rar, name_says_7z_or_rar};
    let by_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(name_says_7z_or_rar);
    if by_name || content_says_7z_or_rar(path) {
        drive_unproven!("A 7z or RAR file keeps its name, so it cannot be renamed back by hand")
    } else {
        drive_unproven!("To go back to the old name, rename it again")
    }
}

/// The numbers the drives recorded in one transaction have now.
pub(crate) struct DriveNumbers(BTreeMap<u64, u64>);

impl DriveNumbers {
    pub(crate) fn of(transaction: &RenameTransaction) -> Self {
        let mut proven = BTreeMap::new();
        for entry in moves(transaction) {
            if !proven.contains_key(&entry.identity.dev)
                && let Some(now) = organisation_paths::drive_number_now(entry)
            {
                proven.insert(entry.identity.dev, now);
            }
        }
        // A number that passed to another drive of this transaction, one that
        // nothing proves: taking it over would mix the two up on record.
        let taken = |now: &u64| {
            !proven.contains_key(now) && moves(transaction).any(|entry| entry.identity.dev == *now)
        };
        if proven.values().any(taken) {
            proven.clear();
        }
        Self(proven)
    }

    /// The number now of the drive recorded as `recorded`; the same one when
    /// it has not changed or nothing proves the drive.
    pub(crate) fn now(&self, recorded: u64) -> u64 {
        self.0.get(&recorded).copied().unwrap_or(recorded)
    }

    pub(crate) fn changed(&self) -> bool {
        self.0.iter().any(|(recorded, now)| recorded != now)
    }

    fn put_into(&self, transaction: &mut RenameTransaction) {
        for entry in &mut transaction.entries {
            let now = self.now(entry.identity.dev);
            if now != entry.identity.dev && is_move(entry) {
                entry.identity.dev = now;
                organisation_paths::take_drive_numbers_now(entry);
            }
        }
    }
}

/// Links and copies are recorded in other ways, which this does not cover.
fn is_move(entry: &TransactionEntry) -> bool {
    matches!(entry.operation, TransactionOperation::RenameMove)
}

fn moves(transaction: &RenameTransaction) -> impl Iterator<Item = &TransactionEntry> {
    transaction.entries.iter().filter(|entry| is_move(entry))
}

/// Puts the numbers the drives have now into `transaction`, so that every
/// later check of this operation compares like with like. Whether anything
/// changed.
pub(crate) fn take_numbers_now(transaction: &mut RenameTransaction) -> bool {
    let numbers = DriveNumbers::of(transaction);
    let changed = numbers.changed();
    if changed {
        numbers.put_into(transaction);
    }
    changed
}

/// `transaction` as [`take_numbers_now`] would make it, for a look only.
pub fn with_numbers_now(transaction: &RenameTransaction) -> Cow<'_, RenameTransaction> {
    let numbers = DriveNumbers::of(transaction);
    if !numbers.changed() {
        return Cow::Borrowed(transaction);
    }
    let mut current = transaction.clone();
    numbers.put_into(&mut current);
    Cow::Owned(current)
}

/// Whether `current` is `recorded` in everything but the drive's number.
pub(crate) fn only_number_differs(recorded: &ObjectIdentity, current: &ObjectIdentity) -> bool {
    recorded.dev != current.dev
        && super::identity::identity_matches(
            &ObjectIdentity {
                dev: current.dev,
                ..recorded.clone()
            },
            current,
        )
}

/// Why Undo leaves the file of `entry` where it is although only the drive's
/// number differs, for a look at a transaction from [`with_numbers_now`].
pub fn unproven_drive(entry: &TransactionEntry) -> Option<&'static str> {
    (is_move(entry) && seems_only_renumbered(entry)).then(|| unproven(&entry.destination_path))
}

/// As [`only_number_differs`] for the file at its new place, from metadata.
pub(crate) fn seems_only_renumbered(entry: &TransactionEntry) -> bool {
    use std::os::unix::fs::MetadataExt;
    let known = &entry.identity;
    std::fs::symlink_metadata(&entry.destination_path).is_ok_and(|now| {
        now.is_file()
            && now.dev() != known.dev
            && (now.ino(), now.len(), now.mtime())
                == (known.ino, known.size_bytes, known.modified_unix)
    })
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::catalogue_health::{SourceRootBinding, own_filesystem_id};

    /// The source folders recorded with `entry`.
    pub(crate) fn recorded_roots(entry: &mut TransactionEntry) -> Vec<&mut serde_json::Value> {
        let sealed = entry
            .unknown
            .get_mut(organisation_paths::CATALOGUE_BINDING_KEY);
        let Some(sealed) = sealed.and_then(|value| value.as_object_mut()) else {
            return Vec::new();
        };
        sealed
            .iter_mut()
            .filter(|(side, _)| *side == "old" || *side == "new")
            .map(|(_, association)| &mut association["root_identity"])
            .collect()
    }

    /// Makes `entry` read as if its drive had another number (`by` higher) at
    /// the rename. Whether a record of it proves the drive all the same.
    pub(crate) fn record_another_number(entry: &mut TransactionEntry, by: u64) -> bool {
        entry.identity.dev += by;
        let mut proves = false;
        for root in recorded_roots(entry) {
            let known: SourceRootBinding = serde_json::from_value(root.clone()).unwrap();
            proves = own_filesystem_id(known.device, &known.filesystem_id);
            root["device"] = (known.device + by).into();
        }
        proves
    }
}
