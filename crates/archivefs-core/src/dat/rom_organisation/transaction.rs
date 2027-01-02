//! Building, applying and rolling back organisation transactions.
//!
//! An organisation transaction is a [`RenameTransaction`] whose entries move
//! files (or symlink objects) from their current location to a canonical
//! destination, exactly like a DAT rename - the engine, journal, no-clobber
//! primitive, identity capture, reconcile and rollback are the shared
//! `rename_apply` ones. What is organisation-specific here is thin:
//!
//! - platform **directory creation** under the master ROM root, recorded
//!   durably before it happens and never removing a pre-existing user
//!   directory on rollback;
//! - the **same-filesystem** directory policy (a move into another directory
//!   on the same device) and, for symlink-only mode, permission to move a
//!   symlink *object* without ever dereferencing its target;
//! - honest reporting of partial apply and of rollback directory cleanup.
//!
//! No copy+delete fallback exists: if the destination is on a different
//! filesystem the mutation is refused before anything happens.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::safe_read::TrustedRoots;

use crate::dat::rename_apply::executor::{
    ApplyError, ApplyExecution, ApplyOutcome, apply_transaction,
};
use crate::dat::rename_apply::identity::capture_identity;
use crate::dat::rename_apply::journal::write_journal;
use crate::dat::rename_apply::model::{
    EntryState, ObjectKind, RenameTransaction, TransactionEntry, TransactionOperation,
    TransactionState,
};
use crate::dat::rename_apply::preflight::DirectoryPolicy;
use crate::dat::rename_apply::rollback::{RollbackOutcome, rollback_transaction};
use crate::dat::single_archive_rename::{self, SingleArchive, TitleOnly};

use crate::dat::rom_organisation::model::{
    OrganisationMode, OrganisationPlan, OrganisationPlanEntry, OrganisationStatus,
};

/// Whether `transaction` was produced by the ROM Organisation page's rename or
/// move workflow: the plain rename workflow, every entry a `RenameMove`, and
/// every entry carrying the exact catalogue binding Apply seals before any
/// mutation. Link, copy, replacement, MAME, repair and PBP records never
/// qualify, so a foreign journal cannot be opened as an Organisation Undo.
pub fn is_organisation_transaction(transaction: &RenameTransaction) -> bool {
    !transaction.entries.is_empty()
        && crate::dat::rename_apply::seal::workflow_of(transaction) == "rename_apply"
        && transaction.entries.iter().all(|entry| {
            matches!(entry.operation, TransactionOperation::RenameMove)
                && (entry.unknown.contains_key("organisation_catalogue_v1")
                    || entry
                        .unknown
                        .contains_key(crate::database::organisation_paths::COMPANION_KEY)
                    || entry
                        .unknown
                        .contains_key(crate::database::organisation_paths::UNCATALOGUED_KEY)
                    || entry
                        .unknown
                        .contains_key(crate::database::organisation_paths::SAVE_KEY))
        })
}

/// Loads, for an Undo selected from History, the exact journal of
/// `history.transaction_id`, and returns it only when all of these hold: the
/// journal is a plain file whose independent seal verifies; it records the
/// same transaction id; it is an Organisation transaction; and it is
/// byte-for-byte the record History holds (so a journal changed since History
/// read it is refused). Read-only. Opening grants no authority by itself: the
/// shared rollback re-verifies the seal and fences every write again.
pub fn open_history_transaction_for_undo(
    journal_dir: &Path,
    history: &RenameTransaction,
) -> Result<RenameTransaction, String> {
    use crate::dat::rename_apply::{journal_path, read_journal, seal};
    let id = history.transaction_id.as_str();
    let path = journal_path(journal_dir, id)
        .ok_or_else(|| format!("{id} is not a valid transaction id."))?;
    // Compact-format records are written and undone only through their own
    // recovery authority, never the seal store this route verifies against.
    #[cfg(target_os = "linux")]
    if crate::dat::rename_apply::uses_compact_recovery_format(journal_dir, id) {
        return Err(format!(
            "{id} uses, or cannot be shown to avoid, the compacted recovery format, which is undone only through its own recovery route. It was not opened for Organisation Undo. Nothing was changed."
        ));
    }
    let check = seal::verify(journal_dir, id);
    if !check.trusted() {
        return Err(check.refusal().unwrap_or_else(|| {
            format!("The journal for {id} could not be verified, so it was not opened for Undo.")
        }));
    }
    let journal = read_journal(&path)
        .map_err(|error| format!("The journal for {id} could not be read: {error}"))?;
    if journal.transaction_id != id {
        return Err(format!(
            "The journal found for {id} records {} instead.",
            journal.transaction_id
        ));
    }
    if !is_organisation_transaction(&journal) {
        return Err(format!(
            "{id} is not a ROM Organisation rename or move, so it cannot be undone from this page."
        ));
    }
    if seal::digest(&journal) != seal::digest(history) {
        return Err(format!(
            "The journal for {id} no longer matches the record History holds. It was not opened for Undo."
        ));
    }
    Ok(journal)
}

/// Whether an unfinished Undo of `transaction_id` can safely be left to
/// History, so the page may move on to another one. Only for plain renames
/// whose journal verifies, where nothing was interrupted and each file is
/// where the record allows. Anything else keeps the page held.
pub fn undo_can_wait_in_history(journal_dir: &Path, transaction_id: &str) -> bool {
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    journals
        .iter()
        .find(|journal| journal.transaction_id == transaction_id)
        .and_then(|found| open_history_transaction_for_undo(journal_dir, found).ok())
        .is_some_and(|journal| plain_renames_all_settled(&journal))
}

/// The record-and-files half of [`undo_can_wait_in_history`]. Looks at file
/// metadata only and changes nothing.
fn plain_renames_all_settled(transaction: &RenameTransaction) -> bool {
    use crate::dat::rename_apply::model::{EntryState, TransactionOperation, TransactionState};
    #[cfg(unix)]
    let transaction = &*crate::dat::rename_apply::drive_number::with_numbers_now(transaction);
    // Sheets, saves, moved folders and adopted links need their companions.
    let companions = [
        crate::database::organisation_paths::SAVE_KEY,
        crate::dat::rename_apply::sheet_text::SHEET_REWRITE_KEY,
        crate::dat::rename_apply::model::RECREATE_SOURCE_DIR_KEY,
        crate::dat::rename_apply::dirsync::HARDLINK_QUARANTINE_KEY,
        crate::dat::rename_apply::executor::LINK_ADOPTED_KEY,
    ];
    matches!(
        transaction.state,
        TransactionState::Applied | TransactionState::RollbackFailed
    ) && crate::dat::rename_apply::rollback::undo_groups(transaction)
        .iter()
        .all(Option::is_none)
        && transaction.entries.iter().all(|entry| {
            entry.operation == TransactionOperation::RenameMove
                && matches!(
                    entry.state,
                    EntryState::Applied
                        | EntryState::RollbackFailed
                        | EntryState::RolledBack
                        | EntryState::Skipped
                        | EntryState::Planned
                )
                && !companions
                    .iter()
                    .any(|key| entry.unknown.contains_key(*key))
                && at_one_name_or_neither(entry)
        })
}

/// The recorded file is at exactly one of the entry's two names, or neither
/// name holds anything. Another file under the other name is allowed: the
/// Undo never overwrites it.
fn at_one_name_or_neither(entry: &crate::dat::rename_apply::model::TransactionEntry) -> bool {
    let mut present = 0;
    let mut recorded = 0;
    for path in [&entry.source_path, &entry.destination_path] {
        let found = match std::fs::symlink_metadata(path) {
            Ok(found) => found,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            // Unreadable is not the same as absent.
            Err(_) => return false,
        };
        present += 1;
        let modified = found
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_secs() as i64);
        #[cfg(unix)]
        let same_object = {
            use std::os::unix::fs::MetadataExt;
            found.ino() == entry.identity.ino && found.dev() == entry.identity.dev
        };
        #[cfg(not(unix))]
        let same_object = true;
        if same_object
            && found.len() == entry.identity.size_bytes
            && modified == Some(entry.identity.modified_unix)
        {
            recorded += 1;
        }
    }
    recorded == 1 || present == 0
}

/// Why `transaction_id` must not be undone yet: a later rename whose Undo is
/// unfinished still needs one of the same files or names. `None` when nothing
/// overlaps. Only later renames count, so there is always one to finish first.
pub fn undo_overlap_refusal(journal_dir: &Path, transaction_id: &str) -> Option<String> {
    use crate::dat::rename_apply::model::{EntryState, TransactionState};
    use crate::dat::rom_organisation::game_rename::rename_group_of;
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let target = journals
        .iter()
        .find(|journal| journal.transaction_id == transaction_id)?;
    let group = |journal: &RenameTransaction| rename_group_of(journal).map(|g| g.id);
    let order =
        |journal: &RenameTransaction| (journal.created_at_unix, journal.transaction_id.clone());
    let steps: Vec<&RenameTransaction> = journals
        .iter()
        .filter(|journal| {
            journal.transaction_id == transaction_id
                || (group(target).is_some() && group(journal) == group(target))
        })
        .collect();
    let newest_step = steps.iter().map(|step| order(step)).max()?;
    let touched: BTreeSet<&Path> = steps
        .iter()
        .flat_map(|step| &step.entries)
        .filter(|entry| entry.state != EntryState::RolledBack)
        .flat_map(|entry| {
            [
                entry.source_path.as_path(),
                entry.destination_path.as_path(),
            ]
        })
        .collect();
    for other in &journals {
        let unfinished = match other.state {
            TransactionState::RollbackFailed => true,
            // Interrupted or failed part way. One that changed nothing does
            // not block.
            TransactionState::Applying
            | TransactionState::RollingBack
            | TransactionState::ApplyFailed => {
                !crate::dat::rom_organisation::game_rename::never_changed(other)
            }
            TransactionState::Applied => other
                .entries
                .iter()
                .any(|entry| entry.state == EntryState::RolledBack),
            _ => false,
        };
        if !unfinished || order(other) <= newest_step || !is_organisation_transaction(other) {
            continue;
        }
        let shared = other
            .entries
            .iter()
            .filter(|entry| {
                matches!(
                    entry.state,
                    EntryState::Applied
                        | EntryState::Applying
                        | EntryState::RollingBack
                        | EntryState::RollbackFailed
                )
            })
            .find(|entry| {
                touched.contains(entry.source_path.as_path())
                    || touched.contains(entry.destination_path.as_path())
            });
        if let Some(entry) = shared {
            return Some(format!(
                "A later rename did not finish and needs the same file or name ({}). Finish its Undo first, then undo this one. Nothing was changed.",
                entry.original_basename
            ));
        }
    }
    None
}

