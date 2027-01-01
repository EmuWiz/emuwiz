//! Rollback of applied rename transactions.
//!
//! Rollback reverses only entries the filesystem confirmed as Applied, in the
//! reverse order they were applied. Every step re-verifies that the destination
//! is still the recorded object and that the original source path is free,
//! renames back with the no-clobber primitive, and confirms the source is
//! restored before marking the entry RolledBack. A rollback never claims a full
//! rollback for a partial one, and a repeated rollback request is a safe no-op
//! for entries already rolled back. Cancellation stops the loop with any
//! not-yet-reversed Applied entries left untouched (and retryable); it is an
//! incomplete rollback, never reported as a full one.
//!
//! An entry whose undo was refused is recorded `RollbackFailed` (needs review)
//! with its reason. A cleanly refused entry does not stop the pass: each later
//! entry is still guarded by its own identity check immediately before its
//! no-overwrite mutation (and batch preflight refused any destination that
//! already existed or repeated), so continuing can only restore an entry that
//! proves it is still the recorded object, or refuse it. A failure after the
//! object has already moved, or any replacement entry, still stops the pass.
//!
//! A later request retries a needs-review move only after fresh read-only
//! validation, against the journal as found before the pass writes it, proves
//! the journal still records that exact operation, both parent directories are
//! plain directories, the original path is free, and the moved object is still
//! at its recorded location, is not a directory and keeps its recorded
//! identity. The retry is the same bound-directory no-overwrite reverse rename
//! as a first undo, re-checked immediately before it; it never deletes.
//!
//! Links (symbolic and hard) and copies are never retried. Their checks still
//! run so the refusal names the real blocker, but removal goes by path name and
//! cannot yet exclude an unrelated object swapped in between check and removal
//! (a first undo keeps that existing exposure; a retry must not add to it).
//! Replacements are separate recovery work. Any refusal leaves the entry and
//! the filesystem unchanged and reports the exact blocker.
//!
//! Every Undo first rereads the journal and requires it to be a plain file
//! equal to this session's record before anything is reconciled, moved,
//! deleted or written; every later write in the pass is fenced against the
//! bytes it validated or last wrote. A changed, replaced, missing or unreadable
//! journal refuses the Undo with `JOURNAL_INTEGRITY_LOST` and is left
//! byte-for-byte unchanged; callers quarantine that Undo handle.
//!
//! MAME rebuild and internal repair follow the same contract. Rebuild keeps
//! its staging lock (which refuses a journal that differs from the one held),
//! and every workflow verifies the independent journal seal first.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::identity::{capture_identity, identity_matches};
use super::journal::{
    checkpoint_journal as write_journal, checkpoint_journal_waiting as write_journal_waiting,
};
use super::model::{
    EntryState, ObjectKind, RenameTransaction, RollbackResult, TransactionOperation,
    TransactionState,
};
use super::noclobber::NoClobberError;
use crate::safe_read::TrustedRoots;

/// Internal marker: the reverse rename happened but its directory sync failed.
pub(super) const IN_FLIGHT_MARK: &str = "\u{1}in-flight:";
/// Internal marker: the reverse rename happened but the restored object could
/// not be confirmed. Treated as in-flight.
const MOVED_MARK: &str = "\u{1}moved:";
/// Internal marker: a link was refused before anything was touched because a
/// folder or device it needs is unavailable (not because the link changed). The
/// entry stays `Applied`, so a later Undo re-runs every gate from the start.
const UNAVAILABLE_MARK: &str = "\u{1}unavailable:";

/// Whether an I/O failure means the place is unreachable right now (folder
/// missing, device or mount gone, network down) rather than that an object
/// there was changed. Used only for checks made before any mutation.
pub(crate) fn is_unavailable(error: &std::io::Error) -> bool {
    if error.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = error.raw_os_error() {
        return [
            libc::EIO,
            libc::ESTALE,
            libc::ENOTCONN,
            libc::ETIMEDOUT,
            libc::EHOSTDOWN,
            libc::EHOSTUNREACH,
            libc::ENETDOWN,
            libc::ENETUNREACH,
            libc::ENODEV,
            libc::ENXIO,
        ]
        .contains(&code);
    }
    false
}

