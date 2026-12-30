//! The gated transaction executor: the only place renames happen.
//!
//! The executor turns an explicitly approved subset of a rename plan into a
//! journal-backed transaction, preflights the whole batch, journals it durably
//! **before** mutating anything, then applies entries one at a time - each one
//! freshly preflighted, renamed with a no-clobber primitive, and confirmed by
//! the filesystem before it is marked Applied. Nothing here runs unattended;
//! it never retries a failed mutation, and a failure stops the batch.
//!
//! # Build and apply are separate layers
//!
//! [`build_transaction`] captures each approved source's identity **at review
//! time** (when the user previews the batch). [`apply_transaction`] then
//! preflights everything again **immediately before** each rename, so a hostile
//! change between review and apply - a different inode, a symlink substitution,
//! a resized file, an appearing destination - is caught. The GUI never calls
//! `std::fs::rename`; this module owns every mutation.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dat::rename_plan::{RenamePlan, RenameProposal};
use crate::safe_read::TrustedRoots;

use super::identity::capture_identity;
use super::journal::{
    checkpoint_journal as write_journal, checkpoint_journal_waiting as write_journal_waiting,
    new_transaction_id,
};
use super::model::{
    EntryState, RenameTransaction, TransactionEntry, TransactionOperation, TransactionState,
    TransactionSummary,
};
use super::noclobber::NoClobberError;
use super::preflight::{PreflightOptions, batch_destinations, run_preflight};

/// How the executor treats a batch that contains a hard preflight conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardConflictMode {
    /// Any hard conflict prevents the batch from starting at all; nothing is
    /// mutated and no journal is written.
    AbortAll,
    /// Only the entries that pass preflight are applied; every other entry is
    /// journaled as Skipped. The user must have explicitly chosen this.
    SkipUnsafeSubset,
}

/// Why a batch could not be built or started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    /// No proposals were both approved and actionable.
    NothingApproved,
    /// Everything approved was a 7z or RAR archive, which keeps its file name.
    NameKept(Vec<PathBuf>),
    /// The plan is stale (its generation no longer matches the current one).
    StalePlan { plan: u64, current: u64 },
    /// The plan was generated with different (or unknown) classification
    /// rules and must be regenerated before it can be applied.
    StaleClassifierVersion {
        plan: Option<String>,
        current: String,
    },
    /// One or more entries failed preflight and the batch is in AbortAll mode.
    HardConflicts(Vec<(PathBuf, Vec<String>)>),
    /// The transaction id could not name a journal file.
    InvalidTransactionId(String),
    /// Writing the journal failed.
    Journal(String),
    /// The batch was cancelled before any mutation.
    Cancelled,
    /// Approved sources no longer match the audit evidence their proposals
    /// were built from (rewritten, replaced, moved or gone). The whole batch
    /// is refused before any journal write or rename; a fresh audit is the
    /// only way forward.
    SourceChangedSinceAudit(Vec<ChangedSource>),
    /// The transaction has already reached (or begun entering) a rollback
    /// or otherwise-settled terminal state and must never be resumed by a
    /// fresh apply call - a caller must build a new transaction instead.
    /// [`apply_transaction`] itself refuses these states (and
    /// [`crate::platform_evidence_fusion::plan_transaction::apply_plan_transaction_with_mode`]
    /// also checks before invoking it): after a
    /// rollback, an entry's source path is restored to its original,
    /// recorded identity, which an ordinary preflight pass would otherwise
    /// treat as fresh and safe - silently resurrecting an already-reversed
    /// transaction (Batch 15 finding).
    AlreadySettled {
        transaction_id: String,
        state: TransactionState,
    },
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NothingApproved => {
                write!(f, "no approved, actionable proposals were selected")
            }
            Self::NameKept(paths) => {
                let mut reasons: Vec<&str> = paths
                    .iter()
                    .filter_map(|path| crate::dat::rename_policy::keeps_its_name(path))
                    .collect();
                reasons.sort_unstable();
                reasons.dedup();
                let why = match reasons.as_slice() {
                    [one] => (*one).to_string(),
                    // Held by its system, not by being a 7z or RAR.
                    [] => crate::dat::rename_policy::SYSTEM_KEEPS_ITS_NAME_WHY.to_string(),
                    _ => crate::dat::rename_policy::KEEPS_ITS_NAME_WHY.to_string(),
                };
                write!(
                    f,
                    "{} file(s) keep their file name, so nothing was renamed: {why}",
                    paths.len()
                )
            }
            Self::StalePlan { plan, current } => write!(
                f,
                "the plan is stale (generation {plan}, current {current}); run a fresh audit"
            ),
            Self::StaleClassifierVersion { .. } => write!(
                f,
                "Rename plan is stale because classification rules changed. Regenerate the plan before applying."
            ),
            Self::HardConflicts(conflicts) => {
                write!(f, "preflight found {} hard conflict(s)", conflicts.len())
            }
            Self::InvalidTransactionId(id) => write!(f, "transaction id '{id}' is not usable"),
            Self::Journal(detail) => write!(f, "could not write the transaction journal: {detail}"),
            Self::Cancelled => write!(f, "the apply was cancelled"),
            Self::SourceChangedSinceAudit(changed) => {
                let shown = changed
                    .iter()
                    .take(3)
                    .map(|change| {
                        let name = change
                            .path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| change.path.to_string_lossy().into_owned());
                        format!("{name}: {}", change.reason.describe())
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                let more = changed.len().saturating_sub(3);
                write!(
                    f,
                    "{} approved file(s) changed since the audit that verified them ({shown}{}); \
                     nothing was renamed. Re-run the audit: unchanged files keep their cached \
                     hashes and only the changed ones are hashed again",
                    changed.len(),
                    if more > 0 {
                        format!(" and {more} more")
                    } else {
                        String::new()
                    }
                )
            }
            Self::AlreadySettled {
                transaction_id,
                state,
            } => write!(
                f,
                "transaction {transaction_id} has already reached {state:?} and cannot be \
                 reapplied; build a fresh transaction instead"
            ),
        }
    }
}

impl std::error::Error for ApplyError {}

/// The result of an apply pass.
#[derive(Debug, Clone)]
pub struct ApplyOutcome {
    pub transaction: RenameTransaction,
    pub summary: TransactionSummary,
}

/// Builds the transaction for the approved, actionable proposals of a plan,
/// capturing each source's identity **at review time**.
///
/// Read-only (identity capture never follows a link) and side-effect free: it
/// writes no journal and renames nothing. The returned transaction is what a
/// caller shows in its read-only review before execution.
pub fn build_transaction(
    plan: &RenamePlan,
    approved_paths: &BTreeSet<String>,
    current_generation: u64,
) -> Result<RenameTransaction, ApplyError> {
    build_transaction_reporting_kept(plan, approved_paths, current_generation)
        .map(|(transaction, _)| transaction)
}

/// [`build_transaction`], also returning the approved 7z and RAR archives
/// whose names are kept (they are not in the transaction).
pub fn build_transaction_reporting_kept(
    plan: &RenamePlan,
    approved_paths: &BTreeSet<String>,
    current_generation: u64,
) -> Result<(RenameTransaction, Vec<PathBuf>), ApplyError> {
    validate_classifier_version(Some(&plan.classifier_version))?;
    if plan.generation != current_generation {
        return Err(ApplyError::StalePlan {
            plan: plan.generation,
            current: current_generation,
        });
    }
    let BuiltEntries {
        entries,
        changed_since_audit,
        name_kept,
    } = build_transaction_entries(plan, approved_paths);
    if !changed_since_audit.is_empty() {
        // Refuse the whole batch: the reviewed plan no longer describes the
        // files on disk, and a partial batch would silently drop the very
        // proposals the user approved. Nothing has been written.
        return Err(ApplyError::SourceChangedSinceAudit(changed_since_audit));
    }
    if entries.is_empty() {
        if !name_kept.is_empty() {
            return Err(ApplyError::NameKept(name_kept));
        }
        return Err(ApplyError::NothingApproved);
    }
    let transaction_id = new_transaction_id(crate::dat::sources::now_unix());
    let created_at_unix = crate::dat::sources::now_unix();
    let mut transaction = RenameTransaction {
        transaction_id,
        plan_generation: plan.generation,
        classifier_version: Some(plan.classifier_version.clone()),
        created_at_unix,
        source_scan_root: plan.scan_root.clone(),
        state: TransactionState::Planned,
        entries,
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    };
    let envelope =
        super::exact_resume::build_envelope(plan, approved_paths, &transaction, created_at_unix);
    super::exact_resume::store_envelope(&mut transaction, envelope);
    super::exact_resume::set_state(&mut transaction, super::model::ExactResumeState::Pending);
    Ok((transaction, name_kept))
}

