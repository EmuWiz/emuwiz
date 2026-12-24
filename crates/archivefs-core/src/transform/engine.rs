//! The executor: drives a plan's steps through the journal, resumes or
//! compensates interrupted transactions, and derives their status.
//!
//! # Protocol
//!
//! For each step the engine appends a durable *Intent*, performs the step, and
//! appends a durable *Done* carrying the evidence the step produced. Every
//! step is decided by probing the world, never by trusting the journal's last
//! line, so a crash anywhere (including between a syscall and its Done) is
//! resolved by re-running the step, which finds its effect present or absent.
//!
//! Direction:
//!
//! - With no failure and no cancellation, apply and recovery move *forward*.
//! - A step that refuses (made no change it cannot reverse) before the plan's
//!   point of no return switches the transaction to *compensation*: every
//!   attempted step is reversed in reverse order, each by probing.
//! - Once the point-of-no-return step is Done the engine only moves forward.
//!   A later problem is recorded as *Blocked* with the facts known to hold;
//!   it is never written as Complete and never "rolled back" by guessing.
//! - A step that cannot classify the world (neither location holds the
//!   expected object, the catalogue diverged) is Blocked in either direction.
//!
//! Complete is appended only after every forward step is Done, including an
//! independent final verification (I7). Compensated is appended only after
//! every attempted step is reversed or explicitly retained as residue.
//!
//! # Execution authority
//!
//! Execution of a real library's plan requires a [`LibraryApproval`]: a
//! person's approval of that exact plan (see [`super::approval`]). The test
//! suite instead uses a test-only `ScratchAuthority` ([`super::authority`]).
//! No file in a game folder, setting or environment variable grants
//! anything. Planning, preview, status and Undo planning are read-only.

use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::catalogue_health::SourceRootBinding;
use crate::dat::rename_apply::dirsync::RenameDirs;
use crate::dat::rename_apply::identity::{
    capture_identity, content_identity_matches, identity_matches,
};
use crate::dat::rename_apply::model::{ObjectIdentity, TransactionEntry};
use crate::dat::rename_apply::noclobber::NoClobberError;
use crate::database::organisation_paths;
use crate::safe_read::TrustedRoots;

use super::approval::LibraryApproval;
use super::authority::ScratchAuthority;
use super::fault::{self, FaultPlan};
use super::fsops;
use super::journal::{self, JournalDamage, JournalWriter, LoadedJournal};
use super::lock;
use super::model::*;

/// Per-call configuration. Production callers pass no fault plan; they
/// execute only under a [`LibraryApproval`].
pub struct Context<'a> {
    pub journal_root: PathBuf,
    pub fault: Option<FaultPlan>,
    pub cancel: Option<&'a AtomicBool>,
    pub(crate) authority: Option<&'a ScratchAuthority>,
    /// A person's approval of one exact plan (see [`super::approval`]).
    pub(crate) approval: Option<LibraryApproval>,
}

impl<'a> Context<'a> {
    pub fn new(journal_root: impl Into<PathBuf>) -> Self {
        Self {
            journal_root: journal_root.into(),
            fault: None,
            cancel: None,
            authority: None,
            approval: None,
        }
    }

    /// Executes the one plan `approval` covers, and nothing else.
    pub fn with_approval(mut self, approval: LibraryApproval) -> Self {
        self.approval = Some(approval);
        self
    }

    /// Whether anything at all may be executed here.
    fn may_execute(&self) -> bool {
        self.authority.is_some() || self.approval.is_some()
    }

    /// This crate's unit tests only (`cfg(test)`, never a feature): execute
    /// under `authority`.
    #[cfg(test)]
    pub(crate) fn with_authority(mut self, authority: &'a ScratchAuthority) -> Self {
        self.authority = Some(authority);
        self
    }
}

/// What a transaction's journal proves about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxnState {
    /// Every step Done and independently verified.
    Complete,
    /// Every attempted step reversed; `residue` lists what was retained.
    Compensated { residue: Vec<PathBuf> },
    /// Stopped short of a terminal outcome; needs review, then recovery.
    Blocked {
        step: usize,
        reason: String,
        safe_facts: Vec<String>,
    },
    /// Another process holds the transaction right now.
    Running,
    /// Interrupted without an outcome; recovery is required.
    Interrupted { last: Option<(usize, Direction)> },
    /// The journal cannot be trusted; nothing will act on it.
    Corrupt { reason: String },
}

impl TxnState {
    /// Only Complete is success. Everything else must never be shown green.
    pub fn is_success(&self) -> bool {
        matches!(self, TxnState::Complete)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, TxnState::Complete | TxnState::Compensated { .. })
    }

    pub fn label(&self) -> &'static str {
        match self {
            TxnState::Complete => "Complete (verified)",
            TxnState::Compensated { residue } if residue.is_empty() => {
                "Rolled back - nothing changed"
            }
            TxnState::Compensated { .. } => "Rolled back - items retained for review",
            TxnState::Blocked { .. } => "Needs attention - recovery incomplete",
            TxnState::Running => "In progress in another process",
            TxnState::Interrupted { .. } => "Interrupted - recovery required",
            TxnState::Corrupt { .. } => "Journal damaged - manual review required",
        }
    }
}

#[derive(Debug)]
pub enum EngineError {
    /// Refused before anything was journalled or changed.
    Refused(String),
    /// The transaction started but could not continue (for example its
    /// journal could not be written). It is not terminal: recovery is
    /// required, and status reports it as Interrupted.
    Interrupted(String),
    /// An injected crash (tests only). The journal is as a dead process left it.
    Crashed(io::Error),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Refused(m) => write!(f, "{m}"),
            EngineError::Interrupted(m) => write!(f, "interrupted: {m}; recovery is required"),
            EngineError::Crashed(e) => write!(f, "crashed: {e}"),
        }
    }
}

/// The last question before an unlink: both files are exactly what the proof
/// read (a long read, a sync and a wait lie between).
fn unchanged(proved: [[i64; 7]; 2], path: &Path, keeper: &Path) -> Result<(), StepError> {
    let now = [fsops::stamp(path)?, fsops::stamp(keeper)?];
    if now == proved {
        return Ok(());
    }
    refused("a file changed after it was verified, so nothing more is removed")
}

enum StepError {
    Crash(io::Error),
    /// No change that compensation cannot find by probing.
    Refused(String),
    /// The world cannot be classified; stop and report.
    Unsafe {
        reason: String,
        facts: Vec<String>,
    },
}

impl From<io::Error> for StepError {
    fn from(e: io::Error) -> Self {
        if fault::is_crash(&e) {
            StepError::Crash(e)
        } else {
            StepError::Refused(e.to_string())
        }
    }
}

fn refused<T>(m: impl Into<String>) -> Result<T, StepError> {
    Err(StepError::Refused(m.into()))
}

fn unsafe_<T>(reason: impl Into<String>, facts: Vec<String>) -> Result<T, StepError> {
    Err(StepError::Unsafe {
        reason: reason.into(),
        facts,
    })
}

/// Any error after an irreversible mutation must stop, not compensate.
fn after_irreversible(e: io::Error) -> StepError {
    if fault::is_crash(&e) {
        StepError::Crash(e)
    } else {
        StepError::Unsafe {
            reason: format!("error after an irreversible step: {e}"),
            facts: vec![],
        }
    }
}

/// The canonical serialisation whose SHA-256 is the plan digest.
pub fn plan_bytes(plan: &Plan) -> Vec<u8> {
    serde_json::to_vec_pretty(plan).expect("plan serialises")
}

pub fn plan_digest(plan: &Plan) -> String {
    journal::hex(&Sha256::digest(plan_bytes(plan)))
}

fn crash_or(e: io::Error) -> EngineError {
    if fault::is_crash(&e) {
        EngineError::Crashed(e)
    } else {
        EngineError::Refused(e.to_string())
    }
}