/// A missing file is an outage only when the folder holding it is gone too: a
/// file deleted from a folder that is present is a changed link.
pub(crate) fn is_file_unavailable(path: &Path, error: &std::io::Error) -> bool {
    if error.kind() != std::io::ErrorKind::NotFound {
        return is_unavailable(error);
    }
    path.parent().is_some_and(|parent| {
        std::fs::symlink_metadata(parent)
            .is_err_and(|parent_error| parent_error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// The outcome of a rollback pass (fully / partially / failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub result: RollbackResult,
    pub transaction: RenameTransaction,
}

/// Rolls back every Applied entry of `transaction`, in reverse order.
///
/// `journal_dir` is where the transaction's journal lives; it is updated
/// durably after every transition. Idempotent: entries already RolledBack (or
/// never Applied) are skipped, so calling this twice never renames anything
/// twice, and a transaction already RolledBack returns a no-op full result.
///
/// Cancellation stops the loop without marking the untouched Applied entries as
/// failed, so they stay eligible for a later rollback. Because the rollback is
/// then incomplete, the result is never `FullyRolledBack` and the transaction
/// is not persisted as `RolledBack`; the leftover entries are reported with a
/// "rollback cancelled" reason.
pub fn rollback_transaction(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<RollbackOutcome, String> {
    rollback_transaction_inner(transaction, journal_dir, cancel, None, false, None, None)
}

/// Identical to [`rollback_transaction`], but additionally re-verifies, for
/// every reverse-rename mutation, that the entire ancestor chain of both the
/// current (destination) and restored (source) paths, not just the leaf, is
/// still plain directories confined to `trusted`, immediately before the
/// rename syscall. This closes a gap ordinary `rollback_transaction` does
/// not cover: an intermediate ancestor directory silently replaced with a
/// symlink (e.g. `source_parent` itself) is transparent to normal path
/// resolution, so an unconfined rollback would follow it like any other
/// directory. Used by [`crate::platform_evidence_fusion::plan_transaction`],
/// which already threads a [`TrustedRoots`] through the forward apply path
/// and is the entry point a future real-canary apply will use.
pub fn rollback_transaction_confined(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    trusted: &TrustedRoots,
) -> Result<RollbackOutcome, String> {
    rollback_transaction_inner(
        transaction,
        journal_dir,
        cancel,
        Some(trusted),
        false,
        None,
        None,
    )
}

/// Identical to [`rollback_transaction`], except that every entry whose
/// destination is in `keep` is left exactly as it is: not checked, not
/// reversed, still Applied. With nothing else left to undo the transaction
/// keeps its state, so a later ordinary Undo still covers the kept entries.
/// For a front-end export whose game list still depends on some of its links.
pub fn rollback_transaction_keeping(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    keep: &std::collections::BTreeSet<std::path::PathBuf>,
) -> Result<RollbackOutcome, String> {
    rollback_transaction_inner(
        transaction,
        journal_dir,
        cancel,
        None,
        false,
        None,
        Some(keep),
    )
}

/// As [`rollback_retrodeck_links`], leaving the links in `keep` applied (a
/// game ES-DE still lists after a partial Undo of the combined operation).
pub(crate) fn rollback_retrodeck_links_keeping(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    trusted: &TrustedRoots,
    keep: &std::collections::BTreeSet<std::path::PathBuf>,
) -> Result<RollbackOutcome, String> {
    crate::launch::es_de_publish::operation::validate_child(journal_dir, transaction)?;
    rollback_transaction_inner(
        transaction,
        journal_dir,
        cancel,
        Some(trusted),
        true,
        None,
        Some(keep),
    )
}

pub(crate) fn rollback_retrodeck_links(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    trusted: &TrustedRoots,
) -> Result<RollbackOutcome, String> {
    crate::launch::es_de_publish::operation::validate_child(journal_dir, transaction)?;
    rollback_transaction_inner(
        transaction,
        journal_dir,
        cancel,
        Some(trusted),
        true,
        None,
        None,
    )
}

/// The one refusal text for a journal whose Undo was surrendered.
pub(crate) fn undo_surrendered_message(state: TransactionState) -> String {
    if state == TransactionState::Finalised {
        "this replacement was finalised: its original was deleted and Undo is no longer available"
            .into()
    } else {
        "a Finalise Replacement was interrupted: Undo is unavailable until it is completed or cancelled in the MAME rebuild page".into()
    }
}

/// Puts back only the files of the named disc sets (each set's lead source
/// path), with every check of a normal Undo; every other entry is left as it
/// is. Used when an Apply stopped part-way through a set, so the set is
/// restored whole and the transaction keeps its own state.
pub fn rollback_disc_sets(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    sets: &std::collections::BTreeSet<String>,
) -> Result<RollbackOutcome, String> {
    rollback_transaction_inner(
        transaction,
        journal_dir,
        &AtomicBool::new(false),
        None,
        false,
        Some(sets),
        None,
    )
}

/// The files an Undo must never separate, by entry: each entry's group (named
/// by its lead's source path), or `None` for a file that stands alone.
///
/// A set's files carry the disc-set tag, or only the companion tag on the
/// files that travel with the main file (Folder platform check). The companion
/// tag names the main file's source path, so the main file joins its set by
/// that path. The disc-set tag wins when both are present. A game renamed with
/// its RetroArch saves is one group with them.
pub(crate) fn undo_groups(transaction: &RenameTransaction) -> Vec<Option<String>> {
    if is_game_with_saves(transaction) {
        // Each game with its own saves (and its disc set): all or none for
        // that game, never one game's saves held by another's.
        if let Some(groups) = per_game_groups(transaction) {
            return groups;
        }
        let lead = transaction
            .entries
            .iter()
            .find(|entry| !is_save(entry))
            .unwrap_or(&transaction.entries[0]);
        let lead = lead.source_path.to_string_lossy().into_owned();
        return vec![Some(lead); transaction.entries.len()];
    }
    set_groups(transaction)
}

/// Every save grouped with the game its entry names, every game with its
/// disc set (or alone); `None` when a save names no game of this
/// transaction (the whole transaction is then one group, as before).
fn per_game_groups(transaction: &RenameTransaction) -> Option<Vec<Option<String>>> {
    let sets = set_groups(transaction);
    let game_group = |entry: &super::model::TransactionEntry, set: &Option<String>| {
        set.clone()
            .unwrap_or_else(|| entry.source_path.to_string_lossy().into_owned())
    };
    let group_of_game = |game: &str| {
        transaction
            .entries
            .iter()
            .zip(&sets)
            .find(|(entry, _)| !is_save(entry) && entry.source_path.to_string_lossy() == game)
            .map(|(entry, set)| game_group(entry, set))
    };
    transaction
        .entries
        .iter()
        .zip(&sets)
        .map(|(entry, set)| {
            if is_save(entry) {
                entry
                    .unknown
                    .get(crate::database::organisation_paths::SAVE_KEY)?
                    .get("game")?
                    .as_str()
                    .and_then(group_of_game)
                    .map(Some)
            } else {
                Some(Some(game_group(entry, set)))
            }
        })
        .collect()
}

fn set_groups(transaction: &RenameTransaction) -> Vec<Option<String>> {
    use crate::database::organisation_paths::{COMPANION_KEY, disc_set_of};
    let companion_lead = |entry: &super::model::TransactionEntry| {
        if !matches!(entry.operation, TransactionOperation::RenameMove) {
            return None;
        }
        entry
            .unknown
            .get(COMPANION_KEY)?
            .get("lead")?
            .as_str()
            .map(str::to_string)
    };
    let companion_leads: std::collections::BTreeSet<String> = transaction
        .entries
        .iter()
        .filter(|entry| disc_set_of(entry).is_none())
        .filter_map(companion_lead)
        .collect();
    transaction
        .entries
        .iter()
        .map(|entry| {
            disc_set_of(entry)
                .or_else(|| companion_lead(entry))
                .or_else(|| {
                    let source = entry.source_path.to_string_lossy();
                    (matches!(entry.operation, TransactionOperation::RenameMove)
                        && companion_leads.contains(source.as_ref()))
                    .then(|| source.into_owned())
                })
        })
        .collect()
}

/// How the reason of a game held by [`saves_played_before_settling`] begins.
/// It is a marker, never shown: Undo's message takes the words after it.
pub const PLAYED_SINCE_HOLD: &str = "save held: ";

/// The games to hold, with why, when every unsettled entry is a save that
/// its place on disk could not settle (both names there, neither, or the
/// save and its game apart). `None` when any unsettled entry is something
/// else (a game, or evidence that could not be read): then nothing goes
/// back, as before. Holds only that game, also when it is the only one.
fn saves_played_before_settling(
    transaction: &RenameTransaction,
    issues: &[super::reconcile::RecoveryIssue],
) -> Option<std::collections::BTreeMap<String, String>> {
    use super::reconcile::RecoveryIssueKind as K;
    let groups = undo_groups(transaction);
    let mut hold = std::collections::BTreeMap::new();
    for issue in issues {
        match issue.kind {
            K::RenameDidNotHappen | K::RenameConfirmed => continue,
            K::DestinationIdentityChanged
            | K::SourceIdentityChanged
            | K::BothSourceAndDestination
            | K::BothAbsent => {}
            _ => return None,
        }
        let entry = transaction.entries.get(issue.entry_index)?;
        let lead = groups.get(issue.entry_index)?.clone()?;
        if !is_save(entry) {
            return None;
        }
        hold.entry(lead).or_insert_with(|| {
            format!("{PLAYED_SINCE_HOLD}{}", held_save_words(transaction, entry))
        });
    }
    (!hold.is_empty()).then_some(hold)
}

/// Where a held save and its game are, read from disk, in plain words, with
/// where the newest save is and what to do.
fn held_save_words(
    transaction: &RenameTransaction,
    save: &super::model::TransactionEntry,
) -> String {
    let name = |path: &std::path::Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let here = |path: &std::path::Path| std::fs::symlink_metadata(path).ok();
    let game =
        save.unknown
            .get(crate::database::organisation_paths::SAVE_KEY)
            .and_then(|value| value.get("game"))
            .and_then(|value| value.as_str())
            .and_then(|game| {
                transaction.entries.iter().find(|entry| {
                    entry.source_path == std::path::Path::new(game) && !is_save(entry)
                })
            });
    let game_words = match game {
        Some(game) => match (
            here(&game.source_path).is_some(),
            here(&game.destination_path).is_some(),
        ) {
            (false, true) => format!("{} (its new name)", name(&game.destination_path)),
            (true, false) => format!("{} (its old name)", name(&game.source_path)),
            (true, true) => format!(
                "both {} and {}",
                name(&game.source_path),
                name(&game.destination_path)
            ),
            (false, false) => format!(
                "neither {} nor {} (EmuWiz cannot find it)",
                name(&game.source_path),
                name(&game.destination_path)
            ),
        },
        None => "where the rename left it".into(),
    };
    let (old, new) = (name(&save.source_path), name(&save.destination_path));
    match (here(&save.source_path), here(&save.destination_path)) {
        (Some(before), Some(after)) => {
            // Dates only for the words: a sync program can give a new file an
            // old date, so nothing is decided on them.
            let when = |meta: &std::fs::Metadata| {
                meta.modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|since| {
                        let text =
                            crate::database::format_unix_timestamp_utc(since.as_secs() as i64);
                        format!(" (saved {} {} UTC)", &text[..10], &text[11..16])
                    })
                    .unwrap_or_default()
            };
            let newer = match (before.modified(), after.modified()) {
                (Ok(a), Ok(b)) if a > b => &old,
                _ => &new,
            };
            format!(
                "The game is {game_words}. Its save is there twice: {old}{} and {new}{}; the newer one by date is {newer}. Both are kept and nothing was changed for this game. Move aside the save you do not want, then press Try Undo again",
                when(&before),
                when(&after)
            )
        }
        (None, Some(_)) => format!(
            "The game is {game_words}, but its save is {new} (its new name), apart from it. Your newest save is {new}; it is kept and nothing was changed for this game. Give the save the same name as the game, then press Try Undo again"
        ),
        (Some(_), None) => format!(
            "The game is {game_words}, but its save is {old} (its old name), apart from it. Your newest save is {old}; it is kept and nothing was changed for this game. Give the save the same name as the game, then press Try Undo again"
        ),
        (None, None) => format!(
            "The game is {game_words}. Its save is neither {old} nor {new}: EmuWiz cannot find it, so nothing was changed for this game. If you moved the save, put it back beside the game under the game's name, then press Try Undo again"
        ),
    }
}

fn is_save(entry: &super::model::TransactionEntry) -> bool {
    entry
        .unknown
        .contains_key(crate::database::organisation_paths::SAVE_KEY)
}

fn is_game_with_saves(transaction: &RenameTransaction) -> bool {
    transaction.entries.iter().any(is_save)
}

/// What a group of this transaction is called in a message.
fn group_words(transaction: &RenameTransaction) -> &'static str {
    if is_game_with_saves(transaction) {
        "game and saves"
    } else {
        "disc set"
    }
}

/// The disc sets this Undo must leave exactly where they are, with the reason:
/// a moved file of the set changed since it was moved, or its old place is
/// taken. Putting the rest back would split the set, so none of it moves.
/// Linked sets are not held: their Undo only removes links.
pub(crate) fn disc_sets_to_keep(
    transaction: &RenameTransaction,
) -> std::collections::BTreeMap<String, String> {
    disc_sets_to_keep_by(transaction, |entry| {
        capture_identity(&entry.destination_path)
            .is_ok_and(|current| identity_matches(&entry.identity, &current))
            || sheet_holds_recorded_text(entry)
    })
}

/// A rewritten disc sheet is a new file (new inode), and a crash between the
/// rewrite and the journal update leaves the journal with the old identity:
/// such a sheet is still the recorded one when it holds exactly the original
/// or the rewritten text the journal recorded.
fn sheet_holds_recorded_text(entry: &super::model::TransactionEntry) -> bool {
    entry
        .unknown
        .get(super::sheet_text::SHEET_REWRITE_KEY)
        .is_some_and(|recorded| super::sheet_text::is_here(&entry.destination_path, recorded))
}

/// As [`disc_sets_to_keep`], from file metadata only: no content is read, so
/// it is quick enough to decide what a page offers. The Undo itself still
/// compares contents.
pub(crate) fn disc_sets_to_keep_by_metadata(
    transaction: &RenameTransaction,
) -> std::collections::BTreeMap<String, String> {
    #[cfg(unix)]
    let transaction = &*super::drive_number::with_numbers_now(transaction);
    disc_sets_to_keep_by(transaction, looks_unchanged)
}

/// Whether the moved file of `entry` still looks like the recorded one, from
/// metadata only.
pub(crate) fn looks_unchanged(entry: &super::model::TransactionEntry) -> bool {
    std::fs::symlink_metadata(&entry.destination_path).is_ok_and(|now| {
        let known = &entry.identity;
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            now.ino() == known.ino && now.dev() == known.dev && now.mtime() == known.modified_unix
        };
        #[cfg(not(unix))]
        let same = true;
        // A game may itself be a link, which Undo puts back like a file.
        let same_kind = match known.kind {
            ObjectKind::RegularFile => now.is_file(),
            ObjectKind::Symlink | ObjectKind::BrokenSymlink => now.file_type().is_symlink(),
            ObjectKind::Other => false,
        };
        same && same_kind && now.len() == known.size_bytes
    }) || sheet_holds_recorded_text(entry)
}

fn disc_sets_to_keep_by(
    transaction: &RenameTransaction,
    unchanged: impl Fn(&super::model::TransactionEntry) -> bool,
) -> std::collections::BTreeMap<String, String> {
    let mut held = std::collections::BTreeMap::new();
    let what = group_words(transaction);
    for (entry, group) in transaction.entries.iter().zip(undo_groups(transaction)) {
        // Applied, or an earlier Undo of it failed (it is still at its new
        // place): either way the whole set must be able to go back.
        if !matches!(
            entry.state,
            EntryState::Applied | EntryState::RollbackFailed
        ) || !matches!(entry.operation, TransactionOperation::RenameMove)
        {
            continue;
        }
        let Some(lead) = group else {
            continue;
        };
        if held.contains_key(&lead) {
            continue;
        }
        let unchanged = unchanged(entry);
        let free = matches!(
            std::fs::symlink_metadata(&entry.source_path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        );
        #[cfg(unix)]
        if !unchanged && super::drive_number::seems_only_renumbered(entry) {
            let path = entry.destination_path.display();
            let reason = format!(
                "kept with its {what} ({lead}): {path}: {}. Nothing of this set was changed",
                super::drive_number::unproven(&entry.destination_path)
            );
            held.insert(lead, reason);
            continue;
        }
        let why = if !unchanged {
            format!(
                "{} has changed since it was moved",
                entry.destination_path.display()
            )
        } else if !free {
            format!("something now occupies {}", entry.source_path.display())
        } else {
            continue;
        };
        held.insert(
            lead.clone(),
            format!(
                "kept with its {what} ({lead}): {why}, so putting the other files back would split the set; nothing of this set was changed. Fix that file, then Undo again"
            ),
        );
    }
    held
}

/// The group an Undo pass is working on: the library reserved for all of it,
/// and the files already back whose library record the group's one commit
/// keeps. Their entries stay `RollingBack` until then, so after a crash the
/// normal recovery finishes them.
#[derive(Default)]
struct OpenGroup {
    lead: Option<String>,
    hold: Option<crate::database::organisation_paths::UndoHold>,
    recorded: Vec<usize>,
    /// A file whose reversal could not be confirmed. Unless it comes forward
    /// it stays in flight, and recovery decides from the disk: no journal
    /// write may call it settled, and the library is not told where it is.
    unconfirmed: Option<usize>,
}

/// Files of a group that cannot all go back are moved forward again (an
/// `Applying` checkpoint before each move, never overwriting), so the group
/// stays whole at its new place. The library has kept nothing of the group
/// yet, so it needs no second change; only a file that could not be moved
/// forward is recorded at its old place. Success is claimed only for what
/// really moved; anything that did not is reported, and the set's location
/// report (`split_disc_set_reports`) then says where every file is.
#[allow(clippy::too_many_arguments)]
fn roll_forward_set(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    fence: &mut Option<JournalFence>,
    trusted: Option<&TrustedRoots>,
    lead: &str,
    back: Vec<usize>,
    group: OpenGroup,
    rolled_back: &mut Vec<std::path::PathBuf>,
    reported: &mut std::collections::BTreeSet<usize>,
    failed: &mut Vec<(std::path::PathBuf, String)>,
) -> Result<(), String> {
    let trusted_roots = trusted.cloned().unwrap_or_else(TrustedRoots::none);
    let what = group_words(transaction);
    let mut moved_forward = 0usize;
    let mut not_forward = 0usize;
    let mut still_back = Vec::new();
    // Lost only if SQLite already ended the transaction, which keeps nothing.
    let _ = group.hold.as_ref().map(|hold| hold.forget());
    for member in back {
        if !matches!(
            transaction.entries[member].operation,
            TransactionOperation::RenameMove
        ) {
            // A removed link is not recreated here; a later Undo removes the
            // rest of the set's links (the original files never moved).
            not_forward += 1;
            continue;
        }
        transaction.entries[member].state = EntryState::Applying;
        persist(journal_dir, transaction, fence)?;
        match super::executor::apply_mutation_in(&transaction.entries[member], &trusted_roots) {
            Ok(()) => {
                transaction.entries[member].state = EntryState::Applied;
                transaction.entries[member].rolled_back_at_unix = None;
                let source = transaction.entries[member].source_path.clone();
                rolled_back.retain(|path| *path != source);
                moved_forward += 1;
            }
            Err((state, reason)) => {
                not_forward += 1;
                let reason =
                    format!("could not be moved forward to keep its {what} whole: {reason}");
                transaction.entries[member].state = state;
                transaction.entries[member].failure_reason = Some(reason.clone());
                // `Applying`: where it is is not known yet, and recovery
                // settles either answer.
                if state != EntryState::Applying {
                    if group.unconfirmed == Some(member) {
                        transaction.entries[member].state = EntryState::RollingBack;
                    } else if group.recorded.contains(&member) {
                        transaction.entries[member].state = EntryState::RollingBack;
                        still_back.push((member, state));
                    }
                }
                reported.insert(member);
                failed.push((transaction.entries[member].source_path.clone(), reason));
            }
        }
        persist(journal_dir, transaction, fence)?;
    }
    if !still_back.is_empty() {
        let told = group.hold.as_ref().map_or(Ok(()), |hold| {
            for (member, _) in &still_back {
                if let Some(catalogue) = hold.begin_undo(&transaction.entries[*member])? {
                    catalogue.commit()?;
                }
            }
            hold.commit()
        });
        match told {
            Ok(()) => {
                for (member, state) in still_back {
                    transaction.entries[member].state = state;
                }
            }
            // Left in flight: the next Undo's recovery tells the library.
            Err(error) => failed.push((
                std::path::PathBuf::from(lead),
                format!("the library could not be told where every file is: {error}"),
            )),
        }
        persist(journal_dir, transaction, fence)?;
    }
    if moved_forward > 0 && not_forward == 0 {
        failed.push((
            std::path::PathBuf::from(lead),
            format!(
                "{moved_forward} file(s) of the {what} of {lead} had already gone back; they were moved forward again so the set stays together at its new place. Fix the problem above, then Undo again"
            ),
        ));
    } else if not_forward > 0 {
        failed.push((
            std::path::PathBuf::from(lead),
            format!(
                "the {what} of {lead} is not whole: {not_forward} file(s) or link(s) could not be kept with it; Undo again once the problem above is fixed"
            ),
        ));
    }
    Ok(())
}

/// Entry indices in reverse order, with the files of each disc set kept
/// together at the place of the set's last file.
fn grouped_reverse_order(groups: &[Option<String>]) -> Vec<usize> {
    let mut order = Vec::with_capacity(groups.len());
    let mut seen = std::collections::BTreeSet::new();
    for index in (0..groups.len()).rev() {
        match &groups[index] {
            None => order.push(index),
            Some(lead) => {
                if seen.insert(lead) {
                    order.extend(
                        (0..groups.len())
                            .rev()
                            .filter(|&other| groups[other].as_ref() == Some(lead)),
                    );
                }
            }
        }
    }
    order
}

/// Each moved disc set whose files are not all in one place (all at their
/// old or all at their new path), with where each file is: `Some(true)` new
/// place, `Some(false)` old place, `None` neither. Read from the filesystem:
/// a file is where the same file object (device and inode, which a rename
/// keeps) is, whether or not its content has since changed.
#[allow(clippy::type_complexity)]
fn split_disc_sets_on_disk(
    transaction: &RenameTransaction,
) -> Vec<(String, Vec<(&super::model::TransactionEntry, Option<bool>)>)> {
    let mut sets =
        std::collections::BTreeMap::<String, Vec<&super::model::TransactionEntry>>::new();
    for (entry, group) in transaction.entries.iter().zip(set_groups(transaction)) {
        if matches!(entry.operation, TransactionOperation::RenameMove)
            && let Some(lead) = group
        {
            sets.entry(lead).or_default().push(entry);
        }
    }
    #[cfg(unix)]
    let numbers = super::drive_number::DriveNumbers::of(transaction);
    // Where a file is, from metadata only (device and inode): its content
    // is never read to locate it, and a file that cannot be read is still
    // where it is.
    let at = |path: &Path, entry: &super::model::TransactionEntry| {
        if let Some(recorded) = entry.unknown.get(super::sheet_text::SHEET_REWRITE_KEY) {
            return super::sheet_text::is_here(path, recorded);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(path).is_ok_and(|current| {
                current.ino() == entry.identity.ino
                    && current.dev() == numbers.now(entry.identity.dev)
            })
        }
        #[cfg(not(unix))]
        {
            capture_identity(path).is_ok_and(|current| identity_matches(&entry.identity, &current))
        }
    };
    let mut split = Vec::new();
    for (lead, members) in sets {
        let places: Vec<(&super::model::TransactionEntry, Option<bool>)> = members
            .iter()
            .map(|entry| {
                let place = if at(&entry.destination_path, entry) {
                    Some(true)
                } else if at(&entry.source_path, entry) {
                    Some(false)
                } else {
                    None
                };
                (*entry, place)
            })
            .collect();
        let all_new = places.iter().all(|(_, place)| *place == Some(true));
        let all_old = places.iter().all(|(_, place)| *place == Some(false));
        if !(all_new || all_old) {
            split.push((lead, places));
        }
    }
    split
}

/// Every path (old and new) of each disc set this transaction left not
/// whole, so later operations can refuse them until the set is recovered.
/// For these locks only, a set with nothing at any of its recorded paths
/// (moved on by a later operation, deleted, or on a disk not attached now)
/// has nothing here to protect; anything at a recorded path keeps it locked,
/// even a copy with another inode. Every check reads the disk afresh.
/// Apply and Undo report incompleteness strictly (`split_disc_set_reports`).
pub fn split_disc_set_paths(
    transaction: &RenameTransaction,
) -> Vec<(String, Vec<std::path::PathBuf>)> {
    split_disc_set_places(transaction)
        .into_iter()
        .map(|(lead, places)| {
            let paths = places
                .iter()
                .flat_map(|(entry, _)| [entry.source_path.clone(), entry.destination_path.clone()])
                .collect();
            (lead, paths)
        })
        .collect()
}

/// Per split set: its lead and each file's entry with where it is.
pub type SplitDiscSetPlaces<'a> = Vec<(
    String,
    Vec<(&'a super::model::TransactionEntry, Option<bool>)>,
)>;

/// The sets [`split_disc_set_paths`] locks, with each file's entry and where
/// it is by device and inode (`Some(true)` new place, `Some(false)` old
/// place, `None` neither), so a lock can follow later History moves.
pub fn split_disc_set_places(transaction: &RenameTransaction) -> SplitDiscSetPlaces<'_> {
    split_disc_sets_on_disk(transaction)
        .into_iter()
        .filter(|(_, places)| {
            let occupied = |path: &Path| std::fs::symlink_metadata(path).is_ok();
            let anything_here = places.iter().any(|(entry, _)| {
                occupied(&entry.source_path) || occupied(&entry.destination_path)
            });
            // Whole by place (every new path occupied and every old path
            // empty, or the reverse), whatever the inodes: a restored set
            // is not locked. This says nothing about the files' contents;
            // Apply and Undo keep their own checks.
            let whole_by_place = |at_new: bool| {
                places.iter().all(|(entry, _)| {
                    let (here, there) = if at_new {
                        (&entry.destination_path, &entry.source_path)
                    } else {
                        (&entry.source_path, &entry.destination_path)
                    };
                    occupied(here) && !occupied(there)
                })
            };
            anything_here && !whole_by_place(true) && !whole_by_place(false)
        })
        .collect()
}

/// For each moved disc set whose files are not all in one place, a report
/// naming where every file is now and how to finish. Read from the
/// filesystem.
pub fn split_disc_set_reports(transaction: &RenameTransaction) -> Vec<(String, String)> {
    let mut reports = Vec::new();
    for (lead, places) in split_disc_sets_on_disk(transaction) {
        let lines: Vec<String> = places
            .iter()
            .map(|(entry, place)| match place {
                Some(true) => format!("{} (new place)", entry.destination_path.display()),
                Some(false) => format!("{} (old place)", entry.source_path.display()),
                None => format!(
                    "{}: not found at {} or {}",
                    entry.original_basename,
                    entry.source_path.display(),
                    entry.destination_path.display()
                ),
            })
            .collect();
        reports.push((
            lead.clone(),
            format!(
                "DISC SET NOT WHOLE: the files of {lead} are not together. Where they are now: {}. Until the set is whole, Rename verified games and Quick Rename block these files in every preview and refuse them at Apply. Some other tools do not check for this: do not rename, move or link these files anywhere else until Undo has finished. Nothing is overwritten. To recover: fix the problem reported for the file above, then Undo again from History; Undo puts the moved files back and then the set is whole at its old place. If a file is reported as not found, restore it from a backup before Undo.",
                lines.join("; ")
            ),
        ));
    }
    reports
}

/// The first step of an Undo that looks at saves before the engine runs: puts
/// the numbers the drives have now on record, in the sealed journal, before
/// anything judges a file by them. The caller holds the transaction's Undo
/// lock. Changes nothing when no drive got another number, and leaves every
/// refusal to [`rollback_transaction`], which checks the same things again.
#[cfg(unix)]
pub(crate) fn put_drive_numbers_on_record(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
) -> Result<(), String> {
    let settled =
        transaction.state.undo_surrendered() || transaction.state == TransactionState::RolledBack;
    if settled || !super::drive_number::DriveNumbers::of(transaction).changed() {
        return Ok(());
    }
    // A compact journal is written only through its own checkpoints.
    #[cfg(target_os = "linux")]
    if super::compact_recovery::is_enrolled(journal_dir, &transaction.transaction_id) {
        return Ok(());
    }
    crate::launch::es_de_publish::operation::require_independent(journal_dir, transaction)?;
    super::writer_gate::protect(journal_dir);
    super::writer_gate::protect(Path::new(&transaction.source_scan_root));
    super::writer_gate::check()?;
    // Takes the journal's word: another Undo may have finished meanwhile.
    let mut fence = JournalFence::validate(transaction, journal_dir)?;
    if fence.is_some()
        && transaction.state != TransactionState::RolledBack
        && !transaction.state.undo_surrendered()
        && super::drive_number::take_numbers_now(transaction)
    {
        persist(journal_dir, transaction, &mut fence)?;
    }
    Ok(())
}

/// How many plain renames one journal write may put in flight together on Undo.
const UNDO_WINDOW_ENTRIES: usize = 32;

fn rollback_transaction_inner(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    trusted: Option<&TrustedRoots>,
    coordinated: bool,
    only_sets: Option<&std::collections::BTreeSet<String>>,
    keep: Option<&std::collections::BTreeSet<std::path::PathBuf>>,
) -> Result<RollbackOutcome, String> {
    let keep = keep.filter(|keep| !keep.is_empty());
    let state_before = transaction.state;
    if !coordinated {
        crate::launch::es_de_publish::operation::require_independent(journal_dir, transaction)?;
    }
    // No Undo while an older, unsealing EmuWiz could rewrite this journal.
    super::writer_gate::protect(journal_dir);
    super::writer_gate::protect(Path::new(&transaction.source_scan_root));
    super::writer_gate::check()?;
    // Undo was surrendered on purpose (Finalise Replacement). This is judged
    // on the caller's copy here and again against the journal on disk by the
    // MAME lock below; neither can be bypassed by a stale copy.
    if transaction.state.undo_surrendered() {
        return Err(undo_surrendered_message(transaction.state));
    }
    let _live = super::journal::mark_transaction_live(journal_dir, &transaction.transaction_id)?;
    let mame_lock = crate::dat::mame_merged_reconstruction::staging_lifecycle::lock_undo(
        transaction,
        journal_dir,
    )?;
    // MAME rebuild holds its staging lock for the whole pass; retry and
    // continuation use the same guarded validation as every other workflow.
    let _mame_lock = mame_lock;
    #[cfg(target_os = "linux")]
    if let Some(result) = super::compact_recovery::fd_undo(journal_dir, transaction, cancel) {
        return result;
    }
    // Every Undo first verifies the journal on disk against its independent
    // seal, and then fences every write of the pass: a changed, replaced,
    // missing or unreadable journal is never overwritten from memory.
    // Compact-enrolled journals are written only through their own
    // checkpoint authority.
    #[cfg(target_os = "linux")]
    let enrolled = super::compact_recovery::is_enrolled(journal_dir, &transaction.transaction_id);
    #[cfg(not(target_os = "linux"))]
    let enrolled = false;
    let mut fence = if !enrolled {
        JournalFence::validate(transaction, journal_dir)?
    } else {
        None
    };
    #[cfg(test)]
    AFTER_JOURNAL_VALIDATION.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    if let Some(fence) = &fence {
        fence.check()?;
    }
    if transaction.state == TransactionState::RolledBack {
        // A `RolledBack` journal is a finished rollback only when its entries
        // agree. One that still records an applied, in-flight or failed-undo
        // entry is contradictory: report it, change nothing on disk and leave
        // the journal exactly as it was found for manual review.
        let contradicting: Vec<(std::path::PathBuf, String)> = transaction
            .entries
            .iter()
            .filter(|entry| entry.blocks_full_rollback())
            .map(|entry| {
                (
                    entry.source_path.clone(),
                    format!(
                        "the journal says rolled back but this entry is recorded as \"{}\"{}; \
                         manual review required",
                        entry.state.label(),
                        entry
                            .failure_reason
                            .as_deref()
                            .map(|reason| format!(" ({reason})"))
                            .unwrap_or_default()
                    ),
                )
            })
            .collect();
        return Ok(RollbackOutcome {
            result: if contradicting.is_empty() {
                RollbackResult::FullyRolledBack
            } else {
                RollbackResult::RollbackFailed {
                    failed: contradicting,
                }
            },
            transaction: transaction.clone(),
        });
    }

    // A drive that has another number since is met with its number of now, on
    // record before anything moves; every check below then stays as it is.
    #[cfg(unix)]
    if fence.is_some() && super::drive_number::take_numbers_now(transaction) {
        persist(journal_dir, transaction, &mut fence)?;
    }

    // Reconcile any in-flight entries first: a crash can have left an entry
    // `Applying` (rename may or may not have run) or `RollingBack` (reverse
    // rename may or may not have run). The filesystem decides which. An entry
    // that cannot be cleanly classified stays unresolved and blocks the
    // rollback from claiming completion.
    let issues = super::reconcile::reconcile_owned(transaction, journal_dir)
        .map_err(|error| error.to_string())?;
    if fence.is_some() {
        // Reconciliation persists only this session's record, if anything: the
        // journal must still equal it before this pass writes again.
        fence = JournalFence::validate(transaction, journal_dir)?;
    }
    // A save still in flight that the files cannot settle because it was
    // played since (its new name changed, or a new save is there beside the
    // old one) holds only its own game: that game keeps its new name with
    // both saves, is named with why, and every other game goes back. Any
    // other unsettled entry stays as strict as before (the whole Undo waits).
    let saves_in_play = saves_played_before_settling(transaction, &issues);
    let unresolved = issues
        .iter()
        .filter(|issue| {
            !matches!(
                issue.kind,
                super::reconcile::RecoveryIssueKind::RenameDidNotHappen
                    | super::reconcile::RecoveryIssueKind::RenameConfirmed
            ) && saves_in_play.is_none()
        })
        .count();
    if unresolved > 0 {
        let detail = issues
            .iter()
            .filter(|issue| {
                matches!(
                    issue.kind,
                    super::reconcile::RecoveryIssueKind::BothSourceAndDestination
                        | super::reconcile::RecoveryIssueKind::DirectorySyncFailed
                        | super::reconcile::RecoveryIssueKind::EvidenceUnavailable
                        | super::reconcile::RecoveryIssueKind::BothAbsent
                        | super::reconcile::RecoveryIssueKind::DestinationIdentityChanged
                        | super::reconcile::RecoveryIssueKind::SourceIdentityChanged
                )
            })
            .map(|issue| format!("{}: {}", issue.kind.label(), issue.detail))
            .collect::<Vec<_>>()
            .join("; ");
        transaction.state = TransactionState::RollbackFailed;
        persist(journal_dir, transaction, &mut fence)?;
        return Ok(RollbackOutcome {
            result: RollbackResult::RollbackFailed {
                failed: vec![(
                    transaction
                        .entries
                        .first()
                        .map(|e| e.source_path.clone())
                        .unwrap_or_default(),
                    format!("manual review required: {detail}"),
                )],
            },
            transaction: transaction.clone(),
        });
    }

    // The fence proved the journal equals this record, so retries are
    // validated against it. Without a fence (compact-enrolled) no
    // needs-review entry is retried automatically.
    let review_journal = fence.is_some().then(|| Ok(transaction.clone()));

    transaction.state = TransactionState::RollingBack;
    persist_waiting(journal_dir, transaction, &mut fence)?;

    let mut rolled_back: Vec<std::path::PathBuf> = Vec::new();
    let mut failed: Vec<(std::path::PathBuf, String)> = Vec::new();
    // Entries already reported by this pass, by index (several entries may
    // share a source path).
    let mut reported = std::collections::BTreeSet::new();
    let mut stopped_by_cancellation = false;

    let groups = undo_groups(transaction);
    let what = group_words(transaction);
    let mut held = disc_sets_to_keep(transaction);
    let played_holds = saves_in_play.unwrap_or_default();
    held.extend(played_holds.clone());
    // A set the library could not follow is left whole too, so one such file
    // never stops the others.
    for (index, problem) in crate::database::organisation_paths::undo_problems(transaction) {
        if let Some(lead) = &groups[index] {
            held.entry(lead.clone()).or_insert_with(|| {
                format!("kept with its {what} ({lead}): {problem}; nothing of this set was changed")
            });
        }
    }
    let in_scope = |entry: &super::model::TransactionEntry| {
        only_sets.is_none_or(|sets| {
            crate::database::organisation_paths::disc_set_of(entry)
                .is_some_and(|lead| sets.contains(&lead))
        }) && keep.is_none_or(|keep| !keep.contains(&entry.destination_path))
    };
    // Reverse order of successful operations only; the files of one disc set
    // are handled one after another, so a failure inside a set can be made
    // good before anything else is touched.
    let order = grouped_reverse_order(&groups);
    let mut reversed_in_set = std::collections::BTreeMap::<String, Vec<usize>>::new();
    // Sets where a file could not go back: the rest of the set is left
    // where it is for this pass.
    let mut stopped_sets = std::collections::BTreeSet::<String>::new();
    let mut open = OpenGroup::default();
    // `None` ends the pass: the last group is finished and nothing follows.
    let mut unrecorded = false;
    // Plain renames journalled `RollingBack` together with an earlier one, by
    // one write, and not reached yet.
    let mut windowed = std::collections::BTreeSet::<usize>::new();
    let windows_ok = !coordinated
        && super::executor::windows_enabled()
        && !super::compact_recovery::is_enrolled(journal_dir, &transaction.transaction_id);
    for (position, index) in order.iter().copied().map(Some).chain([None]).enumerate() {
        // The group before this entry is complete: the library keeps it now.
        if open.lead.is_some() && open.lead != index.and_then(|index| groups[index].clone()) {
            let group = std::mem::take(&mut open);
            let kept = match &group.hold {
                Some(hold) if !group.recorded.is_empty() => hold.commit(),
                _ => Ok(()),
            };
            match kept {
                Ok(()) => {
                    for &member in &group.recorded {
                        mark_rolled_back(&mut transaction.entries[member]);
                    }
                    // The next file is on record as in flight already, and so
                    // is this game: cut off here, recovery finds both on the
                    // disk. The next write records it as put back.
                    if index.is_some_and(|next| windowed.contains(&next)) {
                        unrecorded = true;
                    } else {
                        // The library was just committed: nothing is held.
                        persist_waiting(journal_dir, transaction, &mut fence)?;
                    }
                }
                // Nothing was kept and nothing else wrote meanwhile, so the
                // files go back to where the library has them.
                Err(error)
                    if only_sets.is_none()
                        && crate::database::organisation_paths::is_busy(&error) =>
                {
                    let lead = group.lead.clone().unwrap_or_default();
                    let back = reversed_in_set.remove(&lead).unwrap_or_default();
                    reported.extend(&group.recorded);
                    failed.push((std::path::PathBuf::from(&lead), error));
                    roll_forward_set(
                        transaction,
                        journal_dir,
                        &mut fence,
                        trusted,
                        &lead,
                        back,
                        group,
                        &mut rolled_back,
                        &mut reported,
                        &mut failed,
                    )?;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        let Some(index) = index else {
            break;
        };
        // Cancel is honoured between games: a disc set already started in
        // this pass (its files are handled one after another) is finished
        // first, so a cancel never leaves it split.
        if cancelled(cancel)
            && !groups[index].clone().is_some_and(|lead| {
                reversed_in_set.contains_key(&lead) && !stopped_sets.contains(&lead)
            })
        {
            stopped_by_cancellation = true;
            break;
        }
        if !in_scope(&transaction.entries[index]) {
            continue;
        }
        if groups[index]
            .clone()
            .is_some_and(|lead| stopped_sets.contains(&lead))
        {
            continue;
        }
        if let Some(reason) = groups[index].clone().and_then(|lead| held.get(&lead)) {
            if transaction.entries[index].state == EntryState::Applied {
                reported.insert(index);
                failed.push((
                    transaction.entries[index].source_path.clone(),
                    reason.clone(),
                ));
            }
            continue;
        }
        if !transaction.entries[index].is_eligible_for_rollback() && !windowed.contains(&index) {
            if !is_review_retry_candidate(&transaction.entries[index]) {
                continue;
            }
            if let Err(blocker) = guarded_review_retry(transaction, index, review_journal.as_ref())
            {
                let entry = &transaction.entries[index];
                reported.insert(index);
                failed.push((
                    entry.source_path.clone(),
                    format!(
                        "needs review: {blocker}; nothing was changed (earlier undo attempt: {})",
                        entry
                            .failure_reason
                            .as_deref()
                            .unwrap_or("an earlier undo of this entry failed")
                    ),
                ));
                if let Some(lead) = groups[index].clone() {
                    stopped_sets.insert(lead.clone());
                    if only_sets.is_none()
                        && let Some(back) = reversed_in_set.remove(&lead)
                    {
                        roll_forward_set(
                            transaction,
                            journal_dir,
                            &mut fence,
                            trusted,
                            &lead,
                            back,
                            std::mem::take(&mut open),
                            &mut rolled_back,
                            &mut reported,
                            &mut failed,
                        )?;
                    }
                }
                continue;
            }
        }

        // Another EmuWiz in the way: wait here, before the library is taken
        // for the next game, never while it is held. If it stays, the
        // checkpoint below refuses as it always did.
        if open.hold.is_none() && !windowed.contains(&index) {
            super::gate_pause::wait_until_open();
        } else if open.lead.is_none() {
            // Between two games of a window nothing is written, so nothing
            // else would notice an EmuWiz that could rewrite the record: no
            // further game moves while one is there. Recovery finds on the
            // disk what is back already.
            super::gate_pause::open_or_refused().map_err(|error| error.to_string())?;
        }

        // A refusal here changed nothing: the entry is reported, a set already
        // started is put together again, and the other games continue.
        // A group's library is reserved before its first file moves.
        if groups[index].is_some() && open.lead.is_none() {
            open.lead = groups[index].clone();
        }
        let begun = match &groups[index] {
            None => crate::database::organisation_paths::begin_undo(&transaction.entries[index]),
            Some(_) => {
                let reserved = if open.hold.is_none() && open.recorded.is_empty() {
                    let members =
                        transaction
                            .entries
                            .iter()
                            .zip(&groups)
                            .filter(|(entry, group)| {
                                **group == open.lead
                                    && matches!(entry.operation, TransactionOperation::RenameMove)
                            });
                    crate::database::organisation_paths::UndoHold::take(
                        members.map(|(entry, _)| entry),
                    )
                    .map(|hold| open.hold = hold)
                } else {
                    Ok(())
                };
                reserved.and_then(|()| match &open.hold {
                    Some(hold) => hold.begin_undo(&transaction.entries[index]),
                    None => Ok(None),
                })
            }
        };
        let catalogue = match begun {
            Ok(catalogue) => catalogue,
            Err(reason) => {
                // Another program holds the library: every other entry
                // would wait for it too, so this pass ends here.
                let library_busy = crate::database::organisation_paths::is_busy(&reason);
                reported.insert(index);
                failed.push((transaction.entries[index].source_path.clone(), reason));
                if let Some(lead) = groups[index].clone() {
                    stopped_sets.insert(lead.clone());
                    if only_sets.is_none()
                        && let Some(back) = reversed_in_set.remove(&lead)
                    {
                        roll_forward_set(
                            transaction,
                            journal_dir,
                            &mut fence,
                            trusted,
                            &lead,
                            back,
                            std::mem::take(&mut open),
                            &mut rolled_back,
                            &mut reported,
                            &mut failed,
                        )?;
                    }
                }
                persist(journal_dir, transaction, &mut fence)?;
                if library_busy {
                    break;
                }
                continue;
            }
        };
        // Sealed with the `RollingBack` checkpoint below, before any change.
        {
            use crate::database::organisation_paths::leftover::EXCHANGE_KEY;
            let noted = &mut transaction.entries[index].unknown;
            match catalogue.as_ref().and_then(|move_| move_.exchange()) {
                Some(exchange) => noted.insert(EXCHANGE_KEY.into(), exchange),
                None => noted.remove(EXCHANGE_KEY),
            };
        }
        // A hard link is removed through a private quarantine. Its names are
        // sealed into the journal with the `RollingBack` checkpoint, before any
        // filesystem change, so an interrupted removal can always be found and
        // resumed. A quarantine left by an earlier attempt keeps its record.
        #[cfg(unix)]
        if matches!(
            transaction.entries[index].operation,
            TransactionOperation::CreateHardlink { .. }
        ) {
            use super::dirsync::{
                QuarantineState, hardlink_quarantine_names, hardlink_quarantine_state,
            };
            let entry = &transaction.entries[index];
            // A record is only replaced when its folder is proved and holds no
            // quarantine; an unreachable or unrecognised folder keeps it.
            let need_new = hardlink_quarantine_names(entry).is_none()
                || hardlink_quarantine_state(entry) == QuarantineState::Absent;
            // Sealed only once the live link is proved, so a stand-in folder
            // (an empty mount point) can never poison the record.
            let link_proved = capture_identity(&entry.destination_path)
                .is_ok_and(|current| identity_matches(&entry.identity, &current));
            if need_new && link_proved {
                match super::dirsync::new_hardlink_quarantine_record(&entry.destination_path) {
                    Ok(record) => {
                        transaction.entries[index]
                            .unknown
                            .insert(super::dirsync::HARDLINK_QUARANTINE_KEY.into(), record);
                    }
                    // The folder cannot be reached: the removal reports an
                    // outage below and the entry stays retryable.
                    Err(error) if is_unavailable(&error) => {}
                    Err(error) => {
                        return Err(format!(
                            "no quarantine record could be made for the hard link Undo: {error}"
                        ));
                    }
                }
            }
        }
        // Durable `RollingBack` checkpoint BEFORE the reverse rename syscall.
        // A run of plain renames is journalled in one write: each is in flight
        // from that write on, which recovery settles from the disk.
        let already = windowed.remove(&index);
        transaction.entries[index].state = EntryState::RollingBack;
        let exchange_to_seal = already
            && transaction.entries[index]
                .unknown
                .contains_key(crate::database::organisation_paths::leftover::EXCHANGE_KEY);
        if !already {
            if windows_ok
                && matches!(
                    transaction.entries[index].operation,
                    TransactionOperation::RenameMove
                )
            {
                for &next in order[position + 1..].iter().take(UNDO_WINDOW_ENTRIES - 1) {
                    let entry = &mut transaction.entries[next];
                    // A game that stays whole where it is was never started.
                    let stays = groups[next]
                        .as_ref()
                        .is_some_and(|lead| held.contains_key(lead) || stopped_sets.contains(lead));
                    if stays
                        || !in_scope(&*entry)
                        || entry.state != EntryState::Applied
                        || !matches!(entry.operation, TransactionOperation::RenameMove)
                    {
                        break;
                    }
                    entry.state = EntryState::RollingBack;
                    windowed.insert(next);
                }
            }
            persist(journal_dir, transaction, &mut fence)?;
        } else if exchange_to_seal {
            persist(journal_dir, transaction, &mut fence)?;
        }

        // The reverse rename must have durable directory entries before
        // `RolledBack` is recorded. A sync failure leaves the entry in flight
        // (`RollingBack`): the file may already be back at the source, so it
        // is neither retried nor reported as unchanged; a later reconcile
        // decides from the filesystem and re-attempts the sync first.
        super::gate_pause::before_file_change();
        let attempted = rollback_mutation(&transaction.entries[index], trusted);
        match attempted {
            Ok(()) => {
                #[cfg(unix)]
                if matches!(
                    transaction.entries[index].operation,
                    TransactionOperation::CreateSymlink { .. }
                ) && let Some(proof) = transaction.entries[index].created_link_identity()
                {
                    let tombstone = super::dirsync::link_undo_tombstone_path(
                        &transaction.entries[index].destination_path,
                        &proof,
                    );
                    transaction.entries[index].unknown.insert(
                        "emuwiz_link_undo_tombstone_v1".into(),
                        serde_json::Value::String(tombstone.to_string_lossy().into_owned()),
                    );
                }
                let followed = catalogue.is_some();
                if let Some(Err(error)) = catalogue.map(|catalogue| catalogue.commit()) {
                    // The library kept nothing of this group, so its files
                    // return to it rather than leaving it split.
                    let Some(lead) = groups[index].clone().filter(|_| only_sets.is_none()) else {
                        return Err(error);
                    };
                    stopped_sets.insert(lead.clone());
                    reported.insert(index);
                    failed.push((transaction.entries[index].source_path.clone(), error));
                    let mut back = reversed_in_set.remove(&lead).unwrap_or_default();
                    back.push(index);
                    open.recorded.push(index);
                    roll_forward_set(
                        transaction,
                        journal_dir,
                        &mut fence,
                        trusted,
                        &lead,
                        back,
                        std::mem::take(&mut open),
                        &mut rolled_back,
                        &mut reported,
                        &mut failed,
                    )?;
                    break;
                }
                if followed && groups[index].is_some() {
                    open.recorded.push(index);
                } else {
                    mark_rolled_back(&mut transaction.entries[index]);
                }
                rolled_back.push(transaction.entries[index].source_path.clone());
                if let Some(lead) = groups[index].clone() {
                    reversed_in_set.entry(lead).or_default().push(index);
                }
                #[cfg(test)]
                AFTER_REVERSAL.with(|hook| {
                    if let Some(hook) = hook.borrow_mut().as_mut() {
                        hook(rolled_back.len());
                    }
                });
            }
            Err(reason) => {
                let unavailable = !coordinated && reason.starts_with(UNAVAILABLE_MARK);
                let in_flight =
                    reason.starts_with(IN_FLIGHT_MARK) || reason.starts_with(MOVED_MARK);
                let reason = reason
                    .trim_start_matches(IN_FLIGHT_MARK)
                    .trim_start_matches(MOVED_MARK)
                    .trim_start_matches(UNAVAILABLE_MARK)
                    .to_string();
                if unavailable {
                    // Nothing was touched: the link is still exactly as
                    // recorded, so it stays `Applied` and the next Undo checks
                    // it again from the start. It is reported, never counted as
                    // rolled back, and the independent entries continue.
                    transaction.entries[index].state = EntryState::Applied;
                    transaction.entries[index].failure_reason = Some(reason.clone());
                    reported.insert(index);
                    failed.push((transaction.entries[index].source_path.clone(), reason));
                    persist(journal_dir, transaction, &mut fence)?;
                    continue;
                }
                transaction.entries[index].state = if in_flight
                    || matches!(
                        transaction.entries[index].operation,
                        TransactionOperation::ReplaceExisting { .. }
                    ) {
                    EntryState::RollingBack
                } else {
                    EntryState::RollbackFailed
                };
                transaction.entries[index].failure_reason = Some(reason.clone());
                reported.insert(index);
                failed.push((transaction.entries[index].source_path.clone(), reason));
                // A file of a moved disc set could not go back after others
                // of its set did: those are moved forward again (journalled,
                // never overwriting), so the set stays whole at its new place.
                if let Some(lead) = groups[index].clone() {
                    stopped_sets.insert(lead);
                }
                if only_sets.is_none()
                    && let Some(lead) = groups[index].clone()
                {
                    let mut back = reversed_in_set.remove(&lead).unwrap_or_default();
                    // This file may have gone back without that being
                    // confirmed; if so it comes forward with the others (its
                    // content is proved again before it moves).
                    let unconfirmed = in_flight
                        && matches!(
                            transaction.entries[index].operation,
                            TransactionOperation::RenameMove
                        );
                    if unconfirmed {
                        open.unconfirmed = Some(index);
                        back.push(index);
                    }
                    if !back.is_empty() {
                        roll_forward_set(
                            transaction,
                            journal_dir,
                            &mut fence,
                            trusted,
                            &lead,
                            back,
                            std::mem::take(&mut open),
                            &mut rolled_back,
                            &mut reported,
                            &mut failed,
                        )?;
                    }
                }
                // An in-flight or replacement failure stops the pass; any other
                // refusal lets the independent remaining entries continue.
                if !is_review_retry_candidate(&transaction.entries[index]) {
                    persist(journal_dir, transaction, &mut fence)?;
                    break;
                }
            }
        }
        // Between two plain renames the next entry's `RollingBack` checkpoint
        // records this one as put back, as Apply does. Inside a window that
        // holds for the files of a game too: the next one is on record.
        let next = order.get(position + 1).copied();
        let put_back = transaction.entries[index].state == EntryState::RolledBack
            || open.recorded.contains(&index);
        let covered = !coordinated
            && put_back
            && matches!(
                transaction.entries[index].operation,
                TransactionOperation::RenameMove
            )
            && next.is_some_and(|next| {
                let entry = &transaction.entries[next];
                windowed.contains(&next)
                    || groups[index].is_none()
                        && groups[next].is_none()
                        && in_scope(entry)
                        && entry.is_eligible_for_rollback()
                        && matches!(entry.operation, TransactionOperation::RenameMove)
            })
            && !super::compact_recovery::is_enrolled(journal_dir, &transaction.transaction_id);
        if covered {
            unrecorded = true;
            continue;
        }
        if open.hold.is_none() {
            persist_waiting(journal_dir, transaction, &mut fence)?;
        } else {
            persist(journal_dir, transaction, &mut fence)?;
        }
        unrecorded = false;
    }
    // A stop part way through a window: what it had not reached is as it was.
    for index in std::mem::take(&mut windowed) {
        let entry = &mut transaction.entries[index];
        if entry.state == EntryState::RollingBack
            && std::fs::symlink_metadata(&entry.destination_path).is_ok()
            && std::fs::symlink_metadata(&entry.source_path).is_err()
        {
            entry.state = EntryState::Applied;
            unrecorded = true;
        }
    }
    // A cancel between two entries leaves the one before it to record.
    if unrecorded {
        persist(journal_dir, transaction, &mut fence)?;
    }

    // A pass over named sets that stopped part-way keeps what it did put back.
    if let Some(hold) = &open.hold
        && !open.recorded.is_empty()
    {
        hold.commit()?;
        for &member in &open.recorded {
            mark_rolled_back(&mut transaction.entries[member]);
        }
        persist(journal_dir, transaction, &mut fence)?;
    }
    drop(open);

    // A rollback is complete only when no entry is left Applied or in-flight
    // (`RollingBack`; unresolved recovery states already blocked the pass
    // above). Cancellation leaves the untouched entries Applied rather than
    // marking them failed, so a later retry can finish them - and it must never
    // be read as a full rollback.
    // A set still not whole after this pass is named with where each of its
    // files actually is now (read from disk, not from the journal).
    for (lead, report) in split_disc_set_reports(transaction) {
        failed.push((std::path::PathBuf::from(lead), report));
    }

    // A game held for its save is named once, with why, even when none of
    // its entries is still Applied (its save in flight, its game back).
    for (lead, reason) in &played_holds {
        if !failed.iter().any(|(_, why)| why == reason) {
            failed.push((std::path::PathBuf::from(lead), reason.clone()));
        }
    }

    // An entry still in flight is never complete: the journal is never
    // recorded as put back while one is.
    let remaining_incomplete: Vec<std::path::PathBuf> = transaction
        .entries
        .iter()
        .filter(|entry| in_scope(entry))
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applied | EntryState::RollingBack | EntryState::Applying
            )
        })
        .map(|entry| entry.source_path.clone())
        .collect();

    // An entry still awaiting review (one this pass refused, or did not reach
    // because it stopped) is still
    // unresolved: its recorded state and reason stay in the journal untouched
    // and are reported again here. Without this a repeated request found
    // nothing to process and was recorded as a full rollback.
    for (index, entry) in transaction.entries.iter().enumerate() {
        let already_reported = reported.contains(&index);
        // A link the caller keeps (a game list still points at it) is not
        // part of this Undo, whatever an earlier attempt recorded.
        let kept = keep.is_some_and(|keep| keep.contains(&entry.destination_path));
        if entry.state == EntryState::RollbackFailed && !already_reported && !kept {
            let earlier = entry
                .failure_reason
                .as_deref()
                .unwrap_or("an earlier undo of this entry failed");
            failed.push((
                entry.source_path.clone(),
                if fence.is_some() && is_review_retry_candidate(entry) {
                    format!(
                        "{earlier} (not reached by this Undo; a later Undo retries it only \
                         after fresh checks)"
                    )
                } else {
                    format!(
                        "{earlier} (recorded by an earlier undo attempt and not retried; manual \
                         review required)"
                    )
                },
            ));
        }
    }

    let fully_rolled_back = failed.is_empty() && remaining_incomplete.is_empty();

    let entries_kept = keep.is_some_and(|keep| {
        transaction.entries.iter().any(|entry| {
            matches!(
                entry.state,
                EntryState::Applied | EntryState::RollbackFailed | EntryState::RollingBack
            ) && keep.contains(&entry.destination_path)
        })
    });
    // A kept entry an earlier attempt marked failed was not touched by this
    // one: when its file is still where the change left it (and nothing is
    // at its old name), it is applied again, so the next Undo offers it.
    let mut kept_settled = true;
    if entries_kept && fully_rolled_back {
        // Renamed files only: a kept link keeps its recorded state.
        for entry in transaction.entries.iter_mut().filter(|entry| {
            entry.state == EntryState::RollbackFailed
                && matches!(entry.operation, TransactionOperation::RenameMove)
                && keep.is_some_and(|keep| keep.contains(&entry.destination_path))
        }) {
            let in_place = std::fs::symlink_metadata(&entry.destination_path).is_ok()
                && std::fs::symlink_metadata(&entry.source_path).is_err();
            if in_place {
                entry.state = EntryState::Applied;
                entry.failure_reason = None;
            } else {
                kept_settled = false;
            }
        }
    }
    transaction.state = if entries_kept && fully_rolled_back && kept_settled {
        // Everything else was put back; the kept links are still in place,
        // so the export is still applied and a later Undo covers them.
        TransactionState::Applied
    } else if entries_kept && fully_rolled_back {
        // A kept entry is not where it should be: still needs attention.
        TransactionState::RollbackFailed
    } else if only_sets.is_some() && fully_rolled_back {
        // Only the named sets were put back: the transaction keeps its state
        // (the other entries are untouched and a normal Undo still covers them).
        state_before
    } else if fully_rolled_back {
        TransactionState::RolledBack
    } else {
        TransactionState::RollbackFailed
    };
    persist(journal_dir, transaction, &mut fence)?;

    let result = if fully_rolled_back {
        RollbackResult::FullyRolledBack
    } else if stopped_by_cancellation {
        let mut cancelled_remaining: Vec<(std::path::PathBuf, String)> = remaining_incomplete
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    "rollback cancelled while entries were still applied".to_string(),
                )
            })
            .collect();
        cancelled_remaining.extend(failed);
        if rolled_back.is_empty() {
            RollbackResult::RollbackFailed {
                failed: cancelled_remaining,
            }
        } else {
            RollbackResult::PartiallyRolledBack {
                rolled_back,
                failed: cancelled_remaining,
            }
        }
    } else if rolled_back.is_empty() {
        RollbackResult::RollbackFailed { failed }
    } else {
        RollbackResult::PartiallyRolledBack {
            rolled_back,
            failed,
        }
    };

    Ok(RollbackOutcome {
        result,
        transaction: transaction.clone(),
    })
}

