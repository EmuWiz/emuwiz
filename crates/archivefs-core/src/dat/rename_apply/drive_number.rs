//! A restart, or plugging a drive in again, may give a drive another device
//! number. Journals record files by that number, so an Undo from before would
//! find every file on the drive "changed".
//!
//! The one rule: the number recorded for a file stands for the filesystem its
//! source folder was on then. When that folder is still on the same filesystem
//! (by the filesystem's own identity, which the journal records too), the
//! recorded number means the number the filesystem has now. Nothing else is
//! decided here: inode, size, time and SHA-256 are compared by the same checks
//! as ever. No file is looked at, let alone read.
use std::borrow::Cow;

use super::model::{ObjectIdentity, RenameTransaction, TransactionEntry};
use crate::database::organisation_paths;

/// Said when only the number differs and nothing recorded proves the drive.
pub(crate) const UNPROVEN: &str = "the drive this file is on has another number than at the \
    rename, and the record of the rename does not prove that it is the same drive, so EmuWiz \
    leaves the file where it is. To go back to the old name, rename it again";

/// The number the drive of `entry`'s file has now; the recorded one when it
/// has not changed or nothing proves the drive.
fn number_now(entry: &TransactionEntry) -> u64 {
    organisation_paths::drive_number_now(entry).unwrap_or(entry.identity.dev)
}

/// Whether something with the device number `live` is on the drive recorded
/// for `entry`. The journal's proof is looked at only when the numbers differ.
pub(crate) fn on_recorded_drive(entry: &TransactionEntry, live: u64) -> bool {
    entry.identity.dev == live || number_now(entry) == live
}

/// The identity recorded for `entry`, with the number its drive has now.
pub(crate) fn identity_now(entry: &TransactionEntry) -> ObjectIdentity {
    ObjectIdentity {
        dev: number_now(entry),
        ..entry.identity.clone()
    }
}

/// Puts the numbers the drives have now into `transaction`, so that every
/// later check of this operation compares like with like. Whether anything
/// changed.
pub(crate) fn take_numbers_now(transaction: &mut RenameTransaction) -> bool {
    let mut changed = false;
    for entry in &mut transaction.entries {
        let now = number_now(entry);
        if now != entry.identity.dev {
            entry.identity.dev = now;
            organisation_paths::take_drive_numbers_now(entry);
            changed = true;
        }
    }
    changed
}

/// `transaction` as [`take_numbers_now`] would make it, for a look only.
pub(crate) fn with_numbers_now(transaction: &RenameTransaction) -> Cow<'_, RenameTransaction> {
    let mut current = transaction.clone();
    if take_numbers_now(&mut current) {
        Cow::Owned(current)
    } else {
        Cow::Borrowed(transaction)
    }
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