/// Why an approved source no longer matches its audit evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceChangeReason {
    /// Nothing is at the source path any more (moved, deleted, or unreadable).
    Missing,
    /// The file at the path is a different filesystem object (device or inode
    /// differ): it was replaced, not edited.
    Replaced,
    /// The same object has a different size.
    SizeChanged,
    /// The same object, same size, but its modification time moved.
    ModifiedTimeChanged,
    /// Same object, same size, same modification time, but the change time
    /// differs: the content was rewritten in place and the mtime put back.
    RewrittenInPlace,
    /// The proposal carries no audit evidence at all (neither a fingerprint
    /// nor an archive identity), so nothing ties it to the verified bytes.
    NoAuditEvidence,
    /// The audit recorded a fingerprint without an object stamp, or the
    /// current observation lacks one, so the two cannot be compared.
    FingerprintIncomparable,
    /// An archive proposal's recorded identity (size, mtime, inode, SHA-256)
    /// no longer matches the archive on disk.
    IdentityChanged,
}

impl SourceChangeReason {
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Missing => "no longer at this path",
            Self::Replaced => "replaced by a different file",
            Self::SizeChanged => "size changed",
            Self::ModifiedTimeChanged => "modification time changed",
            Self::RewrittenInPlace => {
                "rewritten in place (change time differs; size and mtime unchanged)"
            }
            Self::NoAuditEvidence => "no audit evidence is attached to this proposal",
            Self::FingerprintIncomparable => "audit fingerprint cannot be compared",
            Self::IdentityChanged => "archive identity changed since the audit",
        }
    }

    /// Whether two fingerprints describe the same, unmodified file: size,
    /// whole-second mtime and the full object stamp (device, inode, change
    /// time, mtime nanoseconds). The path is deliberately not compared.
    fn fingerprints_match(
        audited: &crate::identity_source::hashing::FileFingerprint,
        current: &crate::identity_source::hashing::FileFingerprint,
    ) -> bool {
        audited.size_bytes == current.size_bytes
            && audited.modified_unix_seconds == current.modified_unix_seconds
            && audited.object.is_some()
            && audited.object == current.object
    }

    fn from_fingerprints(
        audited: &crate::identity_source::hashing::FileFingerprint,
        current: &crate::identity_source::hashing::FileFingerprint,
    ) -> Self {
        match (&audited.object, &current.object) {
            (Some(before), Some(after)) => {
                if before.device != after.device || before.inode != after.inode {
                    return Self::Replaced;
                }
            }
            _ => return Self::FingerprintIncomparable,
        }
        if audited.size_bytes != current.size_bytes {
            Self::SizeChanged
        } else if audited.modified_unix_seconds != current.modified_unix_seconds
            || audited.object.as_ref().map(|o| o.modified_nanoseconds)
                != current.object.as_ref().map(|o| o.modified_nanoseconds)
        {
            Self::ModifiedTimeChanged
        } else {
            Self::RewrittenInPlace
        }
    }
}

/// One approved source that failed freshness validation, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedSource {
    pub path: PathBuf,
    pub reason: SourceChangeReason,
}

/// The entries a plan's approved proposals produced, and the approved sources
/// that no longer match the evidence their proposal was built from.
#[derive(Debug, Default)]
pub struct BuiltEntries {
    pub entries: Vec<TransactionEntry>,
    /// Approved, applicable proposals whose source is gone, or whose current
    /// fingerprint/identity differs from the one the audit recorded, each with
    /// the reason. These are never silently dropped from a batch;
    /// [`build_transaction`] refuses the batch when this is non-empty. The
    /// audit evidence of the *unchanged* files is untouched by the refusal:
    /// a fresh audit reuses their cached hashes and hashes only these.
    pub changed_since_audit: Vec<ChangedSource>,
    /// Approved proposals for a 7z or RAR archive (by name or by content):
    /// never renamed, whatever an old preview or a saved approval says. The
    /// other files of the batch go through; these are reported as "name kept"
    /// (owner decision 26 Nov 2026, [`crate::dat::rename_policy`]).
    pub name_kept: Vec<PathBuf>,
}

/// Builds the transaction entries for the approved, actionable proposals of a
/// plan, capturing each source's current identity. Read-only.
///
/// A proposal that carries audit-time evidence (`audited_fingerprint` for a
/// loose file, `audited_identity` for an archive) is bound to it: the entry is
/// built only if the file at the source path still observes to that evidence,
/// so the identity verdict the user reviewed and the bytes about to be renamed
/// are the same bytes. Anything else is reported in `changed_since_audit`.
pub fn build_transaction_entries(
    plan: &RenamePlan,
    approved_paths: &BTreeSet<String>,
) -> BuiltEntries {
    let mut built = BuiltEntries::default();
    let entries = &mut built.entries;
    for proposal in &plan.proposals {
        if !is_applicable_proposal(proposal) {
            continue;
        }
        if !approved_paths.contains(&proposal.source_path.to_string_lossy().into_owned()) {
            continue;
        }
        let Some(proposed) = &proposal.proposed_basename else {
            continue;
        };
        let Some(parent) = proposal.source_path.parent() else {
            continue;
        };
        // Forward renames only: undo and recovery never come through here.
        if crate::dat::rename_policy::name_policy_for(
            &proposal.source_path,
            proposal.platform.as_deref(),
        ) == crate::dat::rename_policy::NamePolicy::KeepsItsName
        {
            built.name_kept.push(proposal.source_path.clone());
            continue;
        }
        if let Some(audited) = proposal.audited_fingerprint.as_ref() {
            let current =
                crate::identity_source::hashing::FileFingerprint::observe(&proposal.source_path);
            match current {
                None => {
                    built.changed_since_audit.push(ChangedSource {
                        path: proposal.source_path.clone(),
                        reason: SourceChangeReason::Missing,
                    });
                    continue;
                }
                Some(current) if !SourceChangeReason::fingerprints_match(audited, &current) => {
                    built.changed_since_audit.push(ChangedSource {
                        path: proposal.source_path.clone(),
                        reason: SourceChangeReason::from_fingerprints(audited, &current),
                    });
                    continue;
                }
                Some(_) => {}
            }
        }
        if proposal.audited_fingerprint.is_none() && proposal.audited_identity.is_none() {
            // Nothing ties this proposal to the bytes the audit verified, so
            // capturing "current" identity would bless whatever is on disk.
            built.changed_since_audit.push(ChangedSource {
                path: proposal.source_path.clone(),
                reason: SourceChangeReason::NoAuditEvidence,
            });
            continue;
        }
        let Ok(current_identity) = capture_identity(&proposal.source_path) else {
            // The source is gone between plan and build; the entry cannot be
            // built with a recorded identity.
            built.changed_since_audit.push(ChangedSource {
                path: proposal.source_path.clone(),
                reason: SourceChangeReason::Missing,
            });
            continue;
        };
        if let Some(audited) = proposal.audited_fingerprint.as_ref() {
            // The identity was captured after the first observation; observe
            // again so the bytes are bracketed by two matching fingerprints.
            let after =
                crate::identity_source::hashing::FileFingerprint::observe(&proposal.source_path);
            if !after
                .as_ref()
                .is_some_and(|after| SourceChangeReason::fingerprints_match(audited, after))
            {
                built.changed_since_audit.push(ChangedSource {
                    path: proposal.source_path.clone(),
                    reason: after.map_or(SourceChangeReason::Missing, |after| {
                        SourceChangeReason::from_fingerprints(audited, &after)
                    }),
                });
                continue;
            }
        }
        let identity = if let Some(audited) = proposal.audited_identity.as_ref() {
            if !super::identity::identity_matches(audited, &current_identity) {
                built.changed_since_audit.push(ChangedSource {
                    path: proposal.source_path.clone(),
                    reason: SourceChangeReason::IdentityChanged,
                });
                continue;
            }
            audited.clone()
        } else {
            current_identity
        };
        entries.push(TransactionEntry {
            source_path: proposal.source_path.clone(),
            destination_path: parent.join(proposed),
            original_basename: proposal.current_basename.clone(),
            proposed_basename: proposed.clone(),
            identity,
            operation: Default::default(),
            preflight_passed: false,
            preflight_failures: Vec::new(),
            state: EntryState::Planned,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: Default::default(),
        });
    }
    built
}