fn mark_rolled_back(entry: &mut super::model::TransactionEntry) {
    entry.state = EntryState::RolledBack;
    entry.rolled_back_at_unix = Some(crate::dat::sources::now_unix());
    entry.failure_reason = None;
}

/// A cleanly refused, non-replacement entry: the pass continues around it and a
/// later pass may retry it after fresh validation.
fn is_review_retry_candidate(entry: &super::model::TransactionEntry) -> bool {
    entry.state == EntryState::RollbackFailed
        && !matches!(
            entry.operation,
            TransactionOperation::ReplaceExisting { .. }
        )
}

/// Fresh validation before a needs-review entry is retried. Read-only: returns
/// the exact blocker and changes nothing when any check fails. The retry itself
/// re-checks everything immediately before its guarded mutation.
fn guarded_review_retry(
    transaction: &RenameTransaction,
    index: usize,
    recorded: Option<&Result<RenameTransaction, String>>,
) -> Result<(), String> {
    let entry = &transaction.entries[index];
    let recorded = match recorded {
        Some(Ok(recorded)) => recorded,
        Some(Err(blocker)) => return Err(blocker.clone()),
        None => return Err("the journal was not inspected for this retry".into()),
    };
    let agrees = recorded.transaction_id == transaction.transaction_id
        && recorded.entries.get(index).is_some_and(|recorded| {
            recorded.state == EntryState::RollbackFailed
                && recorded.source_path == entry.source_path
                && recorded.destination_path == entry.destination_path
                && recorded.identity == entry.identity
                && recorded.operation == entry.operation
        });
    if !agrees {
        return Err("the journal no longer records this entry as awaiting review".into());
    }
    let parents: &[&std::path::Path] = match entry.operation {
        TransactionOperation::RenameMove => &[&entry.source_path, &entry.destination_path],
        _ => &[&entry.destination_path],
    };
    for path in parents {
        let plain_parent = path.parent().is_some_and(|parent| {
            std::fs::symlink_metadata(parent).is_ok_and(|metadata| metadata.file_type().is_dir())
        });
        if !plain_parent {
            return Err(format!(
                "the folder containing {} is missing or is no longer a plain directory",
                path.display()
            ));
        }
    }
    match &entry.operation {
        TransactionOperation::RenameMove => guarded_move_retry(entry),
        // Links are checked so the refusal names the real blocker, but are
        // never retried: removal by path cannot yet exclude an unrelated object
        // swapped in between check and removal.
        TransactionOperation::CreateSymlink {
            expected_target,
            destination_root,
        } => Err(link_not_retried(guarded_symlink_retry(
            entry,
            expected_target,
            destination_root,
        ))),
        TransactionOperation::CreateHardlink {
            expected_source,
            destination_root,
        } => Err(link_not_retried(guarded_hardlink_retry(
            entry,
            expected_source,
            destination_root,
        ))),
        TransactionOperation::CreateCopy { .. } => Err(
            "a retry is not supported for copies: the receipt proves the source and the copied \
             content, not that the file now at the destination is the copy this transaction made"
                .into(),
        ),
        TransactionOperation::ReplaceExisting { .. } => {
            Err("a replacement undo is not retried automatically".into())
        }
    }
}

