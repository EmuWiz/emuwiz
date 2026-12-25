//! Approval-bound exact resume for DAT rename transactions.
//!
//! Exact resume is deliberately a separate executor from fresh apply. It
//! consumes the immutable approval envelope captured when the DAT plan was
//! reviewed, proves the envelope still matches the journal and current plan
//! identity, reconciles every operation against the filesystem, and only then
//! reuses the existing no-clobber mutation primitive.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::dat::rename_plan::RenamePlan;
use crate::safe_read::TrustedRoots;

use super::executor::apply_mutation_in;
use super::identity::{capture_identity, identity_matches};
use super::journal::write_journal;
use super::model::{
    EntryState, ExactResumeEnvelope, ExactResumeOperation, ExactResumeState, ObjectIdentity,
    RenameTransaction, TransactionOperation, TransactionState,
};
use super::preflight::{DirectoryPolicy, PreflightOptions, batch_destinations, run_preflight};

/// The first approval-envelope format. Unknown versions are never guessed at.
pub const EXACT_RESUME_FORMAT_VERSION: u32 = 1;

const ENVELOPE_KEY: &str = "emuwiz_exact_resume_envelope";
const STATE_KEY: &str = "emuwiz_exact_resume_state";

/// The read-only answer about whether an exact retry can be offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactResumeInspection {
    Available {
        pending_operations: usize,
        interrupted: bool,
    },
    AlreadyComplete,
    /// A legacy journal has no approval-bound envelope and cannot be upgraded.
    UnavailableLegacy,
    Refused(ExactResumeRefusal),
}

/// A typed reason exact resume is unavailable or must be refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactResumeRefusal {
    UnsupportedVersion(u32),
    MissingApprovalEvidence,
    MissingCheckpoint,
    EnvelopeTransactionMismatch,
    EnvelopeOperationSetMismatch,
    DuplicateApprovalPath,
    PlanDigestMismatch,
    GenerationMismatch {
        approved: u64,
        current: u64,
    },
    UnsupportedOperation,
    ChangedSource(PathBuf),
    DestinationConflict(PathBuf),
    CannotProveRemaining(PathBuf),
    /// Filesystem evidence is unavailable; no permanent verdict or replay.
    EvidenceUnavailable(PathBuf),
    /// An unfinished Undo needs a name, or History did not answer; Resume
    /// can be pressed again.
    NameReserved(String),
    AlreadySettled(TransactionState),
    InconsistentCompletion,
    NotResumable,
}

impl std::fmt::Display for ExactResumeRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported exact-resume format version {version}")
            }
            Self::MissingApprovalEvidence => write!(
                f,
                "exact resume unavailable: required approval evidence is missing"
            ),
            Self::MissingCheckpoint => {
                write!(f, "exact resume unavailable: durable checkpoint is missing")
            }
            Self::EnvelopeTransactionMismatch => {
                write!(f, "exact resume envelope does not match its transaction")
            }
            Self::EnvelopeOperationSetMismatch => {
                write!(f, "exact resume operation set does not match the journal")
            }
            Self::DuplicateApprovalPath => write!(
                f,
                "exact resume approval evidence contains a duplicate path"
            ),
            Self::PlanDigestMismatch => write!(f, "the approved plan digest no longer matches"),
            Self::GenerationMismatch { approved, current } => write!(
                f,
                "the approved generation is stale (approved {approved}, current {current})"
            ),
            Self::UnsupportedOperation => {
                write!(f, "the exact-resume operation kind is unsupported")
            }
            Self::ChangedSource(path) => {
                write!(f, "the approved source changed: {}", path.display())
            }
            Self::DestinationConflict(path) => write!(
                f,
                "the destination conflicts with the approved operation: {}",
                path.display()
            ),
            Self::CannotProveRemaining(path) => write!(
                f,
                "the filesystem cannot prove the exact remaining operation: {}",
                path.display()
            ),
            Self::EvidenceUnavailable(path) => write!(
                f,
                "the filesystem evidence for {} is unavailable; nothing was resumed or recorded",
                path.display()
            ),
            Self::NameReserved(why) => write!(f, "{why}"),
            Self::AlreadySettled(state) => {
                write!(f, "the transaction is already settled as {state:?}")
            }
            Self::InconsistentCompletion => write!(
                f,
                "the completion checkpoint is inconsistent with the operation states"
            ),
            Self::NotResumable => write!(f, "the transaction is marked not resumable"),
        }
    }
}

/// Errors after an exact resume has passed its structural gates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExactResumeError {
    Refused(ExactResumeRefusal),
    Journal(String),
    Preflight { path: PathBuf, reasons: Vec<String> },
    Mutation { path: PathBuf, reason: String },
}