/// Why Undo would be misleading for `transaction`, or `None` when it still
/// has something to reverse or reconcile.
pub fn undo_blocker(transaction: &RenameTransaction) -> Option<String> {
    // Undo also removes empty platform directories this transaction created.
    let actionable = transaction.applied_count() > 0
        || !transaction.created_directories.is_empty()
        || transaction
            .entries
            .iter()
            .any(TransactionEntry::blocks_full_rollback);
    if transaction.state == TransactionState::RolledBack {
        return Some(if transaction.is_fully_rolled_back() {
            "This organisation was already undone. There is nothing left to undo.".into()
        } else {
            "The journal says this was rolled back, but an entry is recorded otherwise. Undo would change nothing; review the journal before any further action.".into()
        });
    }
    (!actionable)
        .then(|| "This transaction records no applied changes, so there is nothing to undo.".into())
}

/// Builds the transaction for the approved Suggested entries of a plan.
///
/// Read-only and side-effect free: it captures each source's identity and
/// plans which canonical platform directories may need to be created, but
/// writes no journal and mutates nothing.
pub fn build_organisation_transaction(
    plan: &OrganisationPlan,
    approved_sources: &BTreeSet<String>,
    generation: u64,
) -> Result<RenameTransaction, String> {
    build_organisation_transaction_cancellable(
        plan,
        approved_sources,
        generation,
        &std::sync::atomic::AtomicBool::new(false),
    )
}

/// The refusal when Apply is cancelled while it is still reading files:
/// nothing has been changed or journalled at that point.
/// What the builder says when nothing approved is left to rename.
pub const NO_APPROVED_ENTRIES: &str = "no approved Suggested entries in the plan";

pub const BUILD_CANCELLED: &str = "the apply was cancelled before any file was changed";

/// Whether this plan entry would give a 7z or RAR (by name or by content) another
/// file name: such an entry is never part of a built transaction. One archive
/// that was `confirmed` (only shown, for a preview) may have it.
pub(super) fn entry_keeps_its_name(entry: &OrganisationPlanEntry, confirmed: bool) -> bool {
    entry.destination_path.file_name() != entry.source_path.file_name()
        && !entry.is_single_archive(confirmed)
        && crate::dat::rename_policy::name_policy_for(&entry.source_path, entry.platform.as_deref())
            == crate::dat::rename_policy::NamePolicy::KeepsItsName
}

/// The rows of a bulk rename that would give a 7z or RAR another name.
fn renamed_archives(plan: &OrganisationPlan) -> impl Iterator<Item = usize> + '_ {
    let rename = plan.mode == super::model::OrganisationMode::RenameInPlace;
    let rows = plan.entries.iter().enumerate();
    rows.filter(move |(_, entry)| {
        rename
            && entry.status == OrganisationStatus::Suggested
            && entry.destination_path.file_name() != entry.source_path.file_name()
            && single_archive_rename::may_ask(&entry.source_path)
    })
    .map(|(at, _)| at)
}

/// Bulk rename preview: the 7z and RAR rows the library's own records allow
/// are marked; every other one says why only its title may change. Without
/// this step none is renamed. For a worker thread.
pub fn show_bulk_archives(
    plan: &mut OrganisationPlan,
    database: &crate::Database,
) -> Result<(), String> {
    let rows: Vec<usize> = renamed_archives(plan).collect();
    if rows.is_empty() {
        return Ok(());
    }
    let read = |error| format!("could not read the library: {error}");
    let ids = database.archive_path_lookup().map_err(read)?;
    let mounts = crate::dat::archive_mounts::ArchiveMounts::load();
    for at in rows {
        let entry = &mut plan.entries[at];
        let said = match ids.find(&entry.source_path).map_err(read)? {
            Some(id) => single_archive_rename::known(database, id, &entry.source_path, &mounts)
                .map_err(read)?,
            None => Err(TitleOnly::NotIdentified),
        };
        match (said, &mut entry.deferred_capture) {
            (Ok(()), Some(deferred)) => deferred.single_archive = Some(SingleArchive::Shown),
            (said, _) => {
                let why = said.err().unwrap_or(TitleOnly::NotIdentified);
                entry.status = OrganisationStatus::Unsupported;
                entry.reason = Some(why.refusal());
            }
        }
    }
    Ok(())
}

/// Bulk rename Apply: every approved 7z and RAR is looked at again, inside
/// and out. Those that pass are marked in `plan`; the others are returned with
/// why, stay unmarked and so keep their names, and the rest go on.
pub fn confirm_bulk_archives(
    plan: &mut OrganisationPlan,
    approved_sources: &BTreeSet<String>,
    database: &crate::Database,
    cancel: &AtomicBool,
) -> Result<Vec<(PathBuf, TitleOnly)>, String> {
    let rows: Vec<usize> = renamed_archives(plan)
        .filter(|&at| {
            let entry = &plan.entries[at];
            entry.is_single_archive(false)
                && approved_sources.contains(entry.source_path.to_string_lossy().as_ref())
        })
        .collect();
    let mut kept = Vec::new();
    if rows.is_empty() {
        return Ok(kept);
    }
    let read = |error| format!("could not read the library: {error}");
    let ids = database.archive_path_lookup().map_err(read)?;
    let mounts = crate::dat::archive_mounts::ArchiveMounts::load();
    for at in rows {
        let entry = &mut plan.entries[at];
        let id = ids.find(&entry.source_path).map_err(read)?;
        let said = match (id, entry.platform.as_deref()) {
            (Some(id), Some(platform)) => single_archive_rename::may_rename(
                database,
                id,
                &entry.source_path,
                platform,
                &mounts,
                cancel,
            )
            .map_err(read)?,
            _ => Err(TitleOnly::NotIdentified),
        };
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(BUILD_CANCELLED.into());
        }
        match (said, &mut entry.deferred_capture) {
            (Ok(()), Some(deferred)) => deferred.single_archive = Some(SingleArchive::Confirmed),
            (said, _) => kept.push((
                entry.source_path.clone(),
                said.err().unwrap_or(TitleOnly::NotIdentified),
            )),
        }
    }
    Ok(kept)
}

/// The approved games of `plan` that keep their file name because they are a 7z
/// or RAR (decided as at Apply: by name and content). They are not in the
/// transaction, and nothing that follows a rename (saves, playlists) may move.
pub fn kept_file_names(
    plan: &OrganisationPlan,
    approved_sources: &BTreeSet<String>,
) -> Vec<PathBuf> {
    plan.entries
        .iter()
        .filter(|entry| entry.status == OrganisationStatus::Suggested)
        .filter(|entry| {
            approved_sources.contains(&entry.source_path.to_string_lossy().into_owned())
        })
        .filter(|entry| entry_keeps_its_name(entry, true))
        .map(|entry| entry.source_path.clone())
        .collect()
}