fn link_not_retried(check: Result<(), String>) -> String {
    let limitation = "links are not retried automatically: removing a link by path cannot yet \
                      exclude an unrelated object substituted at that path";
    match check {
        Ok(()) => format!("the link still matches its record, but {limitation}"),
        Err(blocker) => format!("{blocker}; {limitation}"),
    }
}

fn guarded_move_retry(entry: &super::model::TransactionEntry) -> Result<(), String> {
    match std::fs::symlink_metadata(&entry.source_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => return Err("the original path is still occupied".into()),
        Err(error) => return Err(format!("the original path cannot be inspected ({error})")),
    }
    let metadata = std::fs::symlink_metadata(&entry.destination_path)
        .map_err(|_| "the moved file is no longer at its recorded location".to_string())?;
    if metadata.file_type().is_dir() {
        return Err("the recorded location is now a directory; restoring could merge".into());
    }
    let current = capture_identity(&entry.destination_path)
        .map_err(|_| "the moved file at its recorded location cannot be identified".to_string())?;
    #[cfg(unix)]
    if super::drive_number::only_number_differs(&entry.identity, &current) {
        return Err(super::drive_number::unproven(&entry.destination_path).into());
    }
    if !identity_matches(&entry.identity, &current) {
        return Err(
            "the file at the recorded location is no longer the one that was moved (identity changed)"
                .into(),
        );
    }
    Ok(())
}