impl std::fmt::Display for ExactResumeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => reason.fmt(f),
            Self::Journal(detail) => {
                write!(f, "could not write the exact-resume journal: {detail}")
            }
            Self::Preflight { path, reasons } => write!(
                f,
                "exact resume preflight failed for {}: {}",
                path.display(),
                reasons.join("; ")
            ),
            Self::Mutation { path, reason } => {
                write!(f, "exact resume failed for {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for ExactResumeError {}

/// The result of an exact-resume attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactResumeResult {
    Completed,
    AlreadyComplete,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactResumeOutcome {
    pub result: ExactResumeResult,
    pub transaction: RenameTransaction,
}

/// Inputs to the separate exact-resume executor. The caller supplies the
/// current plan digest; no fresh plan is built by this path.
#[derive(Debug)]
pub struct ExactResumeExecution<'a> {
    pub transaction: &'a mut RenameTransaction,
    pub current_generation: u64,
    pub current_plan_digest: String,
    pub trusted: TrustedRoots,
    pub journal_dir: PathBuf,
    pub cancel: &'a AtomicBool,
}

/// Computes the digest bound into an approval envelope.
///
/// `RenamePlan` is intentionally a read-only model rather than a persisted
/// wire type. Its complete debug representation is combined with the exact,
/// sorted approval set so every plan field and approval decision participates
/// in the digest without introducing a second plan serializer.
pub fn compute_plan_digest(plan: &RenamePlan, approved_paths: &BTreeSet<String>) -> String {
    let canonical = format!("{plan:?}\nAPPROVED:{approved_paths:?}");
    hex(&Sha256::digest(canonical.as_bytes()))
}

/// Builds the immutable envelope at review/approval time.
pub fn build_envelope(
    plan: &RenamePlan,
    approved_paths: &BTreeSet<String>,
    transaction: &RenameTransaction,
    created_at_unix: u64,
) -> ExactResumeEnvelope {
    let operations = transaction
        .entries
        .iter()
        .enumerate()
        .map(|(index, entry)| ExactResumeOperation {
            index,
            source_path: entry.source_path.clone(),
            destination_path: entry.destination_path.clone(),
            operation: entry.operation.clone(),
            identity: entry.identity.clone(),
            original_basename: entry.original_basename.clone(),
            proposed_basename: entry.proposed_basename.clone(),
        })
        .collect();
    ExactResumeEnvelope {
        format_version: EXACT_RESUME_FORMAT_VERSION,
        transaction_id: transaction.transaction_id.clone(),
        approved_generation: plan.generation,
        classifier_version: plan.classifier_version.clone(),
        plan_digest: compute_plan_digest(plan, approved_paths),
        source_scan_root: plan.scan_root.clone(),
        approved_source_paths: approved_paths.iter().cloned().collect(),
        operations,
        created_at_unix,
    }
}

/// Stores the typed envelope in the journal's forward-compatible payload.
/// Keeping this in `unknown` preserves the public transaction shape used by
/// GUI and non-DAT repair fixtures while making the presence of the reserved
/// keys an explicit legacy boundary.
pub(crate) fn store_envelope(transaction: &mut RenameTransaction, envelope: ExactResumeEnvelope) {
    transaction.unknown.insert(
        ENVELOPE_KEY.to_string(),
        serde_json::to_value(envelope).expect("exact resume envelope is serializable"),
    );
}

pub(crate) fn set_state(transaction: &mut RenameTransaction, state: ExactResumeState) {
    transaction.unknown.insert(
        STATE_KEY.to_string(),
        serde_json::to_value(state).expect("exact resume state is serializable"),
    );
}

pub(crate) fn has_envelope(transaction: &RenameTransaction) -> bool {
    transaction.unknown.contains_key(ENVELOPE_KEY)
}

/// Reads the durable exact-resume checkpoint without requiring a current plan.
///
/// History cleanup uses this to distinguish a legacy journal (no envelope), an
/// explicitly refused exact-resume record, and a record whose approved
/// envelope may still become usable after a current plan is loaded. A malformed
/// checkpoint remains an error so callers can fail closed.
pub fn exact_resume_state(
    transaction: &RenameTransaction,
) -> Result<Option<ExactResumeState>, ExactResumeRefusal> {
    read_state(transaction)
}

fn read_envelope(
    transaction: &RenameTransaction,
) -> Result<Option<ExactResumeEnvelope>, ExactResumeRefusal> {
    let Some(value) = transaction.unknown.get(ENVELOPE_KEY) else {
        return Ok(None);
    };
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|_| ExactResumeRefusal::MissingApprovalEvidence)
}

fn read_state(
    transaction: &RenameTransaction,
) -> Result<Option<ExactResumeState>, ExactResumeRefusal> {
    let Some(value) = transaction.unknown.get(STATE_KEY) else {
        return Ok(None);
    };
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|_| ExactResumeRefusal::MissingCheckpoint)
}

/// Inspects only the durable transaction/envelope. Filesystem reconciliation
/// is performed by [`resume_exact_transaction`] immediately before mutation.
pub fn inspect_exact_resume(
    transaction: &RenameTransaction,
    current_generation: u64,
    current_plan_digest: &str,
) -> ExactResumeInspection {
    let envelope = match read_envelope(transaction) {
        Ok(Some(envelope)) => envelope,
        Ok(None) => return ExactResumeInspection::UnavailableLegacy,
        Err(reason) => return ExactResumeInspection::Refused(reason),
    };
    if let Err(reason) = validate_structure(transaction, &envelope) {
        return ExactResumeInspection::Refused(reason);
    }
    if envelope.approved_generation != current_generation {
        return ExactResumeInspection::Refused(ExactResumeRefusal::GenerationMismatch {
            approved: envelope.approved_generation,
            current: current_generation,
        });
    }
    if envelope.plan_digest != current_plan_digest {
        return ExactResumeInspection::Refused(ExactResumeRefusal::PlanDigestMismatch);
    }
    let state = match read_state(transaction) {
        Ok(state) => state,
        Err(reason) => return ExactResumeInspection::Refused(reason),
    };
    match state {
        Some(ExactResumeState::NotResumable) => {
            ExactResumeInspection::Refused(ExactResumeRefusal::NotResumable)
        }
        Some(ExactResumeState::Completed) => {
            if transaction.state == TransactionState::Applied
                && transaction
                    .entries
                    .iter()
                    .all(|entry| entry.state == EntryState::Applied)
            {
                ExactResumeInspection::AlreadyComplete
            } else {
                ExactResumeInspection::Refused(ExactResumeRefusal::InconsistentCompletion)
            }
        }
        // Any rollback state is settled: reconciliation would reset reversed
        // entries to Planned and resume would replay them.
        _ if is_rollback_state(transaction.state) => {
            ExactResumeInspection::Refused(ExactResumeRefusal::AlreadySettled(transaction.state))
        }
        _ if transaction.state == TransactionState::Applied
            && transaction
                .entries
                .iter()
                .all(|entry| entry.state == EntryState::Applied) =>
        {
            ExactResumeInspection::AlreadyComplete
        }
        _ => ExactResumeInspection::Available {
            pending_operations: transaction
                .entries
                .iter()
                .filter(|entry| entry.state != EntryState::Applied)
                .count(),
            interrupted: transaction.state.needs_recovery()
                || state == Some(ExactResumeState::Interrupted),
        },
    }
}

fn is_rollback_state(state: TransactionState) -> bool {
    matches!(
        state,
        TransactionState::RolledBack
            | TransactionState::RollingBack
            | TransactionState::RollbackFailed
    )
}