/// Whether a proposal may ever be applied: it must be a Suggested, actionable
/// proposal with no collision, a proposed name, and a regular-file source.
fn is_applicable_proposal(proposal: &RenameProposal) -> bool {
    use crate::dat::rename_plan::{ProposalState, SourceObjectKind};
    proposal.state == ProposalState::Suggested
        && proposal.actionable
        && proposal.collision.is_none()
        && proposal.proposed_basename.is_some()
        && proposal.object_kind == SourceObjectKind::RegularFile
}

/// The approval helper the GUI uses: does a recorded decision count as
/// approved for apply?
pub fn is_approved(decision: &crate::dat::rename_plan::ReviewDecision) -> bool {
    *decision == crate::dat::rename_plan::ReviewDecision::AcceptedForReview
}

/// Everything the executor needs to apply a transaction that was built at
/// review time.
#[derive(Debug)]
pub struct ApplyExecution<'a> {
    /// The transaction to apply (built by [`build_transaction`]).
    pub transaction: &'a mut RenameTransaction,
    /// The approved source paths the transaction was built from, re-checked
    /// by preflight.
    pub approved_paths: BTreeSet<String>,
    /// The current plan generation; must equal the transaction's.
    pub current_generation: u64,
    pub trusted: TrustedRoots,
    pub journal_dir: PathBuf,
    pub hard_conflict_mode: HardConflictMode,
    pub cancel: &'a AtomicBool,
    /// Whether the destination may live outside the source's directory.
    /// `SameDirectory` (the default) preserves rename-apply's behaviour.
    pub directory_policy: super::preflight::DirectoryPolicy,
    /// Whether a symlink object is an acceptable source (the ROM organiser's
    /// symlink-only mode). The link object itself is renamed; its target is
    /// never dereferenced and its identity is still re-verified.
    pub allow_symlink_source: bool,
}

/// Applies a prebuilt transaction. This is the only place a rename happens.
pub fn apply_transaction(execution: &mut ApplyExecution<'_>) -> Result<ApplyOutcome, ApplyError> {
    crate::launch::es_de_publish::operation::require_independent(
        &execution.journal_dir,
        execution.transaction,
    )
    .map_err(|error| ApplyError::Journal(error.to_string()))?;
    apply_transaction_inner(execution)
}

// Only the receipt-owning coordinator calls this after binding its child.
pub(crate) fn apply_retrodeck_transaction(
    execution: &mut ApplyExecution<'_>,
) -> Result<ApplyOutcome, ApplyError> {
    crate::launch::es_de_publish::operation::validate_child(
        &execution.journal_dir,
        execution.transaction,
    )
    .map_err(|error| ApplyError::Journal(error.to_string()))?;
    apply_transaction_inner(execution)
}