/// What occupies a link's recorded path, for a precise refusal.
fn link_path_blocker(path: &Path, what: &str) -> Result<std::fs::Metadata, String> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "the recorded {what} is missing, so there is nothing of this transaction's to remove"
        )),
        Err(error) => Err(format!(
            "the recorded {what} path cannot be inspected ({error})"
        )),
        Ok(metadata) if metadata.file_type().is_dir() => Err(format!(
            "a directory now occupies the recorded {what} path; it is never removed"
        )),
        Ok(metadata) => Ok(metadata),
    }
}

fn guarded_symlink_retry(
    entry: &super::model::TransactionEntry,
    expected_target: &Path,
    destination_root: &Path,
) -> Result<(), String> {
    if !expected_target.is_absolute()
        || expected_target != entry.source_path
        || !super::preflight::destination_is_confined(&entry.destination_path, destination_root)
    {
        return Err("the journal does not record a valid owned link operation".into());
    }
    if super::executor::link_adoption(entry) == Some(true) {
        // A link this transaction only adopted is left exactly as found.
        return Ok(());
    }
    let metadata = link_path_blocker(&entry.destination_path, "link")?;
    if !metadata.file_type().is_symlink() {
        return Err(
            "a normal file now occupies the recorded link path; it is never removed".into(),
        );
    }
    match std::fs::read_link(&entry.destination_path) {
        Ok(target) if target == expected_target => Ok(()),
        Ok(_) => Err(
            "the link at the recorded path now points somewhere else; it is never removed".into(),
        ),
        Err(error) => Err(format!("the recorded link cannot be read ({error})")),
    }
}