/// Reconciles and executes the exact approved operation set. No fresh plan or
/// fresh approval set is accepted by this function.
pub fn resume_exact_transaction(
    execution: &mut ExactResumeExecution<'_>,
) -> Result<ExactResumeOutcome, ExactResumeError> {
    let _live = super::journal::mark_transaction_live(
        &execution.journal_dir,
        &execution.transaction.transaction_id,
    )
    .map_err(ExactResumeError::Journal)?;
    super::journal::verify_applied_containment(execution.transaction)
        .map_err(|e| ExactResumeError::Journal(e.to_string()))?;
    let envelope = match read_envelope(execution.transaction) {
        Ok(Some(envelope)) => envelope,
        Ok(None) => {
            return Err(ExactResumeError::Refused(
                ExactResumeRefusal::MissingApprovalEvidence,
            ));
        }
        Err(reason) => return refuse(execution.transaction, &execution.journal_dir, reason),
    };
    if let Err(reason) = validate_structure(execution.transaction, &envelope).and_then(|()| {
        validate_current_identity(
            execution.transaction,
            &envelope,
            execution.current_generation,
            &execution.current_plan_digest,
        )
    }) {
        return refuse(execution.transaction, &execution.journal_dir, reason);
    }
    let state = match read_state(execution.transaction) {
        Ok(Some(state)) => state,
        Ok(None) => {
            return refuse(
                execution.transaction,
                &execution.journal_dir,
                ExactResumeRefusal::MissingCheckpoint,
            );
        }
        Err(reason) => return refuse(execution.transaction, &execution.journal_dir, reason),
    };
    if state == ExactResumeState::NotResumable {
        return Err(ExactResumeError::Refused(ExactResumeRefusal::NotResumable));
    }
    if is_rollback_state(execution.transaction.state) {
        return Err(ExactResumeError::Refused(
            ExactResumeRefusal::AlreadySettled(execution.transaction.state),
        ));
    }
    let all_applied = execution.transaction.state == TransactionState::Applied
        && execution
            .transaction
            .entries
            .iter()
            .all(|entry| entry.state == EntryState::Applied);
    if state == ExactResumeState::Completed && !all_applied {
        return refuse(
            execution.transaction,
            &execution.journal_dir,
            ExactResumeRefusal::InconsistentCompletion,
        );
    }
    if state == ExactResumeState::Completed || all_applied {
        return Ok(ExactResumeOutcome {
            result: ExactResumeResult::AlreadyComplete,
            transaction: execution.transaction.clone(),
        });
    }

    if let Err(reason) = reconcile_exact_entries(execution.transaction, &execution.trusted) {
        // A transient lookup failure is not a permanent recovery verdict.
        if matches!(reason, ExactResumeRefusal::EvidenceUnavailable(_)) {
            return Err(ExactResumeError::Refused(reason));
        }
        return refuse(execution.transaction, &execution.journal_dir, reason);
    }

    let pending = execution
        .transaction
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| (entry.state != EntryState::Applied).then_some(index))
        .collect::<Vec<_>>();
    if pending.is_empty() {
        execution.transaction.state = TransactionState::Applied;
        set_state(execution.transaction, ExactResumeState::Completed);
        persist(execution)?;
        return Ok(ExactResumeOutcome {
            result: ExactResumeResult::Completed,
            transaction: execution.transaction.clone(),
        });
    }

    // The same names as every rename: asked for all before the first write,
    // and again before each one (an Undo may start meanwhile).
    let reserved = |why| ExactResumeError::Refused(ExactResumeRefusal::NameReserved(why));
    let mut watch = crate::dat::rom_organisation::game_rename::ReservedWatch::open(
        &execution.journal_dir,
        &execution.transaction.transaction_id,
        false,
    )
    .map_err(reserved)?;
    for &index in &pending {
        name_is_free(&mut watch, &execution.transaction.entries[index]).map_err(reserved)?;
    }

    execution.transaction.state = TransactionState::Applying;
    set_state(execution.transaction, ExactResumeState::Pending);
    persist(execution)?;

    let approved_paths = envelope
        .approved_source_paths
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    let destinations = batch_destinations(&execution.transaction.entries);
    for index in pending {
        if execution.cancel.load(Ordering::Relaxed) {
            execution.transaction.state = TransactionState::ApplyFailed;
            set_state(execution.transaction, ExactResumeState::Interrupted);
            persist(execution)?;
            return Ok(ExactResumeOutcome {
                result: ExactResumeResult::Interrupted,
                transaction: execution.transaction.clone(),
            });
        }
        if let Err(why) = name_is_free(&mut watch, &execution.transaction.entries[index]) {
            execution.transaction.state = TransactionState::ApplyFailed;
            set_state(execution.transaction, ExactResumeState::Interrupted);
            persist(execution)?;
            return Err(reserved(why));
        }
        let options = PreflightOptions {
            plan_generation: envelope.approved_generation,
            current_generation: execution.current_generation,
            approved_paths: &approved_paths,
            trusted: &execution.trusted,
            batch_destinations: &destinations,
            directory_policy: DirectoryPolicy::SameDirectory,
            allow_symlink_source: false,
        };
        if let Err(failures) = run_preflight(&execution.transaction.entries[index], &options) {
            let reasons = failures
                .iter()
                .map(|failure| failure.reason())
                .collect::<Vec<_>>();
            execution.transaction.entries[index].preflight_passed = false;
            execution.transaction.entries[index].preflight_failures = reasons.clone();
            execution.transaction.entries[index].failure_reason = Some(reasons.join("; "));
            execution.transaction.entries[index].state = EntryState::ApplyFailed;
            execution.transaction.state = TransactionState::ApplyFailed;
            set_state(execution.transaction, ExactResumeState::NotResumable);
            persist(execution)?;
            return Err(ExactResumeError::Preflight {
                path: execution.transaction.entries[index].source_path.clone(),
                reasons,
            });
        }
        execution.transaction.entries[index].preflight_passed = true;
        execution.transaction.entries[index].state = EntryState::Applying;
        persist(execution)?;
        match apply_mutation_in(&execution.transaction.entries[index], &execution.trusted) {
            Ok(()) => {
                execution.transaction.entries[index].state = EntryState::Applied;
                execution.transaction.entries[index].applied_at_unix =
                    Some(crate::dat::sources::now_unix());
                persist(execution)?;
            }
            Err((state, reason)) => {
                execution.transaction.entries[index].state = state;
                execution.transaction.entries[index].failure_reason = Some(reason.clone());
                execution.transaction.state = TransactionState::ApplyFailed;
                set_state(execution.transaction, ExactResumeState::Failed);
                persist(execution)?;
                return Err(ExactResumeError::Mutation {
                    path: execution.transaction.entries[index].source_path.clone(),
                    reason,
                });
            }
        }
    }
    execution.transaction.state = TransactionState::Applied;
    set_state(execution.transaction, ExactResumeState::Completed);
    persist(execution)?;
    Ok(ExactResumeOutcome {
        result: ExactResumeResult::Completed,
        transaction: execution.transaction.clone(),
    })
}