/// [`build_organisation_transaction`], checking `cancel` before each file it
/// reads, so cancelling Apply during its (possibly rate-limited) read of every
/// approved file takes effect at the next file, not after the last one.
pub fn build_organisation_transaction_cancellable(
    plan: &OrganisationPlan,
    approved_sources: &BTreeSet<String>,
    generation: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<RenameTransaction, String> {
    build_transaction(plan, approved_sources, generation, cancel, true)
}

/// Without `read`, a file its preview did not read is not read here either:
/// its entry has no content proof, so nothing can be applied from it. Only
/// for checking a preview against the library.
fn build_transaction(
    plan: &OrganisationPlan,
    approved_sources: &BTreeSet<String>,
    generation: u64,
    cancel: &std::sync::atomic::AtomicBool,
    read: bool,
) -> Result<RenameTransaction, String> {
    crate::dat::rename_apply::executor::validate_classifier_version(Some(&plan.classifier_version))
        .map_err(|error| error.to_string())?;
    if generation != plan.generation {
        return Err(format!(
            "the organisation plan is stale (generation {}; current {generation}); regenerate it",
            plan.generation
        ));
    }
    // A disc set moves whole or not at all: refused before anything else.
    super::disc_sets::refuse_partial_disc_sets(plan, approved_sources)?;
    let mut entries = Vec::new();
    for entry in plan
        .entries
        .iter()
        .filter(|entry| entry.status == OrganisationStatus::Suggested)
    {
        if !approved_sources.contains(&entry.source_path.to_string_lossy().into_owned()) {
            continue;
        }
        if entry.destination_path.as_os_str().is_empty() {
            continue;
        }
        // Forward renames only (never undo or recovery): an old preview or a
        // saved approval renames no 7z or RAR, by name or by content. The
        // other files of the batch go through.
        if entry_keeps_its_name(entry, read) {
            continue;
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(BUILD_CANCELLED.into());
        }
        let identity = match &entry.deferred_capture {
            // Evidence-first preview: read the file now, once. The journal
            // binds exactly the bytes whose SHA-1 was just compared.
            Some(deferred) if read => capture_deferred(entry, deferred)?,
            Some(_) => entry.source_identity.clone().ok_or_else(|| {
                "the organisation preview has no source identity; regenerate it".to_string()
            })?,
            None => {
                let identity = entry.source_identity.clone().ok_or_else(|| {
                    "the organisation preview has no source identity; regenerate it".to_string()
                })?;
                let current = capture_identity(&entry.source_path).map_err(|e| e.to_string())?;
                if !crate::dat::rename_apply::identity::identity_matches(&identity, &current) {
                    return Err(format!(
                        "source identity changed since preview: {}; regenerate the plan",
                        entry.source_path.display()
                    ));
                }
                identity
            }
        };
        // Linked-library defence in depth: only a regular file may become a
        // link source, and both the recorded link target and the approved
        // destination root must be absolute so recovery/rollback can trust
        // them verbatim.
        let operation = if plan.mode == OrganisationMode::BuildLinkedLibrary {
            if identity.kind != ObjectKind::RegularFile
                || !entry.source_path.is_absolute()
                || !plan.master_root.is_absolute()
            {
                continue;
            }
            TransactionOperation::CreateSymlink {
                expected_target: entry.source_path.clone(),
                destination_root: plan.master_root.clone(),
            }
        } else {
            TransactionOperation::RenameMove
        };
        let original_basename = entry
            .source_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(proposed_basename) = entry.destination_path.file_name() else {
            continue;
        };
        entries.push(TransactionEntry {
            source_path: entry.source_path.clone(),
            destination_path: entry.destination_path.clone(),
            original_basename,
            proposed_basename: proposed_basename.to_string_lossy().into_owned(),
            identity,
            operation,
            preflight_passed: false,
            preflight_failures: Vec::new(),
            state: EntryState::Planned,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: with_disc_set(entry, match &entry.catalogue_binding {
                Some(binding) => std::collections::BTreeMap::from([(
                    "organisation_catalogue_v1".into(),
                    binding.clone(),
                )]),
                // A disc-set file the library has no row for (a track, a
                // disc of a playlist) moves with its set and has no
                // catalogue path to change; binding refuses it if a row
                // appears at either path.
                None if entry.disc_set.is_some() => std::collections::BTreeMap::from([(
                    crate::database::organisation_paths::COMPANION_KEY.into(),
                    serde_json::json!({"lead": entry.disc_set.as_ref().map(|s| s.to_string_lossy())}),
                )]),
                // An existing link normally has no library row of its own
                // (the game's row is its target, which never moves): it
                // moves with no catalogue path to change. Binding still binds
                // a link that does have a row, and Apply refuses an
                // uncatalogued move once a row exists at either path.
                None if plan.mode == OrganisationMode::OrganiseSymlinkOnly => {
                    std::collections::BTreeMap::from([(
                        crate::database::organisation_paths::UNCATALOGUED_KEY.into(),
                        serde_json::json!(true),
                    )])
                }
                None => Default::default(),
            }),
        });
    }
    if entries.is_empty() {
        return Err(NO_APPROVED_ENTRIES.to_string());
    }
    // `created_directories` is deliberately left empty here. Directories are
    // only ever recorded as EmuWiz-owned *after* `create_dir` succeeds (see
    // `apply_organisation_transaction`), so a pre-existing user directory is
    // never journalled as owned and recovery/rollback can never remove it.
    Ok(RenameTransaction {
        transaction_id: crate::dat::rename_apply::journal::new_transaction_id(
            crate::dat::sources::now_unix(),
        ),
        plan_generation: plan.generation,
        classifier_version: Some(plan.classifier_version.clone()),
        created_at_unix: crate::dat::sources::now_unix(),
        source_scan_root: plan.master_root.to_string_lossy().into_owned(),
        state: TransactionState::Planned,
        entries,
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    })
}

/// Apply-time content check for an evidence-first preview entry: the file
/// must be the same object with the same metadata as at preview, and its
/// SHA-1, read in the same pass as the journal's SHA-256, must equal the raw
/// SHA-1 its current saved catalogue check recorded. Anything else refuses
/// the whole Apply before anything is renamed.
fn capture_deferred(
    entry: &super::model::OrganisationPlanEntry,
    deferred: &super::model::DeferredCapture,
) -> Result<crate::dat::rename_apply::model::ObjectIdentity, String> {
    let path = entry.source_path.display();
    let changed = || format!("source changed since preview: {path}; regenerate the plan");
    let Some(expected_raw_sha1) = &deferred.expected_raw_sha1 else {
        use crate::dat::rename_apply::identity::preview_snapshot;
        let as_previewed =
            || preview_snapshot(&entry.source_path).is_ok_and(|(_, now)| now == deferred.snapshot);
        if !as_previewed() {
            return Err(changed());
        }
        let identity = capture_identity(&entry.source_path).map_err(|_| changed())?;
        return if as_previewed() {
            Ok(identity)
        } else {
            Err(changed())
        };
    };
    let (identity, sha1) = crate::dat::rename_apply::identity::capture_identity_checking_sha1(
        &entry.source_path,
        &deferred.snapshot,
    )
    .map_err(|_| changed())?;
    let actual: String = sha1.iter().map(|byte| format!("{byte:02x}")).collect();
    if actual != *expected_raw_sha1 {
        return Err(format!(
            "{path} no longer matches the catalogue check its new name came from \
             (SHA-1 differs). Nothing was renamed; check the game again."
        ));
    }
    Ok(identity)
}

/// Read-only: bind each Suggested preview to the exact catalogue game and
/// associations it describes. A failed/stale preview must be regenerated.
pub fn prepare_organisation_catalogue(
    plan: &mut OrganisationPlan,
    database: &crate::Database,
) -> Result<(), String> {
    prepare_organisation_catalogue_with_platforms(plan, database, &Default::default())
}

/// A platform correction sealed into a move's catalogue binding: the
/// canonical platform the evidence established and the evidence source
/// (`verified_dat` for a DAT hash, `header_identity` for a calibrated content
/// validator). Committed with the path change; Undo restores the previous
/// assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformCorrection {
    pub platform: String,
    pub source: &'static str,
}

/// [`prepare_organisation_catalogue`] that also seals the given platform
/// corrections, keyed by source path, into the bindings.
pub fn prepare_organisation_catalogue_with_platforms(
    plan: &mut OrganisationPlan,
    database: &crate::Database,
    corrections: &std::collections::BTreeMap<std::path::PathBuf, PlatformCorrection>,
) -> Result<(), String> {
    // A 7z or RAR keeps its file name: the row says so instead of reaching
    // Apply and finding nothing left to do.
    for entry in &mut plan.entries {
        // By file name only: no file is opened while previewing (a library of
        // many thousands). A 7z or RAR under a plain name is found at Apply.
        if entry.status == OrganisationStatus::Suggested
            && entry.destination_path.file_name() != entry.source_path.file_name()
            && !entry.is_single_archive(false)
            && let Some(why) = crate::dat::rename_policy::keeps_its_name_by_name_for(
                &entry.source_path,
                entry.platform.as_deref(),
            )
        {
            entry.status = OrganisationStatus::Unsupported;
            entry.reason = Some(format!(
                "{}: {why}",
                crate::dat::rename_policy::KEEPS_ITS_NAME
            ));
        }
    }
    // Rows blocked after planning (guard, name rules) block their whole set.
    super::disc_sets::hold_disc_sets_together(&mut plan.entries);
    // An evidence-first preview read no file, so it has no content proof to
    // seal into a binding. Its rows are bound at Apply instead
    // ([`bind_organisation_transaction`]), from Apply's own single read.
    // (Rename Games is checked against the library now all the same, so a
    // refusal is said in the preview; [`bind_what_apply_read`] adds the proof.)
    if plan.suggested().any(|entry| {
        let deferred = entry.deferred_capture.as_ref();
        deferred.is_some_and(|deferred| deferred.expected_raw_sha1.is_some())
    }) {
        return Ok(());
    }
    let approved = plan
        .suggested()
        .map(|e| e.source_path.to_string_lossy().into_owned())
        .collect();
    if plan.suggested().next().is_none() {
        return Ok(());
    }
    let never = std::sync::atomic::AtomicBool::new(false);
    let mut transaction = build_transaction(plan, &approved, plan.generation, &never, false)?;
    for entry in &mut transaction.entries {
        if let Some(correction) = corrections.get(&entry.source_path) {
            entry.unknown.insert(
                crate::database::organisation_paths::PLATFORM_CHANGE_KEY.into(),
                serde_json::json!({"platform": correction.platform, "source": correction.source}),
            );
        }
    }
    crate::dat::rename_apply::journal::timed(
        crate::dat::rename_apply::journal::Phase::Bind,
        || crate::database::organisation_paths::bind(&mut transaction, database),
    )?;
    // The first transaction entry for each source, as `iter().find` gave.
    let mut bound_by_source: std::collections::HashMap<&Path, &TransactionEntry> =
        std::collections::HashMap::with_capacity(transaction.entries.len());
    for bound in &transaction.entries {
        bound_by_source
            .entry(bound.source_path.as_path())
            .or_insert(bound);
    }
    for entry in &mut plan.entries {
        if let Some(bound) = bound_by_source.get(entry.source_path.as_path()) {
            entry.catalogue_binding = bound.unknown.get("organisation_catalogue_v1").cloned();
        }
    }
    Ok(())
}

/// Evidence-first Apply: binds each entry of a transaction just built from an
/// evidence-first plan (whose preview left binding to Apply), exactly as
/// [`prepare_organisation_catalogue`] binds a preview: the same checks, with
/// the content proof taken by the read that also compared each file's
/// catalogue SHA-1. [`apply_organisation_transaction`] then validates and
/// seals the bindings as for any other plan. Refuses an entry already bound.
pub fn bind_organisation_transaction(
    transaction: &mut RenameTransaction,
    database: &crate::Database,
) -> Result<(), String> {
    crate::dat::rename_apply::journal::timed(crate::dat::rename_apply::journal::Phase::Bind, || {
        crate::database::organisation_paths::bind(transaction, database)
    })
}

/// For a Rename Games batch whose previews read no file: now that building
/// `transaction` has read each one, its bindings get the content proofs that
/// let the saved catalogue checks move with the games. Refused when the
/// library no longer says what the person was shown.
pub(crate) fn bind_what_apply_read(
    transaction: &mut RenameTransaction,
    plan: &OrganisationPlan,
    database: &crate::Database,
) -> Result<(), String> {
    if plan
        .suggested()
        .any(|entry| entry.deferred_capture.is_some())
    {
        crate::database::organisation_paths::bind_again_with_content(transaction, database)?;
    }
    Ok(())
}