/// The authorisation gate in front of every execution, checked at apply, at
/// recovery and before every step: either a person's approval of exactly
/// this Production plan, or a test-only `ScratchAuthority` that created both
/// roots, for a plan of its own test policy. Neither can run the other's.
pub(crate) fn authorise(ctx: &Context<'_>, plan: &Plan) -> Result<(), String> {
    let production = plan.filesystem_policy == super::fscompat::FsPolicy::Production;
    match (ctx.authority, &ctx.approval) {
        (Some(authority), None) if !production && plan.filesystem_policy == authority.policy() => {
            for root in [&plan.source_root.path, &plan.destination_root.path] {
                authority.admits(root)?;
            }
        }
        (None, Some(approval)) if production => approval.covers(ctx, plan)?,
        _ => return Err(super::authority::NOT_APPROVED.into()),
    }
    // Only the step sequences the planner produces, entirely inside the
    // admitted roots, are ever executed.
    super::shape::validate(plan)?;
    // The catalogue whose drive the plan checked is the database it writes.
    for binding in plan.members().filter_map(|m| m.catalogue_binding) {
        if organisation_paths::bound_database(binding)? != plan.catalogue {
            return Err(
                "the plan's catalogue is not the database its binding writes; nothing was changed"
                    .into(),
            );
        }
    }
    // An Undo only ever reverses its own relocation.
    super::undo::undo_matches_relocation(ctx, plan)?;
    // A release only ever removes what its own move kept.
    super::release::matches_relocation(ctx, plan)
}

/// Paths a plan may touch, for resource locking.
pub(crate) fn resources(plan: &Plan) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for m in plan.members() {
        out.push(m.source_path.clone());
        out.push(m.destination_path.clone());
        out.extend(m.retired_path.cloned());
    }
    for step in &plan.steps {
        match step {
            Step::Rename { from, to, .. } => {
                out.push(from.clone());
                out.push(to.clone());
            }
            Step::CreatePrivateDir { dir, .. } | Step::RemovePrivateDir { dir, .. } => {
                out.push(dir.clone())
            }
            Step::CopyToStaging { staged, .. } | Step::VerifyStaged { staged, .. } => {
                out.push(staged.clone())
            }
            Step::DiscardDuplicate { path, keeper, .. } => {
                out.push(path.clone());
                out.push(keeper.clone());
            }
            _ => {}
        }
    }
    out
}

/// History folded out of a journal's records.
#[derive(Default)]
struct History {
    fwd_attempted: Vec<bool>,
    fwd_done: Vec<Option<StepEvidence>>,
    comp_done: Vec<Option<StepEvidence>>,
    compensating: bool,
    cancelled: bool,
    failed_before_pnr: bool,
    outcome: Option<(Outcome, String)>,
    last: Option<(usize, Direction)>,
    blocked: Option<(usize, String, Vec<String>)>,
    recoveries: u32,
    undone_by: Vec<String>,
}

impl History {
    fn new(n: usize) -> Self {
        Self {
            fwd_attempted: vec![false; n],
            fwd_done: vec![None; n],
            comp_done: vec![None; n],
            ..Default::default()
        }
    }

    fn fold(plan: &Plan, journal: &LoadedJournal) -> Result<Self, String> {
        let n = plan.steps.len();
        let pnr = plan.point_of_no_return;
        let mut h = Self::new(n);
        for record in &journal.records {
            let in_range = |s: usize| {
                if s < n {
                    Ok(s)
                } else {
                    Err(format!("record {} names step {s} of {n}", record.seq))
                }
            };
            match &record.event {
                Event::Begun { .. } => {}
                Event::Intent { step, direction } => {
                    let s = in_range(*step)?;
                    h.last = Some((s, *direction));
                    h.blocked = None;
                    match direction {
                        Direction::Forward => h.fwd_attempted[s] = true,
                        Direction::Compensate => h.compensating = true,
                    }
                }
                Event::Done {
                    step,
                    direction,
                    evidence,
                } => {
                    let s = in_range(*step)?;
                    match direction {
                        Direction::Forward => h.fwd_done[s] = Some(evidence.clone()),
                        Direction::Compensate => h.comp_done[s] = Some(evidence.clone()),
                    }
                }
                Event::Failed {
                    step, direction, ..
                } => {
                    let s = in_range(*step)?;
                    if *direction == Direction::Forward && h.fwd_done[pnr].is_none() && s <= pnr {
                        h.failed_before_pnr = true;
                    }
                }
                Event::RecoveryStarted { .. } => {
                    h.recoveries += 1;
                    h.blocked = None;
                }
                Event::CancelRequested => h.cancelled = true,
                Event::Blocked {
                    step,
                    reason,
                    safe_facts,
                } => h.blocked = Some((*step, reason.clone(), safe_facts.clone())),
                Event::Outcome { outcome } => {
                    if h.outcome.is_some() {
                        return Err("journal records two outcomes".into());
                    }
                    // Complete is only valid when every forward step is Done.
                    if *outcome == Outcome::Complete && h.fwd_done.iter().any(Option::is_none) {
                        return Err("journal claims Complete with unfinished steps".into());
                    }
                    h.outcome = Some((outcome.clone(), record.sum.clone()));
                }
                Event::UndoneBy { undo_txn } => h.undone_by.push(undo_txn.clone()),
            }
        }
        Ok(h)
    }

    fn state(&self) -> TxnState {
        match &self.outcome {
            Some((Outcome::Complete, _)) => TxnState::Complete,
            Some((Outcome::Compensated { residue }, _)) => TxnState::Compensated {
                residue: residue.clone(),
            },
            None => match &self.blocked {
                Some((step, reason, safe_facts)) => TxnState::Blocked {
                    step: *step,
                    reason: reason.clone(),
                    safe_facts: safe_facts.clone(),
                },
                None => TxnState::Interrupted { last: self.last },
            },
        }
    }
}

pub fn parse_plan(bytes: &[u8]) -> Result<Plan, String> {
    let plan: Plan = serde_json::from_slice(bytes).map_err(|e| format!("plan unreadable: {e}"))?;
    if plan.format != PLAN_FORMAT || plan.version != PLAN_VERSION {
        return Err(format!(
            "plan format {} v{} is not supported by this build ({PLAN_FORMAT} v{PLAN_VERSION})",
            plan.format, plan.version
        ));
    }
    if plan.steps.is_empty() || plan.point_of_no_return >= plan.steps.len() {
        return Err("plan has an invalid step list".into());
    }
    if !matches!(plan.steps.last(), Some(Step::FinalVerify)) {
        return Err("plan does not end with final verification".into());
    }
    Ok(plan)
}

/// A loaded, verified journal with its plan and folded history.
pub struct Loaded {
    pub journal: LoadedJournal,
    pub plan: Plan,
    history: History,
}

pub fn load(ctx: &Context<'_>, txn_id: &str) -> Result<Loaded, String> {
    let journal = journal::load(&ctx.journal_root, txn_id).map_err(|d| match d {
        JournalDamage::Corrupt(m) => m,
        JournalDamage::TornTail { .. } => "torn".into(),
    })?;
    let plan = parse_plan(&journal.plan_bytes)?;
    if plan.txn_id != txn_id {
        return Err(format!(
            "journal {txn_id} holds the plan of {}",
            plan.txn_id
        ));
    }
    if plan_bytes(&plan) != journal.plan_bytes {
        return Err("plan bytes are not in canonical form; the plan may have been edited".into());
    }
    let history = History::fold(&plan, &journal)?;
    Ok(Loaded {
        journal,
        plan,
        history,
    })
}

/// Read-only status of one transaction.
pub fn status(ctx: &Context<'_>, txn_id: &str) -> (TxnState, Option<Plan>) {
    match load(ctx, txn_id) {
        Err(reason) => (TxnState::Corrupt { reason }, None),
        Ok(loaded) => {
            let state = loaded.history.state();
            let state = if !state.is_terminal() && lock::transaction_busy(&loaded.journal.dir) {
                TxnState::Running
            } else {
                state
            };
            (state, Some(loaded.plan))
        }
    }
}