fn guarded_hardlink_retry(
    entry: &super::model::TransactionEntry,
    expected_source: &Path,
    destination_root: &Path,
) -> Result<(), String> {
    if !expected_source.is_absolute()
        || expected_source != entry.source_path
        || !super::preflight::destination_is_confined(&entry.destination_path, destination_root)
    {
        return Err("the journal does not record a valid owned hard link operation".into());
    }
    let metadata = link_path_blocker(&entry.destination_path, "hard link")?;
    if metadata.file_type().is_symlink() {
        return Err("a symbolic link now occupies the recorded hard link path".into());
    }
    let source = capture_identity(&entry.source_path)
        .map_err(|_| "the hard link's source file no longer exists".to_string())?;
    let destination = capture_identity(&entry.destination_path)
        .map_err(|_| "the recorded hard link cannot be identified".to_string())?;
    if !identity_matches(&entry.identity, &source)
        || !identity_matches(&entry.identity, &destination)
    {
        return Err(
            "the recorded hard link no longer names the recorded file (identity changed); \
             it is never removed"
                .into(),
        );
    }
    Ok(())
}

/// Marks every refusal caused by a journal that no longer matches this
/// session's record. Callers must quarantine the Undo handle: another ordinary
/// Undo must not run until the journal has been reviewed and reconciled.
pub const JOURNAL_INTEGRITY_LOST: &str = "journal integrity lost";

/// Whether a rollback error reports lost journal integrity.
pub fn is_journal_integrity_loss(error: &str) -> bool {
    error.contains(JOURNAL_INTEGRITY_LOST) || super::seal::is_seal_refusal(error)
}

pub(crate) fn integrity_lost(detail: &str) -> String {
    format!(
        "{JOURNAL_INTEGRITY_LOST}: {detail}. Nothing further was written or moved; this Undo \
         needs a reviewed recovery of its journal before it can run again"
    )
}

/// Write fencing for a repeat or retry Undo. The journal must be a plain file
/// equal to this session's record before the pass starts, and must still hold
/// exactly the bytes this pass validated or last wrote before every further
/// write. The expected bytes are only ever taken from the validated file or
/// from this session's own record, never from an altered file.
struct JournalFence {
    path: std::path::PathBuf,
    expected: Vec<u8>,
}

impl JournalFence {
    /// `None` only for a transaction that never changed anything and has no
    /// journal yet: there is nothing a journal could be protecting.
    fn validate(
        transaction: &mut RenameTransaction,
        journal_dir: &Path,
    ) -> Result<Option<Self>, String> {
        let path = super::journal::journal_path(journal_dir, &transaction.transaction_id)
            .ok_or_else(|| integrity_lost("the journal cannot be named for this transaction"))?;
        let never_applied = transaction.state == TransactionState::Planned
            && transaction.created_directories.is_empty()
            && transaction.entries.iter().all(|entry| {
                matches!(
                    entry.state,
                    EntryState::Planned | EntryState::PreflightPassed | EntryState::Skipped
                )
            });
        // The independent seal is checked before the journal is trusted.
        match super::seal::verify(journal_dir, &transaction.transaction_id) {
            super::seal::SealCheck::Absent | super::seal::SealCheck::Unavailable(_)
                if never_applied =>
            {
                return Ok(None);
            }
            super::seal::SealCheck::Absent => {
                return Err(integrity_lost("the journal is missing"));
            }
            check if !check.trusted() => {
                return Err(check
                    .refusal()
                    .unwrap_or_else(|| integrity_lost("unverifiable")));
            }
            _ => {}
        }
        let bytes = Self::read_plain(&path)?;
        let recorded: RenameTransaction = serde_json::from_slice(&bytes)
            .map_err(|_| integrity_lost("the journal on disk can no longer be read"))?;
        // The sealed journal is authoritative; the caller's copy is only a
        // cache. A differing cache (a step that failed before its generation
        // was committed, or a newer legitimate generation) is rebuilt from the
        // verified journal, never written over it.
        if receipt_facts(&recorded) != receipt_facts(transaction) {
            *transaction = recorded;
        }
        Ok(Some(Self {
            path,
            expected: bytes,
        }))
    }

    fn read_plain(path: &Path) -> Result<Vec<u8>, String> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => return Err(integrity_lost("the journal is no longer a plain file")),
            Err(_) => return Err(integrity_lost("the journal is missing")),
        }
        // Re-checked on the opened descriptor, never a blocking open.
        super::journal::read_regular_journal(path).map_err(|error| {
            if super::journal::is_not_regular(&error) {
                integrity_lost("the journal is no longer a plain file")
            } else {
                integrity_lost("the journal can no longer be read")
            }
        })
    }

    fn check(&self) -> Result<(), String> {
        if Self::read_plain(&self.path)? != self.expected {
            return Err(integrity_lost("the journal changed outside this Undo"));
        }
        Ok(())
    }

    /// The bytes this session's record serialises to, as the journal writer
    /// stores them.
    fn advance(&mut self, transaction: &RenameTransaction) -> Result<(), String> {
        let body = serde_json::to_string_pretty(transaction).map_err(|error| error.to_string())?;
        self.expected = format!("{body}\n").into_bytes();
        Ok(())
    }
}

/// The record without per-attempt preflight diagnostics, which a refused
/// re-apply may annotate in memory without persisting: they say nothing about
/// what the transaction changed on disk.
fn receipt_facts(transaction: &RenameTransaction) -> RenameTransaction {
    let mut facts = transaction.clone();
    for entry in &mut facts.entries {
        entry.preflight_passed = false;
        entry.preflight_failures.clear();
    }
    facts
}

/// On a `Skipped` entry of a part that [`end_stopped_part`] ended.
const SETTLED_KEY: &str = "emuwiz_stopped_part_settled_v1";

/// Which entries belong to a game that is only partly at its new name by the
/// record: some of its files are, others are not and were neither held back
/// with a reason nor settled since. Recovery alone can leave a part `Applied`
/// like that (a move that never happened is recorded as `Skipped`).
pub(crate) fn in_split_game(transaction: &RenameTransaction) -> Vec<bool> {
    let groups = undo_groups(transaction);
    let mut at: std::collections::HashMap<&str, (bool, bool)> = std::collections::HashMap::new();
    for (entry, group) in transaction.entries.iter().zip(&groups) {
        let Some(group) = group else { continue };
        let at = at.entry(group.as_str()).or_default();
        match entry.state {
            EntryState::Applied | EntryState::RollbackFailed => at.0 = true,
            EntryState::Skipped
                if entry.failure_reason.is_some() || entry.unknown.contains_key(SETTLED_KEY) => {}
            _ => at.1 = true,
        }
    }
    groups
        .iter()
        .map(|group| {
            group
                .as_deref()
                .and_then(|group| at.get(group))
                .is_some_and(|(new, old)| *new && *old)
        })
        .collect()
}