/// Apply an approved organisation with exact catalogue bindings sealed before
/// mutation. The caller must revalidate the preview's platform/destination.
#[allow(clippy::too_many_arguments)]
pub fn apply_organisation_transaction(
    transaction: &mut RenameTransaction,
    approved_sources: &BTreeSet<String>,
    generation: u64,
    trusted: TrustedRoots,
    journal_dir: &Path,
    cancel: &AtomicBool,
    mode: OrganisationMode,
    master_root: &Path,
    database: &crate::Database,
) -> Result<ApplyOutcome, ApplyError> {
    if transaction.state != TransactionState::Planned {
        return Err(ApplyError::Journal(
            "organisation has already started; use recovery or Undo".into(),
        ));
    }
    crate::dat::rename_apply::journal::timed(
        crate::dat::rename_apply::journal::Phase::ValidateBound,
        || crate::database::organisation_paths::validate_bound(transaction, database),
    )
    .map_err(ApplyError::Journal)?;
    // Disc-set checks still current at their files right before the move
    // (metadata only); only these may follow a complete Apply.
    let disc_checks =
        crate::database::organisation_paths::current_disc_set_checks(transaction, false);
    // A game with a prepared copy (see `crate::recovery`) keeps it, and its
    // remembered launch choice, under its new name. Captured before, carried
    // after, only for entries that were really applied; never affects the
    // outcome of the rename itself.
    let prepared = crate::recovery::moves::before(transaction.entries.iter().map(|entry| {
        (
            entry.source_path.as_path(),
            entry.destination_path.as_path(),
        )
    }));
    let outcome = apply_filesystem_organisation_transaction(
        transaction,
        approved_sources,
        generation,
        trusted,
        journal_dir,
        cancel,
        mode,
        master_root,
    )?;
    // An Apply that stopped part-way through a disc set (a file changed or a
    // destination appeared between the checks and the move) puts that set
    // back whole at once, with Undo's own checks; other games are untouched.
    let split = split_disc_sets(transaction);
    let outcome = if split.is_empty() {
        outcome
    } else {
        let repair = crate::dat::rename_apply::rollback_disc_sets(transaction, journal_dir, &split)
            .map_err(ApplyError::Journal)?;
        *transaction = repair.transaction;
        // The repair could not put a set back whole: say so, with where its
        // files are (never reported as a finished Apply).
        let reports = crate::dat::rename_apply::split_disc_set_reports(transaction);
        if !reports.is_empty() {
            // Games that did move keep their prepared copies.
            let moved = transaction.clone();
            crate::recovery::moves::after(prepared, |old, new| {
                moved.entries.iter().any(|entry| {
                    entry.state == crate::dat::rename_apply::model::EntryState::Applied
                        && entry.source_path == old
                        && entry.destination_path == new
                })
            });
            return Err(ApplyError::Journal(
                reports
                    .into_iter()
                    .map(|(_, report)| report)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        }
        crate::dat::rename_apply::ApplyOutcome {
            summary: crate::dat::rename_apply::TransactionSummary::from_transaction(transaction),
            transaction: transaction.clone(),
        }
    };
    crate::recovery::moves::after(prepared, |old, new| {
        outcome.transaction.entries.iter().any(|entry| {
            entry.state == crate::dat::rename_apply::model::EntryState::Applied
                && entry.source_path == old
                && entry.destination_path == new
        })
    });
    // A game held back does not matter to the sets that moved: each check is
    // carried only when every file of its own set was applied.
    let complete = transaction.state == TransactionState::Applied
        && transaction
            .entries
            .iter()
            .all(|entry| matches!(entry.state, EntryState::Applied | EntryState::Skipped));
    if complete {
        crate::database::organisation_paths::carry_disc_set_checks(
            transaction,
            &disc_checks,
            false,
        );
    }
    Ok(outcome)
}

/// Directories the organiser may create and own: one platform folder
/// (`<root>/nes`) or the two-level Unknown folder (`<root>/Unnamed/Unknown`),
/// every component a safe plain name.
const MAX_OWNED_DEPTH: usize = 2;

fn owned_depth(directory: &Path, master_root: &Path) -> Option<usize> {
    use crate::dat::rename_apply::preflight::is_safe_basename;
    let relative = directory.strip_prefix(master_root).ok()?;
    let mut depth = 0;
    for part in relative.components() {
        match part {
            std::path::Component::Normal(name) if is_safe_basename(&name.to_string_lossy()) => {
                depth += 1
            }
            _ => return None,
        }
    }
    (1..=MAX_OWNED_DEPTH).contains(&depth).then_some(depth)
}

fn is_platform_directory_candidate(parent: &Path, master_root: &Path) -> bool {
    owned_depth(parent, master_root).is_some()
}

/// The distinct platform directories an organisation transaction may need to
/// create, derived from the entries' destinations. These are *prospective*
/// only - each becomes owned (and rollback-removable) only once `create_dir`
/// succeeds in `apply_organisation_transaction`.
fn planned_platform_directories(
    transaction: &RenameTransaction,
    master_root: &Path,
) -> Vec<std::path::PathBuf> {
    let mut planned = Vec::new();
    for entry in &transaction.entries {
        if let Some(parent) = entry.destination_path.parent()
            && is_platform_directory_candidate(parent, master_root)
        {
            // Parents first, so `Unnamed` exists before `Unnamed/Unknown`.
            let mut chain: Vec<std::path::PathBuf> = parent
                .ancestors()
                .take_while(|dir| *dir != master_root)
                .map(Path::to_path_buf)
                .collect();
            chain.reverse();
            for dir in chain {
                if !planned.contains(&dir) {
                    planned.push(dir);
                }
            }
        }
    }
    planned
}

/// Re-resolves the current platform identity for every Suggested plan entry
/// against the live database, and re-derives the destination from the same
/// neutral EmuWiz layout identity the preview used.
///
/// Returns `Ok(())` only when nothing changed; otherwise a reason naming the
/// entry that went stale. The GUI calls this immediately before applying, so
/// a platform identity changed by another process (or a changed canonical
/// name / archive destination) is detected and the apply is refused without
/// any mutation. No RomM mapping is consulted: preview and apply agree on the
/// neutral folder by construction.
pub fn revalidate_organisation_plan(
    plan: &OrganisationPlan,
    database_path: &Path,
    canonical_name_for: &dyn Fn(&Path) -> Option<String>,
) -> Result<(), String> {
    use super::plan::{
        OrganisationCandidate, OrganisationPlanRequest, SourceCapture,
        plan_each_candidate_alone_with,
    };

    let database = crate::Database::open_read_only(database_path)
        .map_err(|error| format!("could not open the platform identity database: {error}"))?;
    // Existing links: the approved folders are read again from the library,
    // and each link's game file is checked against them again below.
    let link_roots = if plan.mode == super::model::OrganisationMode::OrganiseSymlinkOnly {
        Some(
            super::link_target::approved_library_roots(&database).map_err(|error| {
                format!("could not read the library's approved folders: {error}")
            })?,
        )
    } else {
        None
    };
    // Read now, for this check only: every archive id in one pass (the path
    // column has no index, so a lookup per entry scanned the whole table),
    // and each destination folder listed once while every entry is still
    // planned on its own, exactly as before. Disc sets are re-planned as a
    // whole, as before. Nothing is reused from the preview.
    let single: Vec<_> = plan.suggested().filter(|e| e.disc_set.is_none()).collect();
    let resolutions = super::rename_guard::LiveResolutions::read_for(&database, single.len());
    let candidates: Vec<OrganisationCandidate> = single
        .iter()
        .map(|entry| OrganisationCandidate {
            source_path: entry.source_path.clone(),
            resolution: resolutions.for_path(
                &super::link_target::identity_path(plan.mode, &entry.source_path),
                plan.generation,
            ),
            canonical_name: canonical_name_for(&entry.source_path),
            content_classification: entry.content_classification.clone(),
            original_metadata: entry.original_metadata.clone(),
        })
        .collect();
    // An evidence-first preview is checked again from metadata too: its
    // content is read once, by the transaction build, after this check.
    let raw_sha1: std::collections::HashMap<std::path::PathBuf, String> = single
        .iter()
        .filter_map(|entry| {
            let deferred = entry.deferred_capture.as_ref()?;
            Some((
                entry.source_path.clone(),
                deferred.expected_raw_sha1.clone()?,
            ))
        })
        .collect();
    // The two kinds never meet in one plan: Rename Games plans without a
    // recorded checksum, the bulk rename always with one.
    debug_assert!(
        raw_sha1.is_empty()
            || !single.iter().any(|entry| {
                let deferred = entry.deferred_capture.as_ref();
                deferred.is_some_and(|deferred| deferred.expected_raw_sha1.is_none())
            })
    );
    let by_metadata = single.iter().any(|entry| {
        let deferred = entry.deferred_capture.as_ref();
        deferred.is_some_and(|deferred| deferred.expected_raw_sha1.is_none())
    });
    let capture = if by_metadata {
        SourceCapture::Metadata
    } else if single.iter().any(|entry| entry.deferred_capture.is_some()) {
        SourceCapture::Snapshot(&raw_sha1)
    } else {
        SourceCapture::Content
    };
    let mut re_entries = plan_each_candidate_alone_with(
        &OrganisationPlanRequest {
            master_root: &plan.master_root,
            mode: plan.mode,
            content_policy: plan.content_policy,
            candidates: &candidates,
            generation: plan.generation,
            unknown_folder: None,
            preferred_folders: None,
            link_target_roots: link_roots.as_deref(),
        },
        capture,
    )
    .into_iter();
    // Same order, first failure and message as the one-entry check.
    let mut disc_sets_checked = BTreeSet::new();
    for entry in plan.suggested() {
        if let Some(sheet) = &entry.disc_set {
            if disc_sets_checked.insert(sheet.clone()) {
                revalidate_disc_set(plan, sheet, &database)?;
            }
            continue;
        }
        let re_entry = re_entries
            .next()
            .ok_or("the organisation could not be checked again")?;
        if entry.deferred_capture.as_ref().map(|d| d.snapshot)
            != re_entry.deferred_capture.as_ref().map(|d| d.snapshot)
        {
            return Err(format!(
                "source changed since preview: {}; regenerate the plan",
                entry.source_path.display()
            ));
        }
        if re_entry.status != super::model::OrganisationStatus::Suggested
            || re_entry.destination_path != entry.destination_path
            || re_entry.platform.as_deref() != entry.platform.as_deref()
            || re_entry.layout_folder != entry.layout_folder
        {
            return Err(stale_entry_message(entry, &re_entry));
        }
    }
    Ok(())
}

/// Why a reviewed entry no longer matches a fresh plan: a destination that
/// now exists is said as such; anything else is a changed identity.
fn stale_entry_message(
    entry: &super::model::OrganisationPlanEntry,
    re_entry: &super::model::OrganisationPlanEntry,
) -> String {
    if re_entry.status == super::model::OrganisationStatus::Conflict
        && re_entry.destination_path == entry.destination_path
    {
        return format!(
            "{} now exists, so {} was not moved there; regenerate the plan",
            entry.destination_path.display(),
            entry.source_path.display()
        );
    }
    format!(
        "the platform identity for {} changed since the plan was generated; regenerate the plan",
        entry.source_path.display()
    )
}

/// The original one-entry-at-a-time revalidation, kept to prove the batched
/// version above reaches the same decision with the same message.
#[cfg(test)]
pub(crate) fn revalidate_organisation_plan_per_entry(
    plan: &OrganisationPlan,
    database_path: &Path,
    canonical_name_for: &dyn Fn(&Path) -> Option<String>,
) -> Result<(), String> {
    use super::plan::{OrganisationCandidate, OrganisationPlanRequest, build_organisation_plan};

    let database = crate::Database::open_read_only(database_path)
        .map_err(|error| format!("could not open the platform identity database: {error}"))?;
    // Existing links: the approved folders are read again from the library,
    // and each link's game file is checked against them again below.
    let link_roots = if plan.mode == super::model::OrganisationMode::OrganiseSymlinkOnly {
        Some(
            super::link_target::approved_library_roots(&database).map_err(|error| {
                format!("could not read the library's approved folders: {error}")
            })?,
        )
    } else {
        None
    };
    let mut disc_sets_checked = BTreeSet::new();
    for entry in plan.suggested() {
        // A disc set is planned as a whole, so it is re-planned as a whole.
        if let Some(sheet) = &entry.disc_set {
            if disc_sets_checked.insert(sheet.clone()) {
                revalidate_disc_set(plan, sheet, &database)?;
            }
            continue;
        }
        let candidate = OrganisationCandidate {
            source_path: entry.source_path.clone(),
            resolution: live_resolution_for(
                &database,
                &super::link_target::identity_path(plan.mode, &entry.source_path),
                plan.generation,
            ),
            canonical_name: canonical_name_for(&entry.source_path),
            content_classification: entry.content_classification.clone(),
            original_metadata: entry.original_metadata.clone(),
        };
        let re_plan = build_organisation_plan(&OrganisationPlanRequest {
            master_root: &plan.master_root,
            mode: plan.mode,
            content_policy: plan.content_policy,
            candidates: std::slice::from_ref(&candidate),
            generation: plan.generation,
            unknown_folder: None,
            preferred_folders: None,
            link_target_roots: link_roots.as_deref(),
        });
        let re_entry = &re_plan.entries[0];
        if re_entry.status != super::model::OrganisationStatus::Suggested
            || re_entry.destination_path != entry.destination_path
            || re_entry.platform.as_deref() != entry.platform.as_deref()
            || re_entry.layout_folder != entry.layout_folder
        {
            return Err(stale_entry_message(entry, re_entry));
        }
    }
    Ok(())
}

/// [`revalidate_organisation_plan`] for one disc set: every file of the set
/// is planned again together from live platform evidence and must get
/// exactly the reviewed folder, platform and set.
fn revalidate_disc_set(
    plan: &OrganisationPlan,
    sheet: &Path,
    database: &crate::Database,
) -> Result<(), String> {
    use super::plan::{
        OrganisationCandidate, OrganisationPlanRequest, build_organisation_plan_reporting,
    };
    let members: Vec<_> = plan
        .entries
        .iter()
        .filter(|entry| entry.disc_set.as_deref() == Some(sheet))
        .collect();
    let candidates: Vec<OrganisationCandidate> = members
        .iter()
        .map(|entry| OrganisationCandidate {
            source_path: entry.source_path.clone(),
            resolution: live_resolution_for(database, &entry.source_path, plan.generation),
            canonical_name: None,
            content_classification: entry.content_classification.clone(),
            original_metadata: entry.original_metadata.clone(),
        })
        .collect();
    let mut ignore = |_: crate::job_progress::JobProgress| {};
    let mut reporter = crate::job_progress::ProgressReporter::new(&mut ignore);
    let re_plan = build_organisation_plan_reporting(
        &OrganisationPlanRequest {
            master_root: &plan.master_root,
            mode: plan.mode,
            content_policy: plan.content_policy,
            candidates: &candidates,
            generation: plan.generation,
            unknown_folder: None,
            preferred_folders: None,
            link_target_roots: None,
        },
        None,
        &mut reporter,
    )
    .ok_or("the disc set could not be checked again")?;
    for entry in members {
        let same = re_plan.entries.iter().any(|re_entry| {
            re_entry.source_path == entry.source_path
                && re_entry.status == entry.status
                && re_entry.destination_path == entry.destination_path
                && re_entry.platform == entry.platform
                && re_entry.layout_folder == entry.layout_folder
                && re_entry.disc_set == entry.disc_set
        });
        if !same {
            return Err(format!(
                "the disc set of {} changed since the plan was generated (its files, sheets or platform); regenerate the plan",
                sheet.display()
            ));
        }
    }
    Ok(())
}

pub(super) fn live_resolution_for(
    database: &crate::Database,
    source: &Path,
    generation: u64,
) -> crate::platform::identity::PlatformIdentityResolution {
    match database
        .find_archive_id_by_absolute_path(source)
        .ok()
        .flatten()
    {
        Some(archive_id) => {
            let evidence = database
                .current_platform_identity_evidence(archive_id, generation)
                .ok()
                .unwrap_or_default();
            crate::platform::identity::resolve_platform_identity(generation, evidence)
        }
        None => playlist_disc_resolution(database, source, generation),
    }
}

/// A playlist the scan never registered (a scan lists only the discs) takes
/// the platform of the first library disc it names; anything else that is not
/// in the library stays `Unknown`.
pub(super) fn playlist_disc_resolution(
    database: &crate::Database,
    source: &Path,
    generation: u64,
) -> crate::platform::identity::PlatformIdentityResolution {
    use super::disc_sets::{SheetKind, is_plain_reference, read_references, sheet_kind};
    if let (Some(SheetKind::Playlist), Some(folder)) = (sheet_kind(source), source.parent()) {
        for reference in read_references(source, SheetKind::Playlist).unwrap_or_default() {
            if !is_plain_reference(&reference) {
                continue;
            }
            let disc = folder.join(&reference);
            if let Ok(Some(archive_id)) = database.find_archive_id_by_absolute_path(&disc) {
                let evidence = database
                    .current_platform_identity_evidence(archive_id, generation)
                    .ok()
                    .unwrap_or_default();
                return crate::platform::identity::resolve_platform_identity(generation, evidence);
            }
        }
    }
    crate::platform::identity::PlatformIdentityResolution::Unknown { generation }
}

/// Applies an organisation transaction.
///
/// Ordering is the same as rename-apply: durable journal of intent first,
/// then the platform directories this transaction proves it created, then the
/// shared executor's per-entry Applying checkpoint + no-clobber move. A
/// cancellation before any file mutation leaves zero file mutations.
///
/// # Directory ownership contract
///
/// A directory is appended to `transaction.created_directories` **only after
/// `create_dir` succeeds**, and the journal is rewritten durably immediately
/// afterwards. A directory that already exists is never recorded as owned, so
/// a pre-existing user directory can never be removed by rollback. If the
/// process crashes after a `create_dir` but before the ownership journal
/// write, the directory is unproven: recovery conservatively leaves it alone
/// rather than deleting it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_filesystem_organisation_transaction(
    transaction: &mut RenameTransaction,
    approved_sources: &BTreeSet<String>,
    generation: u64,
    trusted: TrustedRoots,
    journal_dir: &Path,
    cancel: &AtomicBool,
    mode: OrganisationMode,
    master_root: &Path,
) -> Result<ApplyOutcome, ApplyError> {
    // Live from the first Applying journal write, before the shared engine.
    let _live = crate::dat::rename_apply::journal::mark_transaction_live(
        journal_dir,
        &transaction.transaction_id,
    )
    .map_err(crate::dat::rename_apply::ApplyError::Journal)?;
    crate::dat::rename_apply::executor::validate_classifier_version(
        transaction.classifier_version.as_deref(),
    )?;
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(ApplyError::Cancelled);
    }

    // Record durable intent before creating any directory or moving anything.
    // At this point `created_directories` is empty, so a crash here cannot
    // claim ownership of any directory.
    transaction.state = TransactionState::Applying;
    write_journal(journal_dir, transaction)
        .map_err(|error| ApplyError::Journal(error.to_string()))?;

    // The platform directories this transaction may need, derived from the
    // entries' destinations (never persisted as owned up front).
    let planned = planned_platform_directories(transaction, master_root);

    // Create only the platform directories that do not already exist. Each one
    // is appended to `created_directories` and journalled durably as soon as
    // `create_dir` succeeds, so the persisted ownership claim and the on-disk
    // directory are as close as the filesystem allows.
    for directory in &planned {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        match std::fs::symlink_metadata(directory) {
            Ok(_) => {
                // Already present (or appeared concurrently): pre-existing,
                // never ours.
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::create_dir(directory) {
                    Ok(()) => {
                        transaction.created_directories.push(directory.clone());
                        write_journal(journal_dir, transaction).map_err(|journal_error| {
                            ApplyError::Journal(journal_error.to_string())
                        })?;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        // Appeared concurrently; pre-existing, not ours.
                    }
                    Err(error) => {
                        transaction.state = TransactionState::ApplyFailed;
                        write_journal(journal_dir, transaction).map_err(|journal_error| {
                            ApplyError::Journal(journal_error.to_string())
                        })?;
                        return Err(ApplyError::Journal(format!(
                            "could not create platform directory {}: {error}",
                            directory.display()
                        )));
                    }
                }
            }
            Err(_) => {
                transaction.state = TransactionState::ApplyFailed;
                write_journal(journal_dir, transaction)
                    .map_err(|journal_error| ApplyError::Journal(journal_error.to_string()))?;
                return Err(ApplyError::Journal(format!(
                    "could not inspect platform directory {}",
                    directory.display()
                )));
            }
        }
    }

    // Batch preflight immediately before the shared executor runs, so a
    // pre-existing conflict (identity changed, destination appeared, stale
    // generation) is rejected cleanly: the freshly created platform
    // directories are removed again and the failure is journaled, leaving no
    // orphaned mutation. The shared executor re-preflights a moment later for
    // the race window; any directories it would then leave are recorded in
    // the journal and recoverable.
    let destinations =
        crate::dat::rename_apply::preflight::batch_destinations(&transaction.entries);
    let preflight_options = crate::dat::rename_apply::preflight::PreflightOptions {
        plan_generation: transaction.plan_generation,
        current_generation: generation,
        approved_paths: approved_sources,
        trusted: &trusted,
        batch_destinations: &destinations,
        directory_policy: DirectoryPolicy::SameFilesystem,
        allow_symlink_source: mode == OrganisationMode::OrganiseSymlinkOnly,
    };
    let mut hard_conflicts: Vec<(std::path::PathBuf, Vec<String>)> = Vec::new();
    for entry in &mut transaction.entries {
        if let Err(failures) =
            crate::dat::rename_apply::preflight::run_preflight(entry, &preflight_options)
        {
            let reasons: Vec<String> = failures.iter().map(|f| f.reason()).collect();
            entry.preflight_failures = reasons.clone();
            entry.preflight_passed = false;
            hard_conflicts.push((entry.source_path.clone(), reasons));
        }
    }
    if !hard_conflicts.is_empty() {
        // Clean up only the directories this call created (all empty) and
        // journal the failure so recovery does not resurface them.
        let created = transaction.created_directories.clone();
        for directory in created.iter().rev() {
            let _ = std::fs::remove_dir(directory);
        }
        transaction.created_directories = Vec::new();
        transaction.state = TransactionState::ApplyFailed;
        write_journal(journal_dir, transaction)
            .map_err(|error| ApplyError::Journal(error.to_string()))?;
        return Err(ApplyError::HardConflicts(hard_conflicts));
    }

    // The shared executor runs the same preflight (trusted roots, safe
    // basenames, destination-not-exists, case-fold, batch collisions, stale
    // generation, identity re-check), the same Applying checkpoint and the
    // same no-clobber move.
    apply_transaction(&mut ApplyExecution {
        transaction,
        approved_paths: approved_sources.clone(),
        current_generation: generation,
        trusted,
        journal_dir: journal_dir.to_path_buf(),
        hard_conflict_mode: crate::dat::rename_apply::executor::HardConflictMode::AbortAll,
        cancel,
        directory_policy: DirectoryPolicy::SameFilesystem,
        allow_symlink_source: mode == OrganisationMode::OrganiseSymlinkOnly,
    })
}