/// Every transaction under the journal root, with its status. Entries that
/// are not transactions are reported as Corrupt, never ignored.
pub fn list(ctx: &Context<'_>) -> Vec<(String, TxnState, Option<Plan>)> {
    let mut out = Vec::new();
    match journal::list(&ctx.journal_root) {
        Ok((ids, foreign)) => {
            for id in ids {
                let (state, plan) = status(ctx, &id);
                out.push((id, state, plan));
            }
            for path in foreign {
                if path.file_name().is_some_and(|n| n == lock::LOCK_DIR) {
                    continue;
                }
                out.push((
                    path.display().to_string(),
                    TxnState::Corrupt {
                        reason: "unrecognised entry in the journal directory".into(),
                    },
                    None,
                ));
            }
        }
        Err(e) => out.push((
            ctx.journal_root.display().to_string(),
            TxnState::Corrupt {
                reason: format!("journal directory unreadable: {e}"),
            },
            None,
        )),
    }
    out
}

/// Applies an approved plan. `approved_digest` must equal the digest shown
/// in preview: a plan that differs in any byte is refused (I4).
pub fn apply(
    ctx: &Context<'_>,
    plan: &Plan,
    approved_digest: &str,
) -> Result<TxnState, EngineError> {
    // First, before reading anything the caller supplied: without an
    // approval (or the test-only authority) there is no execution at all.
    if !ctx.may_execute() {
        return Err(EngineError::Refused(super::authority::NOT_APPROVED.into()));
    }
    let bytes = plan_bytes(plan);
    let digest = journal::hex(&Sha256::digest(&bytes));
    if digest != approved_digest {
        return Err(EngineError::Refused(
            "the plan differs from the one approved in preview; nothing was changed".into(),
        ));
    }
    parse_plan(&bytes).map_err(EngineError::Refused)?;
    authorise(ctx, plan).map_err(EngineError::Refused)?;
    let _locks = lock::acquire(&ctx.journal_root, &resources(plan))
        .map_err(|e| EngineError::Refused(e.to_string()))?;
    let writer = JournalWriter::create(&ctx.journal_root, &plan.txn_id, &bytes, ctx.fault.clone())
        .map_err(crash_or)?;
    // Journalled from here on, so not a plain refusal: the transaction stays
    // listed until it is recovered.
    let _txn_lock = lock::lock_transaction(writer.dir())
        .map_err(|e| EngineError::Interrupted(e.to_string()))?;
    let mut run = Run {
        plan,
        ctx,
        writer,
        h: History::new(plan.steps.len()),
    };
    run.append(Event::Begun {
        pid: std::process::id(),
        engine: ENGINE.into(),
    })?;
    let state = run.drive()?;
    finished(ctx, plan, &state);
    Ok(state)
}

/// After a Complete Undo, records it on the relocation (audit only).
fn finished(ctx: &Context<'_>, plan: &Plan, state: &TxnState) {
    if *state == TxnState::Complete && matches!(plan.kind, PlanKind::Undo { .. }) {
        let _ = super::undo::mark_undone(ctx, plan);
    }
}

/// Recovers (resumes or compensates) one transaction. Terminal transactions
/// are returned as they are, with nothing appended (I3).
pub fn recover(ctx: &Context<'_>, txn_id: &str) -> Result<TxnState, EngineError> {
    // As in `apply`: no approval, no recovery, before any journal is read
    // or locked. Status reading uses `status`, not this.
    if !ctx.may_execute() {
        return Err(EngineError::Refused(super::authority::NOT_APPROVED.into()));
    }
    let journal = match journal::load(&ctx.journal_root, txn_id) {
        Ok(j) => j,
        Err(JournalDamage::Corrupt(reason)) => return Ok(TxnState::Corrupt { reason }),
        Err(JournalDamage::TornTail { .. }) => unreachable!("load reports torn tails in-band"),
    };
    let plan = match parse_plan(&journal.plan_bytes) {
        Ok(p) if p.txn_id == txn_id && plan_bytes(&p) == journal.plan_bytes => p,
        Ok(_) => {
            return Ok(TxnState::Corrupt {
                reason: "plan does not match its journal".into(),
            });
        }
        Err(reason) => return Ok(TxnState::Corrupt { reason }),
    };
    let history = match History::fold(&plan, &journal) {
        Ok(h) => h,
        Err(reason) => return Ok(TxnState::Corrupt { reason }),
    };
    if history.state().is_terminal() {
        return Ok(history.state());
    }
    authorise(ctx, &plan).map_err(EngineError::Refused)?;
    let _locks = lock::acquire(&ctx.journal_root, &resources(&plan))
        .map_err(|e| EngineError::Refused(e.to_string()))?;
    let _txn_lock = match lock::lock_transaction(&journal.dir) {
        Ok(l) => l,
        Err(lock::LockError::Busy(_)) => return Ok(TxnState::Running),
        Err(e) => return Err(EngineError::Refused(e.to_string())),
    };
    // Re-load under the lock: another recovery may have finished meanwhile.
    let journal = match journal::load(&ctx.journal_root, txn_id) {
        Ok(j) => j,
        Err(JournalDamage::Corrupt(reason)) => return Ok(TxnState::Corrupt { reason }),
        Err(JournalDamage::TornTail { .. }) => unreachable!(),
    };
    let history = match History::fold(&plan, &journal) {
        Ok(h) => h,
        Err(reason) => return Ok(TxnState::Corrupt { reason }),
    };
    if history.state().is_terminal() {
        return Ok(history.state());
    }
    let torn = journal.torn_tail.as_ref().map(|(_, b)| journal::hex(b));
    let writer = JournalWriter::reopen(&journal, ctx.fault.clone()).map_err(crash_or)?;
    let attempt = history.recoveries + 1;
    let mut run = Run {
        plan: &plan,
        ctx,
        writer,
        h: history,
    };
    run.append(Event::RecoveryStarted {
        attempt,
        pid: std::process::id(),
        torn_tail_bytes: torn,
    })?;
    let state = run.drive()?;
    finished(ctx, &plan, &state);
    Ok(state)
}

/// Recovers every non-terminal transaction, oldest id first.
pub fn recover_all(ctx: &Context<'_>) -> Vec<(String, Result<TxnState, EngineError>)> {
    let ids = journal::list(&ctx.journal_root)
        .map(|(ids, _)| ids)
        .unwrap_or_default();
    ids.into_iter()
        .map(|id| {
            let r = recover(ctx, &id);
            (id, r)
        })
        .collect()
}

/// The catalogue move of one member, as the shared path code reads it.
pub(crate) fn catalogue_entry(plan: &Plan, member: usize) -> Result<TransactionEntry, String> {
    let p = plan
        .member(member)
        .ok_or("the plan names a file it does not have")?;
    let Some(binding) = p.catalogue_binding else {
        return Err("this file has no catalogue binding".into());
    };
    let name = |path: &Path| {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut value = serde_json::json!({
        "source_path": p.source_path,
        "destination_path": p.destination_path,
        "original_basename": name(p.source_path),
        "proposed_basename": name(p.destination_path),
        "identity": p.source_identity,
        "operation": { "kind": "rename_move" },
    });
    value[organisation_paths::CATALOGUE_BINDING_KEY] = binding.clone();
    serde_json::from_value(value).map_err(|e| format!("catalogue entry: {e}"))
}

struct Run<'p, 'c, 'x> {
    plan: &'p Plan,
    ctx: &'c Context<'x>,
    writer: JournalWriter,
    h: History,
}