/// Ends the record of a rename that stopped part-way as what it is once every
/// game is whole: a finished rename of the games that have their new names.
/// The others (never reached, or put back) are `Skipped`: no Undo owes them
/// anything, so their names are free again. `stamp` is written on every entry.
/// Refuses, changing nothing, while any file could be out of place. Verified
/// and fenced like every write of an Undo.
pub(crate) fn end_stopped_part(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    stamp: &(&'static str, serde_json::Value),
) -> Result<(), String> {
    let _serial = super::journal::serialise_undo(journal_dir, &transaction.transaction_id);
    let _live = super::journal::mark_transaction_live(journal_dir, &transaction.transaction_id)?;
    let mut fence = JournalFence::validate(transaction, journal_dir)?;
    let mut ended = transaction.clone();
    for entry in &mut ended.entries {
        entry.unknown.insert(stamp.0.into(), stamp.1.clone());
        match entry.state {
            EntryState::Applied => continue,
            EntryState::Skipped => {}
            EntryState::Planned | EntryState::PreflightPassed | EntryState::RolledBack => {
                entry.state = EntryState::Skipped;
            }
            // Refused before it moved (another file may have its new name, or
            // it is gone: neither is this rename's doing), or only where it
            // is counts.
            EntryState::ApplyFailed
                if entry
                    .unknown
                    .get(super::model::NOTHING_MOVED_KEY)
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                    || std::fs::symlink_metadata(&entry.source_path).is_ok()
                        && std::fs::symlink_metadata(&entry.destination_path)
                            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                entry.state = EntryState::Skipped;
            }
            _ => {
                return Err(format!(
                    "{} is not settled yet, so the rename was not taken up. Press Undo, or look at it in History.",
                    entry.original_basename
                ));
            }
        }
        // Skipped for good, not as recovery found it: this game is whole.
        entry
            .unknown
            .insert(SETTLED_KEY.into(), serde_json::Value::Bool(true));
    }
    ended.state = TransactionState::Applied;
    persist_waiting(journal_dir, &mut ended, &mut fence)?;
    *transaction = ended;
    Ok(())
}

/// Explicit recovery route for a caller whose policy is to re-enter recovery
/// reconciliation for entries whose earlier undo failed. It first proves the
/// journal on disk still equals this session's record, then durably records
/// the re-entry (fenced), so the following Undo never overwrites a changed
/// journal from memory.
pub fn reenter_recovery_reconciliation(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
) -> Result<(), String> {
    if transaction.state == TransactionState::RolledBack
        || !transaction
            .entries
            .iter()
            .any(|entry| entry.state == EntryState::RollbackFailed)
    {
        return Ok(());
    }
    let mut fence = JournalFence::validate(transaction, journal_dir)?;
    for entry in &mut transaction.entries {
        if entry.state == EntryState::RollbackFailed {
            entry.state = EntryState::RollingBack;
        }
    }
    persist(journal_dir, transaction, &mut fence)
}

/// The destination must be confined to its recorded root. A root that cannot be
/// reached right now (missing or a device error) is an outage, not an invalid
/// record, so the link stays retryable.
fn confined_or_unavailable(
    entry: &super::model::TransactionEntry,
    root: &Path,
    invalid: &str,
) -> Result<(), String> {
    if super::preflight::destination_is_confined(&entry.destination_path, root) {
        return Ok(());
    }
    let outage = root.is_absolute()
        && entry.destination_path.starts_with(root)
        && std::fs::symlink_metadata(root).is_err_and(|error| is_unavailable(&error));
    Err(if outage {
        format!(
            "{UNAVAILABLE_MARK}rollback refused: the destination folder {} is not available",
            root.display()
        )
    } else {
        format!("rollback refused: {invalid}")
    })
}

/// Test-only: the coordinated (RetroDeck-style) entry into the shared pass, so
/// a test can show its behaviour is unchanged by retryable Undo.
#[cfg(test)]
pub(super) fn rollback_coordinated_for_test(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    trusted: &TrustedRoots,
) -> Result<RollbackOutcome, String> {
    rollback_transaction_inner(
        transaction,
        journal_dir,
        cancel,
        Some(trusted),
        true,
        None,
        None,
    )
}

/// Whether a link's folders are unreachable right now (a folder or device is
/// gone), judged afresh from the filesystem.
pub fn link_unavailable_now(entry: &super::model::TransactionEntry) -> bool {
    let folder_unproven = {
        #[cfg(unix)]
        {
            matches!(entry.operation, TransactionOperation::CreateHardlink { .. })
                && super::dirsync::hardlink_quarantine_state(entry)
                    == super::dirsync::QuarantineState::Unknown
        }
        #[cfg(not(unix))]
        {
            false
        }
    };
    matches!(
        entry.operation,
        TransactionOperation::CreateSymlink { .. } | TransactionOperation::CreateHardlink { .. }
    ) && (folder_unproven
        || [&entry.source_path, &entry.destination_path]
            .iter()
            .filter_map(|path| path.parent())
            .any(|parent| {
                std::fs::symlink_metadata(parent).is_err_and(|error| is_unavailable(&error))
            }))
}

/// Records, on the user's explicit decision, that link entries held back by a
/// permanently unavailable folder will not be undone. Nothing is deleted or
/// moved and nothing is recorded as rolled back: each entry becomes
/// `RollbackFailed` (never retried, left for the user), the transaction stays
/// `RollbackFailed`, and the previous state and reason are kept as evidence
/// under `emuwiz_undo_abandoned_v1`. Every index must be an applied or in-flight
/// link whose folders are unavailable now; otherwise nothing is written. The
/// journal is verified against its seal and fenced like any Undo write.
pub fn abandon_unavailable_links(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    indices: &[usize],
) -> Result<(), String> {
    crate::launch::es_de_publish::operation::require_independent(journal_dir, transaction)?;
    super::writer_gate::protect(journal_dir);
    super::writer_gate::protect(Path::new(&transaction.source_scan_root));
    super::writer_gate::check()?;
    let _live = super::journal::mark_transaction_live(journal_dir, &transaction.transaction_id)?;
    if indices.is_empty() {
        return Err("no link was selected to abandon".into());
    }
    let fence = JournalFence::validate(transaction, journal_dir)?
        .ok_or_else(|| "this transaction has no journal to record the decision in".to_string())?;
    for &index in indices {
        let entry = transaction
            .entries
            .get(index)
            .ok_or_else(|| "the journal no longer has the selected link".to_string())?;
        if !matches!(entry.state, EntryState::Applied | EntryState::RollingBack) {
            return Err(format!(
                "{} is not waiting to be undone, so it cannot be abandoned",
                entry.destination_path.display()
            ));
        }
        if !link_unavailable_now(entry) {
            return Err(format!(
                "{} is available now, so it is not abandoned; roll back instead",
                entry.destination_path.display()
            ));
        }
    }
    let now = crate::dat::sources::now_unix();
    for &index in indices {
        let entry = &mut transaction.entries[index];
        let previous_state = entry.state.label().to_string();
        let previous_reason = entry.failure_reason.take();
        entry.unknown.insert(
            "emuwiz_undo_abandoned_v1".into(),
            serde_json::json!({
                "at_unix": now,
                "previous_state": previous_state,
                "previous_reason": previous_reason,
                "quarantine": entry.unknown.get("emuwiz_hl_quarantine_v1"),
            }),
        );
        entry.failure_reason = Some(format!(
            "abandoned by the user while its folder was unavailable; the link was left in place and was not undone{}",
            previous_reason
                .map(|reason| format!(" (earlier: {reason})"))
                .unwrap_or_default()
        ));
        entry.state = EntryState::RollbackFailed;
    }
    transaction.state = TransactionState::RollbackFailed;
    persist(journal_dir, transaction, &mut Some(fence))
}

/// Persists this session's record, fenced when the pass is a repeat or retry.
fn persist(
    journal_dir: &Path,
    transaction: &mut RenameTransaction,
    fence: &mut Option<JournalFence>,
) -> Result<(), String> {
    persist_by(write_journal, journal_dir, transaction, fence)
}

/// [`persist`] where no library transaction is open and nothing is in flight
/// that a wait could make stale: refused by the writer gate, it waits for it
/// within the pause in force. The journal is sealed, so one that somebody else
/// changed during the wait is still refused.
fn persist_waiting(
    journal_dir: &Path,
    transaction: &mut RenameTransaction,
    fence: &mut Option<JournalFence>,
) -> Result<(), String> {
    persist_by(write_journal_waiting, journal_dir, transaction, fence)
}

/// A receipt's journal for a change other than an Undo: held against every
/// other user of it, verified against its seal, and never written over when
/// somebody else changed it.
pub(crate) struct VerifiedJournal {
    journal_dir: std::path::PathBuf,
    fence: Option<JournalFence>,
    _live: super::journal::LiveTransactionGuard,
}

impl VerifiedJournal {
    /// `transaction` is what the journal on disk says afterwards, with the
    /// numbers its drives have now.
    pub(crate) fn open(
        transaction: &mut RenameTransaction,
        journal_dir: &Path,
    ) -> Result<Self, String> {
        super::writer_gate::protect(journal_dir);
        super::writer_gate::protect(Path::new(&transaction.source_scan_root));
        super::writer_gate::check()?;
        let live = super::journal::mark_transaction_live(journal_dir, &transaction.transaction_id)?;
        let fence = JournalFence::validate(transaction, journal_dir)?
            .ok_or_else(|| integrity_lost("the journal is missing"))?;
        *transaction = serde_json::from_slice(&fence.expected)
            .map_err(|_| integrity_lost("the journal on disk can no longer be read"))?;
        let mut journal = Self {
            journal_dir: journal_dir.to_path_buf(),
            fence: Some(fence),
            _live: live,
        };
        #[cfg(unix)]
        if super::drive_number::take_numbers_now(transaction) {
            journal.save(transaction)?;
        }
        Ok(journal)
    }

    pub(crate) fn save(&mut self, transaction: &mut RenameTransaction) -> Result<(), String> {
        persist_waiting(&self.journal_dir, transaction, &mut self.fence)
    }
}

fn persist_by(
    write: fn(&Path, &mut RenameTransaction) -> Result<(), crate::ArchiveFsError>,
    journal_dir: &Path,
    transaction: &mut RenameTransaction,
    fence: &mut Option<JournalFence>,
) -> Result<(), String> {
    if let Some(fence) = fence.as_ref() {
        fence.check()?;
    }
    write(journal_dir, transaction).map_err(|error| error.to_string())?;
    if let Some(fence) = fence.as_mut() {
        fence.advance(transaction)?;
    }
    Ok(())
}