/// The outcome of rolling back an organisation transaction: the shared
/// rollback of the moved entries, plus which platform directories this
/// transaction created were removed and which could not be removed (they
/// still exist, possibly because they are no longer empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganisationRollbackOutcome {
    pub rollback: RollbackOutcome,
    /// Directories this transaction created that were removed (still empty).
    pub directories_removed: Vec<std::path::PathBuf>,
    /// Directories this transaction created that remain (not empty, or not
    /// removable). Never a pre-existing user directory.
    pub directories_remaining: Vec<std::path::PathBuf>,
    /// Hidden link tombstones retired after a complete Undo, and any kept.
    pub tombstones: super::tombstones::TombstoneCleanup,
    /// Games left as they are (RetroArch, or a save made since that cannot
    /// come along), one each with why; a later Undo still covers them.
    pub kept_for_retroarch: Vec<super::game_rename::HeldGame>,
    /// The destinations of the entries kept that way.
    pub kept_paths: std::collections::BTreeSet<std::path::PathBuf>,
    /// RetroArch was open and EmuWiz could not tell which game it had.
    pub retroarch_notice: Option<&'static str>,
}

/// Rolls back an organisation transaction: the entry moves via the shared
/// rollback engine, then any platform directories this transaction created
/// that are now empty. A pre-existing user directory is never removed, and a
/// directory is only removed when it is empty and sits exactly one level
/// beneath the configured master ROM root.
pub fn rollback_organisation_transaction(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    master_root: &Path,
) -> Result<OrganisationRollbackOutcome, String> {
    // An Undo the person chose: from its start the rename is not offered for
    // finishing any more; when no game went back (refused, or every game was
    // held) and some still have their new names, it is again. The put-back of
    // a run that failed is part of that run and decides nothing.
    let open = super::bulk_request::close_for_undo(journal_dir, transaction)?;
    let put_back = |transaction: &RenameTransaction| {
        transaction
            .entries
            .iter()
            .filter(|entry| entry.state == crate::dat::rename_apply::model::EntryState::RolledBack)
            .count()
    };
    let before = put_back(transaction);
    let result = rollback_organisation_transaction_leaving(
        transaction,
        journal_dir,
        cancel,
        master_root,
        &BTreeSet::new(),
    );
    if let Some(request) = open
        && put_back(transaction) == before
        && super::bulk_request::any_renamed(journal_dir, &request.id)
    {
        let _ = request.save(journal_dir);
    }
    result
}