fn apply_transaction_inner(execution: &mut ApplyExecution<'_>) -> Result<ApplyOutcome, ApplyError> {
    let _live = super::journal::mark_transaction_live(
        &execution.journal_dir,
        &execution.transaction.transaction_id,
    )
    .map_err(ApplyError::Journal)?;
    validate_classifier_version(execution.transaction.classifier_version.as_deref())?;
    if cancelled(execution.cancel) {
        return Err(ApplyError::Cancelled);
    }
    let transaction = &mut *execution.transaction;
    // After a rollback every source is back at its recorded identity, so
    // preflight alone would accept the transaction again and silently replay
    // a reversed batch. Refused before preflight or any journal write, for
    // every caller of the shared executor.
    if matches!(
        transaction.state,
        TransactionState::RolledBack
            | TransactionState::RollingBack
            | TransactionState::RollbackFailed
            | TransactionState::Finalising
            | TransactionState::Finalised
    ) {
        return Err(ApplyError::AlreadySettled {
            transaction_id: transaction.transaction_id.clone(),
            state: transaction.state,
        });
    }
    if transaction.plan_generation != execution.current_generation {
        return Err(ApplyError::StalePlan {
            plan: transaction.plan_generation,
            current: execution.current_generation,
        });
    }

    // A caller-supplied in-memory proof cannot by itself authorize reentry.
    // Require the same recovery-relevant record in the independently sealed journal before
    // treating a destination link as this transaction's own object.
    if transaction
        .entries
        .iter()
        .any(|entry| entry.created_link_identity().is_some())
    {
        #[cfg(target_os = "linux")]
        if super::compact_recovery::is_enrolled(&execution.journal_dir, &transaction.transaction_id)
        {
            return Err(ApplyError::Journal("resuming a compact-enrolled link creation requires its own authenticated recovery path".into()));
        }
        let check = super::seal::verify(&execution.journal_dir, &transaction.transaction_id);
        if !check.trusted() {
            return Err(ApplyError::Journal(
                check
                    .refusal()
                    .unwrap_or_else(|| "link creation proof is not sealed".into()),
            ));
        }
        let path =
            super::journal::journal_path(&execution.journal_dir, &transaction.transaction_id)
                .ok_or_else(|| {
                    ApplyError::Journal("link creation journal cannot be named".into())
                })?;
        let saved = super::journal::read_journal(&path)
            .map_err(|error| ApplyError::Journal(error.to_string()))?;
        if super::seal::digest(&saved) != super::seal::digest(transaction) {
            return Err(ApplyError::Journal(
                "the in-memory link creation proof differs from the sealed journal".into(),
            ));
        }
    }

    let destinations = batch_destinations(&transaction.entries);
    let preflight_options = PreflightOptions {
        plan_generation: transaction.plan_generation,
        current_generation: execution.current_generation,
        approved_paths: &execution.approved_paths,
        trusted: &execution.trusted,
        batch_destinations: &destinations,
        directory_policy: execution.directory_policy,
        allow_symlink_source: execution.allow_symlink_source,
    };

    // Preflight the whole batch first.
    let mut hard_conflicts: Vec<(PathBuf, Vec<String>)> = Vec::new();
    let batch_folders = super::preflight::BatchCanonical::enter();
    for entry in &mut transaction.entries {
        if let Err(failures) = run_preflight(entry, &preflight_options) {
            entry.preflight_failures = failures.iter().map(|f| f.reason()).collect();
            entry.preflight_passed = false;
            hard_conflicts.push((entry.source_path.clone(), entry.preflight_failures.clone()));
        } else {
            entry.preflight_passed = true;
        }
    }

    drop(batch_folders);
    match execution.hard_conflict_mode {
        HardConflictMode::AbortAll => {
            if !hard_conflicts.is_empty() {
                return Err(ApplyError::HardConflicts(hard_conflicts));
            }
        }
        HardConflictMode::SkipUnsafeSubset => {
            for entry in &mut transaction.entries {
                if !entry.preflight_passed {
                    entry.state = EntryState::Skipped;
                }
            }
        }
    }

    // Journal the exact batch before the first mutation.
    write_journal_waiting(&execution.journal_dir, transaction)
        .map_err(|error| ApplyError::Journal(error.to_string()))?;

    if transaction
        .entries
        .iter()
        .all(|e| e.state == EntryState::Skipped)
    {
        transaction.state = TransactionState::ApplyFailed;
        if super::exact_resume::has_envelope(transaction) {
            super::exact_resume::set_state(transaction, super::model::ExactResumeState::Failed);
        }
        write_journal(&execution.journal_dir, transaction)
            .map_err(|error| ApplyError::Journal(error.to_string()))?;
        let summary = TransactionSummary::from_transaction(transaction);
        return Ok(ApplyOutcome {
            transaction: transaction.clone(),
            summary,
        });
    }

    transaction.state = TransactionState::Applying;
    write_journal_waiting(&execution.journal_dir, transaction)
        .map_err(|error| ApplyError::Journal(error.to_string()))?;

    // Apply one at a time. For each entry the journal is durably checkpointed
    // to `Applying` BEFORE the rename syscall, so a crash at any point leaves
    // a recoverable record (the file is either at the source with the entry
    // Planned/Applying, or at the destination with the entry Applying, and
    // recovery reconciles either case).
    // After Cancel, only disc sets already started are finished (a set is
    // never left split by a cancel); nothing new is started.
    let mut finishing: Option<std::collections::BTreeSet<String>> = None;
    // And the saves of a game that already moved (a save entry names its
    // game): a game is never left without its saves by a cancel.
    let mut owed_saves: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    // Entries before this index were journalled `Applying` together with an
    // earlier one (one write for the window) and are already checked.
    let mut window_end = 0usize;
    let windows_ok = windows_enabled()
        && !super::compact_recovery::is_enrolled(
            &execution.journal_dir,
            &transaction.transaction_id,
        );
    // The entry to handle next: the one after this, or this one again when the
    // writer gate closed before its checkpoint and opened again.
    let mut next = 0usize;
    // How often in a row that happened to the same entry.
    let mut started_over = 0usize;
    while next < transaction.entries.len() {
        let index = next;
        next += 1;
        if finishing.is_none() && cancelled(execution.cancel) {
            let started: std::collections::BTreeSet<String> = transaction
                .entries
                .iter()
                .filter(|entry| entry.state == EntryState::Applied)
                .filter_map(crate::database::organisation_paths::disc_set_of)
                .collect();
            owed_saves = saves_of_moved_games(transaction, index);
            if !started.is_empty() || !owed_saves.is_empty() {
                finishing = Some(started);
            }
        }
        if let Some(started) = &finishing {
            if !crate::database::organisation_paths::disc_set_of(&transaction.entries[index])
                .is_some_and(|lead| started.contains(&lead))
                && !owed_saves.contains(&index)
            {
                continue;
            }
        } else if cancelled(execution.cancel) {
            unwind_window(transaction, index, window_end);
            transaction.state = TransactionState::ApplyFailed;
            if super::exact_resume::has_envelope(transaction) {
                super::exact_resume::set_state(
                    transaction,
                    super::model::ExactResumeState::Interrupted,
                );
            }
            write_journal(&execution.journal_dir, transaction)
                .map_err(|error| ApplyError::Journal(error.to_string()))?;
            let summary = TransactionSummary::from_transaction(transaction);
            return Ok(ApplyOutcome {
                transaction: transaction.clone(),
                summary,
            });
        }
        if transaction.entries[index].state == EntryState::Skipped {
            continue;
        }
        // Held back since the preview (O8): skipped with the reason, never
        // once it is in flight.
        if index >= window_end
            && finishing.is_none()
            && transaction.entries[index].state == EntryState::Planned
            && let Some(reason) = held_back(&transaction.entries[index])
        {
            transaction.entries[index].state = EntryState::Skipped;
            transaction.entries[index].failure_reason = Some(reason);
            continue;
        }

        // The first file of a disc set to move: every file of the set is
        // checked first, so a set that cannot move whole does not start.
        if let Some(lead) =
            crate::database::organisation_paths::disc_set_of(&transaction.entries[index])
        {
            let members: Vec<usize> = (0..transaction.entries.len())
                .filter(|&other| {
                    crate::database::organisation_paths::disc_set_of(&transaction.entries[other])
                        .as_deref()
                        == Some(lead.as_str())
                })
                .collect();
            // Started: a file before this one has been dealt with, or one is
            // in a state only a move gives. A set marked in flight together
            // with an earlier window has not started: it is checked whole now,
            // as it always was when its turn came.
            let started = members.iter().any(|&member| {
                let state = transaction.entries[member].state;
                state != EntryState::Planned && (member < index || state != EntryState::Applying)
            });
            let refused = (!started)
                .then(|| {
                    members.iter().find_map(|&member| {
                        run_preflight(&transaction.entries[member], &preflight_options)
                            .err()
                            .map(|failures| (member, failures))
                    })
                })
                .flatten();
            if let Some((member, failures)) = refused {
                let reasons: Vec<String> = failures.iter().map(|f| f.reason()).collect();
                let entry = &mut transaction.entries[member];
                if entry.state == EntryState::Planned || member < window_end {
                    // Refused before any file of the set moved, and the file
                    // had not been started in an earlier run: nothing moved.
                    entry.unknown.insert(
                        super::model::NOTHING_MOVED_KEY.to_string(),
                        serde_json::Value::Bool(true),
                    );
                }
                entry.preflight_passed = false;
                entry.preflight_failures = reasons.clone();
                entry.state = EntryState::ApplyFailed;
                entry.failure_reason = Some(format!(
                    "{}; nothing of the disc set of {lead} was moved",
                    reasons.join("; ")
                ));
                transaction.state = TransactionState::ApplyFailed;
                if super::exact_resume::has_envelope(transaction) {
                    super::exact_resume::set_state(
                        transaction,
                        super::model::ExactResumeState::Failed,
                    );
                }
                write_journal(&execution.journal_dir, transaction)
                    .map_err(|error| ApplyError::Journal(error.to_string()))?;
                break;
            }
        }

        // Preflight (before entering the mutation window).
        // Every entry is checked again just before it moves, window or not: a
        // rename earlier in the batch may have changed what this one meets.
        let never_started_here =
            index < window_end || transaction.entries[index].state == EntryState::Planned;
        if let Err(failures) = run_preflight(&transaction.entries[index], &preflight_options) {
            if never_started_here {
                // Refused before its own move began in this run: nothing of
                // this entry moved. A resumed entry (already `Applying` from
                // an earlier run) gets no such mark.
                transaction.entries[index].unknown.insert(
                    super::model::NOTHING_MOVED_KEY.to_string(),
                    serde_json::Value::Bool(true),
                );
            }
            transaction.entries[index].preflight_passed = false;
            transaction.entries[index].preflight_failures =
                failures.iter().map(|f| f.reason()).collect();
            transaction.entries[index].state = EntryState::ApplyFailed;
            transaction.entries[index].failure_reason = Some(
                failures
                    .iter()
                    .map(|f| f.reason())
                    .collect::<Vec<_>>()
                    .join("; "),
            );
            transaction.state = TransactionState::ApplyFailed;
            if super::exact_resume::has_envelope(transaction) {
                super::exact_resume::set_state(transaction, super::model::ExactResumeState::Failed);
            }
            write_journal(&execution.journal_dir, transaction)
                .map_err(|error| ApplyError::Journal(error.to_string()))?;
            break;
        }
        transaction.entries[index].preflight_passed = true;

        // A fresh link entry proves absence before its checkpoint. An existing
        // link is refused even when its target text matches; only an object
        // this transaction creates may later be eligible for Undo.
        let catalogue = match crate::database::organisation_paths::begin(
            &transaction.entries[index],
            false,
            false,
        ) {
            Ok(catalogue) => catalogue,
            Err(error) => {
                // The entry before this one may be waiting for this
                // entry's checkpoint: record it before leaving. Nothing
                // moved and the run stops here, so the record says the apply
                // failed (not that it is still running).
                transaction.state = TransactionState::ApplyFailed;
                write_journal(&execution.journal_dir, transaction)
                    .map_err(|error| ApplyError::Journal(error.to_string()))?;
                return Err(ApplyError::Journal(error.to_string()));
            }
        };
        let prior_state = transaction.entries[index].state;
        if prior_state == EntryState::Planned {
            if let Err(reason) = record_link_adoption(&mut transaction.entries[index]) {
                transaction.entries[index].state = EntryState::ApplyFailed;
                transaction.entries[index].failure_reason = Some(reason);
                transaction.state = TransactionState::ApplyFailed;
                if super::exact_resume::has_envelope(transaction) {
                    super::exact_resume::set_state(
                        transaction,
                        super::model::ExactResumeState::Failed,
                    );
                }
                write_journal(&execution.journal_dir, transaction)
                    .map_err(|error| ApplyError::Journal(error.to_string()))?;
                break;
            }
        }

        let prepared_copy = match super::copy::prepare(&mut transaction.entries[index]) {
            Ok(prepared) => prepared,
            Err(reason) => {
                transaction.entries[index].state = EntryState::ApplyFailed;
                transaction.entries[index].failure_reason = Some(reason);
                transaction.state = TransactionState::ApplyFailed;
                write_journal(&execution.journal_dir, transaction)
                    .map_err(|e| ApplyError::Journal(e.to_string()))?;
                break;
            }
        };
        // Durable `Applying` checkpoint BEFORE the rename syscall. If this
        // write fails, no mutation may happen.
        let in_window = index < window_end;
        // What a refused checkpoint puts back in memory: a plain rename not
        // started yet, and whatever goes in flight with it.
        let before_window = (!in_window
            && !super::compact_recovery::is_enrolled(
                &execution.journal_dir,
                &transaction.transaction_id,
            )
            && prior_state == EntryState::Planned
            && matches!(
                transaction.entries[index].operation,
                TransactionOperation::RenameMove
            )
            && started_over < START_OVER_LIMIT
            && super::gate_pause::may_wait())
        .then(|| {
            let end = transaction.entries.len().min(index + WINDOW_ENTRIES);
            transaction.entries[index..end].to_vec()
        });
        start_entry(&mut transaction.entries[index]);
        #[cfg(target_os = "linux")]
        if let Some(result) = super::compact_recovery::fd_prepare_apply_entry(
            &execution.journal_dir,
            transaction,
            index,
        ) {
            result.map_err(|e| ApplyError::Journal(e.to_string()))?;
        }
        if !in_window {
            if windows_ok && finishing.is_none() && is_windowable(&transaction.entries[index]) {
                window_end = open_window(transaction, index, &preflight_options);
            }
            if let Err(error) = write_journal(&execution.journal_dir, transaction) {
                let error = error.to_string();
                let Some(before) =
                    before_window.filter(|_| super::writer_gate::is_gate_refusal(&error))
                else {
                    return Err(ApplyError::Journal(error));
                };
                // The gate refused before anything was written, and none of
                // these files moved. Give the library back, wait with nothing
                // held, then start this file over: it and every file with it
                // are checked again before they move.
                transaction.entries[index..index + before.len()].clone_from_slice(&before);
                window_end = index;
                drop(catalogue);
                if !super::gate_pause::wait_until_open() {
                    return Err(ApplyError::Journal(error));
                }
                started_over += 1;
                next = index;
                continue;
            }
            started_over = 0;
        }

        super::gate_pause::before_file_change();
        // Mutation window: the rename syscall plus the filesystem
        // confirmation. Nothing else runs while the file is in flight.
        #[cfg(target_os = "linux")]
        let mutation =
            super::compact_recovery::fd_apply_entry(&execution.journal_dir, transaction, index);
        #[cfg(not(target_os = "linux"))]
        let mutation: Option<Result<(), (EntryState, String)>> = None;
        // An entry already applied, or interrupted after its checkpoint (the
        // crash may have followed the link syscall), re-verifies its own
        // journalled link - the conclusion `reconcile_recovery` also reaches.
        let mutation = mutation.or_else(|| {
            match prior_state {
                EntryState::Applied => {
                    reverify_recorded_link(&transaction.entries[index], prior_state)
                }
                // Interrupted before the syscall: no link yet, so create it.
                // Unavailable evidence is kept, never treated as "no link".
                EntryState::Applying => {
                    reverify_recorded_link(&transaction.entries[index], prior_state).filter(
                        |result| {
                            transaction.entries[index].created_link_identity().is_some()
                                || !matches!(result, Err((EntryState::ApplyFailed, _)))
                        },
                    )
                }
                _ => None,
            }
        });
        let mutation = prepared_copy.map(|copy| copy.publish()).or(mutation);
        match mutation
            .unwrap_or_else(|| apply_mutation_in(&transaction.entries[index], &execution.trusted))
        {
            Ok(()) => {
                if let TransactionOperation::CreateSymlink {
                    expected_target, ..
                } = &transaction.entries[index].operation
                    && link_adoption(&transaction.entries[index]) == Some(false)
                    && transaction.entries[index].created_link_identity().is_none()
                {
                    let proof = capture_identity(&transaction.entries[index].destination_path);
                    let target = std::fs::read_link(&transaction.entries[index].destination_path);
                    match (proof, target) {
                        (Ok(proof), Ok(target))
                            if proof.kind == super::model::ObjectKind::Symlink
                                && target == *expected_target =>
                        {
                            transaction.entries[index]
                                .record_created_link(&proof)
                                .map_err(|error| ApplyError::Journal(error.to_string()))?;
                        }
                        _ => {
                            transaction.entries[index].state = EntryState::ApplyFailed;
                            transaction.entries[index].failure_reason =
                                Some("created link could not be proved; review the journal".into());
                            transaction.state = TransactionState::ApplyFailed;
                            write_journal(&execution.journal_dir, transaction)
                                .map_err(|error| ApplyError::Journal(error.to_string()))?;
                            break;
                        }
                    }
                }
                if let Some(catalogue) = catalogue {
                    catalogue
                        .commit()
                        .map_err(|error| ApplyError::Journal(error.to_string()))?;
                }
                transaction.entries[index].state = EntryState::Applied;
                transaction.entries[index].applied_at_unix = Some(crate::dat::sources::now_unix());
                #[cfg(test)]
                test_hook::applied(execution.cancel);
            }
            Err((state, reason)) => {
                if state == EntryState::ApplyFailed
                    && reason == DESTINATION_APPEARED
                    && matches!(
                        transaction.entries[index].operation,
                        TransactionOperation::RenameMove
                    )
                {
                    // The kernel refused the rename itself: nothing moved.
                    transaction.entries[index].unknown.insert(
                        super::model::NOTHING_MOVED_KEY.to_string(),
                        serde_json::Value::Bool(true),
                    );
                }
                let uncertain_link = matches!(
                    &transaction.entries[index].operation,
                    TransactionOperation::CreateSymlink { expected_target, .. }
                        if link_adoption(&transaction.entries[index]) == Some(false)
                            && std::fs::read_link(&transaction.entries[index].destination_path)
                                .is_ok_and(|target| target == *expected_target)
                );
                transaction.entries[index].state = if uncertain_link {
                    EntryState::Applying
                } else {
                    state
                };
                transaction.entries[index].failure_reason = Some(if uncertain_link {
                    format!(
                        "{reason}; a link may have been created but ownership is unproved; recovery requires review"
                    )
                } else {
                    reason
                });
                transaction.state = TransactionState::ApplyFailed;
                if super::exact_resume::has_envelope(transaction) {
                    super::exact_resume::set_state(
                        transaction,
                        super::model::ExactResumeState::Failed,
                    );
                }
                write_journal(&execution.journal_dir, transaction)
                    .map_err(|error| ApplyError::Journal(error.to_string()))?;
                break;
            }
        }
        // Between two plain renames, the next entry's `Applying` checkpoint
        // records this one as `Applied`, so one write serves both. A stop in
        // the gap leaves this entry `Applying` with its file and library
        // moved, which recovery already settles from the disk.
        if finishing.is_none()
            && (index + 1 < window_end
                || next_checkpoint_covers(&execution.journal_dir, transaction, index))
        {
            continue;
        }
        // The library has this move and nothing is held: this may wait.
        write_journal_waiting(&execution.journal_dir, transaction)
            .map_err(|error| ApplyError::Journal(error.to_string()))?;
    }

    // A stop part way through a window: what it had not reached stays planned.
    unwind_window(transaction, 0, window_end);
    if finishing.is_some() && transaction.state == TransactionState::Applying {
        // Cancelled: the started sets are complete, the rest never began.
        transaction.state = TransactionState::ApplyFailed;
        if super::exact_resume::has_envelope(transaction) {
            super::exact_resume::set_state(
                transaction,
                super::model::ExactResumeState::Interrupted,
            );
        }
    } else if transaction.state == TransactionState::Applying {
        transaction.state = TransactionState::Applied;
        if super::exact_resume::has_envelope(transaction) {
            super::exact_resume::set_state(transaction, super::model::ExactResumeState::Completed);
        }
    }
    write_journal_waiting(&execution.journal_dir, transaction)
        .map_err(|error| ApplyError::Journal(error.to_string()))?;

    let summary = TransactionSummary::from_transaction(transaction);
    Ok(ApplyOutcome {
        transaction: transaction.clone(),
        summary,
    })
}