fn name_is_free(
    watch: &mut crate::dat::rom_organisation::game_rename::ReservedWatch,
    entry: &super::model::TransactionEntry,
) -> Result<(), String> {
    watch
        .current()?
        .conflict(&entry.source_path, &entry.destination_path)
        .map_or(Ok(()), Err)
}

fn persist(execution: &ExactResumeExecution<'_>) -> Result<(), ExactResumeError> {
    write_journal(&execution.journal_dir, execution.transaction)
        .map_err(|error| ExactResumeError::Journal(error.to_string()))
}

fn refuse(
    transaction: &mut RenameTransaction,
    journal_dir: &Path,
    reason: ExactResumeRefusal,
) -> Result<ExactResumeOutcome, ExactResumeError> {
    set_state(transaction, ExactResumeState::NotResumable);
    write_journal(journal_dir, transaction)
        .map_err(|error| ExactResumeError::Journal(error.to_string()))?;
    Err(ExactResumeError::Refused(reason))
}

fn validate_current_identity(
    transaction: &RenameTransaction,
    envelope: &ExactResumeEnvelope,
    current_generation: u64,
    current_plan_digest: &str,
) -> Result<(), ExactResumeRefusal> {
    if envelope.approved_generation != current_generation {
        return Err(ExactResumeRefusal::GenerationMismatch {
            approved: envelope.approved_generation,
            current: current_generation,
        });
    }
    if envelope.plan_digest != current_plan_digest {
        return Err(ExactResumeRefusal::PlanDigestMismatch);
    }
    if transaction.classifier_version.as_deref() != Some(envelope.classifier_version.as_str()) {
        return Err(ExactResumeRefusal::MissingApprovalEvidence);
    }
    Ok(())
}

fn validate_structure(
    transaction: &RenameTransaction,
    envelope: &ExactResumeEnvelope,
) -> Result<(), ExactResumeRefusal> {
    if envelope.format_version != EXACT_RESUME_FORMAT_VERSION {
        return Err(ExactResumeRefusal::UnsupportedVersion(
            envelope.format_version,
        ));
    }
    if read_state(transaction)?.is_none() {
        return Err(ExactResumeRefusal::MissingCheckpoint);
    }
    if envelope.transaction_id != transaction.transaction_id
        || envelope.approved_generation != transaction.plan_generation
        || envelope.source_scan_root != transaction.source_scan_root
    {
        return Err(ExactResumeRefusal::EnvelopeTransactionMismatch);
    }
    if transaction.classifier_version.as_deref() != Some(envelope.classifier_version.as_str())
        || envelope.plan_digest.is_empty()
        || envelope.approved_source_paths.is_empty()
    {
        return Err(ExactResumeRefusal::MissingApprovalEvidence);
    }
    let mut approvals = envelope.approved_source_paths.clone();
    approvals.sort();
    if approvals.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(ExactResumeRefusal::DuplicateApprovalPath);
    }
    if envelope.operations.len() != transaction.entries.len() {
        return Err(ExactResumeRefusal::EnvelopeOperationSetMismatch);
    }
    for (index, (operation, entry)) in envelope
        .operations
        .iter()
        .zip(transaction.entries.iter())
        .enumerate()
    {
        if operation.index != index
            || operation.source_path != entry.source_path
            || operation.destination_path != entry.destination_path
            || operation.operation != entry.operation
            || operation.identity != entry.identity
            || operation.original_basename != entry.original_basename
            || operation.proposed_basename != entry.proposed_basename
        {
            return Err(ExactResumeRefusal::EnvelopeOperationSetMismatch);
        }
        if approvals
            .binary_search(&operation.source_path.to_string_lossy().into_owned())
            .is_err()
        {
            return Err(ExactResumeRefusal::MissingApprovalEvidence);
        }
        if !matches!(operation.operation, TransactionOperation::RenameMove) {
            return Err(ExactResumeRefusal::UnsupportedOperation);
        }
    }
    Ok(())
}

/// What the filesystem affirmatively says about one path.
#[derive(Clone, Copy)]
struct PathEvidence {
    present: bool,
    matches_recorded: bool,
}