/// [`rollback_organisation_transaction`] of only some games: every entry whose
/// new path is in `leave` stays exactly as it is, renamed and covered by a
/// later Undo. `leave` holds whole games (a game, its saves and its set).
pub(crate) fn rollback_organisation_transaction_leaving(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    cancel: &AtomicBool,
    master_root: &Path,
    leave: &BTreeSet<PathBuf>,
) -> Result<OrganisationRollbackOutcome, String> {
    // Two Undos of the same transaction (a double click, or two windows) must
    // not race each other's journal fence and seal: both could fail closed and
    // leave a healthy transaction needing a reviewed recovery. The second waits
    // and then judges the journal the first left.
    let _serial =
        crate::dat::rename_apply::journal::serialise_undo(journal_dir, &transaction.transaction_id);
    let _live = crate::dat::rename_apply::journal::mark_transaction_live(
        journal_dir,
        &transaction.transaction_id,
    )?;
    // Judged from the journal as it is now that this Undo holds the lock. The
    // sealed journal is authoritative and the caller's copy only a cache (as
    // the journal fence treats it): a differing copy (History's, read before;
    // a step that failed before its journal write; another Undo that finished
    // first) is replaced by the journal once its seal is verified. A journal
    // the seal does not vouch for is refused with the seal's own reason.
    if let Some(path) =
        crate::dat::rename_apply::journal::journal_path(journal_dir, &transaction.transaction_id)
        && let Ok(current) = crate::dat::rename_apply::journal::read_journal(&path)
        && current != *transaction
    {
        let check =
            crate::dat::rename_apply::seal::verify(journal_dir, &transaction.transaction_id);
        if !check.trusted() {
            return Err(check.refusal().unwrap_or_else(|| {
                crate::dat::rename_apply::rollback::integrity_lost("unverifiable")
            }));
        }
        *transaction = current;
    }
    // First of all, or every file on a drive that got another number would look
    // changed to the save checks below.
    #[cfg(unix)]
    crate::dat::rename_apply::rollback::put_drive_numbers_on_record(transaction, journal_dir)?;
    // Anything EmuWiz ended in the middle of is settled from the disk before
    // the save checks: a save that moved and was played since is then
    // Applied, and the checks below take the newest save back with its game
    // (or hold it) like any save played after a rename.
    if transaction.entries.iter().any(|entry| {
        matches!(
            entry.state,
            crate::dat::rename_apply::model::EntryState::Applying
                | crate::dat::rename_apply::model::EntryState::RollingBack
        )
    }) {
        crate::dat::rename_apply::reconcile::reconcile_owned(transaction, journal_dir)?;
    }
    // O8: never while RetroArch may write saves this Undo takes back; a game
    // it has loaded, or with progress made since, stays as it is. Saves made
    // since and saves changed by playing are recorded first, so every later
    // check (and the engine) judges the files as they are now.
    let mut first_save = super::game_rename::first_save_on_undo(
        transaction,
        &super::game_rename::live_save_locations(),
    )?;
    if !leave.is_empty() {
        // Nothing of a game that stays is looked after here: its newer saves
        // are its next Undo's to carry.
        let staying: BTreeSet<&Path> = transaction
            .entries
            .iter()
            .filter(|entry| leave.contains(&entry.destination_path))
            .flat_map(|entry| {
                [
                    entry.source_path.as_path(),
                    entry.destination_path.as_path(),
                ]
            })
            .collect();
        first_save.carry.retain(|save| {
            save.unknown
                .get(crate::database::organisation_paths::SAVE_KEY)
                .and_then(|value| value.get("game"))
                .and_then(|value| value.as_str())
                .is_none_or(|game| !staying.contains(Path::new(game)))
        });
        first_save
            .refresh
            .retain(|(save, _, _)| !leave.contains(save));
        first_save.held.retain(|held| !leave.contains(&held.game));
        first_save.keep.extend(leave.iter().cloned());
    }
    if !first_save.carry.is_empty() || !first_save.refresh.is_empty() {
        carry_newer_saves_into_journal(transaction, journal_dir, &mut first_save)?;
    }
    let still = transaction.entries.iter().filter(|entry| {
        matches!(
            entry.state,
            crate::dat::rename_apply::model::EntryState::Applied
                | crate::dat::rename_apply::model::EntryState::RollbackFailed
        )
    });
    // A file an interrupted Undo was moving is settled first, even when every
    // other game is held back.
    let in_flight = transaction.entries.iter().any(|entry| {
        matches!(
            entry.state,
            crate::dat::rename_apply::model::EntryState::Applying
                | crate::dat::rename_apply::model::EntryState::RollingBack
        )
    });
    if !in_flight
        && !first_save.keep.is_empty()
        && still
            .clone()
            .all(|entry| first_save.keep.contains(&entry.destination_path))
    {
        // Every game is held back: nothing moves, and the result says so
        // game by game (never "undone").
        let failed = first_save
            .held
            .iter()
            .map(|held| (held.game.clone(), held.reason.clone()))
            .collect();
        return Ok(OrganisationRollbackOutcome {
            rollback: crate::dat::rename_apply::RollbackOutcome {
                result: crate::dat::rename_apply::RollbackResult::RollbackFailed { failed },
                transaction: transaction.clone(),
            },
            directories_removed: Vec::new(),
            directories_remaining: Vec::new(),
            tombstones: Default::default(),
            kept_for_retroarch: first_save.held,
            kept_paths: first_save.keep,
            retroarch_notice: first_save.notice,
        });
    }
    if let Some(reason) = undo_refused_now(transaction, journal_dir) {
        return Err(reason);
    }
    // The last word before anything moves: every file Undo will put back is
    // as the journal now says (held games are left as they are).
    refuse_to_separate_a_game_from_its_saves(transaction, &first_save.keep)?;
    let disc_checks =
        crate::database::organisation_paths::current_disc_set_checks(transaction, true);
    // Undo puts a prepared copy's link (and remembered launch choice) back
    // with the file, exactly as apply carried it forward.
    let prepared = crate::recovery::moves::before(
        transaction
            .entries
            .iter()
            .filter(|entry| entry.state == crate::dat::rename_apply::model::EntryState::Applied)
            .map(|entry| {
                (
                    entry.destination_path.as_path(),
                    entry.source_path.as_path(),
                )
            }),
    );
    let rollback = if first_save.keep.is_empty() {
        rollback_transaction(transaction, journal_dir, cancel)?
    } else {
        crate::dat::rename_apply::rollback::rollback_transaction_keeping(
            transaction,
            journal_dir,
            cancel,
            &first_save.keep,
        )?
    };
    // The engine counts a kept entry as done (right for a game-list link it
    // was asked to keep); a game held back is not undone, so the result says
    // partly, naming each held game.
    let mut rollback = rollback;
    if !first_save.held.is_empty()
        && rollback.result == crate::dat::rename_apply::RollbackResult::FullyRolledBack
    {
        rollback.result = crate::dat::rename_apply::RollbackResult::PartiallyRolledBack {
            rolled_back: transaction
                .entries
                .iter()
                .filter(|entry| {
                    entry.state == crate::dat::rename_apply::model::EntryState::RolledBack
                })
                .map(|entry| entry.source_path.clone())
                .collect(),
            failed: first_save
                .held
                .iter()
                .map(|held| (held.game.clone(), held.reason.clone()))
                .collect(),
        };
    }
    crate::recovery::moves::after(prepared, |old, new| {
        transaction.entries.iter().any(|entry| {
            entry.state == crate::dat::rename_apply::model::EntryState::RolledBack
                && entry.destination_path == old
                && entry.source_path == new
        })
    });
    // Only after the engine and the journal agree the Undo is complete.
    let fully = matches!(
        rollback.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    ) && transaction.is_fully_rolled_back();
    let tombstones = if matches!(
        rollback.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    ) {
        super::tombstones::retire_link_tombstones(transaction)
    } else {
        Default::default()
    };
    if fully {
        crate::database::organisation_paths::carry_disc_set_checks(transaction, &disc_checks, true);
    }

    let mut directories_removed = Vec::new();
    let mut directories_remaining = Vec::new();
    for directory in transaction.created_directories.iter().rev() {
        if !is_owned_platform_directory(directory, master_root) {
            // Defensive: never remove a directory that is not one or two safe
            // components beneath the master root.
            directories_remaining.push(directory.clone());
            continue;
        }
        match std::fs::symlink_metadata(directory) {
            Ok(metadata) if metadata.is_dir() => {
                let is_empty = std::fs::read_dir(directory)
                    .map(|mut read_dir| read_dir.next().is_none())
                    .unwrap_or(false);
                if is_empty {
                    if std::fs::remove_dir(directory).is_ok() {
                        directories_removed.push(directory.clone());
                    } else {
                        directories_remaining.push(directory.clone());
                    }
                } else {
                    directories_remaining.push(directory.clone());
                }
            }
            // Missing (never created, or already gone): nothing to clean.
            _ => {}
        }
    }
    Ok(OrganisationRollbackOutcome {
        rollback,
        directories_removed,
        directories_remaining,
        tombstones,
        kept_for_retroarch: first_save.held,
        kept_paths: first_save.keep,
        retroarch_notice: first_save.notice,
    })
}