/// The reverse-rename mutation window for one applied entry. Requires the
/// destination to still be the recorded object and the original source path
/// to be free. Called only after the entry's `RollingBack` state has been
/// durably persisted.
fn rollback_mutation(
    entry: &super::model::TransactionEntry,
    trusted: Option<&TrustedRoots>,
) -> Result<(), String> {
    if matches!(
        entry.operation,
        TransactionOperation::ReplaceExisting { .. }
    ) {
        if let Some(trusted) = trusted
            && !trusted.is_empty()
            && [&entry.source_path, &entry.destination_path]
                .iter()
                .any(|path| {
                    path.parent()
                        .is_none_or(|parent| !ancestor_chain_is_confined(parent, trusted))
                })
        {
            return Err("replacement undo is outside the current trusted roots".into());
        }
        return super::replacement::undo(entry);
    }
    if let TransactionOperation::CreateSymlink {
        expected_target,
        destination_root,
    } = &entry.operation
    {
        if !expected_target.is_absolute() || expected_target != &entry.source_path {
            return Err("rollback refused: invalid journalled symlink target".to_string());
        }
        confined_or_unavailable(entry, destination_root, "invalid journalled symlink target")?;
        if super::executor::link_adoption(entry) == Some(true) {
            return Ok(());
        }
        let proof = entry.created_link_identity().ok_or_else(|| {
            "rollback refused: journal has no created-link object proof; manual review required"
                .to_string()
        })?;
        #[cfg(unix)]
        {
            let dirs =
                super::dirsync::RenameDirs::open(&entry.source_path, &entry.destination_path)
                    .map_err(|error| {
                        let mark = if is_unavailable(&error) {
                            UNAVAILABLE_MARK
                        } else {
                            ""
                        };
                        format!("{mark}rollback refused: could not bind link parent: {error}")
                    })?;
            dirs.remove_recorded_link(&proof, expected_target)
                .map_err(|error| format!("rollback refused: {error}"))?;
            return Ok(());
        }
        #[cfg(not(unix))]
        return Err("linked-library Undo is unsupported on this platform".into());
    }
    if let TransactionOperation::CreateHardlink {
        expected_source,
        destination_root,
    } = &entry.operation
    {
        if !expected_source.is_absolute() || expected_source != &entry.source_path {
            return Err("rollback refused: invalid journalled hardlink source".to_string());
        }
        confined_or_unavailable(
            entry,
            destination_root,
            "invalid journalled hardlink source",
        )?;
        let mark = |path: &Path, error: &std::io::Error| {
            if is_file_unavailable(path, error) {
                UNAVAILABLE_MARK
            } else {
                ""
            }
        };
        let source = capture_identity(&entry.source_path).map_err(|error| {
            format!(
                "{}rollback refused: hardlink source no longer exists",
                mark(&entry.source_path, &error)
            )
        })?;
        // A quarantine from an interrupted attempt means the link was already
        // moved aside: the export name is legitimately empty, and the retained
        // object is proved against the record where it sits.
        #[cfg(unix)]
        let resuming = super::dirsync::hardlink_quarantine_present(entry);
        #[cfg(not(unix))]
        let resuming = false;
        let destination_matches = if resuming {
            true
        } else {
            let destination = capture_identity(&entry.destination_path).map_err(|error| {
                format!(
                    "{}rollback refused: hardlink destination no longer exists",
                    mark(&entry.destination_path, &error)
                )
            })?;
            identity_matches(&entry.identity, &destination)
        };
        if !identity_matches(&entry.identity, &source) || !destination_matches {
            return Err(
                "rollback refused: hardlink identity changed, or its drive has another number \
                 now, so EmuWiz cannot tell that this is the link it made. The link stays where \
                 it is and can be used; if you no longer want it, check it and remove it yourself"
                    .to_string(),
            );
        }
        // Removed through a private quarantine (see `remove_recorded_hardlink`),
        // never by an unchecked unlink of the export name. Leftovers are
        // reported as in flight so the next Undo resumes them from the journal.
        #[cfg(unix)]
        {
            let dirs =
                super::dirsync::HardlinkDir::open(&entry.destination_path).map_err(|error| {
                    let mark = if is_unavailable(&error) {
                        UNAVAILABLE_MARK
                    } else {
                        ""
                    };
                    format!("{mark}rollback refused: could not bind link parent: {error}")
                })?;
            let (quarantine_dir, quarantine_file) =
                super::dirsync::hardlink_quarantine_names(entry).ok_or_else(|| {
                    format!(
                        "{UNAVAILABLE_MARK}rollback refused: the journal has no usable quarantine record for this hard link yet; nothing was changed"
                    )
                })?;
            if super::dirsync::hardlink_quarantine_folder_id(entry) != Some(dirs.id()) {
                return Err(format!(
                    "{UNAVAILABLE_MARK}rollback refused: the destination folder is not the one recorded for this hard link; nothing was changed"
                ));
            }
            return dirs
                .remove(&entry.identity, &quarantine_dir, &quarantine_file)
                .map_err(|error| match error {
                    super::dirsync::HardlinkUndoError::Refused(reason) => {
                        format!("rollback refused: {reason}")
                    }
                    super::dirsync::HardlinkUndoError::Retained(reason) => format!(
                        "{IN_FLIGHT_MARK}the hard link is not fully removed ({reason}); \
                         nothing was recorded as undone and the next Undo resumes it"
                    ),
                });
        }
        #[cfg(not(unix))]
        return Err("linked-library Undo is unsupported on this platform".into());
    }
    if let TransactionOperation::CreateCopy {
        expected_source,
        destination_root,
    } = &entry.operation
    {
        if !expected_source.is_absolute()
            || expected_source != &entry.source_path
            || !super::preflight::destination_is_confined(&entry.destination_path, destination_root)
        {
            return Err("rollback refused: invalid journalled copy source".into());
        }
        return super::copy::undo(entry, destination_root);
    }
    // Destination must still exist and still be the recorded object.
    match capture_identity(&entry.destination_path) {
        Err(_) => {
            return Err(
                "rollback refused: the destination no longer exists (it was changed externally)"
                    .to_string(),
            );
        }
        #[cfg(unix)]
        Ok(current) if super::drive_number::only_number_differs(&entry.identity, &current) => {
            return Err(format!(
                "rollback refused: {}",
                super::drive_number::unproven(&entry.destination_path)
            ));
        }
        Ok(current)
            if !identity_matches(&entry.identity, &current)
                && !sheet_holds_recorded_text(entry) =>
        {
            return Err(
                "rollback refused: the destination is no longer the object that was renamed"
                    .to_string(),
            );
        }
        Ok(_) => {}
    }

    // Original source path must be free.
    if std::fs::symlink_metadata(&entry.source_path).is_ok() {
        return Err("rollback refused: the original source path is now occupied".to_string());
    }

    // A game renamed together with its own folder: that folder was removed
    // (empty) after the move, so it is put back below (after every refusal
    // check), only when it is exactly the recorded one, directly beneath a
    // still-plain trusted ancestor.
    let recreate: Option<std::path::PathBuf> = match entry
        .unknown
        .get(super::model::RECREATE_SOURCE_DIR_KEY)
        .and_then(|value| value.as_str())
        .map(std::path::PathBuf::from)
    {
        Some(folder)
            if entry.source_path.parent() == Some(folder.as_path())
                && std::fs::symlink_metadata(&folder)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            let confined = match (folder.parent(), trusted) {
                (Some(parent), Some(trusted)) if !trusted.is_empty() => {
                    ancestor_chain_is_confined(parent, trusted)
                }
                // No trusted roots given: the folder's parent must at least
                // be a plain directory (never a link).
                (Some(parent), _) => std::fs::symlink_metadata(parent)
                    .is_ok_and(|metadata| metadata.file_type().is_dir()),
                _ => false,
            };
            if !confined {
                return Err(
                    "rollback refused: the game's old folder cannot be put back safely".to_string(),
                );
            }
            Some(folder)
        }
        _ => None,
    };

    // Ancestor-directory containment, immediately before the mutation. The
    // leaf-only check above (`symlink_metadata` on the source path itself)
    // cannot see an *intermediate* ancestor - the source or destination
    // parent, grandparent, or deeper - that has been replaced with a
    // symlink: ordinary path resolution follows it transparently, exactly
    // as `cd`/`open` would. `ancestor_chain_is_confined` walks every
    // ancestor component up to the trusted root and requires each one to
    // still be a plain directory (never a symlink), regardless of where a
    // substituted symlink's target points - inside the trusted root or
    // outside it makes no difference, since the caller's expected canonical
    // location was replaced either way. Checked right here, immediately
    // before the rename syscall below, so there is no earlier-check/later-
    // mutation gap for a race to exploit.
    if let Some(trusted) = trusted
        && !trusted.is_empty()
    {
        let destination_confined = entry
            .destination_path
            .parent()
            .is_some_and(|parent| ancestor_chain_is_confined(parent, trusted));
        let source_confined = entry
            .source_path
            .parent()
            .is_some_and(|parent| ancestor_chain_is_confined(parent, trusted));
        if !destination_confined || !source_confined {
            return Err(
                "rollback refused: an ancestor directory has been replaced (e.g. with a \
                 symlink) and is no longer a plain directory confined to the trusted root - \
                 manual recovery required"
                    .to_string(),
            );
        }
    }

    // Every refusal check has passed: only now is the old folder put back
    // (and taken away again if a later step refuses before the file moves).
    let mut recreated: Option<&std::path::Path> = None;
    if let Some(folder) = &recreate {
        std::fs::create_dir(folder).map_err(|error| {
            format!("rollback refused: could not put the game's old folder back ({error})")
        })?;
        recreated = Some(folder.as_path());
    }
    let undo_recreation = |recreated: Option<&std::path::Path>| {
        if let Some(folder) = recreated {
            let _ = std::fs::remove_dir(folder);
        }
    };
    // Bind both parents (O_NOFOLLOW + identity) and rename between the descriptors.
    let no_roots = crate::safe_read::TrustedRoots::none();
    let dirs = match super::dirsync::RenameDirs::open_in(
        &entry.source_path,
        &entry.destination_path,
        trusted.unwrap_or(&no_roots),
    ) {
        Ok(dirs) => dirs,
        Err(error) => {
            undo_recreation(recreated);
            return Err(format!(
                "rollback refused: could not bind the parent directories ({error}); nothing was moved"
            ));
        }
    };
    // A disc set's sheet whose text was rewritten with the new names: the
    // original text goes back just before the file name does (refused when
    // someone changed the sheet since), and is rewritten again if the
    // rename then refuses.
    let sheet = entry.unknown.get(super::sheet_text::SHEET_REWRITE_KEY);
    if let Some(recorded) = sheet
        && let Err(reason) = super::sheet_text::restore_original(&entry.destination_path, recorded)
    {
        undo_recreation(recreated);
        return Err(format!("rollback refused: {reason}"));
    }
    #[cfg(test)]
    BEFORE_REVERSE_RENAME.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    match dirs.rename_noreplace(true) {
        Ok(()) => {
            #[cfg(test)]
            AFTER_REVERSE_RENAME.with(|hook| {
                if let Some(hook) = hook.borrow_mut().take() {
                    hook();
                }
            });
            // Confirm the source was restored with the recorded identity,
            // inside the bound source directory.
            match capture_identity(&dirs.source_entry()) {
                Ok(current)
                    if identity_matches(&entry.identity, &current)
                        || entry
                            .unknown
                            .get(super::sheet_text::SHEET_REWRITE_KEY)
                            .is_some_and(|recorded| {
                                super::sheet_text::is_original(recorded, &current)
                            }) =>
                {
                    // The bound directories must be durable, and still the ones
                    // the paths name, before `RolledBack` may be recorded. A
                    // failure leaves the entry in flight: the file is back at
                    // the original path, so it is never retried nor reported
                    // as unchanged.
                    dirs.sync_and_verify(true).map_err(|error| {
                        IN_FLIGHT_MARK.to_string()
                            + &format!(
                                "the reverse rename completed but its directory entries could \
                                 not be synchronised ({error}); the file is back at the original \
                                 path and the rollback was not recorded - review before any \
                                 further action"
                            )
                    })?;
                    // The game's old folder was put back above, so the renamed
                    // folder this rename created is now empty: remove it, but
                    // only when it is empty (`remove_dir` refuses otherwise,
                    // and anything else in it is never touched).
                    if recreated.is_some()
                        && let Some(new_dir) = entry.destination_path.parent()
                        && Some(new_dir) != entry.source_path.parent()
                    {
                        let _ = std::fs::remove_dir(new_dir);
                    }
                    Ok(())
                }
                // The file has already moved back: never a clean refusal, so the
                // pass stops and reconciliation decides from the filesystem.
                Ok(_) => Err(MOVED_MARK.to_string()
                    + "rollback renamed but the restored source identity does not match"),
                Err(_) => Err(MOVED_MARK.to_string()
                    + "rollback renamed but the restored source path is not readable"),
            }
        }
        Err(error) => {
            if let Some(recorded) = sheet {
                let _ = super::sheet_text::finish_rewrite(&entry.destination_path, recorded);
            }
            undo_recreation(recreated);
            match error {
                NoClobberError::DestinationExists => Err(
                    "rollback refused: the original source path is occupied (no-overwrite)"
                        .to_string(),
                ),
                error => Err(format!("rollback rename failed: {error}")),
            }
        }
    }
}

/// Whether every ancestor of `path`, from `path` itself up to and including
/// whichever trusted root contains it, is a plain directory - never a
/// symlink. Uses `symlink_metadata` (never follows the final component of
/// each ancestor), so a substituted symlink is caught by its own file type
/// rather than by comparing where it happens to resolve to; this is why an
/// inside-root and an outside-root substitution are refused identically.
/// `path` must be literally contained in one of `trusted`'s roots (a
/// `starts_with` prefix match on the recorded, non-canonical path) or this
/// returns `false` immediately - a path outside every trusted root was
/// never safe to rename into/out of in the first place.
fn ancestor_chain_is_confined(path: &Path, trusted: &TrustedRoots) -> bool {
    let Some(root) = trusted
        .roots()
        .iter()
        .find(|root| path.starts_with(root.as_path()))
    else {
        return false;
    };
    let mut current = path;
    loop {
        match std::fs::symlink_metadata(current) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            _ => return false,
        }
        if current == root.as_path() {
            return true;
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => return false,
        }
    }
}

/// Test-only, per-thread: invoked with the number of entries reversed so far
/// immediately after each reversal. It lets a test cancel at an exact point
/// instead of racing a second thread against the rollback worker. Compiled out
/// of production builds.
#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_REVERSE_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static AFTER_REVERSE_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static AFTER_REVERSAL: std::cell::RefCell<Option<Box<dyn FnMut(usize)>>> =
        const { std::cell::RefCell::new(None) };
    pub(super) static AFTER_JOURNAL_VALIDATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

/// Test hook: `hook` runs with the number of files put back so far.
#[cfg(test)]
pub(crate) fn set_after_reversal_hook(hook: Option<Box<dyn FnMut(usize)>>) {
    AFTER_REVERSAL.with(|slot| *slot.borrow_mut() = hook);
}