impl Run<'_, '_, '_> {
    fn append(&mut self, event: Event) -> Result<(), EngineError> {
        self.writer.append(event).map(|_| ()).map_err(|e| {
            if fault::is_crash(&e) {
                EngineError::Crashed(e)
            } else {
                EngineError::Interrupted(format!("the journal could not be written ({e})"))
            }
        })
    }

    fn facts(&self) -> Vec<String> {
        let mut facts = Vec::new();
        for (i, step) in self.plan.steps.iter().enumerate() {
            if self.h.fwd_done[i].is_some() {
                facts.push(format!("step {i} ({}) done", step.label()));
            }
            if self.h.comp_done[i].is_some() {
                facts.push(format!("step {i} ({}) reversed", step.label()));
            }
        }
        for m in self.plan.members() {
            // What is observably true now: later members may not have
            // reached retention yet.
            let at = [
                m.retired_path,
                Some(m.source_path),
                Some(m.destination_path),
            ]
            .into_iter()
            .flatten()
            .find(|p| std::fs::symlink_metadata(p).is_ok());
            if let Some(at) = at {
                facts.push(format!("a copy is kept at {}", at.display()));
            }
        }
        facts
    }

    fn block(
        &mut self,
        step: usize,
        reason: String,
        mut facts: Vec<String>,
    ) -> Result<TxnState, EngineError> {
        facts.extend(self.facts());
        self.append(Event::Blocked {
            step,
            reason: reason.clone(),
            safe_facts: facts.clone(),
        })?;
        Ok(TxnState::Blocked {
            step,
            reason,
            safe_facts: facts,
        })
    }

    /// Whether the point of no return was, or may have been, passed. A
    /// release's first removal cannot be reversed, so one that was started
    /// and whose file is not plainly still there counts as passed even when
    /// the crash came before it was recorded.
    fn past_pnr(&self) -> bool {
        let pnr = self.plan.point_of_no_return;
        self.h.fwd_done[pnr].is_some()
            || (matches!(self.plan.kind, PlanKind::Release { .. })
                && self.h.fwd_attempted[pnr]
                && !self
                    .plan
                    .retired_path
                    .as_ref()
                    .is_some_and(|p| std::fs::symlink_metadata(p).is_ok()))
    }

    fn drive(&mut self) -> Result<TxnState, EngineError> {
        let n = self.plan.steps.len();
        let mut compensate = !self.past_pnr()
            && (self.h.compensating || self.h.cancelled || self.h.failed_before_pnr);
        if !compensate {
            for i in 0..n {
                if self.h.fwd_done[i].is_some() {
                    continue;
                }
                let past = self.past_pnr();
                if !past && self.ctx.cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    self.append(Event::CancelRequested)?;
                    compensate = true;
                    break;
                }
                self.append(Event::Intent {
                    step: i,
                    direction: Direction::Forward,
                })?;
                self.h.fwd_attempted[i] = true;
                match self.forward(i) {
                    Ok(evidence) => {
                        self.append(Event::Done {
                            step: i,
                            direction: Direction::Forward,
                            evidence: evidence.clone(),
                        })?;
                        self.h.fwd_done[i] = Some(evidence);
                    }
                    Err(StepError::Crash(e)) => return Err(EngineError::Crashed(e)),
                    Err(StepError::Refused(error)) => {
                        self.append(Event::Failed {
                            step: i,
                            direction: Direction::Forward,
                            error: error.clone(),
                        })?;
                        if !self.past_pnr() {
                            compensate = true;
                            break;
                        }
                        return self.block(i, error, vec![]);
                    }
                    Err(StepError::Unsafe { reason, facts }) => {
                        return self.block(i, reason, facts);
                    }
                }
            }
            if !compensate {
                self.append(Event::Outcome {
                    outcome: Outcome::Complete,
                })?;
                return Ok(TxnState::Complete);
            }
        }
        for i in (0..n).rev() {
            if !self.h.fwd_attempted[i] || self.h.comp_done[i].is_some() {
                continue;
            }
            self.append(Event::Intent {
                step: i,
                direction: Direction::Compensate,
            })?;
            match self.compensate(i) {
                Ok(evidence) => {
                    self.append(Event::Done {
                        step: i,
                        direction: Direction::Compensate,
                        evidence: evidence.clone(),
                    })?;
                    self.h.comp_done[i] = Some(evidence);
                }
                Err(StepError::Crash(e)) => return Err(EngineError::Crashed(e)),
                Err(StepError::Refused(reason)) => return self.block(i, reason, vec![]),
                Err(StepError::Unsafe { reason, facts }) => return self.block(i, reason, facts),
            }
        }
        let residue = self
            .h
            .comp_done
            .iter()
            .flatten()
            .filter_map(|e| match e {
                StepEvidence::Retained { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        self.append(Event::Outcome {
            outcome: Outcome::Compensated {
                residue: residue.clone(),
            },
        })?;
        Ok(TxnState::Compensated { residue })
    }

    fn point(&self, step: usize, at: &'static str) -> io::Result<()> {
        fault::point(&self.ctx.fault, step, at)
    }

    // ---- evidence ------------------------------------------------------

    fn member(&self, index: usize) -> Result<Member<'_>, StepError> {
        self.plan
            .member(index)
            .map_or_else(|| refused("the plan names a file it does not have"), Ok)
    }

    fn staged_identity(&self, member: usize) -> Option<ObjectIdentity> {
        self.plan
            .steps
            .iter()
            .enumerate()
            .find_map(|(i, s)| match (s, &self.h.fwd_done[i]) {
                (
                    Step::CopyToStaging { member: m, .. },
                    Some(StepEvidence::Identity { identity }),
                ) if *m == member => Some(identity.clone()),
                _ => None,
            })
    }

    fn dir_id(&self, dir: &Path) -> Option<DirId> {
        self.plan
            .steps
            .iter()
            .enumerate()
            .find_map(|(i, s)| match (s, &self.h.fwd_done[i]) {
                (Step::CreatePrivateDir { dir: d, .. }, Some(StepEvidence::Directory { id }))
                    if d == dir =>
                {
                    Some(*id)
                }
                _ => None,
            })
    }

    fn expected(&self, expect: Expect, member: usize) -> Result<ObjectIdentity, StepError> {
        match expect {
            Expect::Original => Ok(self.member(member)?.source_identity.clone()),
            Expect::Staged => self.staged_identity(member).map_or_else(
                || unsafe_("the staged copy's identity was never recorded", vec![]),
                Ok,
            ),
            Expect::Published => self
                .member(member)?
                .published_identity
                .cloned()
                .map_or_else(|| unsafe_("the plan has no published identity", vec![]), Ok),
        }
    }

    /// The identity the destination must carry once published.
    fn destination_identity(&self, member: usize) -> Result<ObjectIdentity, StepError> {
        let expect = match (&self.plan.kind, self.plan.strategy) {
            (PlanKind::Undo { .. } | PlanKind::Release { .. }, _) => Expect::Published,
            (PlanKind::Relocate, Strategy::AtomicRename) => Expect::Original,
            (PlanKind::Relocate, Strategy::CopyVerifyRetire) => Expect::Staged,
        };
        self.expected(expect, member)
    }

    fn catalogue_entry(&self, member: usize) -> Result<TransactionEntry, StepError> {
        catalogue_entry(self.plan, member).map_err(StepError::Refused)
    }

    /// Opens the shared catalogue move. `towards_destination` is the row's
    /// direction (forward relocation = true).
    fn catalogue(
        &self,
        member: usize,
        towards_destination: bool,
    ) -> Result<organisation_paths::CatalogueMove, StepError> {
        let entry = self.catalogue_entry(member)?;
        match organisation_paths::begin(&entry, !towards_destination, true) {
            Ok(Some(mv)) => Ok(mv),
            Ok(None) => refused("the plan has no catalogue binding"),
            Err(e) => refused(e),
        }
    }

    fn roots_current(&self) -> Result<(), StepError> {
        let p = self.plan;
        let parent = |path: &Path| path.parent().map(Path::to_path_buf).unwrap_or_default();
        let folders = |of: fn(&Member<'_>) -> PathBuf| {
            let mut v: Vec<PathBuf> = p.members().map(|m| parent(&of(&m))).collect();
            v.sort();
            v.dedup();
            v
        };
        for (root, folders) in [
            (&p.source_root, folders(|m| m.source_path.clone())),
            (&p.destination_root, folders(|m| m.destination_path.clone())),
        ] {
            let folders: Vec<&Path> = folders.iter().map(PathBuf::as_path).collect();
            if SourceRootBinding::inspect(&root.path).as_ref() != Some(&root.binding) {
                return refused(format!(
                    "library root {} is unavailable or is no longer the same filesystem. If its \
                     drive is not connected, connect it and try again. If it is, the \
                     drive may have another number now: EmuWiz then leaves the files as they are",
                    root.path.display()
                ));
            }
            // Fail closed: the filesystem must still be a supported one with
            // the options it was planned with, and the game's folder must
            // not have become a mount nested in the root.
            // Re-authorised before every step: the root must still be the
            // very directory the authority created (not replaced, remounted
            // or substituted).
            authorise(self.ctx, p).map_err(StepError::Refused)?;
            let policy = p.filesystem_policy;
            let (facts, _) = super::fscompat::check_root(&root.path, &folders, policy)
                .map_err(StepError::Refused)?;
            if !p.filesystems.contains(&facts) {
                return refused(format!(
                    "{} changed filesystem type or mount options since planning ({})",
                    root.path.display(),
                    facts.summary()
                ));
            }
        }
        // The catalogue's drive (bound at planning) and the journal's drive
        // carry the commit and the records retirement depends on.
        let policy = p.filesystem_policy;
        let catalogue_dir = p.catalogue.parent().unwrap_or(Path::new("/"));
        let (facts, _) = super::fscompat::check_path(catalogue_dir, policy)
            .map_err(|e| StepError::Refused(format!("the catalogue's drive: {e}")))?;
        if !p.filesystems.contains(&facts) {
            return refused(format!(
                "the catalogue's drive changed filesystem type or mount options since planning ({})",
                facts.summary()
            ));
        }
        super::fscompat::check_path(&self.ctx.journal_root, policy)
            .map_err(|e| StepError::Refused(format!("the transaction journal's drive: {e}")))?;
        Ok(())
    }

    // ---- forward steps -------------------------------------------------

    fn forward(&self, i: usize) -> Result<StepEvidence, StepError> {
        self.point(i, "begin")?;
        // Every step, not only the first: storage can change mid-operation
        // (remounted read-only, replaced, options changed), above all before
        // the original is retired.
        self.roots_current()?;
        match &self.plan.steps[i] {
            Step::CheckPreconditions => self.check_preconditions(),
            Step::CreatePrivateDir { dir, root } => self.create_private_dir(i, dir, root),
            Step::CopyToStaging { staged, member } => self.copy_to_staging(i, staged, *member),
            Step::VerifyStaged { staged, member } => self.verify_staged(staged, *member),
            Step::Rename {
                from,
                to,
                roots,
                expect,
                member,
            } => {
                let expected = self.expected(*expect, *member)?;
                self.rename(i, from, to, roots, expected, false)
            }
            Step::CommitCatalogue { reverse, member } => self.commit(i, *member, !*reverse, false),
            Step::DiscardDuplicate {
                path,
                keeper,
                root,
                member,
            } => self.discard(i, path, keeper, root, *member),
            Step::RemovePrivateDir { dir, root } => self.remove_private_dir(i, dir, root, false),
            Step::FinalVerify => self.final_verify(),
        }
    }

    fn check_preconditions(&self) -> Result<StepEvidence, StepError> {
        let p = self.plan;
        self.roots_current()?;
        match &p.kind {
            PlanKind::Relocate => {
                for m in p.members() {
                    let current = capture_identity(m.source_path)?;
                    if !identity_matches(m.source_identity, &current) {
                        return refused(
                            "the source changed since planning (content, inode or time); regenerate the plan",
                        );
                    }
                    if !fsops::not_found(m.destination_path)? {
                        return refused("the destination already exists; nothing was overwritten");
                    }
                }
                let moving: Vec<&Path> = p.members().map(|m| m.source_path.as_path()).collect();
                let verdict = super::graph::relocation_verdict(&moving);
                if !verdict.blockers.is_empty() || verdict.digest != p.dependency_digest {
                    return refused(
                        "the game's dependencies changed since planning; regenerate the plan",
                    );
                }
                // DAT-declared set dependencies, re-read now (a DAT audit
                // may have run since planning).
                let db = crate::Database::open_read_only(&p.catalogue).map_err(|e| {
                    StepError::Refused(format!("the catalogue cannot be read: {e}"))
                })?;
                let mut declared = Vec::new();
                for m in p.members() {
                    declared.extend(
                        organisation_paths::audited_set_dependencies(&db, m.source_path)
                            .map_err(StepError::Refused)?,
                    );
                }
                let saves = super::plan::saved_progress_is_current(&db, p);
                drop(db);
                saves.map_err(StepError::Refused)?;
                if !declared.is_empty() {
                    return refused(
                        "the DAT audit now records set dependencies for this file; it is not relocated by this slice",
                    );
                }
                // Each row must still name the original (not already the
                // destination: that would be a catalogue this plan did not
                // see).
                for i in self.bound() {
                    if self.catalogue(i, true)?.already() {
                        return refused(
                            "the catalogue already names the destination; regenerate the plan",
                        );
                    }
                }
            }
            PlanKind::Undo {
                of_txn,
                of_complete_sum,
                ..
            } => {
                super::undo::forward_still_undoable(self.ctx, of_txn, of_complete_sum, &p.txn_id)
                    .map_err(StepError::Refused)?;
                // A save made at the new place since the move, or a first
                // save RetroArch could still write there (O8).
                super::plan::no_progress_made_since_move(p).map_err(StepError::Refused)?;
                for (i, m) in p.members().enumerate() {
                    let published = self.expected(Expect::Published, i)?;
                    let current = capture_identity(m.destination_path)?;
                    if !identity_matches(&published, &current) {
                        return refused(
                            "the relocated file changed since it was relocated; Undo would discard that change",
                        );
                    }
                    if !fsops::not_found(m.source_path)? {
                        return refused(
                            "something now exists at the original location; nothing was overwritten",
                        );
                    }
                    if let Some(retired) = m.retired_path {
                        let r = capture_identity(retired)?;
                        if !identity_matches(m.source_identity, &r) {
                            return refused(
                                "the retained original no longer matches its recorded identity",
                            );
                        }
                    }
                }
                // Undo starts only while the catalogue still names the
                // relocated location.
                for i in self.bound() {
                    if self.catalogue(i, false)?.already() {
                        return refused(
                            "the catalogue no longer names the relocated location; Undo would not match it",
                        );
                    }
                }
            }
            PlanKind::Release { of_txn, .. } => {
                super::release::still_releasable(self.ctx, of_txn, Some(p))
                    .map_err(StepError::Refused)?;
                super::release::only_ours(p).map_err(StepError::Refused)?;
                super::release::library_names_game(p).map_err(StepError::Refused)?;
                for m in p.members().filter(|m| m.published_identity.is_some()) {
                    super::release::duplicate_is_proved(&m).map_err(StepError::Refused)?;
                }
                return Ok(super::release::measure(p));
            }
        }
        Ok(StepEvidence::Verified {
            summary: "preconditions re-proved".into(),
        })
    }

    fn create_private_dir(
        &self,
        i: usize,
        dir: &Path,
        root: &Path,
    ) -> Result<StepEvidence, StepError> {
        let (parent, name) = fsops::open_parent(dir, root)?;
        match parent.stat(name)? {
            // The name carries this transaction's random id: an existing
            // private directory is the one an interrupted attempt created.
            Some(st) if fsops::is_private_dir(&st) => {
                // Found after a crash: it may be visible but not yet durable.
                parent.sync()?;
                return Ok(StepEvidence::Directory {
                    id: (st.st_dev, st.st_ino),
                });
            }
            Some(_) => return refused(format!("{} is occupied by something else", dir.display())),
            None => {}
        }
        parent.mkdir_private(name)?;
        self.point(i, "after_mkdir")?;
        parent.sync()?;
        let st = parent
            .stat(name)?
            .ok_or_else(|| StepError::Refused("created directory vanished".into()))?;
        Ok(StepEvidence::Directory {
            id: (st.st_dev, st.st_ino),
        })
    }

    fn copy_to_staging(
        &self,
        i: usize,
        staged: &Path,
        member: usize,
    ) -> Result<StepEvidence, StepError> {
        let p = self.plan;
        let m = self.member(member)?;
        let Some(proof) = m.source_identity.freshness.clone() else {
            return refused("the plan has no content proof for the source");
        };
        let (sdir, sname) = fsops::open_parent(m.source_path, &p.source_root.path)?;
        let (ddir, dname) = fsops::open_parent(staged, &p.destination_root.path)?;
        if let Some(parent) = staged.parent()
            && let Some(id) = self.dir_id(parent)
            && id != ddir.id
        {
            return unsafe_(
                "the staging directory is not the one this plan created",
                vec![],
            );
        }
        if ddir.stat(dname)?.is_some() {
            // A previous attempt left a (possibly partial) copy. Remove it
            // only while the original is proven intact.
            let current = capture_identity(&sdir.entry(sname))?;
            if !identity_matches(m.source_identity, &current) {
                return refused("the source changed; an earlier partial copy is retained");
            }
            ddir.unlink(dname)?;
            ddir.sync()?;
        }
        let mut source = sdir.open_read(sname)?;
        let meta = source.metadata()?;
        let id = m.source_identity;
        if !meta.is_file()
            || meta.dev() != id.dev
            || meta.ino() != id.ino
            || meta.len() != id.size_bytes
            || meta.modified()? != proof.modified
        {
            return refused("the source changed since planning; nothing was copied");
        }
        let mut out = ddir.create_new(dname)?;
        self.point(i, "created")?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 1 << 20];
        let limit = id.size_bytes.saturating_add(1);
        let mut total = 0u64;
        let mut first = true;
        loop {
            let want = (limit - total).min(buffer.len() as u64) as usize;
            if want == 0 {
                break;
            }
            let n = source.read(&mut buffer[..want])?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            out.write_all(&buffer[..n])?;
            total += n as u64;
            if first {
                first = false;
                self.point(i, "partial")?;
            }
        }
        self.point(i, "written")?;
        let read_hash: [u8; 32] = hasher.finalize().into();
        if total != id.size_bytes || read_hash != proof.sha256 {
            return refused(
                "the source changed while it was being copied; the partial copy will be compensated",
            );
        }
        // The published copy keeps the original's permission bits (never
        // set-id or sticky bits), so other users and media services keep
        // the access they had. It is created 0600 and only widened here,
        // once its content is complete.
        {
            use std::os::unix::fs::PermissionsExt;
            out.set_permissions(std::fs::Permissions::from_mode(meta.mode() & 0o777))?;
        }
        out.set_times(std::fs::FileTimes::new().set_modified(proof.modified))?;
        out.sync_all()?;
        self.point(i, "synced")?;
        fsops::drop_cache(&out);
        drop(out);
        ddir.sync()?;
        self.point(i, "dir_synced")?;
        let identity = capture_identity(&ddir.entry(dname))?;
        Ok(StepEvidence::Identity { identity })
    }

    fn verify_staged(&self, staged: &Path, member: usize) -> Result<StepEvidence, StepError> {
        let p = self.plan;
        let m = self.member(member)?;
        let recorded = self.expected(Expect::Staged, member)?;
        let (ddir, dname) = fsops::open_parent(staged, &p.destination_root.path)?;
        if let Ok(f) = ddir.open_read(dname) {
            fsops::drop_cache(&f);
        }
        let current = capture_identity(&ddir.entry(dname))?;
        if !identity_matches(&recorded, &current)
            || !content_identity_matches(m.source_identity, &current)
        {
            return refused("the staged copy does not match the source content");
        }
        let (sdir, sname) = fsops::open_parent(m.source_path, &p.source_root.path)?;
        let source = capture_identity(&sdir.entry(sname))?;
        if !identity_matches(m.source_identity, &source) {
            return refused("the source changed after it was copied");
        }
        Ok(StepEvidence::Identity { identity: current })
    }

    fn rename(
        &self,
        i: usize,
        from: &Path,
        to: &Path,
        roots: &[PathBuf],
        expected: ObjectIdentity,
        compensate: bool,
    ) -> Result<StepEvidence, StepError> {
        let trusted = TrustedRoots::from_paths(roots);
        if trusted.roots().len() != {
            let mut r = roots.to_vec();
            r.sort();
            r.dedup();
            r.len()
        } {
            return refused("a library root is unavailable");
        }
        let dirs = RenameDirs::open_in(from, to, &trusted)?;
        let probe = |path: PathBuf| -> io::Result<Option<ObjectIdentity>> {
            match capture_identity(&path) {
                Ok(id) => Ok(Some(id)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        };
        let at_from = probe(dirs.source_entry())?;
        let at_to = probe(dirs.destination_entry())?;
        let ours = |x: &Option<ObjectIdentity>| {
            x.as_ref().is_some_and(|id| identity_matches(&expected, id))
        };
        let describe = || {
            vec![
                format!(
                    "{}: {}",
                    from.display(),
                    if at_from.is_some() {
                        "present"
                    } else {
                        "absent"
                    }
                ),
                format!(
                    "{}: {}",
                    to.display(),
                    if at_to.is_some() { "present" } else { "absent" }
                ),
            ]
        };
        let (reverse, landing) = if compensate {
            (true, dirs.source_entry())
        } else {
            (false, dirs.destination_entry())
        };
        let (here, there) = if compensate {
            (&at_to, &at_from)
        } else {
            (&at_from, &at_to)
        };
        if ours(here) && there.is_none() {
            self.point(
                i,
                if compensate {
                    "comp_before_rename"
                } else {
                    "before_rename"
                },
            )?;
            // An Undo may have started while the file was copied: asked again
            // directly before a file of the game takes its new name.
            if !compensate
                && self.plan.kind == PlanKind::Relocate
                && let Some(m) = self
                    .plan
                    .members()
                    .find(|m| m.destination_path.as_path() == to)
            {
                let one = [(m.source_path.to_path_buf(), to.to_path_buf())];
                super::plan::refuse_reserved_names(&self.plan.catalogue, &one)
                    .map_err(StepError::Refused)?;
            }
            match dirs.rename_noreplace(reverse) {
                Ok(()) => {}
                Err(NoClobberError::DestinationExists) => {
                    return refused(
                        "the target appeared just before the rename; nothing was overwritten",
                    );
                }
                Err(e) => return refused(format!("{e:?}")),
            }
            self.point(
                i,
                if compensate {
                    "comp_after_rename"
                } else {
                    "after_rename"
                },
            )?;
            dirs.sync_and_verify(reverse)?;
            self.point(i, if compensate { "comp_synced" } else { "synced" })?;
            let landed = capture_identity(&landing)?;
            if !identity_matches(&expected, &landed) {
                return unsafe_(
                    "the moved object changed identity during the rename",
                    describe(),
                );
            }
            return Ok(StepEvidence::Identity { identity: landed });
        }
        if here.is_none() && ours(there) {
            dirs.sync_and_verify(reverse)?;
            return Ok(StepEvidence::AlreadyDone {
                finding: "the object is already in place".into(),
            });
        }
        if compensate {
            // Forward never moved it: the object is not at the destination,
            // or the destination holds something this plan did not create
            // while the original is still where it was.
            // This view may come from a reverse rename that a crash left
            // visible but not durable: make it durable before recording it.
            if at_to.is_none() && at_from.is_some() {
                dirs.sync_and_verify(reverse)?;
                return Ok(StepEvidence::AlreadyDone {
                    finding: "the object was never moved".into(),
                });
            }
            if ours(&at_from) && at_to.is_some() {
                dirs.sync_and_verify(reverse)?;
                return Ok(StepEvidence::AlreadyDone {
                    finding: "the object was never moved; the destination belongs to someone else"
                        .into(),
                });
            }
            return unsafe_(
                "the moved object cannot be located with its recorded identity",
                describe(),
            );
        }
        if ours(&at_from) && at_to.is_some() {
            return refused(
                "the target is occupied by an object this plan did not create; nothing was overwritten",
            );
        }
        if at_from.is_some() && at_to.is_none() {
            return refused(format!(
                "{} changed since it was verified (possibly a user modification); it was not moved",
                from.display()
            ));
        }
        unsafe_("neither location holds the expected object", describe())
    }

    /// The members the library has a row for.
    fn bound(&self) -> Vec<usize> {
        self.plan
            .members()
            .enumerate()
            .filter(|(_, m)| m.catalogue_binding.is_some())
            .map(|(i, _)| i)
            .collect()
    }

    /// Moves a member's catalogue row towards the destination
    /// (`towards_destination`) or back towards the source. The content the
    /// row will name is re-proved first, and the row's saved checks go with
    /// it when the file it will name holds exactly the checked content.
    fn commit(
        &self,
        i: usize,
        member: usize,
        towards_destination: bool,
        compensating: bool,
    ) -> Result<StepEvidence, StepError> {
        let p = self.plan;
        let m = self.member(member)?;
        if compensating {
            // Reversing: if the row never moved (or is already back), there is
            // nothing to do, whatever other rows a concurrent scan added at
            // the other path; those are separate entries and are left alone.
            let entry = self.catalogue_entry(member)?;
            match organisation_paths::bound_row_at(&entry, !towards_destination) {
                Ok(true) => {
                    return Ok(StepEvidence::AlreadyDone {
                        finding: "the catalogue row names the original location".into(),
                    });
                }
                Ok(false) => {}
                Err(e) => {
                    return unsafe_(format!("the catalogue row cannot be located: {e}"), vec![]);
                }
            }
        }
        // An interrupted Undo resumed later: a save made at the new place
        // meanwhile would be left behind (O8), as at its start. Checked
        // before the catalogue's write lock is taken.
        if !compensating && !towards_destination && matches!(p.kind, PlanKind::Undo { .. }) {
            super::plan::no_progress_made_since_move(p).map_err(StepError::Refused)?;
        }
        // Read in full before the catalogue's write lock is taken.
        let landed = self.landed(member, towards_destination);
        let mut mv = self.catalogue(member, towards_destination)?;
        if mv.already() {
            return Ok(StepEvidence::AlreadyDone {
                finding: "the catalogue already names the target".into(),
            });
        }
        // A first save made while an interrupted copy waited for Recover
        // would be left behind.
        if !compensating
            && towards_destination
            && matches!(p.kind, PlanKind::Relocate)
            && p.strategy == Strategy::CopyVerifyRetire
        {
            super::plan::no_new_saved_progress(p).map_err(StepError::Refused)?;
        }
        // Re-prove the content the row is about to name, and that the
        // original is unmodified (I6), immediately before the swap.
        let source = capture_identity(m.source_path);
        let source_ok = source
            .as_ref()
            .is_ok_and(|s| identity_matches(m.source_identity, s));
        let forward_relocation = matches!(p.kind, PlanKind::Relocate) == towards_destination;
        if towards_destination {
            let dest = capture_identity(m.destination_path)?;
            if !identity_matches(&self.destination_identity(member)?, &dest) {
                return refused(
                    "the destination does not hold the verified copy; the catalogue was not changed",
                );
            }
            if forward_relocation && p.strategy == Strategy::CopyVerifyRetire && !source_ok {
                return refused(
                    "the source changed after it was copied; the catalogue was not changed",
                );
            }
        } else if !source_ok && !(matches!(p.kind, PlanKind::Relocate)) {
            return refused("the restored original does not match its recorded identity");
        }
        self.point(i, "before_commit")?;
        let carried = mv.carry_relocated(&landed).map_err(StepError::Refused)?;
        mv.commit().map_err(StepError::Refused)?;
        self.point(i, "after_commit")?;
        Ok(StepEvidence::Catalogue {
            rows_changed: 1 + carried,
        })
    }

    /// Where `member`'s row is about to point, and (for the row of a disc
    /// set's sheet) where the set's other files are, each read in full and
    /// observed unchanged around the read. A file that cannot be proved is
    /// left out, and the checks that need it then stay where they were.
    fn landed(&self, member: usize, towards_destination: bool) -> Vec<organisation_paths::Landed> {
        use crate::identity_source::hashing::FileFingerprint;
        let sheet = self
            .plan
            .member(member)
            .is_some_and(|m| crate::game_package::is_descriptor(m.source_path));
        self.plan
            .members()
            .enumerate()
            .filter(|(i, _)| *i == member || sheet)
            .filter_map(|(i, m)| {
                let (from, to, before) = if towards_destination {
                    (m.source_path, m.destination_path, m.source_identity.clone())
                } else {
                    let published = self.destination_identity(i).ok()?;
                    (m.destination_path, m.source_path, published)
                };
                if !std::fs::symlink_metadata(to).ok()?.is_file() {
                    return None;
                }
                let first = FileFingerprint::observe(to)?;
                let now = capture_identity(to).ok()?;
                let same = content_identity_matches(m.source_identity, &now)
                    && FileFingerprint::observe(to)? == first;
                same.then(|| organisation_paths::Landed {
                    from: from.clone(),
                    to: to.clone(),
                    sha256: now.freshness.as_ref().map(|f| f.sha256),
                    before,
                    observed: first,
                })
            })
            .collect()
    }

    /// The last check before a file is permanently removed: everything
    /// pending on both drives is written out (a write error is reported
    /// here), and the drives' facts, their error counters among them, are
    /// compared again. ext4 records an error it found a moment later, from a
    /// worker, so that worker is given time.
    fn settle(&self, i: usize, path: &Path, keeper: &Path) -> Result<(), StepError> {
        self.point(i, "before_settle")?;
        for p in [path, keeper] {
            let dir = p.parent().unwrap_or(Path::new("/"));
            fsops::sync_drive(dir).map_err(|e| {
                StepError::Refused(format!(
                    "{} reports a write error ({e}); nothing more was removed",
                    dir.display()
                ))
            })?;
        }
        if self.plan.filesystem_policy == super::fscompat::FsPolicy::Production {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        self.roots_current()
    }

    fn discard(
        &self,
        i: usize,
        path: &Path,
        keeper: &Path,
        root: &Path,
        member: usize,
    ) -> Result<StepEvidence, StepError> {
        let m = self.member(member)?;
        let (dir, name) = fsops::open_parent(path, root)?;
        let Some(st) = dir.stat(name)? else {
            // The unlink may be visible but not yet durable.
            dir.sync()?;
            return Ok(StepEvidence::AlreadyDone {
                finding: "the duplicate is already removed".into(),
            });
        };
        if matches!(self.plan.kind, PlanKind::Release { .. }) {
            // The library row is asked again before every removal: a move or
            // rescan elsewhere must stop the rest.
            super::release::library_names_game(self.plan).map_err(StepError::Refused)?;
            let proved = [fsops::stamp(path)?, fsops::stamp(keeper)?];
            super::release::duplicate_is_proved(&m).map_err(StepError::Refused)?;
            self.settle(i, path, keeper)?;
            self.point(i, "before_unlink")?;
            super::release::library_names_game(self.plan).map_err(StepError::Refused)?;
            unchanged(proved, path, keeper)?;
            dir.unlink(name)?;
            self.point(i, "after_unlink").map_err(after_irreversible)?;
            dir.sync().map_err(after_irreversible)?;
            return Ok(StepEvidence::Freed {
                bytes: if st.st_nlink == 1 {
                    u64::try_from(st.st_blocks).unwrap_or(0) * 512
                } else {
                    0
                },
            });
        }
        let published = self.expected(Expect::Published, member)?;
        let proved = [fsops::stamp(path)?, fsops::stamp(keeper)?];
        let current = capture_identity(&dir.entry(name))?;
        if !identity_matches(&published, &current)
            || !content_identity_matches(m.source_identity, &current)
        {
            return unsafe_(
                "the private directory does not hold the recorded duplicate; it is retained",
                vec![],
            );
        }
        let kept = capture_identity(keeper)?;
        if !identity_matches(m.source_identity, &kept) {
            return refused("the original is not verified intact; the duplicate is retained");
        }
        self.settle(i, path, keeper)?;
        self.point(i, "before_unlink")?;
        unchanged(proved, path, keeper)?;
        dir.unlink(name)?;
        self.point(i, "after_unlink").map_err(after_irreversible)?;
        dir.sync().map_err(after_irreversible)?;
        Ok(StepEvidence::Verified {
            summary: "removed a byte-identical duplicate while the verified original is in place"
                .into(),
        })
    }

    fn remove_private_dir(
        &self,
        i: usize,
        dir: &Path,
        root: &Path,
        compensate: bool,
    ) -> Result<StepEvidence, StepError> {
        let (parent, name) = fsops::open_parent(dir, root)?;
        match parent.stat(name)? {
            None => {
                // The removal may be visible but not yet durable.
                parent.sync()?;
                return Ok(StepEvidence::AlreadyDone {
                    finding: "the directory is already gone".into(),
                });
            }
            Some(st) if !fsops::is_private_dir(&st) => {
                return unsafe_(
                    format!("{} is not this plan's private directory", dir.display()),
                    vec![],
                );
            }
            Some(_) => {}
        }
        match parent.rmdir(name) {
            Ok(()) => {}
            Err(e)
                if e.raw_os_error() == Some(libc::ENOTEMPTY)
                    || e.raw_os_error() == Some(libc::EEXIST) =>
            {
                if compensate {
                    return Ok(StepEvidence::Retained {
                        path: dir.to_path_buf(),
                        reason: "the directory is not empty; its contents were kept".into(),
                    });
                }
                return unsafe_(
                    format!("{} is not empty; it is retained for review", dir.display()),
                    vec![],
                );
            }
            Err(e) => return Err(e.into()),
        }
        self.point(i, "after_rmdir")?;
        parent.sync()?;
        Ok(StepEvidence::None)
    }

    fn final_verify(&self) -> Result<StepEvidence, StepError> {
        let p = self.plan;
        let fail = |what: String| unsafe_(format!("final verification failed: {what}"), vec![]);
        self.roots_current()?;
        if matches!(p.kind, PlanKind::Release { .. }) {
            for m in p.members() {
                let Some(published) = m.published_identity else {
                    continue;
                };
                let found = capture_identity(m.destination_path)?;
                if !identity_matches(published, &found) {
                    return fail(format!(
                        "{} does not hold the verified content",
                        m.destination_path.display()
                    ));
                }
                if let Some(retired) = m.retired_path
                    && !fsops::not_found(retired)?
                {
                    return fail(format!("{} still exists", retired.display()));
                }
            }
            super::release::library_names_game(p).or_else(|e| fail(e).map(|_: StepEvidence| ()))?;
            return Ok(StepEvidence::Verified {
                summary: "the game is intact at its new place and its kept originals are gone"
                    .into(),
            });
        }
        let relocate = matches!(p.kind, PlanKind::Relocate);
        for (i, m) in p.members().enumerate() {
            let (here, gone) = if relocate {
                (m.destination_path, m.source_path)
            } else {
                (m.source_path, m.destination_path)
            };
            let wanted = if relocate {
                self.destination_identity(i)?
            } else {
                m.source_identity.clone()
            };
            let found = capture_identity(here)?;
            if !identity_matches(&wanted, &found)
                || !content_identity_matches(m.source_identity, &found)
            {
                return fail(format!(
                    "{} does not hold the verified content",
                    here.display()
                ));
            }
            if !fsops::not_found(gone)? {
                return fail(format!("{} is still occupied", gone.display()));
            }
            if relocate && let Some(retired) = m.retired_path {
                let r = capture_identity(retired)?;
                if !identity_matches(m.source_identity, &r) {
                    return fail(
                        "the retained original does not match its recorded identity".into(),
                    );
                }
            }
        }
        for i in self.bound() {
            if !self.catalogue(i, relocate)?.already() {
                return fail("the catalogue does not name the moved file".into());
            }
        }
        for step in &p.steps {
            if let Step::RemovePrivateDir { dir, .. } = step
                && !fsops::not_found(dir)?
            {
                return fail(format!("{} still exists", dir.display()));
            }
        }
        Ok(StepEvidence::Verified {
            summary: "end state independently re-proved".into(),
        })
    }

    // ---- compensation --------------------------------------------------

    fn compensate(&self, i: usize) -> Result<StepEvidence, StepError> {
        self.point(i, "comp_begin")?;
        self.roots_current()?;
        let p = self.plan;
        let nothing = || {
            Ok(StepEvidence::AlreadyDone {
                finding: "nothing to reverse".into(),
            })
        };
        match &p.steps[i] {
            Step::CheckPreconditions | Step::VerifyStaged { .. } | Step::FinalVerify => nothing(),
            // Only reached when these failed before mutating: a Done discard
            // or removal is past the point of no return. A release cannot
            // put a removed original back, so it never claims to have.
            Step::DiscardDuplicate { .. }
                if matches!(p.kind, PlanKind::Release { .. }) && self.past_pnr() =>
            {
                unsafe_("an original may already be removed", vec![])
            }
            Step::DiscardDuplicate { .. } | Step::RemovePrivateDir { .. } => nothing(),
            Step::CreatePrivateDir { dir, root } => self.remove_private_dir(i, dir, root, true),
            Step::CopyToStaging { staged, member } => {
                let m = self.member(*member)?;
                let (ddir, dname) = fsops::open_parent(staged, &p.destination_root.path)?;
                let Some(st) = ddir.stat(dname)? else {
                    // An earlier removal may be visible but not yet durable.
                    ddir.sync()?;
                    return nothing();
                };
                let source = capture_identity(m.source_path);
                let intact = source
                    .as_ref()
                    .is_ok_and(|s| identity_matches(m.source_identity, s));
                if !fsops::is_regular(&st) || !intact {
                    // Make the retained copy durable so the residue the
                    // outcome lists still exists after a power loss.
                    ddir.sync()?;
                    return Ok(StepEvidence::Retained {
                        path: staged.to_path_buf(),
                        reason: "the original is not verified intact, so this copy was kept".into(),
                    });
                }
                self.point(i, "comp_before_unlink")?;
                ddir.unlink(dname)?;
                ddir.sync()?;
                Ok(StepEvidence::Verified {
                    summary: "removed the staged copy; the verified original is in place".into(),
                })
            }
            Step::Rename {
                from,
                to,
                roots,
                expect,
                member,
            } => {
                let expected = self.expected(*expect, *member)?;
                self.rename(i, from, to, roots, expected, true)
            }
            Step::CommitCatalogue { reverse, member } => self.commit(i, *member, *reverse, true),
        }
    }
}