/// Adds the newer saves an Undo carries back to this transaction's own
/// journal (sealed, before any file moves), so the rollback and any Recover
/// treat each game and its saves as one. RetroArch is checked again now: if
/// it is running, or the journal cannot take them (a compact or Advanced
/// Protection journal), the games concerned are kept instead, with why.
fn carry_newer_saves_into_journal(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    first_save: &mut super::game_rename::UndoFirstSave,
) -> Result<(), String> {
    let carry = std::mem::take(&mut first_save.carry);
    // Read afresh: whether RetroArch is running now, not at the preview.
    let refusal = if super::game_rename::live_save_locations().retroarch_running {
        Some(
            "RetroArch started, so saves made since cannot be moved safely. Close RetroArch, then press Undo again.",
        )
    } else if crate::dat::rename_apply::exact_resume::has_envelope(transaction)
        || crate::dat::rename_apply::compact_recovery::journal_is_compact(
            journal_dir,
            &transaction.transaction_id,
        )
    {
        Some(
            "this kind of History entry cannot take the saves made since, so they are kept where they are.",
        )
    } else {
        None
    };
    if let Some(why) = refusal {
        let games: std::collections::BTreeSet<std::path::PathBuf> = carry
            .iter()
            .filter_map(|save| {
                save.unknown
                    .get(crate::database::organisation_paths::SAVE_KEY)
                    .and_then(|value| value.get("game"))
                    .and_then(|value| value.as_str())
                    .map(std::path::PathBuf::from)
            })
            .chain(first_save.refresh.iter().map(|(_, _, game)| game.clone()))
            .collect();
        first_save.refresh.clear();
        let entries = transaction.entries.clone();
        let groups = super::game_groups::GameGroups::new(&entries);
        for game in games {
            if let Some(entry) = entries.iter().find(|entry| entry.source_path == game) {
                let name = entry
                    .destination_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                super::game_rename::hold_game(
                    first_save,
                    &groups,
                    entry,
                    format!(
                        "{name} keeps its new name or place with its saves: {why} Nothing is overwritten, and this stays in History."
                    ),
                );
            }
        }
        return Ok(());
    }
    // A save changed by playing goes back under its identity as it is now,
    // recorded before anything moves.
    for (save, identity, _) in std::mem::take(&mut first_save.refresh) {
        if let Some(entry) = transaction.entries.iter_mut().find(|entry| {
            // Only the entry that moved this save there: a failed entry
            // with the same destination never takes its identity.
            entry.destination_path == save
                && matches!(
                    entry.state,
                    crate::dat::rename_apply::model::EntryState::Applied
                        | crate::dat::rename_apply::model::EntryState::RollbackFailed
                )
        }) {
            entry.identity = identity;
        }
    }
    transaction.entries.extend(carry);
    crate::dat::rename_apply::write_journal(journal_dir, transaction).map_err(|error| {
        format!("the saves made since could not be recorded ({error}). Nothing was undone.")
    })
}

/// Why an Undo of disc sets has nothing it could put back as the files stand
/// now, or `None`. Reads file metadata only; changes nothing. An operation an
/// earlier Undo or Apply left part-way is never judged here: its own recovery
/// must run.
///
/// A game renamed with its saves is not judged here: its Undo says itself what
/// to do when playing has changed a save, which is nothing to put right.
pub fn disc_sets_not_ready_to_undo(transaction: &RenameTransaction) -> Option<String> {
    if transaction.entries.iter().any(|entry| {
        entry
            .unknown
            .contains_key(crate::database::organisation_paths::SAVE_KEY)
    }) {
        return None;
    }
    groups_not_ready_to_undo(transaction)
}

fn groups_not_ready_to_undo(transaction: &RenameTransaction) -> Option<String> {
    use crate::dat::rename_apply::model::EntryState;
    if transaction.entries.iter().any(|entry| {
        matches!(
            entry.state,
            EntryState::Applying | EntryState::RollingBack | EntryState::RollbackFailed
        )
    }) {
        return None;
    }
    let held = crate::dat::rename_apply::rollback::disc_sets_to_keep_by_metadata(transaction);
    let reason = held.values().next()?;
    let groups = crate::dat::rename_apply::rollback::undo_groups(transaction);
    transaction
        .entries
        .iter()
        .zip(groups)
        .filter(|(entry, _)| entry.state == EntryState::Applied)
        .all(|(_, group)| group.is_some_and(|lead| held.contains_key(&lead)))
        .then(|| format!("Undo cannot start yet: {reason}."))
}