thread_local! {
    static WINDOWS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Held by the game-rename Apply and Undo (see `game_rename`): while it is,
/// the renames of this thread are journalled in windows. Every other caller of
/// the executor (organiser moves, conversions, repairs, projections) keeps its
/// checkpoint before each entry, so what they promise about a failure between
/// two entries is unchanged.
pub struct WindowGuard(());

impl WindowGuard {
    pub fn enter() -> Self {
        WINDOWS.with(|depth| depth.set(depth.get() + 1));
        Self(())
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        WINDOWS.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

pub type HoldBackGate = Box<dyn FnMut(&TransactionEntry) -> Option<String>>;

thread_local! {
    static HOLD_BACK: std::cell::RefCell<Option<HoldBackGate>> =
        const { std::cell::RefCell::new(None) };
}

/// While entered, asked before each entry starts (and before one joins a
/// window; for a disc set the answer has to be the same for all its files): `Some(reason)` skips it, with
/// the reason, and the run carries on. Bulk Rename uses it for games that
/// RetroArch loads during a long run (O8).
pub struct HoldBack(());

impl HoldBack {
    pub fn enter(gate: HoldBackGate) -> Self {
        HOLD_BACK.with(|slot| *slot.borrow_mut() = Some(gate));
        HoldBack(())
    }
}

impl Drop for HoldBack {
    fn drop(&mut self) {
        HOLD_BACK.with(|slot| *slot.borrow_mut() = None);
    }
}

fn held_back(entry: &TransactionEntry) -> Option<String> {
    HOLD_BACK.with(|slot| slot.borrow_mut().as_mut().and_then(|gate| gate(entry)))
}

pub(crate) fn windows_enabled() -> bool {
    WINDOWS.with(|depth| depth.get() > 0)
}

/// How many plain renames one journal write may put in flight together. Each
/// is recorded `Applying` before any of them moves, which is what recovery
/// already settles from the disk, one entry at a time.
const WINDOW_ENTRIES: usize = 32;

/// How often in a row one file is started over because the writer gate closed
/// just before its checkpoint. Each time waits for the gate to open again.
const START_OVER_LIMIT: usize = 10;

/// A plain rename small enough that checking it first is quick, or any rename
/// of a disc set (a set is checked whole before it starts either way).
fn is_windowable(entry: &TransactionEntry) -> bool {
    matches!(entry.operation, TransactionOperation::RenameMove)
        && (crate::database::organisation_paths::disc_set_of(entry).is_some()
            || entry.identity.size_bytes <= SHARED_CHECKPOINT_MAX_BYTES)
}

/// The entries of the disc set `lead`, when they are one unbroken run that
/// starts at `first`, all still planned (`first` itself may already be in
/// flight) and short enough for one window.
fn whole_set_from(
    transaction: &RenameTransaction,
    first: usize,
    lead: &str,
    room: usize,
) -> Option<usize> {
    let members: Vec<usize> = (0..transaction.entries.len())
        .filter(|&other| {
            crate::database::organisation_paths::disc_set_of(&transaction.entries[other]).as_deref()
                == Some(lead)
        })
        .collect();
    let unbroken = members.first() == Some(&first)
        && members.len() <= room
        && members.windows(2).all(|pair| pair[1] == pair[0] + 1);
    let waiting = members.iter().skip(1).all(|&member| {
        transaction.entries[member].state == EntryState::Planned
            && is_windowable(&transaction.entries[member])
    });
    (unbroken && waiting).then_some(members.len())
}

/// Checks the renames after `index` and marks the ones that pass `Applying`
/// in memory, so the caller's one write records them all. A disc set is taken
/// whole or not at all. Stops at the first that is not eligible or does not
/// pass: that one is handled alone when it comes. Returns the index after the
/// last one included.
fn open_window(
    transaction: &mut RenameTransaction,
    index: usize,
    options: &PreflightOptions<'_>,
) -> usize {
    let mark = |transaction: &mut RenameTransaction, from: usize, count: usize| {
        for entry in &mut transaction.entries[from..from + count] {
            entry.preflight_passed = true;
            start_entry(entry);
        }
    };
    let mut end = index + 1;
    // The entry the caller is about to move: the rest of its set goes with it
    // (the set was checked whole when it was reached).
    if let Some(lead) =
        crate::database::organisation_paths::disc_set_of(&transaction.entries[index])
    {
        match whole_set_from(transaction, index, &lead, WINDOW_ENTRIES) {
            Some(count) => {
                mark(transaction, index + 1, count - 1);
                end = index + count;
            }
            None => return end,
        }
    }
    while end < transaction.entries.len() && end - index < WINDOW_ENTRIES {
        let entry = &transaction.entries[end];
        if entry.state != EntryState::Planned || !is_windowable(entry) {
            break;
        }
        // One to hold back is reached alone, outside the window.
        if held_back(entry).is_some() {
            break;
        }
        let count = match crate::database::organisation_paths::disc_set_of(entry) {
            Some(lead) => {
                match whole_set_from(transaction, end, &lead, WINDOW_ENTRIES - (end - index)) {
                    Some(count) => count,
                    None => break,
                }
            }
            None => 1,
        };
        if transaction.entries[end..end + count]
            .iter()
            .any(|member| run_preflight(member, options).is_err())
        {
            break;
        }
        mark(transaction, end, count);
        end += count;
    }
    end
}

/// Puts entries of the window that were never reached back to `Planned`, when
/// their file is still where it was and nothing is at the new name.
fn unwind_window(transaction: &mut RenameTransaction, from: usize, window_end: usize) {
    for entry in transaction
        .entries
        .iter_mut()
        .take(window_end)
        .skip(from)
        .filter(|entry| {
            entry.state == EntryState::Applying
                && matches!(entry.operation, TransactionOperation::RenameMove)
        })
    {
        if std::fs::symlink_metadata(&entry.source_path).is_ok()
            && std::fs::symlink_metadata(&entry.destination_path).is_err()
        {
            entry.state = EntryState::Planned;
        }
    }
}

/// The largest next file whose check is quick enough to share a journal write.
/// Preflight hashes the whole next file before that write, so for a big one
/// the entry just moved would stay unrecorded for seconds or minutes, and the
/// journal cost is a small part of the time there anyway.
const SHARED_CHECKPOINT_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Whether the entry after `index` is certain to write the journal before it
/// changes anything: both are plain renames, neither in a disc set, and this
/// is not a compact-recovery transaction (which checkpoints entry by entry).
fn next_checkpoint_covers(
    journal_dir: &std::path::Path,
    transaction: &RenameTransaction,
    index: usize,
) -> bool {
    let plain = |entry: &TransactionEntry| {
        matches!(entry.operation, TransactionOperation::RenameMove)
            && crate::database::organisation_paths::disc_set_of(entry).is_none()
    };
    let entry = &transaction.entries[index];
    let Some(next) = transaction.entries.get(index + 1) else {
        return false;
    };
    entry.state == EntryState::Applied
        && next.state == EntryState::Planned
        && plain(entry)
        && plain(next)
        && next.identity.size_bytes <= SHARED_CHECKPOINT_MAX_BYTES
        && !super::compact_recovery::is_enrolled(journal_dir, &transaction.transaction_id)
}

/// Rejects plans whose classification provenance is missing or differs from
/// the current classifier. This check is intentionally performed before any
/// journal write or filesystem mutation.
pub(crate) fn validate_classifier_version(plan_version: Option<&str>) -> Result<(), ApplyError> {
    let current = crate::dat::classification::CLASSIFIER_VERSION;
    if plan_version == Some(current) {
        Ok(())
    } else {
        Err(ApplyError::StaleClassifierVersion {
            plan: plan_version.map(str::to_string),
            current: current.to_string(),
        })
    }
}

/// The mutation window: the no-clobber rename and the filesystem confirmation.
///
/// Called only after the entry's `Applying` state has been durably persisted.
/// On success returns `Ok`; on any failure returns the entry state to record
/// (`ApplyFailed`) and the exact reason.
///
/// `pub(crate)` (rather than private): reused, unchanged, by
/// [`crate::repair::quarantine`]'s own per-entry apply loop, which needs to
/// interleave a domain-specific re-proof between entries and so cannot
/// delegate the whole batch to [`apply_transaction`]. Semantics here are not
/// altered by that reuse.
#[cfg(test)]
pub(crate) fn apply_mutation(entry: &TransactionEntry) -> Result<(), (EntryState, String)> {
    apply_mutation_in(entry, &crate::safe_read::TrustedRoots::none())
}

/// [`apply_mutation`] with the transaction's trusted roots: the rename's parent
/// directories are then resolved FROM those roots with per-component
/// `openat(O_NOFOLLOW)`, so an ancestor replaced after preflight is refused
/// rather than followed outside the root.
pub(crate) fn apply_mutation_in(
    entry: &TransactionEntry,
    trusted: &crate::safe_read::TrustedRoots,
) -> Result<(), (EntryState, String)> {
    if matches!(
        entry.operation,
        TransactionOperation::ReplaceExisting { .. }
    ) {
        return super::replacement::apply(entry);
    }
    if let TransactionOperation::CreateSymlink {
        expected_target,
        destination_root,
    } = &entry.operation
    {
        return apply_symlink_mutation(entry, expected_target, destination_root, trusted)
            .map(|_| ());
    }
    if let TransactionOperation::CreateHardlink {
        expected_source,
        destination_root,
    } = &entry.operation
    {
        return apply_hardlink_mutation(entry, expected_source, destination_root);
    }
    if let TransactionOperation::CreateCopy {
        expected_source,
        destination_root,
    } = &entry.operation
    {
        return apply_copy_mutation(entry, expected_source, destination_root);
    }
    // Bind BOTH parent directories (O_NOFOLLOW + identity checked) before anything
    // is touched. The rename below is issued against these descriptors, the source
    // is re-proved inside the bound source directory, and the same descriptors are
    // fsynced, so a directory replaced after this point cannot redirect the
    // rename or receive the durability sync in place of the real one.
    let dirs = super::dirsync::RenameDirs::open_in(&entry.source_path, &entry.destination_path, trusted)
        .map_err(|error| {
            (
                EntryState::ApplyFailed,
                format!("could not bind the parent directories before the rename: {error}; nothing was moved"),
            )
        })?;
    // Re-prove the source immediately before the rename. Preflight validated
    // an earlier moment; a changed or swapped source is refused without
    // touching it.
    match capture_identity(&dirs.source_entry()) {
        Ok(current) if super::identity::identity_matches(&entry.identity, &current) => {}
        Ok(_) => {
            return Err((
                EntryState::ApplyFailed,
                "the source changed after review, or its drive has another number now; it was not \
                 moved. Make a new preview to rename it"
                    .to_string(),
            ));
        }
        Err(error) => {
            return Err((
                EntryState::ApplyFailed,
                format!("could not re-verify the source before the rename: {error}"),
            ));
        }
    }
    run_test_before_rename(&entry.source_path, &entry.destination_path);
    match dirs.rename_noreplace(false) {
        Ok(()) => {
            // The filesystem must confirm the rename (inside the bound
            // directories) before Applied.
            match confirm_rename_bound(entry, &dirs) {
                Ok(()) => {
                    // The bound directories must be durable, and must still be
                    // the directories the paths name, before success is recorded.
                    // The rename has already happened, so a failure leaves the
                    // entry in flight (`Applying`), never `Applied` and never
                    // reported as unchanged; it is not retried.
                    dirs.sync_and_verify(false).map_err(|error| {
                        (
                            EntryState::Applying,
                            format!(
                                "the rename completed but its directory entries could not be \
                                 synchronised ({error}); the file is at the destination and the \
                                 completion was not recorded - review before any further action"
                            ),
                        )
                    })
                }
                Err(reason) => restore_failed_rename(entry, &dirs, reason),
            }
        }
        Err(NoClobberError::DestinationExists) => {
            Err((EntryState::ApplyFailed, DESTINATION_APPEARED.to_string()))
        }
        Err(error) => Err((EntryState::ApplyFailed, error.to_string())),
    }
}

/// Records that `entry` is about to start moving (the durable `Applying`
/// checkpoint). Any earlier "nothing moved" mark is dropped here, so a mark
/// can never outlive a later start of the same entry: from now on a failure
/// may have happened after the file moved.
pub(crate) fn start_entry(entry: &mut TransactionEntry) {
    entry.unknown.remove(super::model::NOTHING_MOVED_KEY);
    entry.state = EntryState::Applying;
}

/// The no-replace rename was refused because the destination name had been
/// taken since the check: the syscall changed nothing. The apply loop reads
/// this exact reason to mark the entry as nothing moved.
const DESTINATION_APPEARED: &str =
    "the destination appeared during apply and was never overwritten";

/// A swap landing between the source re-proof and the rename can still move a
/// replacement object. Never report that as success: if the object now at the
/// destination is not the reviewed one and the source name is free, put it back
/// (descriptor-bound, no overwrite). A restore failure is reported, not hidden.
fn restore_failed_rename(
    entry: &TransactionEntry,
    dirs: &super::dirsync::RenameDirs,
    reason: String,
) -> Result<(), (EntryState, String)> {
    let moved_foreign_object = std::fs::symlink_metadata(dirs.source_entry()).is_err()
        && matches!(
            capture_identity(&dirs.destination_entry()),
            Ok(current) if !super::identity::identity_matches(&entry.identity, &current)
        );
    if moved_foreign_object {
        return match dirs.rename_noreplace(true) {
            Ok(()) => {
                // The rename AND its reversal both happened; only a durable
                // reversal settles the entry as an unchanged failure. If the sync
                // fails the on-disk directory entries are not proven, so the entry
                // stays in flight (`Applying`): never `ApplyFailed`/settled, which
                // would let a crash resurface the moved replacement and a replay
                // proceed on an unproven state.
                match dirs.sync_and_verify(true) {
                    Ok(()) => Err((
                        EntryState::ApplyFailed,
                        format!("{reason}; the replacement object was restored to the source path"),
                    )),
                    Err(error) => Err((
                        EntryState::Applying,
                        format!(
                            "{reason}; the replacement object was restored to the source path \
                             but the directory entries could not be synchronised ({error}); the \
                             restore was not recorded as durable - review before any further action"
                        ),
                    )),
                }
            }
            Err(error) => Err((
                EntryState::ApplyFailed,
                format!("{reason}; could not restore the moved replacement: {error}"),
            )),
        };
    }
    Err((EntryState::ApplyFailed, reason))
}

#[cfg(test)]
thread_local! {
    static TEST_BEFORE_RENAME: std::cell::Cell<Option<fn(&std::path::Path)>> = const { std::cell::Cell::new(None) };
}

/// Indexes of the save entries (organisation_paths SAVE_KEY, naming their
/// game) not yet moved whose game has moved: finished after a cancel. Not
/// yet moved = from `from` (the entry the loop is at) on, `Planned`, or
/// `Applying` because an open window marked it ahead (Bulk Rename).
fn saves_of_moved_games(
    transaction: &RenameTransaction,
    from: usize,
) -> std::collections::BTreeSet<usize> {
    let moved: std::collections::BTreeSet<&std::path::Path> = transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .map(|entry| entry.source_path.as_path())
        .collect();
    transaction
        .entries
        .iter()
        .enumerate()
        .skip(from)
        .filter(|(_, entry)| matches!(entry.state, EntryState::Planned | EntryState::Applying))
        .filter(|(_, entry)| {
            entry
                .unknown
                .get(crate::database::organisation_paths::SAVE_KEY)
                .and_then(|value| value.get("game"))
                .and_then(|value| value.as_str())
                .is_some_and(|game| moved.contains(std::path::Path::new(game)))
        })
        .map(|(index, _)| index)
        .collect()
}

#[cfg(test)]
pub(crate) fn set_test_before_rename_hook(hook: Option<fn(&std::path::Path)>) {
    TEST_BEFORE_RENAME.with(|cell| cell.set(hook));
}

#[cfg(test)]
fn run_test_before_rename(source: &std::path::Path, _destination: &std::path::Path) {
    TEST_BEFORE_RENAME.with(|cell| {
        if let Some(hook) = cell.take() {
            hook(source);
        }
    });
}

#[cfg(not(test))]
fn run_test_before_rename(_source: &std::path::Path, _destination: &std::path::Path) {}

fn apply_copy_mutation(
    _entry: &TransactionEntry,
    _expected_source: &std::path::Path,
    _destination_root: &std::path::Path,
) -> Result<(), (EntryState, String)> {
    Err((
        EntryState::ApplyFailed,
        "copy requires journalled exclusive staging through apply_transaction".into(),
    ))
}

fn apply_hardlink_mutation(
    entry: &TransactionEntry,
    expected_source: &std::path::Path,
    destination_root: &std::path::Path,
) -> Result<(), (EntryState, String)> {
    if !expected_source.is_absolute()
        || expected_source != entry.source_path
        || !super::preflight::destination_is_confined(&entry.destination_path, destination_root)
    {
        return Err((
            EntryState::ApplyFailed,
            "invalid journalled hardlink source or destination".to_string(),
        ));
    }
    let source = capture_identity(&entry.source_path).map_err(|_| {
        (
            EntryState::ApplyFailed,
            "hardlink source no longer exists".to_string(),
        )
    })?;
    if source.kind != super::model::ObjectKind::RegularFile
        || !super::identity::identity_matches(&entry.identity, &source)
    {
        return Err((
            EntryState::ApplyFailed,
            "hardlink source changed since review".to_string(),
        ));
    }
    match std::fs::symlink_metadata(&entry.destination_path) {
        Ok(_) => {
            return Err((
                EntryState::ApplyFailed,
                "destination already exists and was not replaced".to_string(),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err((EntryState::ApplyFailed, error.to_string())),
    }
    std::fs::hard_link(expected_source, &entry.destination_path)
        .map_err(|error| (EntryState::ApplyFailed, error.to_string()))?;
    let source_after = capture_identity(&entry.source_path).map_err(|_| {
        (
            EntryState::ApplyFailed,
            "hardlink source disappeared".to_string(),
        )
    })?;
    let destination_after = capture_identity(&entry.destination_path).map_err(|_| {
        (
            EntryState::ApplyFailed,
            "created hardlink destination disappeared".to_string(),
        )
    })?;
    if super::identity::identity_matches(&entry.identity, &source_after)
        && super::identity::identity_matches(&entry.identity, &destination_after)
    {
        Ok(())
    } else {
        Err((
            EntryState::ApplyFailed,
            "created hardlink failed identity verification".to_string(),
        ))
    }
}

/// Entry metadata recording absence before a new `CreateSymlink` checkpoint.
/// New entries write `false`; older journals may contain `true` for an
/// adopted, unowned link, which Undo must leave in place. A missing marker
/// never authorizes adoption or removal.
pub(crate) const LINK_ADOPTED_KEY: &str = "emuwiz_link_adopted_v1";

/// The recorded adoption decision for a link entry, if any.
pub(crate) fn link_adoption(entry: &TransactionEntry) -> Option<bool> {
    match &entry.operation {
        TransactionOperation::CreateSymlink { .. } => entry
            .unknown
            .get(LINK_ADOPTED_KEY)
            .and_then(|v| v.as_bool()),
        _ => None,
    }
}

/// Whether the exact link is present. Only `NotFound` proves absence: any other
/// error is unavailable evidence, never "absent".
fn probe_exact_link(
    entry: &TransactionEntry,
    expected_target: &std::path::Path,
) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(&entry.destination_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        Ok(metadata) if !metadata.file_type().is_symlink() => Ok(false),
        Ok(_) => Ok(std::fs::read_link(&entry.destination_path)? == expected_target),
    }
}

/// Journals absence for a fresh link entry. Existing or unavailable evidence
/// records nothing, so the caller fails before its checkpoint.
pub(crate) fn record_link_adoption(entry: &mut TransactionEntry) -> Result<(), String> {
    let TransactionOperation::CreateSymlink { .. } = &entry.operation else {
        return Ok(());
    };
    match std::fs::symlink_metadata(&entry.destination_path) {
        Ok(_) => return Err("the destination appeared before the link checkpoint; it is not owned by this transaction".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("link evidence unavailable: {error}")),
    }
    entry
        .unknown
        .insert(LINK_ADOPTED_KEY.to_string(), serde_json::Value::Bool(false));
    Ok(())
}

/// Repeating Apply on a link entry this transaction already applied (or was
/// applying when interrupted): its own recorded link must be exactly in place.
/// Nothing is created; an absent link fails the entry for review.
pub(crate) fn reverify_recorded_link(
    entry: &TransactionEntry,
    prior_state: EntryState,
) -> Option<Result<(), (EntryState, String)>> {
    link_adoption(entry)?;
    let TransactionOperation::CreateSymlink {
        expected_target, ..
    } = &entry.operation
    else {
        return None;
    };
    Some(match probe_exact_link(entry, expected_target) {
        Ok(true)
            if entry.created_link_identity().is_some_and(|proof| {
                capture_identity(&entry.destination_path)
                    .is_ok_and(|actual| super::identity::link_identity_matches(&proof, &actual))
            }) =>
        {
            Ok(())
        }
        Ok(true) => Err((
            EntryState::ApplyFailed,
            "the link at the destination is not this transaction's proved object".to_string(),
        )),
        Ok(false) => Err((
            if entry.created_link_identity().is_some() {
                prior_state
            } else {
                EntryState::ApplyFailed
            },
            "the link recorded by this transaction is no longer in place".to_string(),
        )),
        // Unavailable evidence keeps the entry's outcome (and its Undo
        // eligibility); only the transaction fails.
        Err(error) => Err((prior_state, format!("link evidence unavailable: {error}"))),
    })
}

fn apply_symlink_mutation(
    entry: &TransactionEntry,
    expected_target: &std::path::Path,
    destination_root: &std::path::Path,
    trusted: &crate::safe_read::TrustedRoots,
) -> Result<(), (EntryState, String)> {
    if !expected_target.is_absolute() || expected_target != entry.source_path {
        return Err((
            EntryState::ApplyFailed,
            "invalid journalled symlink target".to_string(),
        ));
    }
    if !super::preflight::destination_is_confined(&entry.destination_path, destination_root) {
        return Err((
            EntryState::ApplyFailed,
            "link destination is outside its approved root".to_string(),
        ));
    }
    let source = capture_identity(&entry.source_path).map_err(|_| {
        (
            EntryState::ApplyFailed,
            "link source no longer exists".to_string(),
        )
    })?;
    if source.kind != super::model::ObjectKind::RegularFile
        || !super::identity::identity_matches(&entry.identity, &source)
    {
        return Err((
            EntryState::ApplyFailed,
            "link source changed since review".to_string(),
        ));
    }
    let adoption = link_adoption(entry);
    match std::fs::symlink_metadata(&entry.destination_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            match std::fs::read_link(&entry.destination_path) {
                Ok(target) if target == expected_target => {
                    return Err((
                        EntryState::ApplyFailed,
                        "the existing link has no matching creation proof from this transaction"
                            .to_string(),
                    ));
                }
                _ => {
                    return Err((
                        EntryState::ApplyFailed,
                        "destination symlink points elsewhere".to_string(),
                    ));
                }
            }
        }
        Ok(_) => {
            return Err((
                EntryState::ApplyFailed,
                "destination already exists and was not replaced".to_string(),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if adoption == Some(true) {
                return Err((
                    EntryState::ApplyFailed,
                    "the adopted link disappeared before it could be confirmed".to_string(),
                ));
            }
        }
        Err(error) => return Err((EntryState::ApplyFailed, error.to_string())),
    }
    #[cfg(unix)]
    {
        let dirs = super::dirsync::RenameDirs::open_in(
            &entry.source_path,
            &entry.destination_path,
            trusted,
        )
        .map_err(|error| {
            (
                EntryState::ApplyFailed,
                format!("could not bind link directories: {error}"),
            )
        })?;
        let bound_source = capture_identity(&dirs.source_entry()).map_err(|error| {
            (
                EntryState::ApplyFailed,
                format!("bound link source is unavailable: {error}"),
            )
        })?;
        if !super::identity::identity_matches(&entry.identity, &bound_source) {
            return Err((
                EntryState::ApplyFailed,
                "bound link source changed since review".into(),
            ));
        }
        dirs.create_link(expected_target)
            .map_err(|error| (EntryState::ApplyFailed, error.to_string()))?;
        let source_after = capture_identity(&dirs.source_entry()).map_err(|_| {
            (
                EntryState::ApplyFailed,
                "link source disappeared".to_string(),
            )
        })?;
        if super::preflight::destination_is_confined(&entry.destination_path, destination_root)
            && super::identity::identity_matches(&entry.identity, &source_after)
        {
            Ok(())
        } else {
            Err((
                EntryState::ApplyFailed,
                "created link failed verification".into(),
            ))
        }
    }
    #[cfg(not(unix))]
    {
        Err((
            EntryState::ApplyFailed,
            "symlink creation is unsupported on this platform".to_string(),
        ))
    }
}

/// Confirms, from the filesystem and INSIDE the bound directories, that a rename
/// actually happened: the source is gone and the destination exists with the
/// recorded identity.
fn confirm_rename_bound(
    entry: &TransactionEntry,
    dirs: &super::dirsync::RenameDirs,
) -> Result<(), String> {
    if std::fs::symlink_metadata(dirs.source_entry()).is_ok() {
        return Err("the source still exists after the rename".to_string());
    }
    match capture_identity(&dirs.destination_entry()) {
        Err(_) => Err("the destination does not exist after the rename".to_string()),
        Ok(current) => {
            if super::identity::identity_matches(&entry.identity, &current) {
                Ok(())
            } else {
                Err("the destination identity does not match the recorded source".to_string())
            }
        }
    }
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

/// Test hook: runs after each entry is applied, with the number applied so
/// far and the cancel flag (failure injection: cancel, change or occupy a
/// file mid-Apply).
#[cfg(test)]
pub(crate) mod test_hook {
    use std::cell::RefCell;
    use std::sync::atomic::AtomicBool;
    type Hook = Box<dyn FnMut(usize, &AtomicBool)>;
    thread_local! {
        static AFTER_APPLIED: RefCell<Option<(usize, Hook)>> = const { RefCell::new(None) };
    }
    pub(crate) fn after_applied(hook: impl FnMut(usize, &AtomicBool) + 'static) {
        AFTER_APPLIED.with(|slot| *slot.borrow_mut() = Some((0, Box::new(hook))));
    }
    pub(crate) fn clear() {
        AFTER_APPLIED.with(|slot| *slot.borrow_mut() = None);
    }
    pub(super) fn applied(cancel: &AtomicBool) {
        AFTER_APPLIED.with(|slot| {
            if let Some((count, hook)) = slot.borrow_mut().as_mut() {
                *count += 1;
                hook(*count, cancel);
            }
        });
    }
}