/// Only `NotFound` proves absence. Any other lookup failure (permission, symlink
/// loop, I/O) and any failure to inspect an object that is present is
/// unavailable evidence: no conclusion may be drawn from it.
fn observe_path(
    path: &Path,
    recorded: &ObjectIdentity,
) -> Result<PathEvidence, ExactResumeRefusal> {
    match super::lookup::symlink_metadata(path) {
        Ok(_) => capture_identity(path)
            .map(|current| PathEvidence {
                present: true,
                matches_recorded: identity_matches(recorded, &current),
            })
            .map_err(|_| ExactResumeRefusal::EvidenceUnavailable(path.to_path_buf())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(PathEvidence {
            present: false,
            matches_recorded: false,
        }),
        Err(_) => Err(ExactResumeRefusal::EvidenceUnavailable(path.to_path_buf())),
    }
}

fn reconcile_exact_entries(
    transaction: &mut RenameTransaction,
    trusted: &TrustedRoots,
) -> Result<(), ExactResumeRefusal> {
    // Observe every entry before changing any state: a later unavailable path
    // must not leave earlier operations reset or cause a journal rewrite.
    let observed = transaction
        .entries
        .iter()
        .map(|entry| {
            Ok((
                observe_path(&entry.source_path, &entry.identity)?,
                observe_path(&entry.destination_path, &entry.identity)?,
            ))
        })
        .collect::<Result<Vec<_>, ExactResumeRefusal>>()?;
    for (entry, (source, destination)) in transaction.entries.iter_mut().zip(observed) {
        match (
            source.present,
            destination.present,
            source.matches_recorded,
            destination.matches_recorded,
        ) {
            (true, false, true, false) | (true, false, true, true) => {
                entry.state = EntryState::Planned;
                entry.failure_reason = None;
            }
            (false, true, false, true) => {
                confirm_durable(entry, trusted)?;
                entry.state = EntryState::Applied;
                entry
                    .applied_at_unix
                    .get_or_insert(crate::dat::sources::now_unix());
            }
            (true, true, _, _) | (false, true, _, false) => {
                return Err(ExactResumeRefusal::DestinationConflict(
                    entry.destination_path.clone(),
                ));
            }
            (true, false, false, _) => {
                return Err(ExactResumeRefusal::ChangedSource(entry.source_path.clone()));
            }
            (false, false, _, _) => {
                return Err(ExactResumeRefusal::CannotProveRemaining(
                    entry.source_path.clone(),
                ));
            }
            (false, true, _, true) => {
                confirm_durable(entry, trusted)?;
                entry.state = EntryState::Applied;
                entry
                    .applied_at_unix
                    .get_or_insert(crate::dat::sources::now_unix());
            }
        }
    }
    Ok(())
}

/// A rename the filesystem shows must have durable directory entries before it
/// is promoted to `Applied` on that evidence alone (the same rule as
/// `reconcile_recovery`). The sync is descriptor-bound: both parents are opened
/// and identity-checked, the destination entry is proven present inside the
/// opened directory, and the same descriptors are fsynced and re-verified. A
/// failure refuses the resume; it is never treated as proof and the rename is
/// never repeated.
fn confirm_durable(
    entry: &super::model::TransactionEntry,
    trusted: &TrustedRoots,
) -> Result<(), ExactResumeRefusal> {
    super::dirsync::sync_observed_rename(
        &entry.source_path,
        &entry.destination_path,
        true,
        &entry.identity,
        trusted,
    )
    .map_err(|_| ExactResumeRefusal::CannotProveRemaining(entry.source_path.clone()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::rename_apply::journal::{journal_path, read_journal};
    use crate::dat::rename_apply::model::TransactionEntry;

    struct Fixture {
        dir: tempfile::TempDir,
        journal: PathBuf,
        transaction: RenameTransaction,
    }

    fn fixture(two_operations: bool) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("roms");
        let journal = dir.path().join("journal");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&journal).unwrap();
        let mut entries = Vec::new();
        for (source_name, destination_name) in [("a.bin", "A.bin"), ("b.bin", "B.bin")] {
            if !two_operations && source_name == "b.bin" {
                break;
            }
            let source = root.join(source_name);
            std::fs::write(&source, source_name.as_bytes()).unwrap();
            let identity = capture_identity(&source).unwrap();
            entries.push(TransactionEntry {
                source_path: source,
                destination_path: root.join(destination_name),
                original_basename: source_name.to_string(),
                proposed_basename: destination_name.to_string(),
                identity,
                operation: TransactionOperation::RenameMove,
                preflight_passed: false,
                preflight_failures: Vec::new(),
                state: EntryState::Applying,
                failure_reason: None,
                applied_at_unix: None,
                rolled_back_at_unix: None,
                unknown: Default::default(),
            });
        }
        let approved_source_paths = entries
            .iter()
            .map(|entry| entry.source_path.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let operations = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| ExactResumeOperation {
                index,
                source_path: entry.source_path.clone(),
                destination_path: entry.destination_path.clone(),
                operation: entry.operation.clone(),
                identity: entry.identity.clone(),
                original_basename: entry.original_basename.clone(),
                proposed_basename: entry.proposed_basename.clone(),
            })
            .collect();
        let mut transaction = RenameTransaction {
            transaction_id: "exact-test".to_string(),
            plan_generation: 7,
            classifier_version: Some(crate::dat::classification::CLASSIFIER_VERSION.to_string()),
            created_at_unix: 1,
            source_scan_root: root.to_string_lossy().into_owned(),
            state: TransactionState::Applying,
            entries,
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        };
        let transaction_id = transaction.transaction_id.clone();
        let approved_generation = transaction.plan_generation;
        let source_scan_root = transaction.source_scan_root.clone();
        store_envelope(
            &mut transaction,
            ExactResumeEnvelope {
                format_version: EXACT_RESUME_FORMAT_VERSION,
                transaction_id,
                approved_generation,
                classifier_version: crate::dat::classification::CLASSIFIER_VERSION.to_string(),
                plan_digest: "digest".to_string(),
                source_scan_root,
                approved_source_paths,
                operations,
                created_at_unix: 1,
            },
        );
        set_state(&mut transaction, ExactResumeState::Pending);
        Fixture {
            dir,
            journal,
            transaction,
        }
    }

    fn resume(fixture: &mut Fixture) -> Result<ExactResumeOutcome, ExactResumeError> {
        let root = fixture.dir.path().join("roms");
        let cancel = AtomicBool::new(false);
        resume_exact_transaction(&mut ExactResumeExecution {
            transaction: &mut fixture.transaction,
            current_generation: 7,
            current_plan_digest: "digest".to_string(),
            trusted: TrustedRoots::from_paths([&root]),
            journal_dir: fixture.journal.clone(),
            cancel: &cancel,
        })
    }

    /// Resume writes names too: refused while an unfinished Undo needs one,
    /// nothing changed, and possible again once that Undo has finished.
    #[test]
    fn resume_waits_while_an_unfinished_undo_needs_a_name() {
        use crate::dat::rom_organisation::rename_guard_tests::{
            cut_off_undo, finish_undo, unfinished_undo,
        };
        let mut fixture = fixture(true);
        let wanted = fixture.transaction.entries[1].destination_path.clone();
        let mut undo = unfinished_undo(&fixture.journal, &wanted, &wanted.with_extension("now"));
        cut_off_undo(&fixture.journal, &mut undo);
        let error = resume(&mut fixture).unwrap_err();
        assert!(
            matches!(
                error,
                ExactResumeError::Refused(ExactResumeRefusal::NameReserved(_))
            ),
            "{error}"
        );
        assert!(
            fixture
                .transaction
                .entries
                .iter()
                .all(|entry| entry.source_path.exists() && !entry.destination_path.exists())
        );
        finish_undo(&fixture.journal, &mut undo);
        assert_eq!(
            resume(&mut fixture).unwrap().result,
            ExactResumeResult::Completed
        );
    }

    #[test]
    fn interrupted_approved_rename_resumes_only_the_exact_remaining_operations() {
        let mut fixture = fixture(true);
        let first_source = fixture.transaction.entries[0].source_path.clone();
        let first_destination = fixture.transaction.entries[0].destination_path.clone();
        let first_identity = fixture.transaction.entries[0].identity.clone();
        std::fs::rename(&first_source, &first_destination).unwrap();
        fixture.transaction.entries[0].state = EntryState::Applied;
        write_journal(&fixture.journal, &fixture.transaction).unwrap();
        assert_eq!(
            inspect_exact_resume(&fixture.transaction, 7, "digest"),
            ExactResumeInspection::Available {
                pending_operations: 1,
                interrupted: true,
            }
        );

        let outcome = resume(&mut fixture).unwrap();
        assert_eq!(outcome.result, ExactResumeResult::Completed);
        assert_eq!(
            read_state(&outcome.transaction).unwrap(),
            Some(ExactResumeState::Completed)
        );
        assert!(!first_source.exists());
        assert!(first_destination.exists());
        assert!(identity_matches(
            &first_identity,
            &capture_identity(&first_destination).unwrap()
        ));
        assert!(!fixture.transaction.entries[1].source_path.exists());
        assert!(fixture.transaction.entries[1].destination_path.exists());
        let reloaded =
            read_journal(&journal_path(&fixture.journal, "exact-test").unwrap()).unwrap();
        assert_eq!(
            read_state(&reloaded).unwrap(),
            Some(ExactResumeState::Completed)
        );
        assert_eq!(
            inspect_exact_resume(&outcome.transaction, 7, "digest"),
            ExactResumeInspection::AlreadyComplete
        );
    }

    #[test]
    fn a_rename_whose_directory_sync_fails_is_not_promoted_by_exact_resume() {
        use crate::dat::rename_apply::dirsync::set_test_hook;
        let mut fixture = fixture(false);
        let source = fixture.transaction.entries[0].source_path.clone();
        let destination = fixture.transaction.entries[0].destination_path.clone();
        // The rename happened; its completion was never recorded.
        std::fs::rename(&source, &destination).unwrap();
        fixture.transaction.entries[0].failure_reason =
            Some("the rename completed but its directory entries could not be synchronised".into());
        write_journal(&fixture.journal, &fixture.transaction).unwrap();
        set_test_hook(Some(Box::new(|_| {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        })));
        let result = resume(&mut fixture);
        set_test_hook(None);
        assert!(
            matches!(
                result,
                Err(ExactResumeError::Refused(
                    ExactResumeRefusal::CannotProveRemaining(_)
                ))
            ),
            "{result:?}"
        );
        assert_ne!(fixture.transaction.entries[0].state, EntryState::Applied);
        assert_ne!(
            read_state(&fixture.transaction).unwrap(),
            Some(ExactResumeState::Completed)
        );
        assert!(destination.exists() && !source.exists(), "never repeated");
        // A refusal marks the envelope not resumable; recovery reconciliation
        // (which re-attempts the sync) is the way forward, not a replay.
        assert_eq!(
            read_state(&fixture.transaction).unwrap(),
            Some(ExactResumeState::NotResumable)
        );
    }

    // ---- lookup-evidence regression tests -------------------------------------

    /// Moves entry `index`'s source or destination under `parent` and keeps the
    /// durable envelope consistent with the journal.
    fn relocate(fixture: &mut Fixture, index: usize, destination: bool, parent: &Path) -> PathBuf {
        std::fs::create_dir_all(parent).unwrap();
        let entry = &mut fixture.transaction.entries[index];
        let name = if destination {
            entry.destination_path.file_name().unwrap().to_owned()
        } else {
            entry.source_path.file_name().unwrap().to_owned()
        };
        let new_path = parent.join(name);
        if destination {
            entry.destination_path = new_path.clone();
        } else {
            let old = entry.source_path.clone();
            std::fs::rename(&old, &new_path).unwrap();
            entry.source_path = new_path.clone();
        }
        let mut envelope = read_envelope(&fixture.transaction).unwrap().unwrap();
        let entry = &fixture.transaction.entries[index];
        envelope.operations[index].source_path = entry.source_path.clone();
        envelope.operations[index].destination_path = entry.destination_path.clone();
        envelope.approved_source_paths = fixture
            .transaction
            .entries
            .iter()
            .map(|entry| entry.source_path.to_string_lossy().into_owned())
            .collect();
        store_envelope(&mut fixture.transaction, envelope);
        write_journal(&fixture.journal, &fixture.transaction).unwrap();
        new_path
    }

    /// Replaces the real directory `dir` with a symlink to itself (ELOOP).
    fn loop_directory(dir: &Path) -> PathBuf {
        let preserved = dir.with_extension("preserved");
        std::fs::rename(dir, &preserved).unwrap();
        std::os::unix::fs::symlink(dir.file_name().unwrap(), dir).unwrap();
        preserved
    }

    fn journal_bytes(fixture: &Fixture) -> Vec<u8> {
        std::fs::read(journal_path(&fixture.journal, &fixture.transaction.transaction_id).unwrap())
            .unwrap()
    }

    /// Everything that must be untouched after an unavailable-evidence refusal.
    fn assert_preserved(
        fixture: &Fixture,
        error: ExactResumeError,
        unavailable: &Path,
        journal_before: &[u8],
        states_before: &[EntryState],
    ) {
        assert_eq!(
            error,
            ExactResumeError::Refused(ExactResumeRefusal::EvidenceUnavailable(
                unavailable.to_path_buf()
            ))
        );
        assert_eq!(journal_bytes(fixture), journal_before, "journal rewritten");
        let states: Vec<_> = fixture
            .transaction
            .entries
            .iter()
            .map(|entry| entry.state)
            .collect();
        assert_eq!(states, states_before, "an entry state was changed");
        assert_eq!(
            read_state(&fixture.transaction).unwrap(),
            Some(ExactResumeState::Pending),
            "a transient lookup fault must not retire the record"
        );
    }

    fn states(fixture: &Fixture) -> Vec<EntryState> {
        fixture
            .transaction
            .entries
            .iter()
            .map(|e| e.state)
            .collect()
    }

    /// Restores directory modes before TempDir cleanup, even on assertion failure.
    struct ModeGuard(PathBuf);
    impl Drop for ModeGuard {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    fn running_as_root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    #[test]
    fn destination_eloop_with_a_valid_source_is_never_reset_to_planned() {
        let mut fixture = fixture(false);
        let root = fixture.dir.path().join("roms");
        let out = root.join("out");
        let destination = relocate(&mut fixture, 0, true, &out);
        let source = fixture.transaction.entries[0].source_path.clone();
        loop_directory(&out);
        assert_eq!(
            std::fs::symlink_metadata(&destination)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ELOOP)
        );
        let (before, states_before) = (journal_bytes(&fixture), states(&fixture));
        let error = resume(&mut fixture).unwrap_err();
        assert_preserved(&fixture, error, &destination, &before, &states_before);
        assert_eq!(std::fs::read(&source).unwrap(), b"a.bin");
    }

    #[test]
    fn source_eloop_is_unavailable_evidence_not_a_changed_or_unprovable_source() {
        let mut fixture = fixture(false);
        let root = fixture.dir.path().join("roms");
        let held = root.join("held");
        let source = relocate(&mut fixture, 0, false, &held);
        let preserved = loop_directory(&held);
        assert_eq!(
            std::fs::symlink_metadata(&source)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::ELOOP)
        );
        let (before, states_before) = (journal_bytes(&fixture), states(&fixture));
        let error = resume(&mut fixture).unwrap_err();
        assert_preserved(&fixture, error, &source, &before, &states_before);
        assert_eq!(std::fs::read(preserved.join("a.bin")).unwrap(), b"a.bin");
    }

    #[test]
    fn eacces_on_either_path_is_unavailable_evidence() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return; // mode bits do not constrain root; do not claim coverage
        }
        for destination_side in [true, false] {
            let mut fixture = fixture(false);
            let root = fixture.dir.path().join("roms");
            let dir = root.join("restricted");
            let path = relocate(&mut fixture, 0, destination_side, &dir);
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
            let _guard = ModeGuard(dir.clone());
            assert_eq!(
                std::fs::symlink_metadata(&path).unwrap_err().raw_os_error(),
                Some(libc::EACCES)
            );
            let (before, states_before) = (journal_bytes(&fixture), states(&fixture));
            let error = resume(&mut fixture).unwrap_err();
            assert_preserved(&fixture, error, &path, &before, &states_before);
        }
    }

    #[test]
    fn a_present_but_uninspectable_object_is_unavailable_not_changed() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return;
        }
        let mut fixture = fixture(false);
        let source = fixture.transaction.entries[0].source_path.clone();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o000)).unwrap();
        let (before, states_before) = (journal_bytes_or_write(&mut fixture), states(&fixture));
        let error = resume(&mut fixture).unwrap_err();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_preserved(&fixture, error, &source, &before, &states_before);
        assert_eq!(std::fs::read(&source).unwrap(), b"a.bin");
    }

    fn journal_bytes_or_write(fixture: &mut Fixture) -> Vec<u8> {
        write_journal(&fixture.journal, &fixture.transaction).unwrap();
        journal_bytes(fixture)
    }

    #[test]
    fn an_unavailable_later_entry_leaves_earlier_entries_unreconciled() {
        let mut fixture = fixture(true);
        let root = fixture.dir.path().join("roms");
        let out = root.join("out");
        let destination = relocate(&mut fixture, 1, true, &out);
        loop_directory(&out);
        let (before, states_before) = (journal_bytes(&fixture), states(&fixture));
        assert_eq!(states_before, vec![EntryState::Applying; 2]);
        let error = resume(&mut fixture).unwrap_err();
        assert_preserved(&fixture, error, &destination, &before, &states_before);
        // Nothing was moved either.
        assert!(fixture.transaction.entries[0].source_path.exists());
        assert!(!fixture.transaction.entries[0].destination_path.exists());
    }

    #[test]
    fn genuinely_absent_destination_and_valid_source_still_resumes() {
        let mut fixture = fixture(false);
        let source = fixture.transaction.entries[0].source_path.clone();
        let destination = fixture.transaction.entries[0].destination_path.clone();
        assert_eq!(
            std::fs::symlink_metadata(&destination).unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        let outcome = resume(&mut fixture).unwrap();
        assert_eq!(outcome.result, ExactResumeResult::Completed);
        assert!(!source.exists());
        assert_eq!(std::fs::read(&destination).unwrap(), b"a.bin");
    }

    #[test]
    fn genuinely_absent_source_with_the_recorded_destination_is_recognised_as_applied() {
        let mut fixture = fixture(false);
        let source = fixture.transaction.entries[0].source_path.clone();
        let destination = fixture.transaction.entries[0].destination_path.clone();
        std::fs::rename(&source, &destination).unwrap();
        let outcome = resume(&mut fixture).unwrap();
        assert_eq!(outcome.result, ExactResumeResult::Completed);
        assert_eq!(outcome.transaction.entries[0].state, EntryState::Applied);
        assert_eq!(std::fs::read(&destination).unwrap(), b"a.bin");
    }

    #[test]
    fn repeated_attempts_preserve_uncertain_evidence_and_resume_once_it_is_provable() {
        let mut fixture = fixture(false);
        let root = fixture.dir.path().join("roms");
        let held = root.join("held");
        // Source and destination share one directory, as the resume policy requires.
        let source = relocate(&mut fixture, 0, false, &held);
        let destination = relocate(&mut fixture, 0, true, &held);
        let preserved = loop_directory(&held);
        let (before, states_before) = (journal_bytes(&fixture), states(&fixture));
        for _ in 0..3 {
            // Re-read the persisted record each time, as a restart would.
            fixture.transaction = read_journal(
                &journal_path(&fixture.journal, &fixture.transaction.transaction_id).unwrap(),
            )
            .unwrap();
            let error = resume(&mut fixture).unwrap_err();
            assert_preserved(&fixture, error, &source, &before, &states_before);
            assert_eq!(std::fs::read(preserved.join("a.bin")).unwrap(), b"a.bin");
        }
        // The namespace comes back: NotFound is now affirmative evidence.
        std::fs::remove_file(&held).unwrap();
        std::fs::rename(&preserved, &held).unwrap();
        fixture.transaction = read_journal(
            &journal_path(&fixture.journal, &fixture.transaction.transaction_id).unwrap(),
        )
        .unwrap();
        let outcome = resume(&mut fixture).unwrap();
        assert_eq!(outcome.result, ExactResumeResult::Completed);
        assert!(!source.exists());
        assert_eq!(std::fs::read(&destination).unwrap(), b"a.bin");
    }

    #[test]
    fn changed_source_refuses_before_mutation() {
        let mut fixture = fixture(false);
        let source = fixture.transaction.entries[0].source_path.clone();
        std::fs::remove_file(&source).unwrap();
        std::fs::write(&source, b"replacement").unwrap();
        let error = resume(&mut fixture).unwrap_err();
        assert_eq!(
            error,
            ExactResumeError::Refused(ExactResumeRefusal::ChangedSource(source.clone()))
        );
        assert!(!fixture.transaction.entries[0].destination_path.exists());
        assert_eq!(
            read_state(&fixture.transaction).unwrap(),
            Some(ExactResumeState::NotResumable)
        );
    }

    #[test]
    fn conflicting_destination_refuses_without_clobbering() {
        let mut fixture = fixture(false);
        let destination = fixture.transaction.entries[0].destination_path.clone();
        std::fs::write(&destination, b"user data").unwrap();
        let error = resume(&mut fixture).unwrap_err();
        assert_eq!(
            error,
            ExactResumeError::Refused(ExactResumeRefusal::DestinationConflict(destination.clone()))
        );
        assert_eq!(std::fs::read(destination).unwrap(), b"user data");
        assert!(fixture.transaction.entries[0].source_path.exists());
    }

    #[test]
    fn changed_plan_digest_refuses_before_filesystem_access() {
        let mut fixture = fixture(false);
        let root = fixture.dir.path().join("roms");
        let cancel = AtomicBool::new(false);
        let error = resume_exact_transaction(&mut ExactResumeExecution {
            transaction: &mut fixture.transaction,
            current_generation: 7,
            current_plan_digest: "different".to_string(),
            trusted: TrustedRoots::from_paths([root]),
            journal_dir: fixture.journal.clone(),
            cancel: &cancel,
        })
        .unwrap_err();
        assert_eq!(
            error,
            ExactResumeError::Refused(ExactResumeRefusal::PlanDigestMismatch)
        );
        assert!(fixture.transaction.entries[0].source_path.exists());
        assert!(!fixture.transaction.entries[0].destination_path.exists());
    }

    #[test]
    fn unknown_version_is_refused_and_legacy_is_never_upgraded() {
        let mut fixture = fixture(false);
        fixture.transaction.unknown.get_mut(ENVELOPE_KEY).unwrap()["format_version"] =
            serde_json::json!(99);
        assert_eq!(
            inspect_exact_resume(&fixture.transaction, 7, "digest"),
            ExactResumeInspection::Refused(ExactResumeRefusal::UnsupportedVersion(99))
        );

        let mut legacy = fixture.transaction.clone();
        legacy.unknown.remove(ENVELOPE_KEY);
        legacy.unknown.remove(STATE_KEY);
        let root = fixture.dir.path().join("roms");
        assert_eq!(
            inspect_exact_resume(&legacy, 7, "digest"),
            ExactResumeInspection::UnavailableLegacy
        );
        assert_eq!(
            resume_exact_transaction(&mut ExactResumeExecution {
                transaction: &mut legacy,
                current_generation: 7,
                current_plan_digest: "digest".to_string(),
                trusted: TrustedRoots::from_paths([root]),
                journal_dir: fixture.journal.clone(),
                cancel: &AtomicBool::new(false),
            })
            .unwrap_err(),
            ExactResumeError::Refused(ExactResumeRefusal::MissingApprovalEvidence)
        );
    }

    #[test]
    fn changed_operation_set_and_missing_checkpoint_fail_closed() {
        let mut changed = fixture(false);
        let changed_destination = changed.transaction.entries[0]
            .destination_path
            .with_file_name("other.bin");
        changed.transaction.entries[0].destination_path = changed_destination;
        assert_eq!(
            inspect_exact_resume(&changed.transaction, 7, "digest"),
            ExactResumeInspection::Refused(ExactResumeRefusal::EnvelopeOperationSetMismatch)
        );

        let mut no_checkpoint = fixture(false).transaction;
        no_checkpoint.unknown.remove(STATE_KEY);
        assert_eq!(
            inspect_exact_resume(&no_checkpoint, 7, "digest"),
            ExactResumeInspection::Refused(ExactResumeRefusal::MissingCheckpoint)
        );
    }

    #[test]
    fn malformed_journal_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("truncated.json");
        std::fs::write(&path, "{\"transaction_id\":").unwrap();
        assert!(read_journal(&path).is_err());
    }

    #[test]
    fn malformed_resume_envelope_fails_closed() {
        let mut fixture = fixture(false);
        fixture.transaction.unknown.insert(
            ENVELOPE_KEY.to_string(),
            serde_json::json!({"format_version": 1}),
        );
        assert_eq!(
            inspect_exact_resume(&fixture.transaction, 7, "digest"),
            ExactResumeInspection::Refused(ExactResumeRefusal::MissingApprovalEvidence)
        );
    }

    #[test]
    fn cancelled_exact_resume_persists_interrupted_checkpoint() {
        let mut fixture = fixture(false);
        let root = fixture.dir.path().join("roms");
        let cancel = AtomicBool::new(true);
        let outcome = resume_exact_transaction(&mut ExactResumeExecution {
            transaction: &mut fixture.transaction,
            current_generation: 7,
            current_plan_digest: "digest".to_string(),
            trusted: TrustedRoots::from_paths([root]),
            journal_dir: fixture.journal.clone(),
            cancel: &cancel,
        })
        .unwrap();
        assert_eq!(outcome.result, ExactResumeResult::Interrupted);
        assert_eq!(
            read_journal(&journal_path(&fixture.journal, "exact-test").unwrap())
                .unwrap()
                .unknown
                .get(STATE_KEY)
                .and_then(|value| serde_json::from_value(value.clone()).ok()),
            Some(ExactResumeState::Interrupted)
        );
    }
    #[test]
    fn injected_lookup_failures_preserve_the_entire_exact_resume_record() {
        for errno in [
            libc::EIO,
            libc::ENODEV,
            libc::ENOTCONN,
            libc::ESTALE,
            libc::ENOTDIR,
            libc::EINVAL,
        ] {
            for destination in [false, true] {
                let mut fixture = fixture(true);
                write_journal(&fixture.journal, &fixture.transaction).unwrap();
                let path = if destination {
                    fixture.transaction.entries[1].destination_path.clone()
                } else {
                    fixture.transaction.entries[1].source_path.clone()
                };
                let before = fixture.transaction.clone();
                let journal_before = journal_bytes(&fixture);
                let fault = super::super::lookup::Fault::at(&path, errno);
                let error = resume(&mut fixture).unwrap_err();
                assert_eq!(
                    error,
                    ExactResumeError::Refused(ExactResumeRefusal::EvidenceUnavailable(path))
                );
                assert_eq!(fixture.transaction, before);
                assert_eq!(journal_bytes(&fixture), journal_before);
                drop(fault);
                assert_eq!(
                    resume(&mut fixture).unwrap().result,
                    ExactResumeResult::Completed
                );
            }
        }
    }
}