/// [`disc_sets_not_ready_to_undo`], and the library's side of it: an Undo the
/// library would refuse (for a disc set, for any one of its files) stops here,
/// before the journal is marked as being undone or any file moves.
///
/// Judged only while the journal still says what `transaction` does: another
/// Undo may have finished while this one waited, and then the engine, which
/// takes the journal's word, decides.
fn undo_refused_now(transaction: &RenameTransaction, journal_dir: &Path) -> Option<String> {
    use crate::dat::rename_apply::model::EntryState;
    use crate::database::organisation_paths::undo_problems;
    let path = crate::dat::rename_apply::journal_path(journal_dir, &transaction.transaction_id)?;
    let on_disk = crate::dat::rename_apply::read_journal(&path).ok()?;
    let states = |tx: &RenameTransaction| tx.entries.iter().map(|e| e.state).collect::<Vec<_>>();
    if on_disk.state != transaction.state || states(&on_disk) != states(transaction) {
        return None;
    }
    if let Some(reason) = groups_not_ready_to_undo(transaction) {
        return Some(reason);
    }
    if transaction
        .entries
        .iter()
        .any(|entry| matches!(entry.state, EntryState::Applying | EntryState::RollingBack))
    {
        return None;
    }
    let problems = undo_problems(transaction);
    if problems.is_empty() {
        return None;
    }
    let held = crate::dat::rename_apply::rollback::disc_sets_to_keep_by_metadata(transaction);
    let groups = crate::dat::rename_apply::rollback::undo_groups(transaction);
    // Refused only when nothing at all could go back; otherwise the engine
    // keeps just the sets it cannot move and undoes the rest.
    let mut first = None;
    for (index, entry) in transaction.entries.iter().enumerate() {
        match entry.state {
            EntryState::RollbackFailed => return None,
            EntryState::Applied => {}
            _ => continue,
        }
        if let Some(problem) = problems.get(&index) {
            first.get_or_insert(problem);
        } else if !groups[index].as_ref().is_some_and(|lead| {
            held.contains_key(lead)
                || problems
                    .keys()
                    .any(|other| groups[*other].as_ref() == Some(lead))
        }) {
            return None;
        }
    }
    first.map(|problem| format!("Undo was not started, so no file was moved: {problem}"))
}

/// Disc sets an Apply left part-way: some files moved, others did not.
fn split_disc_sets(transaction: &RenameTransaction) -> BTreeSet<String> {
    use crate::dat::rename_apply::model::EntryState;
    let mut moved = BTreeSet::new();
    let mut not_moved = BTreeSet::new();
    for entry in &transaction.entries {
        if let Some(lead) = crate::database::organisation_paths::disc_set_of(entry) {
            if entry.state == EntryState::Applied {
                moved.insert(lead);
            } else {
                not_moved.insert(lead);
            }
        }
    }
    moved.intersection(&not_moved).cloned().collect()
}

/// Adds the disc-set marker to an entry's journal fields when it is part of
/// a set (see [`crate::database::organisation_paths::DISC_SET_KEY`]).
fn with_disc_set(
    entry: &super::model::OrganisationPlanEntry,
    mut unknown: std::collections::BTreeMap<String, serde_json::Value>,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    if let Some(lead) = &entry.disc_set {
        unknown.insert(
            crate::database::organisation_paths::DISC_SET_KEY.into(),
            serde_json::json!({"lead": lead.to_string_lossy()}),
        );
    }
    unknown
}

/// A game renamed with its RetroArch saves is undone as one group. The shared
/// rollback refuses an entry whose file changed and reverses the rest, which
/// would put the game back under its old name and leave a save (changed by
/// playing) under the new one, so the game would no longer find it. Every
/// renamed file is therefore checked first, with the same identity check the
/// rollback uses, and nothing is moved unless all of them can go back.
fn refuse_to_separate_a_game_from_its_saves(
    transaction: &RenameTransaction,
    kept: &std::collections::BTreeSet<std::path::PathBuf>,
) -> Result<(), String> {
    use crate::dat::rename_apply::identity::identity_matches;
    use crate::dat::rename_apply::model::EntryState;
    let has_saves = transaction.entries.iter().any(|entry| {
        entry
            .unknown
            .contains_key(crate::database::organisation_paths::SAVE_KEY)
    });
    if !has_saves {
        return Ok(());
    }
    #[cfg(unix)]
    let transaction = &*crate::dat::rename_apply::drive_number::with_numbers_now(transaction);
    let groups = super::game_groups::GameGroups::new(&transaction.entries);
    for entry in &transaction.entries {
        if entry.state != EntryState::Applied || kept.contains(&entry.destination_path) {
            continue;
        }
        // Only a game with saves can be separated from them; a changed game
        // without saves is the engine's to refuse, on its own.
        let with_saves = entry
            .unknown
            .contains_key(crate::database::organisation_paths::SAVE_KEY)
            || groups.of(entry).iter().any(|member| {
                member
                    .unknown
                    .contains_key(crate::database::organisation_paths::SAVE_KEY)
            });
        if !with_saves {
            continue;
        }
        let current = capture_identity(&entry.destination_path);
        #[cfg(unix)]
        if current.as_ref().is_ok_and(|current| {
            crate::dat::rename_apply::drive_number::only_number_differs(&entry.identity, current)
        }) {
            return Err(format!(
                "{}: {}. Nothing was undone.",
                entry.destination_path.display(),
                crate::dat::rename_apply::drive_number::unproven(&entry.destination_path)
            ));
        }
        if !current.is_ok_and(|current| identity_matches(&entry.identity, &current)) {
            let group = groups.of(entry);
            return Err(format!(
                "{} has changed since the rename (a save changes when the game is played), so Undo would separate the game from its saves. Nothing was undone: the game and its saves keep the new name together. {}",
                entry.destination_path.display(),
                super::game_rename::hand_rename_advice(&group)
            ));
        }
    }
    Ok(())
}

/// A directory EmuWiz may remove on rollback (only when it created it and it
/// is empty): one or two safe components beneath the master ROM root.
pub(super) fn is_owned_platform_directory(directory: &Path, master_root: &Path) -> bool {
    owned_depth(directory, master_root).is_some()
}

#[cfg(test)]
mod unfinished_undo_tests {
    use super::plain_renames_all_settled;
    use crate::dat::rename_apply::model::{EntryState, RenameTransaction, TransactionState};

    /// One renamed file still to put back, one already back and one moved away.
    fn partly_undone(dir: &std::path::Path) -> RenameTransaction {
        let entry = |name: &str, state: &str| {
            let source = dir.join(format!("{name}.old"));
            let destination = dir.join(format!("{name}.new"));
            let at = if state == "rolled_back" {
                &source
            } else {
                &destination
            };
            std::fs::write(at, name).unwrap();
            let identity = crate::dat::rename_apply::identity::capture_identity(at).unwrap();
            serde_json::json!({
                "source_path": source,
                "destination_path": destination,
                "original_basename": format!("{name}.old"),
                "proposed_basename": format!("{name}.new"),
                "identity": identity,
            })
        };
        let entries = vec![
            entry("a", "applied"),
            entry("b", "rolled_back"),
            entry("c", "applied"),
        ];
        let mut transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
            "transaction_id": "t",
            "plan_generation": 0,
            "created_at_unix": 0,
            "source_scan_root": dir,
            "state": "planned",
            "entries": [],
        }))
        .unwrap_or_else(|error| panic!("fixture: {error}"));
        transaction.entries = serde_json::from_value(serde_json::Value::Array(entries)).unwrap();
        transaction.state = TransactionState::RollbackFailed;
        transaction.entries[0].state = EntryState::RollbackFailed;
        transaction.entries[1].state = EntryState::RolledBack;
        transaction.entries[2].state = EntryState::Applied;
        std::fs::remove_file(dir.join("a.new")).unwrap();
        transaction
    }

    #[test]
    fn an_interrupted_later_rename_holds_only_the_undo_it_overlaps() {
        use super::undo_overlap_refusal;
        use crate::dat::rename_apply::journal::journal_path;
        let temp = tempfile::tempdir().unwrap();
        let journals = temp.path().join("journal");
        std::fs::create_dir(&journals).unwrap();
        let mut older = partly_undone(temp.path());
        older.transaction_id = "older".into();
        older.state = TransactionState::Applied;
        for entry in &mut older.entries {
            entry.state = EntryState::Applied;
            entry
                .unknown
                .insert("organisation_catalogue_v1".into(), true.into());
        }
        let write = |journal: &RenameTransaction| {
            let path = journal_path(&journals, &journal.transaction_id).unwrap();
            std::fs::write(path, serde_json::to_vec(journal).unwrap()).unwrap();
        };
        write(&older);
        let mut later = older.clone();
        later.transaction_id = "later".into();
        later.created_at_unix += 1;
        later.entries.truncate(1);
        let refused = |later: &RenameTransaction| {
            write(later);
            undo_overlap_refusal(&journals, "older").is_some()
        };
        for (state, entry) in [
            (TransactionState::Applying, EntryState::Applying),
            (TransactionState::RollingBack, EntryState::RollingBack),
            (TransactionState::ApplyFailed, EntryState::Applied),
        ] {
            later.state = state;
            later.entries[0].state = entry;
            assert!(refused(&later), "{state:?}");
        }
        // Failed with nothing changed.
        later.state = TransactionState::ApplyFailed;
        later.entries[0].state = EntryState::Planned;
        assert!(!refused(&later));
        // Interrupted, but sharing no file or name.
        later.state = TransactionState::Applying;
        later.entries[0].state = EntryState::Applying;
        later.entries[0].source_path = temp.path().join("other.old");
        later.entries[0].destination_path = temp.path().join("other.new");
        assert!(!refused(&later));
    }

    #[test]
    fn a_moved_file_releases_the_page_and_anything_unsettled_keeps_it() {
        let temp = tempfile::tempdir().unwrap();
        let settled = partly_undone(temp.path());
        assert!(plain_renames_all_settled(&settled));
        let held = |change: &dyn Fn(&mut RenameTransaction)| {
            let mut transaction = settled.clone();
            change(&mut transaction);
            assert!(!plain_renames_all_settled(&transaction));
        };
        held(&|t| t.state = TransactionState::RollingBack);
        held(&|t| t.entries[2].state = EntryState::RollingBack);
        held(&|t| t.entries[2].state = EntryState::Applying);
        held(&|t| {
            t.entries[2].unknown.insert(
                crate::database::organisation_paths::SAVE_KEY.into(),
                true.into(),
            );
        });
        // A different file under one name, the recorded one under neither.
        std::fs::write(temp.path().join("a.old"), "someone else's").unwrap();
        assert!(!plain_renames_all_settled(&settled));
    }
}
