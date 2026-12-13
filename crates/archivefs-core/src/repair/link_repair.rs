//! Repairing and removing game-file links, journalled with Undo, through the
//! shared rename executor (`dat::rename_apply`). Nothing here reads, moves or
//! deletes a link's target: only link objects are renamed or created.
//!
//! - **Remove link**: the link object is renamed, in its own folder, to a
//!   hidden held name (`.emuwiz-held-link.<id>.<name>.emuwiz-kept`), never
//!   deleted. The scanner ignores held names. Undo renames it back.
//! - **Retarget**: two transactions under one receipt. First the old link is
//!   held as above; then a new link pointing at the new target is made under
//!   a hidden name (`.emuwiz-held-link.<id>+<name>.emuwiz-kept`) and renamed
//!   to the original path. If the second step does not complete, both are rolled
//!   back before the error is reported, so the original link is back where it
//!   was. Undo moves the new link out and removes it, then undoes the hold.
//! - A large plan is applied in parts under one receipt. The receipt names a
//!   part before it starts, so a run that is killed part-way is undone
//!   completely from its receipt.
//!
//! The names end in `.emuwiz-kept` because some front ends list hidden files
//! (ES-DE does so by default) and pick games by the end of the name alone: a
//! kept link that still ended in `.st` was listed there as a second, dead
//! game. Earlier versions kept links without that ending. Those names are
//! still recognised everywhere, and their receipts still undo.
//!
//! The held name is in the link's own folder, so the hold is a rename on the
//! link's own filesystem, never a copy.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::dat::classification::CLASSIFIER_VERSION;
use crate::dat::rename_apply::executor::{ApplyExecution, HardConflictMode, apply_transaction};
use crate::dat::rename_apply::identity::capture_identity;
use crate::dat::rename_apply::journal::{journal_path, read_journal, write_journal};
use crate::dat::rename_apply::model::{
    EntryState, ObjectKind, RenameTransaction, RollbackResult, TransactionEntry,
    TransactionOperation, TransactionState,
};
use crate::dat::rename_apply::preflight::DirectoryPolicy;
use crate::dat::rename_apply::rollback::rollback_transaction;
use crate::safe_read::TrustedRoots;

/// The prefix of every held link's file name. The scanner skips these.
pub const HELD_LINK_PREFIX: &str = ".emuwiz-held-link.";

/// The ending of every held link's file name: no front end takes it for a
/// game. Names from earlier versions do not have it; they are recognised by
/// the prefix alone.
pub const HELD_LINK_SUFFIX: &str = ".emuwiz-kept";

/// The longest file name Linux filesystems accept, in bytes.
const MAX_NAME_BYTES: usize = 255;

/// Whether a file name is a link held by a remove or retarget.
///
/// Also true for the hidden Undo tombstones the shared rename executor leaves
/// when it rolls back a created link (`.emuwiz-undone-<dev>-<ino>`): a
/// tombstone that could not be retired is never listed as a game either.
pub fn is_held_link_name(name: &str) -> bool {
    name.starts_with(HELD_LINK_PREFIX) || name.starts_with(".emuwiz-undone-")
}

/// One requested change: retarget `link` at `new_target`, or remove it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkChange {
    pub link: PathBuf,
    /// `None` removes the link (it is held, not deleted).
    pub new_target: Option<PathBuf>,
    /// The link text the caller saw (the check's report). When set, a link
    /// that now says anything else is refused: it was changed since.
    pub expected_stored: Option<PathBuf>,
    /// The new target's (device, inode) as the caller found it. When set, a
    /// target that is now another file object (a copy put in its place, or
    /// a file moved there) is refused.
    pub expected_target: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedLinkChange {
    pub link: PathBuf,
    /// The link text exactly as stored now.
    pub stored_target: PathBuf,
    pub new_target: Option<PathBuf>,
    pub held_as: PathBuf,
    /// The library folder the link is in; a part never mixes folders.
    pub root: PathBuf,
    /// The new target's (device, inode) the plan was made for, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_target: Option<(u64, u64)>,
}

/// A read-only, validated plan. Nothing is changed by planning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkRepairPlan {
    pub source_root: PathBuf,
    pub changes: Vec<PlannedLinkChange>,
    /// Requested changes that were refused, with why.
    pub refused: Vec<(PathBuf, String)>,
}

/// Names the transactions of one applied plan, for Undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRepairReceipt {
    pub hold_transaction: String,
    pub create_transaction: Option<String>,
    pub changed: usize,
    /// A large plan is applied in parts so each Undo record stays small (the
    /// record is rewritten for every link; one record for thousands of links
    /// took hours). The first part is named above; these are the others, in
    /// the order applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<LinkRepairPart>,
    /// The last part named here was being applied when this was written: its
    /// records may be missing, untouched or half done. Written BEFORE a part
    /// starts, so a run that is killed part-way is undone completely.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unfinished: bool,
    /// The repair was stopped by the person before every link was done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// When the repair started (seconds since 1970); 0 in receipts written
    /// before this was recorded.
    #[serde(default)]
    pub started_unix: u64,
}

/// One part's two Undo records: the hold, and the placing of new links.
type PartRecords<'a> = (&'a String, &'a Option<String>);

/// Told a part's records before each is first written.
type PartStarted<'a> = dyn FnMut(&str, Option<&str>) -> Result<(), String> + 'a;

impl LinkRepairReceipt {
    /// The parts in the order applied.
    fn parts(&self) -> Vec<PartRecords<'_>> {
        std::iter::once((&self.hold_transaction, &self.create_transaction))
            .chain(
                self.more
                    .iter()
                    .map(|part| (&part.hold_transaction, &part.create_transaction)),
            )
            .collect()
    }
}

/// One further part of an applied plan: its two Undo records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRepairPart {
    pub hold_transaction: String,
    pub create_transaction: Option<String>,
}

/// Links per Undo record. The engine rewrites a record's journal for every
/// entry, so one part costs about the square of its size while the parts
/// add up linearly: measured on Saltbox (2026-12-06), 100 links took 29 s
/// and every 200-link part about 110 s (0.29 against 0.55 s a link).
const LINKS_PER_PART: usize = 100;
// Pinned: parts above 100 links cost quadratically more (see above), so a
// larger value fails the build.
const _: () = assert!(LINKS_PER_PART <= 100);

fn refuse_linked_folders(root: &Path, link: &Path) -> Result<(), String> {
    let parent = link.parent().ok_or("the link has no folder")?;
    let relative = parent
        .strip_prefix(root)
        .map_err(|_| "the link is outside the source folder".to_string())?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        let metadata = std::fs::symlink_metadata(&current)
            .map_err(|error| format!("{}: {error}", current.display()))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(format!(
                "{} is not a plain folder; links reached through linked folders are not changed",
                current.display()
            ));
        }
    }
    Ok(())
}

fn validate(root: &Path, change: &LinkChange, id: &str) -> Result<PlannedLinkChange, String> {
    let link = &change.link;
    if !link.is_absolute() {
        return Err("the link path is not absolute".into());
    }
    refuse_linked_folders(root, link)?;
    let metadata = std::fs::symlink_metadata(link).map_err(|error| error.to_string())?;
    if !metadata.file_type().is_symlink() {
        // The distinction the owner asked for: only a link is ever removed or
        // retargeted here; a real file never is.
        return Err("not a link; a real game file is never removed or retargeted here".into());
    }
    let stored_target = std::fs::read_link(link).map_err(|error| error.to_string())?;
    if let Some(expected) = &change.expected_stored
        && *expected != stored_target
    {
        return Err(format!(
            "the link was changed since the check (it now leads to {}); it was left as it is",
            stored_target.display()
        ));
    }
    let name = link
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the link name is not valid text")?;
    if is_held_link_name(name) {
        return Err("this is a held link from an earlier change".into());
    }
    let held_name = format!("{HELD_LINK_PREFIX}{id}.{name}{HELD_LINK_SUFFIX}");
    if held_name.len() > MAX_NAME_BYTES {
        return Err(
            "its name is too long: there is no room to keep the original link beside it for Undo"
                .into(),
        );
    }
    let held_as = link.with_file_name(held_name);
    if std::fs::symlink_metadata(&held_as).is_ok() {
        return Err(format!("{} already exists", held_as.display()));
    }
    if let Some(target) = &change.new_target {
        if !target.is_absolute() {
            return Err("the new target is not absolute".into());
        }
        // Applying refuses a target that is itself a link; so does the plan,
        // so the preview never promises what the repair will not do.
        if std::fs::symlink_metadata(target).is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err("the new target is itself a link".into());
        }
        let mut resolver = crate::scan_links::LinkResolver::live(None);
        let resolved = resolver
            .resolve_path(target)
            .ok_or("the new target cannot be reached (or is on an unchecked remote mount)")?;
        let metadata = std::fs::metadata(&resolved).map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err("the new target is not a regular, non-empty file".into());
        }
        if let Some(why) = crate::scan_links::read_refused(&resolved) {
            return Err(format!("the new target is in {why}"));
        }
        if let Some(expected) = change.expected_target
            && (metadata.dev(), metadata.ino()) != expected
        {
            return Err(REPLACED_SINCE_CHECK.into());
        }
    }
    Ok(PlannedLinkChange {
        link: link.clone(),
        stored_target,
        new_target: change.new_target.clone(),
        held_as,
        root: root.to_path_buf(),
        expected_target: change.expected_target,
    })
}

const REPLACED_SINCE_CHECK: &str = "the file the check found is not the same file any more (replaced or moved since); \
     the link was left as it is";

/// Whether a planned change still describes the filesystem: the link says
/// what it said when planned, and the new target is the same file object.
fn still_as_planned(change: &PlannedLinkChange) -> Result<(), String> {
    match std::fs::read_link(&change.link) {
        Ok(now) if now == change.stored_target => {}
        Ok(now) => {
            return Err(format!(
                "the link was changed since the check (it now leads to {}); it was left as it is",
                now.display()
            ));
        }
        Err(_) => return Err("the link is no longer there as a link; nothing was changed".into()),
    }
    if let (Some(target), Some(expected)) = (&change.new_target, change.expected_target) {
        let same = std::fs::symlink_metadata(target)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == expected);
        if !same {
            return Err(REPLACED_SINCE_CHECK.into());
        }
    }
    Ok(())
}

/// Validates the requested changes under `source_root` (read-only).
pub fn plan_link_changes(source_root: &Path, changes: &[LinkChange]) -> LinkRepairPlan {
    plan_link_changes_in(&[source_root.to_path_buf()], changes)
}

/// [`plan_link_changes`] for links in any of several library folders: each
/// link is checked against the innermost folder that holds it, and a link
/// outside all of them is refused.
pub fn plan_link_changes_in(source_roots: &[PathBuf], changes: &[LinkChange]) -> LinkRepairPlan {
    let id = short_id();
    let mut planned = Vec::new();
    let mut refused = Vec::new();
    let mut seen = HashSet::new();
    for change in changes {
        if !seen.insert(change.link.clone()) {
            refused.push((change.link.clone(), "requested twice".into()));
            continue;
        }
        let Some(source_root) = source_roots
            .iter()
            .filter(|root| change.link.starts_with(root))
            .max_by_key(|root| root.components().count())
        else {
            refused.push((
                change.link.clone(),
                "the link is outside the library folders".into(),
            ));
            continue;
        };
        match validate(source_root, change, &id) {
            Ok(change) => planned.push(change),
            Err(why) => refused.push((change.link.clone(), why)),
        }
    }
    // Links of one folder together, so a part never mixes folders.
    planned.sort_by(|a, b| a.root.cmp(&b.root));
    LinkRepairPlan {
        source_root: source_roots.first().cloned().unwrap_or_default(),
        changes: planned,
        refused,
    }
}

fn short_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{:x}{:05x}", now.as_secs(), now.subsec_micros())
}

fn now_unix() -> u64 {
    crate::dat::sources::now_unix()
}

fn entry(
    source: PathBuf,
    destination: PathBuf,
    operation: TransactionOperation,
) -> Result<TransactionEntry, String> {
    let identity =
        capture_identity(&source).map_err(|error| format!("{}: {error}", source.display()))?;
    let basename = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    Ok(TransactionEntry {
        original_basename: basename(&source),
        proposed_basename: basename(&destination),
        source_path: source,
        destination_path: destination,
        identity,
        operation,
        preflight_passed: false,
        preflight_failures: Vec::new(),
        state: EntryState::Planned,
        failure_reason: None,
        applied_at_unix: None,
        rolled_back_at_unix: None,
        unknown: Default::default(),
    })
}

fn transaction(root: &Path, entries: Vec<TransactionEntry>) -> RenameTransaction {
    RenameTransaction {
        transaction_id: crate::dat::rename_apply::journal::new_transaction_id(now_unix()),
        plan_generation: 1,
        classifier_version: Some(CLASSIFIER_VERSION.to_string()),
        created_at_unix: now_unix(),
        source_scan_root: root.to_string_lossy().into_owned(),
        state: TransactionState::Planned,
        entries,
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    }
}

fn run(
    transaction: &mut RenameTransaction,
    trusted: TrustedRoots,
    journal_dir: &Path,
    cancel: &AtomicBool,
    allow_symlink_source: bool,
) -> Result<usize, String> {
    write_journal(journal_dir, transaction).map_err(|error| error.to_string())?;
    let approved = transaction
        .entries
        .iter()
        .map(|entry| entry.source_path.to_string_lossy().into_owned())
        .collect();
    let outcome = apply_transaction(&mut ApplyExecution {
        transaction,
        approved_paths: approved,
        current_generation: 1,
        trusted,
        journal_dir: journal_dir.to_path_buf(),
        hard_conflict_mode: HardConflictMode::AbortAll,
        cancel,
        directory_policy: DirectoryPolicy::SameDirectory,
        allow_symlink_source,
    })
    .map_err(|error| format!("{error:?}"))?;
    *transaction = outcome.transaction;
    Ok(outcome.summary.applied)
}

fn roll_back(transaction: &mut RenameTransaction, journal_dir: &Path) -> Result<(), String> {
    let outcome = rollback_transaction(transaction, journal_dir, &AtomicBool::new(false))?;
    match outcome.result {
        RollbackResult::FullyRolledBack => {
            // Undo of a created link renames it to a hidden tombstone rather
            // than unlinking by name; retire those through the existing,
            // proof-checked route. One that cannot be proved stays hidden
            // (the scanner skips it) and does not undo the rollback.
            crate::dat::rom_organisation::tombstones::retire_link_tombstones(transaction);
            Ok(())
        }
        other => Err(format!("rollback incomplete: {other:?}")),
    }
}

fn receipt_path(journal_dir: &Path, hold: &str) -> PathBuf {
    journal_dir.join(format!("link-repair-{hold}.json"))
}

/// Applies a plan. Returns the receipt (also written beside the journals).
pub fn apply_link_changes(
    plan: &LinkRepairPlan,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<LinkRepairReceipt, String> {
    if plan.changes.is_empty() {
        return Err("nothing to change".into());
    }
    apply_in_parts(plan, journal_dir, cancel, LINKS_PER_PART)
}

fn apply_in_parts(
    plan: &LinkRepairPlan,
    journal_dir: &Path,
    cancel: &AtomicBool,
    links_per_part: usize,
) -> Result<LinkRepairReceipt, String> {
    apply_parts(
        plan,
        journal_dir,
        cancel,
        links_per_part,
        PartFailure::PutEverythingBack,
        &mut |_, _| {},
    )
    .map(|outcome| outcome.receipt.expect("whole plan applied"))
}

/// What a stopped or failed part does to the parts before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PartFailure {
    /// The plan is applied whole or not at all.
    PutEverythingBack,
    /// Finished parts stay (and stay undoable from the receipt); the rest
    /// of the plan is not attempted.
    KeepFinishedParts,
}

/// What [`repair_links`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LinkRepairOutcome {
    /// Names every record written; `None` when nothing was changed.
    pub receipt: Option<LinkRepairReceipt>,
    pub repaired: Vec<PathBuf>,
    /// Links of the part that failed (put back as they were), with why.
    pub failed: Vec<(PathBuf, String)>,
    /// Links not attempted because the repair was stopped or a part failed.
    pub not_attempted: Vec<PathBuf>,
    /// Stopped by the user.
    pub stopped: bool,
    /// Links left as they are because they, or their found file, changed
    /// since the plan, with why.
    pub changed: Vec<(PathBuf, String)>,
}

/// Applies a plan for the library repair page: in parts, telling `progress`
/// (links done, links in the plan) as each part finishes. Stopping (through
/// `cancel`) or a failing part keeps the finished parts, which one Undo of
/// the receipt puts back; the failed part's own links are back as they were.
pub fn repair_links(
    plan: &LinkRepairPlan,
    journal_dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<LinkRepairOutcome, String> {
    if plan.changes.is_empty() {
        return Err("nothing to change".into());
    }
    apply_parts(
        plan,
        journal_dir,
        cancel,
        LINKS_PER_PART,
        PartFailure::KeepFinishedParts,
        progress,
    )
}

fn apply_parts(
    plan: &LinkRepairPlan,
    journal_dir: &Path,
    cancel: &AtomicBool,
    links_per_part: usize,
    on_failure: PartFailure,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<LinkRepairOutcome, String> {
    let total = plan.changes.len();
    let parts: Vec<&[PlannedLinkChange]> = plan
        .changes
        .chunk_by(|a, b| a.root == b.root)
        .flat_map(|folder| folder.chunks(links_per_part))
        .collect();
    let mut outcome = LinkRepairOutcome::default();
    let mut receipt: Option<LinkRepairReceipt> = None;
    progress(0, total);
    for (number, part) in parts.iter().enumerate() {
        // Each link is checked again just before its part: a link changed
        // since the plan is left alone (with why) and the rest go ahead;
        // in whole-or-nothing mode it stops the repair.
        let mut verified = Vec::with_capacity(part.len());
        let mut changed_now = None;
        for change in *part {
            match still_as_planned(change) {
                Ok(()) => verified.push(change.clone()),
                Err(why) => {
                    changed_now.get_or_insert_with(|| why.clone());
                    outcome.changed.push((change.link.clone(), why));
                }
            }
        }
        let part: &[PlannedLinkChange] = &verified;
        if part.is_empty() {
            progress(outcome.repaired.len(), total);
            continue;
        }
        let mut begun = false;
        // Called before each of the part's two records is first written: the
        // receipt names the record before anything can have changed.
        let mut started = |hold: &str, create: Option<&str>| -> Result<(), String> {
            let part_of = || LinkRepairPart {
                hold_transaction: hold.to_string(),
                create_transaction: create.map(str::to_string),
            };
            match (&mut receipt, begun) {
                (None, _) => {
                    receipt = Some(LinkRepairReceipt {
                        hold_transaction: hold.to_string(),
                        create_transaction: create.map(str::to_string),
                        changed: 0,
                        more: Vec::new(),
                        unfinished: true,
                        stopped: false,
                        started_unix: now_unix(),
                    });
                }
                (Some(receipt), false) => {
                    receipt.more.push(part_of());
                    receipt.unfinished = true;
                }
                (Some(receipt), true) => match receipt.more.last_mut() {
                    Some(last) => *last = part_of(),
                    None => receipt.create_transaction = create.map(str::to_string),
                },
            }
            begun = true;
            write_receipt(journal_dir, receipt.as_ref().expect("set above"))
        };
        let applied = if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            Err("stopped".to_string())
        } else if let (Some(why), PartFailure::PutEverythingBack) = (&changed_now, on_failure) {
            Err(why.clone())
        } else {
            apply_part(&part[0].root, part, journal_dir, cancel, &mut started)
        };
        if let (Err(why), PartFailure::KeepFinishedParts) = (&applied, on_failure) {
            // This part's own links are back as they were (or its records
            // say what is left, and Undo finishes them).
            let stopped = cancel.load(std::sync::atomic::Ordering::SeqCst);
            if let Some(receipt) = &mut receipt {
                if !begun {
                    receipt.unfinished = false;
                }
                receipt.stopped = stopped;
                write_receipt(journal_dir, receipt)?;
            }
            for change in part {
                if stopped {
                    outcome.not_attempted.push(change.link.clone());
                } else {
                    outcome.failed.push((change.link.clone(), why.clone()));
                }
            }
            outcome.not_attempted.extend(
                parts[number + 1..]
                    .iter()
                    .flat_map(|rest| rest.iter().map(|change| change.link.clone())),
            );
            outcome.stopped = stopped;
            outcome.receipt = receipt.filter(|receipt| receipt.changed > 0 || receipt.unfinished);
            return Ok(outcome);
        }
        match (applied, &mut receipt) {
            (Ok(()), Some(receipt)) => {
                receipt.changed += part.len();
                receipt.unfinished = false;
                write_receipt(journal_dir, receipt)?;
                outcome
                    .repaired
                    .extend(part.iter().map(|change| change.link.clone()));
                progress(outcome.repaired.len(), total);
            }
            (Ok(()), None) => return Err("a part was applied without its receipt".into()),
            (Err(why), None) => return Err(why),
            // Put back whatever the failed part still holds and every earlier
            // part, so a plan is applied whole or not at all. The receipt
            // stays if that fails, so Undo can be tried again.
            (Err(why), Some(receipt)) => {
                if !begun {
                    // Nothing of this part exists: only earlier parts do.
                    receipt.unfinished = false;
                }
                undo_link_changes(receipt, journal_dir)
                    .map_err(|undo| format!("{why}; putting the links back failed: {undo}"))?;
                let _ = std::fs::remove_file(receipt_path(journal_dir, &receipt.hold_transaction));
                return Err(format!("{why}; every link was put back"));
            }
        }
    }
    match (receipt, on_failure) {
        (Some(receipt), _) => outcome.receipt = Some(receipt),
        // Every link changed since the plan: nothing was touched, and each
        // is listed with why.
        (None, PartFailure::KeepFinishedParts) if !outcome.changed.is_empty() => {}
        (None, _) => return Err("nothing to change".into()),
    }
    Ok(outcome)
}

/// Writes (or replaces) the receipt: staged beside it, then renamed over.
fn write_receipt(journal_dir: &Path, receipt: &LinkRepairReceipt) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = receipt_path(journal_dir, &receipt.hold_transaction);
    let staged = path.with_extension("json.new");
    let text = serde_json::to_vec_pretty(receipt).map_err(|error| error.to_string())?;
    let said = |error: std::io::Error| format!("{}: {error}", path.display());
    let _ = std::fs::remove_file(&staged);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)
        .map_err(said)?;
    file.write_all(&text)
        .and_then(|()| file.sync_all())
        .map_err(said)?;
    std::fs::rename(&staged, &path).map_err(said)
}

/// Applies one part of a plan: its two Undo records' names. On an error the
/// part's own links are back as they were.
fn apply_part(
    root: &PathBuf,
    changes: &[PlannedLinkChange],
    journal_dir: &Path,
    cancel: &AtomicBool,
    started: &mut PartStarted<'_>,
) -> Result<(), String> {
    // Step 1: hold every link (rename in its own folder).
    let hold_entries = changes
        .iter()
        .map(|change| {
            entry(
                change.link.clone(),
                change.held_as.clone(),
                TransactionOperation::RenameMove,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    if hold_entries.iter().any(|e| {
        !matches!(
            e.identity.kind,
            ObjectKind::Symlink | ObjectKind::BrokenSymlink
        )
    }) {
        return Err("a link changed into something else since the plan; nothing changed".into());
    }
    let mut hold = transaction(root, hold_entries);
    started(&hold.transaction_id, None)?;
    let applied = run(
        &mut hold,
        TrustedRoots::from_paths([root]),
        journal_dir,
        cancel,
        true,
    )?;
    if applied != changes.len() {
        roll_back(&mut hold, journal_dir)?;
        return Err(format!(
            "only {applied} of {} links could be set aside; all were put back",
            changes.len()
        ));
    }
    // A link re-pointed in the moment between the check before this part
    // and setting it aside: the whole part is put back as it was.
    if changes.iter().any(|change| {
        std::fs::read_link(&change.held_as).ok().as_ref() != Some(&change.stored_target)
    }) {
        roll_back(&mut hold, journal_dir)?;
        return Err("a link was changed as the repair reached it; this part was put back".into());
    }
    // Step 2: put the new links at the original paths. Each is first made
    // under a hidden name of this plan's and then moved into place by an
    // ordinary rename: a rename is proved by the link's own identity, so a
    // run that is killed between the two can always be undone. (A link
    // created directly at the original path could not be proved to be ours
    // if the run stopped before its record was written.)
    let retargets: Vec<&PlannedLinkChange> = changes
        .iter()
        .filter(|change| change.new_target.is_some())
        .collect();
    if !retargets.is_empty() {
        let placed = (|| -> Result<(), String> {
            let mut entries = Vec::with_capacity(retargets.len());
            for change in &retargets {
                let target = change.new_target.as_ref().expect("filtered");
                let identity = capture_identity(target).ok();
                let regular = identity
                    .as_ref()
                    .is_some_and(|identity| identity.kind == ObjectKind::RegularFile);
                if !regular {
                    return Err("a new target is no longer a regular file".into());
                }
                if let (Some(identity), Some(expected)) = (&identity, change.expected_target)
                    && (identity.dev, identity.ino) != expected
                {
                    return Err(REPLACED_SINCE_CHECK.into());
                }
                let staged = staged_new_link(&change.link, &change.held_as)
                    .ok_or("the held name is not valid")?;
                std::os::unix::fs::symlink(target, &staged)
                    .map_err(|error| format!("{}: {error}", staged.display()))?;
                entries.push(entry(
                    staged,
                    change.link.clone(),
                    TransactionOperation::RenameMove,
                )?);
            }
            #[cfg(test)]
            tests::new_links_staged();
            let mut create = transaction(root, entries);
            started(&hold.transaction_id, Some(&create.transaction_id))?;
            let applied = run(
                &mut create,
                TrustedRoots::from_paths([root]),
                journal_dir,
                cancel,
                true,
            )?;
            if applied != retargets.len() {
                roll_back(&mut create, journal_dir)?;
                return Err(format!(
                    "only {applied} of {} new links could be created",
                    retargets.len()
                ));
            }
            Ok(())
        })();
        if let Err(why) = placed {
            // Put the original links back before reporting.
            remove_staged_new_links(&hold);
            roll_back(&mut hold, journal_dir)
                .map_err(|undo| format!("{why}; putting the links back failed: {undo}"))?;
            return Err(format!("{why}; the original links were put back"));
        }
    }
    Ok(())
}

/// The hidden name a new link has before it is moved into place: the held
/// name with `+` after this plan's id where the held name has `.`, so the
/// two never collide and the scanner skips both. A held name from an earlier
/// version (no [`HELD_LINK_SUFFIX`]) gives the staged name that version used,
/// so an interrupted repair of that version is still cleaned up.
fn staged_new_link(link: &Path, held_as: &Path) -> Option<PathBuf> {
    let name = link.file_name()?.to_str()?;
    let held = held_as
        .file_name()?
        .to_str()?
        .strip_prefix(HELD_LINK_PREFIX)?;
    // The id never holds a dot, which keeps the two forms apart even for a
    // link whose own name ends in the suffix.
    let id_before = |ending: &str| {
        held.strip_suffix(ending)
            .filter(|id| !id.is_empty() && !id.contains('.'))
    };
    let (id, suffix) = match id_before(&format!(".{name}{HELD_LINK_SUFFIX}")) {
        Some(id) => (id, HELD_LINK_SUFFIX),
        None => (id_before(&format!(".{name}"))?, ""),
    };
    Some(link.with_file_name(format!("{HELD_LINK_PREFIX}{id}+{name}{suffix}")))
}

/// Removes the new links of a part that are not in place (never moved, or
/// moved back by Undo). Only a link under this plan's own hidden name is
/// removed; the name carries the plan's id, which nothing else uses.
fn remove_staged_new_links(hold: &RenameTransaction) {
    for entry in &hold.entries {
        let Some(staged) = staged_new_link(&entry.source_path, &entry.destination_path) else {
            continue;
        };
        if std::fs::symlink_metadata(&staged).is_ok_and(|found| found.file_type().is_symlink()) {
            let _ = std::fs::remove_file(&staged);
        }
    }
}

#[cfg(test)]
fn load(journal_dir: &Path, id: &str) -> Result<RenameTransaction, String> {
    let path = journal_path(journal_dir, id).ok_or("the journal name is not valid")?;
    read_journal(&path).map_err(|error| error.to_string())
}

/// Undoes an applied plan, a stopped one included: moves the new links out
/// (only while each is still the very link that was put there) and removes
/// them, then puts the held links back.
pub fn undo_link_changes(receipt: &LinkRepairReceipt, journal_dir: &Path) -> Result<(), String> {
    undo_link_changes_with(receipt, journal_dir, &mut |_, _| {})
}

/// [`undo_link_changes`], telling `progress` (parts undone, parts) as each
/// part is put back.
pub fn undo_link_changes_with(
    receipt: &LinkRepairReceipt,
    journal_dir: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<(), String> {
    // The parts in reverse order of applying, the first part last.
    let parts = receipt.parts();
    let last = parts.len() - 1;
    let total = parts.len();
    progress(0, total);
    for (undone, (number, (hold, create))) in parts.into_iter().enumerate().rev().enumerate() {
        if undone > 0 {
            progress(undone, total);
        }
        // Only the part that was being applied when the receipt was written
        // may have a record that was never written or never started.
        let unfinished = receipt.unfinished && number == last;
        for id in [create.as_ref(), Some(hold)].into_iter().flatten() {
            let Some(mut transaction) = load_for_undo(journal_dir, id, unfinished)? else {
                continue;
            };
            if id == hold {
                // The new links are back under their hidden names by now.
                remove_staged_new_links(&transaction);
            }
            roll_back(&mut transaction, journal_dir)?;
        }
    }
    // A receipt whose replacement was being staged when the run stopped.
    let staged = receipt_path(journal_dir, &receipt.hold_transaction).with_extension("json.new");
    let _ = std::fs::remove_file(staged);
    progress(total, total);
    Ok(())
}

/// The suffix a receipt is renamed to once its repair has been undone.
const UNDONE_SUFFIX: &str = ".undone.json";
/// The suffix a receipt is renamed to once its repair has been finalised: its
/// retained links are removed and Undo is gone for good.
pub const FINALISED_SUFFIX: &str = ".finalised.json";
/// A finalise that was interrupted, or left some retained link it could not
/// prove: Undo is already gone, and the cleanup can be finished again.
pub const FINALISING_SUFFIX: &str = ".finalising.json";
const FINALISED_REFUSAL: &str = "this link repair was finalised: its original links were removed, so it can no longer be undone";

/// One Undo or Finalise at a time in this EmuWiz.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Whether the receipt at `path` has been renamed to its finalised name.
fn finalised_sibling(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".json"))
        .is_some_and(|name| {
            [FINALISED_SUFFIX, FINALISING_SUFFIX]
                .iter()
                .any(|suffix| path.with_file_name(format!("{name}{suffix}")).exists())
        })
}

fn is_finalised_file(name: &str) -> bool {
    name.ends_with(FINALISED_SUFFIX) || name.ends_with(FINALISING_SUFFIX)
}

/// What finalising did: how many retained links it removed, and those it left
/// where they are because they could not be proved to be the recorded link
/// (with why). When any are left, the repair stays in the finalising state and
/// the owner can finish the cleanup again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinaliseOutcome {
    pub removed: usize,
    pub kept: Vec<(PathBuf, String)>,
}

/// Whether the repair whose receipt was at `path` has been finalised (and
/// the receipt renamed), for a screen that finds the receipt gone.
pub fn link_repair_was_finalised(path: &Path) -> bool {
    finalised_sibling(path)
}

/// Finalises the repair whose receipt is at `path`: the owner no longer needs
/// Undo, so the original links kept beside the repaired ones for it are
/// removed. This is the point of no return, so it is done in this order:
/// the receipt is renamed to `….finalising.json` first (Undo is gone from
/// then on, atomically); then each retained link is removed; and only when
/// every one is gone is the receipt renamed to `….finalised.json`.
///
/// No link is ever unlinked by name on the strength of a check made earlier:
/// each is proved against the identity the repair's own journal recorded for
/// it (the same link object, same target text), moved (no-replace) into a
/// private quarantine folder, proved again there, and only then removed. What
/// does not prove (replaced by another link or a file since) is left exactly
/// where it is, reported, and the repair stays in the finalising state. Running
/// it again on the `….finalising.json` (or `….finalised.json`) receipt
/// finishes the cleanup; it never brings Undo back. Nothing but retained links
/// is ever removed, no game file is touched, and nothing is finalised unless
/// this is called, so Undo stays available until the owner asks.
pub fn finalise_link_repair(path: &Path) -> Result<FinaliseOutcome, String> {
    let _held = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the receipt name is not valid")?;
    if file.ends_with(UNDONE_SUFFIX) {
        return Err("this link repair was undone: there is nothing to finalise".into());
    }
    let already = is_finalised_file(file);
    if !already && std::fs::symlink_metadata(path).is_err() {
        return Err(if finalised_sibling(path) {
            "this link repair has already been finalised".into()
        } else {
            "this link repair was undone: there is nothing to finalise".into()
        });
    }
    let receipt = read_link_repair_receipt(path)?;
    if receipt.unfinished {
        return Err(
            "this repair was interrupted: Undo it (or let recovery finish it) first; it cannot \
             be finalised"
                .into(),
        );
    }
    let journal_dir = path.parent().ok_or("the receipt has no folder")?;
    let stem = file
        .strip_suffix(FINALISED_SUFFIX)
        .or_else(|| file.strip_suffix(FINALISING_SUFFIX))
        .or_else(|| file.strip_suffix(".json"))
        .ok_or("the receipt name is not valid")?;
    let finalising = journal_dir.join(format!("{stem}{FINALISING_SUFFIX}"));
    let finalised = journal_dir.join(format!("{stem}{FINALISED_SUFFIX}"));
    let mut current = path.to_path_buf();
    if !already {
        std::fs::rename(path, &finalising)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        current = finalising.clone();
    }
    let mut outcome = FinaliseOutcome::default();
    for (hold, _) in receipt.parts() {
        let Some(journal) = journal_path(journal_dir, hold) else {
            continue;
        };
        // A part with no record has nothing retained.
        let Ok(transaction) = read_journal(&journal) else {
            continue;
        };
        for entry in &transaction.entries {
            let retained = &entry.destination_path;
            if entry.state != EntryState::Applied
                || !retained
                    .file_name()
                    .is_some_and(|name| is_held_link_name(&name.to_string_lossy()))
            {
                continue;
            }
            let folder = retained.parent().unwrap_or(retained);
            match crate::dat::rom_organisation::tombstones::retire_proved_link(
                retained,
                folder,
                &entry.identity,
                None,
            ) {
                Ok(true) => outcome.removed += 1,
                Ok(false) => {}
                Err(why) => outcome.kept.push((retained.clone(), why)),
            }
        }
    }
    if outcome.kept.is_empty() && current != finalised {
        std::fs::rename(&current, &finalised)
            .map_err(|error| format!("{}: {error}", current.display()))?;
    }
    Ok(outcome)
}

/// Undoes the repair whose receipt is at `path`, then renames the receipt
/// to `….undone.json` so it is no longer offered for Undo. Undoing again is
/// harmless, so a failure leaves the receipt where it is.
pub fn undo_link_repair(
    path: &Path,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<LinkRepairReceipt, String> {
    // One Undo or Finalise at a time in this EmuWiz, from whichever screen it
    // is asked: the second one finds the receipt already marked.
    let _held = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = path.file_name().and_then(|name| name.to_str());
    if file.is_some_and(is_finalised_file) || finalised_sibling(path) {
        return Err(FINALISED_REFUSAL.into());
    }
    let is_undone = file.is_some_and(|name| name.ends_with(UNDONE_SUFFIX));
    if is_undone || std::fs::symlink_metadata(path).is_err() {
        return Err("this link repair has already been undone".into());
    }
    let receipt = read_link_repair_receipt(path)?;
    let journal_dir = path.parent().ok_or("the receipt has no folder")?;
    undo_link_changes_with(&receipt, journal_dir, progress)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".json"))
        .ok_or("the receipt name is not valid")?;
    std::fs::rename(path, journal_dir.join(format!("{name}{UNDONE_SUFFIX}")))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(receipt)
}

/// The newest repair in `journal_dir` that has not been undone: its
/// receipt's path and the receipt.
pub fn latest_link_repair(journal_dir: &Path) -> Option<(PathBuf, LinkRepairReceipt)> {
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(journal_dir).ok()?.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("link-repair-")
            || !name.ends_with(".json")
            || name.ends_with(UNDONE_SUFFIX)
            || is_finalised_file(name)
        {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) else {
            continue;
        };
        if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
            newest = Some((modified, entry.path()));
        }
    }
    let (_, path) = newest?;
    let receipt = read_link_repair_receipt(&path).ok()?;
    // A receipt that changed nothing and left nothing unfinished has
    // nothing to undo.
    (receipt.changed > 0 || receipt.unfinished).then_some((path, receipt))
}

/// One link repair as History lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRepairRecord {
    /// The receipt (renamed `….undone.json` once undone).
    pub path: PathBuf,
    pub receipt: LinkRepairReceipt,
    /// When it started: the receipt's own time, or for an older receipt the
    /// time its file was last written.
    pub started_unix: u64,
    pub undone: bool,
    /// Finalised: Undo is gone for good (the retained links are removed, or
    /// being removed: see `cleanup_pending`).
    pub finalised: bool,
    /// Finalising began but some retained link is still there (interrupted, or
    /// one could not be proved and was left): the cleanup can be finished.
    pub cleanup_pending: bool,
}

impl LinkRepairRecord {
    /// Whether Undo is still offered.
    pub fn can_undo(&self) -> bool {
        !self.undone && !self.finalised && (self.receipt.changed > 0 || self.receipt.unfinished)
    }

    /// Whether the owner may finalise it: a finished or stopped repair that
    /// changed links and still has Undo. An interrupted one is undone or
    /// recovered first.
    pub fn can_finalise(&self) -> bool {
        self.can_undo() && !self.receipt.unfinished
    }
}

/// Every link repair in `journal_dir`, newest first.
pub fn link_repair_records(journal_dir: &Path) -> Vec<LinkRepairRecord> {
    let Ok(entries) = std::fs::read_dir(journal_dir) else {
        return Vec::new();
    };
    let mut records: Vec<LinkRepairRecord> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if !name.starts_with("link-repair-") || !name.ends_with(".json") {
                return None;
            }
            let path = entry.path();
            let receipt = read_link_repair_receipt(&path).ok()?;
            let written = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_secs());
            Some(LinkRepairRecord {
                started_unix: if receipt.started_unix > 0 {
                    receipt.started_unix
                } else {
                    written
                },
                undone: name.ends_with(UNDONE_SUFFIX),
                finalised: is_finalised_file(&name),
                cleanup_pending: name.ends_with(FINALISING_SUFFIX),
                path,
                receipt,
            })
        })
        .collect();
    records.sort_by_key(|record| std::cmp::Reverse(record.started_unix));
    records
}

/// Every link `record`'s repair set aside, from its own journals.
pub(super) fn links_of_repair(record: &LinkRepairRecord) -> Vec<PathBuf> {
    let Some(journal_dir) = record.path.parent() else {
        return Vec::new();
    };
    record
        .receipt
        .parts()
        .into_iter()
        .filter_map(|(hold, _)| read_journal(&journal_path(journal_dir, hold)?).ok())
        .flat_map(|transaction| transaction.entries)
        .map(|entry| entry.source_path)
        .collect()
}

/// Where the library repair page keeps link-repair records and receipts.
pub fn default_link_repair_dir() -> Result<PathBuf, String> {
    crate::app_dirs::data_dir()
        .map(|data| data.join("link-repair"))
        .map_err(|error| error.to_string())
}

/// The record to undo; `None` for a record of an unfinished part that was
/// never written, or was written and never started (nothing to put back).
fn load_for_undo(
    journal_dir: &Path,
    id: &str,
    unfinished: bool,
) -> Result<Option<RenameTransaction>, String> {
    let path = journal_path(journal_dir, id).ok_or("the journal name is not valid")?;
    if unfinished
        && matches!(std::fs::symlink_metadata(&path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return Ok(None);
    }
    let transaction = read_journal(&path).map_err(|error| error.to_string())?;
    let untouched = transaction.state == TransactionState::Planned
        && transaction
            .entries
            .iter()
            .all(|entry| entry.state == EntryState::Planned);
    if unfinished && untouched {
        // Written and never started: nothing changed. The record is removed
        // through the engine so no unfinished record is left behind.
        crate::dat::rename_apply::journal::remove_journal(journal_dir, id)
            .map_err(|error| error.to_string())?;
        return Ok(None);
    }
    Ok(Some(transaction))
}

/// Reads a receipt written by [`apply_link_changes`].
pub fn read_link_repair_receipt(path: &Path) -> Result<LinkRepairReceipt, String> {
    let text = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_slice(&text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fx {
        _dir: tempfile::TempDir,
        root: PathBuf,
        games: PathBuf,
        moved: PathBuf,
        journals: PathBuf,
    }

    /// A scratch copy of the Atari situation: links in a game folder point at
    /// a folder that has since moved; the files exist at the new place.
    fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("usbdrive/games/atari-st");
        let old = root.join("downloads/jdownloader2/output/Atari ST");
        let moved = root.join("downloads/Atari ST");
        let journals = root.join("journals");
        for folder in [&games, &moved, &journals] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for name in ["Alpha.st", "Beta.st"] {
            std::fs::write(moved.join(name), format!("disk {name}")).unwrap();
            symlink(old.join(name), games.join(name)).unwrap();
        }
        std::fs::write(games.join("Real.st"), b"real file").unwrap();
        Fx {
            _dir: dir,
            root,
            games,
            moved,
            journals,
        }
    }

    fn listing(folder: &Path) -> Vec<(String, Option<PathBuf>)> {
        let mut names: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read_link(&path).ok(),
                )
            })
            .collect();
        names.sort();
        names
    }

    fn retargets(fx: &Fx) -> Vec<LinkChange> {
        ["Alpha.st", "Beta.st"]
            .iter()
            .map(|name| LinkChange {
                link: fx.games.join(name),
                new_target: Some(fx.moved.join(name)),
                ..Default::default()
            })
            .collect()
    }

    /// `count` more broken links in `folder` whose files sit in `fx.moved`.
    fn more_links(fx: &Fx, folder: &Path, prefix: &str, count: usize) -> Vec<LinkChange> {
        std::fs::create_dir_all(folder).unwrap();
        let old = fx.root.join("downloads/jdownloader2/output/Atari ST");
        (0..count)
            .map(|number| {
                let name = format!("{prefix}{number}.st");
                std::fs::write(fx.moved.join(&name), format!("disk {name}")).unwrap();
                symlink(old.join(&name), folder.join(&name)).unwrap();
                LinkChange {
                    link: folder.join(&name),
                    new_target: Some(fx.moved.join(&name)),
                    ..Default::default()
                }
            })
            .collect()
    }

    #[test]
    fn a_repair_stopped_part_way_keeps_its_finished_parts_and_one_undo_restores_all() {
        let fx = fixture();
        let changes = more_links(&fx, &fx.games, "S", 5);
        let before = listing(&fx.games);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let outcome = apply_parts(
            &plan,
            &fx.journals,
            &cancel,
            2,
            PartFailure::KeepFinishedParts,
            &mut |done, total| {
                seen.push((done, total));
                if done >= 2 {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
        )
        .unwrap();
        assert_eq!(seen, [(0, 5), (2, 5)]);
        assert!(outcome.stopped);
        assert_eq!(outcome.repaired.len(), 2);
        assert_eq!(outcome.not_attempted.len(), 3);
        assert!(outcome.failed.is_empty());
        let receipt = outcome.receipt.expect("two links changed");
        assert_eq!(receipt.changed, 2);
        assert!(!receipt.unfinished);
        for link in &outcome.repaired {
            assert!(std::fs::read_link(link).unwrap().starts_with(&fx.moved));
        }
        for link in &outcome.not_attempted {
            assert!(!std::fs::read_link(link).unwrap().starts_with(&fx.moved));
        }

        let (path, latest) = latest_link_repair(&fx.journals).expect("offered for Undo");
        assert_eq!(latest, receipt);
        let mut undone = Vec::new();
        undo_link_repair(&path, &mut |done, total| undone.push((done, total))).unwrap();
        assert_eq!(undone.first(), Some(&(0, 1)));
        assert_eq!(undone.last(), Some(&(1, 1)));
        assert_eq!(listing(&fx.games), before);
        assert!(latest_link_repair(&fx.journals).is_none(), "undone once");
    }

    #[test]
    fn history_lists_each_repair_once_and_a_second_undo_is_refused() {
        let fx = fixture();
        let changes = more_links(&fx, &fx.games, "H", 3);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        let cancel = AtomicBool::new(false);
        let outcome = apply_parts(
            &plan,
            &fx.journals,
            &cancel,
            1,
            PartFailure::KeepFinishedParts,
            &mut |done, _| {
                if done >= 1 {
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            },
        )
        .unwrap();
        assert!(outcome.stopped);
        let records = link_repair_records(&fx.journals);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert!(record.receipt.stopped, "recorded as stopped");
        assert_eq!(record.receipt.changed, 1);
        assert!(record.started_unix > 0);
        assert!(record.can_undo());

        undo_link_repair(&record.path, &mut |_, _| {}).unwrap();
        let records = link_repair_records(&fx.journals);
        assert_eq!(records.len(), 1, "still listed, now undone");
        assert!(records[0].undone && !records[0].can_undo());
        let again = undo_link_repair(&record.path, &mut |_, _| {}).unwrap_err();
        assert_eq!(again, "this link repair has already been undone");
        let again = undo_link_repair(&records[0].path, &mut |_, _| {}).unwrap_err();
        assert_eq!(again, "this link repair has already been undone");
    }

    fn retained_links(folder: &Path) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(folder)
            .unwrap()
            .flatten()
            .filter(|entry| is_held_link_name(&entry.file_name().to_string_lossy()))
            .map(|entry| entry.path())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn finalising_removes_only_the_retained_links_ends_undo_and_can_be_repeated() {
        let fx = fixture();
        let repair = |prefix: &str| {
            let changes = more_links(&fx, &fx.games, prefix, 3);
            let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
            let outcome =
                repair_links(&plan, &fx.journals, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            assert_eq!(outcome.repaired.len(), 3);
            (outcome.repaired, outcome.receipt.unwrap())
        };
        let (repaired, _) = repair("F");
        assert_eq!(retained_links(&fx.games).len(), 3, "kept for Undo");
        let record = link_repair_records(&fx.journals).pop().unwrap();
        // Looking at it, listing it, even offering it, deletes nothing.
        assert!(record.can_undo() && record.can_finalise());
        assert_eq!(retained_links(&fx.games).len(), 3);

        let outcome = finalise_link_repair(&record.path).unwrap();
        assert_eq!((outcome.removed, outcome.kept.len()), (3, 0));
        assert!(retained_links(&fx.games).is_empty());
        for link in &repaired {
            assert!(std::fs::read_link(link).unwrap().starts_with(&fx.moved));
            assert!(link.exists(), "a repaired link and its game stay");
        }
        let records = link_repair_records(&fx.journals);
        assert_eq!(records.len(), 1, "still in History");
        assert!(records[0].finalised && !records[0].can_undo() && !records[0].can_finalise());
        assert!(latest_link_repair(&fx.journals).is_none());
        // Undo is gone for good, from either name; finalising again says so.
        assert_eq!(
            undo_link_repair(&record.path, &mut |_, _| {}).unwrap_err(),
            FINALISED_REFUSAL
        );
        assert_eq!(
            undo_link_repair(&records[0].path, &mut |_, _| {}).unwrap_err(),
            FINALISED_REFUSAL
        );
        assert_eq!(
            finalise_link_repair(&record.path).unwrap_err(),
            "this link repair has already been finalised"
        );
        assert!(link_repair_was_finalised(&record.path));

        // Something else has taken the place of two retained links (a regular
        // file, and a different link): neither is removed, both are reported,
        // the repair stays in the finalising state (Undo already gone), and a
        // retry finishes it once they are cleared.
        let (_, receipt) = repair("G");
        let record = link_repair_records(&fx.journals)
            .into_iter()
            .find(|record| !record.finalised)
            .unwrap();
        assert_eq!(receipt.changed, 3);
        let kept = retained_links(&fx.games);
        assert_eq!(kept.len(), 3);
        std::fs::remove_file(&kept[0]).unwrap();
        std::fs::write(&kept[0], "not a link").unwrap();
        let before = std::fs::read_link(&kept[1]).unwrap();
        std::fs::remove_file(&kept[1]).unwrap();
        symlink("/elsewhere/mine.st", &kept[1]).unwrap();
        let outcome = finalise_link_repair(&record.path).unwrap();
        assert_eq!(outcome.removed, 1);
        let mut left: Vec<_> = outcome.kept.iter().map(|(path, _)| path.clone()).collect();
        left.sort();
        assert_eq!(left, vec![kept[0].clone(), kept[1].clone()]);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), b"not a link");
        assert_eq!(
            std::fs::read_link(&kept[1]).unwrap(),
            Path::new("/elsewhere/mine.st"),
            "a different link is left exactly as it is"
        );
        assert_ne!(before, Path::new("/elsewhere/mine.st"));
        let pending = link_repair_records(&fx.journals)
            .into_iter()
            .find(|record| record.cleanup_pending)
            .expect("shown as finalising");
        assert!(pending.finalised && pending.cleanup_pending);
        assert!(!pending.can_undo() && !pending.can_finalise());
        assert_eq!(
            undo_link_repair(&pending.path, &mut |_, _| {}).unwrap_err(),
            FINALISED_REFUSAL,
            "an unfinished finalise never brings Undo back"
        );
        std::fs::remove_file(&kept[0]).unwrap();
        std::fs::remove_file(&kept[1]).unwrap();
        let outcome = finalise_link_repair(&pending.path).unwrap();
        assert_eq!((outcome.removed, outcome.kept.len()), (0, 0));
        let done = link_repair_records(&fx.journals)
            .into_iter()
            .filter(|record| record.finalised && !record.cleanup_pending)
            .count();
        assert_eq!(done, 2, "both repairs now finalised, nothing left to do");
        assert!(retained_links(&fx.games).is_empty());
    }

    #[test]
    fn an_undone_or_interrupted_repair_cannot_be_finalised() {
        let fx = fixture();
        let changes = more_links(&fx, &fx.games, "U", 2);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        repair_links(&plan, &fx.journals, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let record = link_repair_records(&fx.journals).pop().unwrap();
        undo_link_repair(&record.path, &mut |_, _| {}).unwrap();
        let undone = link_repair_records(&fx.journals).pop().unwrap();
        assert!(undone.undone && !undone.can_finalise());
        assert!(
            finalise_link_repair(&undone.path)
                .unwrap_err()
                .contains("nothing to finalise")
        );
        assert!(
            finalise_link_repair(&record.path)
                .unwrap_err()
                .contains("nothing to finalise")
        );
        assert!(retained_links(&fx.games).is_empty());
    }

    #[test]
    fn a_link_or_found_file_changed_between_plan_and_repair_is_left_alone() {
        // Review of 8c19d2ac, (1), the repair-time half: planned while the
        // check's view still held, changed before the part was applied.
        let fx = fixture();
        let identity = |path: &Path| {
            let metadata = std::fs::metadata(path).unwrap();
            Some((metadata.dev(), metadata.ino()))
        };
        let mut requested = retargets(&fx);
        requested.extend(more_links(&fx, &fx.games, "Unchanged", 1));
        let changes: Vec<LinkChange> = requested
            .into_iter()
            .map(|change| LinkChange {
                expected_stored: Some(std::fs::read_link(&change.link).unwrap()),
                expected_target: identity(change.new_target.as_ref().unwrap()),
                ..change
            })
            .collect();
        assert_eq!(changes.len(), 3);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        assert_eq!(plan.changes.len(), changes.len(), "{:?}", plan.refused);
        let repointed = &changes[0].link;
        std::fs::remove_file(repointed).unwrap();
        symlink("/elsewhere/mine.st", repointed).unwrap();
        let replaced = changes[1].new_target.clone().unwrap();
        let copy = replaced.with_extension("copy");
        std::fs::copy(&replaced, &copy).unwrap();
        std::fs::rename(&copy, &replaced).unwrap();

        let journals = fx.root.join("journals");
        std::fs::create_dir_all(&journals).unwrap();
        let outcome =
            repair_links(&plan, &journals, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let changed: Vec<&PathBuf> = outcome.changed.iter().map(|(link, _)| link).collect();
        assert_eq!(changed, vec![repointed, &changes[1].link]);
        assert!(outcome.changed[0].1.contains("changed since the check"));
        assert_eq!(outcome.changed[1].1, REPLACED_SINCE_CHECK);
        assert_eq!(outcome.repaired, vec![changes[2].link.clone()]);
        assert!(outcome.receipt.is_some());

        // Every link changed: nothing is touched, all are listed, no receipt.
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes[..2]);
        assert!(plan.changes.is_empty(), "already refused at planning");
        let only = PlannedLinkChange {
            link: repointed.clone(),
            stored_target: changes[0].expected_stored.clone().unwrap(),
            new_target: changes[0].new_target.clone(),
            held_as: repointed.with_file_name(".held-only"),
            root: fx.root.join("usbdrive/games"),
            expected_target: changes[0].expected_target,
        };
        let plan = LinkRepairPlan {
            source_root: only.root.clone(),
            changes: vec![only],
            refused: Vec::new(),
        };
        let none = repair_links(&plan, &journals, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert_eq!(none.changed.len(), 1);
        assert!(none.repaired.is_empty() && none.receipt.is_none());
        assert_eq!(
            std::fs::read_link(repointed).unwrap(),
            PathBuf::from("/elsewhere/mine.st")
        );

        // Planned now, the same changes are refused by the plan itself.
        let again = plan_link_changes(&fx.root.join("usbdrive/games"), &changes[..2]);
        assert!(again.changes.is_empty());
        assert!(again.refused[0].1.contains("changed since the check"));
        assert_eq!(again.refused[1].1, REPLACED_SINCE_CHECK);
    }

    #[test]
    fn a_receipt_that_changed_nothing_is_not_offered_for_undo() {
        let dir = tempfile::tempdir().unwrap();
        let receipt = LinkRepairReceipt {
            hold_transaction: "h".into(),
            create_transaction: None,
            changed: 0,
            more: Vec::new(),
            unfinished: false,
            stopped: true,
            started_unix: 1,
        };
        write_receipt(dir.path(), &receipt).unwrap();
        assert!(latest_link_repair(dir.path()).is_none());
        assert!(
            link_repair_records(dir.path())
                .iter()
                .all(|record| !record.can_undo())
        );
    }

    #[test]
    fn a_new_target_that_is_itself_a_link_is_refused_by_the_plan() {
        let fx = fixture();
        let hop = fx.root.join("downloads/hop.st");
        symlink(fx.moved.join("Alpha.st"), &hop).unwrap();
        let plan = plan_link_changes(
            &fx.root.join("usbdrive/games"),
            &[LinkChange {
                link: fx.games.join("Alpha.st"),
                new_target: Some(hop),
                ..Default::default()
            }],
        );
        assert!(plan.changes.is_empty());
        assert_eq!(plan.refused[0].1, "the new target is itself a link");
    }

    #[test]
    fn a_failing_part_is_put_back_and_the_finished_parts_stay_undoable() {
        let fx = fixture();
        let changes = more_links(&fx, &fx.games, "F", 4);
        let before = listing(&fx.games);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        assert!(plan.refused.is_empty(), "{:?}", plan.refused);
        // The second part's first target disappears after the preview.
        std::fs::remove_file(plan.changes[2].new_target.as_ref().unwrap()).unwrap();
        let outcome = apply_parts(
            &plan,
            &fx.journals,
            &AtomicBool::new(false),
            2,
            PartFailure::KeepFinishedParts,
            &mut |_, _| {},
        )
        .unwrap();
        assert!(!outcome.stopped);
        assert_eq!(outcome.repaired.len(), 2);
        assert_eq!(outcome.failed.len(), 2, "{:?}", outcome.failed);
        assert!(outcome.not_attempted.is_empty());
        for (link, _) in &outcome.failed {
            let change = plan
                .changes
                .iter()
                .find(|change| &change.link == link)
                .unwrap();
            assert_eq!(&std::fs::read_link(link).unwrap(), &change.stored_target);
        }
        let receipt = outcome.receipt.unwrap();
        undo_link_changes(&receipt, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), before);
    }

    #[test]
    fn links_in_two_library_folders_are_repaired_under_one_receipt() {
        let fx = fixture();
        let second = fx.root.join("usbdrive/more/atari2600");
        let mut changes = more_links(&fx, &fx.games, "A", 2);
        changes.extend(more_links(&fx, &second, "B", 2));
        changes.push(LinkChange {
            link: fx.root.join("elsewhere/Game.st"),
            new_target: Some(fx.moved.join("Alpha.st")),
            ..Default::default()
        });
        let (first_before, second_before) = (listing(&fx.games), listing(&second));
        let roots = [
            fx.root.join("usbdrive/games"),
            fx.root.join("usbdrive/more"),
        ];
        let plan = plan_link_changes_in(&roots, &changes);
        assert_eq!(plan.refused.len(), 1);
        assert_eq!(plan.refused[0].1, "the link is outside the library folders");
        assert_eq!(plan.changes.len(), 4);
        let outcome =
            repair_links(&plan, &fx.journals, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert_eq!(outcome.repaired.len(), 4);
        let receipt = outcome.receipt.unwrap();
        assert_eq!(receipt.changed, 4);
        assert_eq!(receipt.more.len(), 1, "one part per folder");
        undo_link_changes(&receipt, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), first_before);
        assert_eq!(listing(&second), second_before);
    }

    #[test]
    fn retargeting_repairs_the_links_and_undo_puts_the_original_links_back() {
        let fx = fixture();
        let before = listing(&fx.games);
        let targets_before = listing(&fx.moved);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &retargets(&fx));
        assert!(plan.refused.is_empty(), "{:?}", plan.refused);
        let receipt = apply_link_changes(&plan, &fx.journals, &AtomicBool::new(false)).unwrap();
        for name in ["Alpha.st", "Beta.st"] {
            let link = fx.games.join(name);
            assert_eq!(std::fs::read_link(&link).unwrap(), fx.moved.join(name));
            assert_eq!(
                std::fs::read_to_string(&link).unwrap(),
                format!("disk {name}")
            );
        }
        // The targets were never touched.
        assert_eq!(listing(&fx.moved), targets_before);
        // The old links are held, hidden, in their own folder.
        let held: Vec<_> = listing(&fx.games)
            .into_iter()
            .filter(|(name, _)| is_held_link_name(name))
            .collect();
        assert_eq!(held.len(), 2);

        let saved =
            read_link_repair_receipt(&receipt_path(&fx.journals, &receipt.hold_transaction))
                .unwrap();
        assert_eq!(saved, receipt);
        undo_link_changes(&saved, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), before);
        assert_eq!(listing(&fx.moved), targets_before);
    }

    #[test]
    fn removing_a_link_holds_it_and_never_touches_a_real_file_or_the_target() {
        let fx = fixture();
        let before = listing(&fx.games);
        let plan = plan_link_changes(
            &fx.root.join("usbdrive/games"),
            &[
                LinkChange {
                    link: fx.games.join("Alpha.st"),
                    new_target: None,
                    ..Default::default()
                },
                LinkChange {
                    link: fx.games.join("Real.st"),
                    new_target: None,
                    ..Default::default()
                },
            ],
        );
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.refused.len(), 1);
        assert!(plan.refused[0].1.contains("not a link"));
        let receipt = apply_link_changes(&plan, &fx.journals, &AtomicBool::new(false)).unwrap();
        assert!(receipt.create_transaction.is_none());
        assert!(std::fs::symlink_metadata(fx.games.join("Alpha.st")).is_err());
        assert_eq!(
            std::fs::read(fx.games.join("Real.st")).unwrap(),
            b"real file"
        );
        assert!(fx.moved.join("Alpha.st").is_file());
        undo_link_changes(&receipt, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), before);
    }

    #[test]
    fn a_failure_while_creating_the_new_links_puts_the_original_links_back() {
        let fx = fixture();
        let before = listing(&fx.games);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &retargets(&fx));
        assert!(plan.refused.is_empty());
        // The second target disappears after planning: the creation step
        // cannot complete, so the whole change must be undone.
        std::fs::remove_file(fx.moved.join("Beta.st")).unwrap();
        let error = apply_link_changes(&plan, &fx.journals, &AtomicBool::new(false)).unwrap_err();
        assert!(error.contains("put back"), "{error}");
        assert_eq!(listing(&fx.games), before);
    }

    /// More links than fit one Undo record (the Atari repair is 8,046).
    fn many(fx: &Fx, count: usize) -> Vec<LinkChange> {
        let old = fx.root.join("downloads/jdownloader2/output/Atari ST");
        (0..count)
            .map(|n| {
                let name = format!("Game {n:04}.st");
                std::fs::write(fx.moved.join(&name), format!("disk {n}")).unwrap();
                symlink(old.join(&name), fx.games.join(&name)).unwrap();
                LinkChange {
                    link: fx.games.join(&name),
                    new_target: Some(fx.moved.join(&name)),
                    ..Default::default()
                }
            })
            .collect()
    }

    #[test]
    fn a_large_repair_is_applied_in_parts_with_one_receipt_and_one_undo() {
        let fx = fixture();
        let changes = many(&fx, 2 * TEST_PART + 3);
        let before = listing(&fx.games);
        let targets_before = listing(&fx.moved);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        assert!(plan.refused.is_empty(), "{:?}", plan.refused);
        let receipt =
            apply_in_parts(&plan, &fx.journals, &AtomicBool::new(false), TEST_PART).unwrap();
        assert_eq!(receipt.changed, changes.len());
        assert_eq!(receipt.more.len(), 2);
        assert!(!receipt.unfinished);
        // No Undo record holds more than one part.
        for id in std::iter::once(&receipt.hold_transaction)
            .chain(receipt.more.iter().map(|part| &part.hold_transaction))
        {
            assert!(load(&fx.journals, id).unwrap().entries.len() <= TEST_PART);
        }
        for change in &changes {
            assert_eq!(
                std::fs::read_link(&change.link).ok(),
                change.new_target,
                "{}",
                change.link.display()
            );
        }
        assert_eq!(listing(&fx.moved), targets_before);
        // The receipt on disk undoes every part.
        let saved =
            read_link_repair_receipt(&receipt_path(&fx.journals, &receipt.hold_transaction))
                .unwrap();
        assert_eq!(saved, receipt);
        undo_link_changes(&saved, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), before);
        assert_eq!(listing(&fx.moved), targets_before);
    }

    #[test]
    fn a_failure_in_a_later_part_puts_every_earlier_link_back_too() {
        let fx = fixture();
        let changes = many(&fx, 2 * TEST_PART + 3);
        let before = listing(&fx.games);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        // A target in the LAST part disappears after planning.
        let last = plan.changes.last().unwrap().new_target.clone().unwrap();
        std::fs::remove_file(last).unwrap();
        let error =
            apply_in_parts(&plan, &fx.journals, &AtomicBool::new(false), TEST_PART).unwrap_err();
        assert!(error.contains("every link was put back"), "{error}");
        assert_eq!(listing(&fx.games), before);
        // No receipt is left for a repair that did not happen.
        let receipts = std::fs::read_dir(&fx.journals)
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("link-repair-")
            })
            .count();
        assert_eq!(receipts, 0);
    }

    const KILL_ROOT: &str = "EMUWIZ_LINK_REPAIR_KILL_ROOT";
    const KILL_AFTER: &str = "EMUWIZ_LINK_REPAIR_KILL_AFTER";
    /// Small parts keep these tests quick: every change costs two durable
    /// Undo-record writes, whatever the part size.
    const TEST_PART: usize = 5;
    const KILL_LINKS: usize = 2 * TEST_PART + 3;

    fn kill_changes(root: &Path) -> Vec<LinkChange> {
        (0..KILL_LINKS)
            .map(|n| {
                let name = format!("Game {n:04}.st");
                LinkChange {
                    link: root.join("usbdrive/games/atari-st").join(&name),
                    new_target: Some(root.join("downloads/Atari ST").join(&name)),
                    ..Default::default()
                }
            })
            .collect()
    }

    /// In the killed worker only: ends the process when the second part's
    /// new links exist under their hidden names and no record names them yet.
    pub(super) fn new_links_staged() {
        thread_local! {
            static PARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        if std::env::var_os(KILL_ROOT).is_some()
            && std::env::var(KILL_AFTER).as_deref() == Ok("staged")
        {
            PARTS.set(PARTS.get() + 1);
            if PARTS.get() == 2 {
                // SAFETY: ends this process at once, as a crash or kill would.
                unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
            }
        }
    }

    /// Run only as a child of the test below: applies the repair and is
    /// killed (SIGKILL, no cleanup of any kind) after a given number of
    /// links have been changed.
    #[test]
    fn killed_repair_worker() {
        let Some(root) = std::env::var_os(KILL_ROOT).map(PathBuf::from) else {
            return;
        };
        // "staged" is handled by `new_links_staged`.
        let after: usize = std::env::var(KILL_AFTER)
            .unwrap()
            .parse()
            .unwrap_or(usize::MAX);
        crate::dat::rename_apply::executor::test_hook::after_applied(move |count, _| {
            if count == after {
                // SAFETY: ends this process at once, as a crash or kill would.
                unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
            }
        });
        let plan = plan_link_changes(&root.join("usbdrive/games"), &kill_changes(&root));
        let _ = apply_in_parts(
            &plan,
            &root.join("journals"),
            &AtomicBool::new(false),
            TEST_PART,
        );
        std::process::exit(0);
    }

    /// Owner 2026-12-05: a repair that is forcibly ended part-way through a
    /// later part (and through the first) is undone completely from its
    /// receipt: every original link and target back, nothing left behind,
    /// and undoing again changes nothing.
    #[test]
    fn a_repair_killed_part_way_is_undone_completely_from_its_receipt() {
        use std::os::unix::process::ExitStatusExt;
        // Changes counted across the two steps of each part (set aside, then
        // create): 5 + 5 complete the first part.
        for (after, where_) in [
            (Some(2 * TEST_PART + 2), "setting aside in the second part"),
            (None, "new links made but not yet recorded, second part"),
            (Some(3 * TEST_PART + 2), "placing links in the second part"),
            (Some(4 * TEST_PART), "the last link of the second part"),
            (Some(2), "setting aside in the first part"),
            (Some(TEST_PART + 2), "placing links in the first part"),
        ] {
            let fx = fixture();
            let changes = many(&fx, KILL_LINKS);
            assert_eq!(changes, kill_changes(&fx.root)[..]);
            let before = listing(&fx.games);
            let targets_before = listing(&fx.moved);
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "repair::link_repair::tests::killed_repair_worker",
                ])
                .env(KILL_ROOT, &fx.root)
                .env(
                    KILL_AFTER,
                    after.map_or("staged".to_string(), |count| count.to_string()),
                )
                .env(
                    crate::test_environment::ADOPT_ENVIRONMENT,
                    crate::test_environment::isolated_root().expect("private test root"),
                )
                .status()
                .unwrap();
            assert_eq!(status.signal(), Some(libc::SIGKILL), "{where_}");
            assert_ne!(listing(&fx.games), before, "{where_}: nothing had changed");

            // A fresh process finds the receipt beside the Undo records.
            let receipts: Vec<PathBuf> = std::fs::read_dir(&fx.journals)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|path| {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    name.starts_with("link-repair-") && name.ends_with(".json")
                })
                .collect();
            assert_eq!(receipts.len(), 1, "{where_}");
            let receipt = read_link_repair_receipt(&receipts[0]).unwrap();
            assert!(receipt.unfinished, "{where_}");
            if after.is_none_or(|count| count > 2 * TEST_PART) {
                assert_eq!(receipt.changed, TEST_PART, "{where_}");
                assert_eq!(receipt.more.len(), 1, "{where_}");
            }

            for pass in ["first Undo", "Undo again"] {
                undo_link_changes(&receipt, &fx.journals)
                    .unwrap_or_else(|error| panic!("{where_}, {pass}: {error}"));
                // Every original link exactly as it was, the interrupted
                // part included; no held link, tombstone or other file left.
                assert_eq!(listing(&fx.games), before, "{where_}, {pass}");
                assert_eq!(listing(&fx.moved), targets_before, "{where_}, {pass}");
                for entry in std::fs::read_dir(&fx.journals).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    if name.starts_with("link-repair-") {
                        assert!(name.ends_with(".json"), "{where_}, {pass}: left {name}");
                        continue;
                    }
                    if !name.ends_with(".json") || name.starts_with('.') {
                        continue;
                    }
                    // No record is left unfinished.
                    let record = read_journal(&path).unwrap();
                    assert_eq!(
                        record.state,
                        TransactionState::RolledBack,
                        "{where_}, {pass}: {name}"
                    );
                    assert!(
                        record
                            .entries
                            .iter()
                            .all(|entry| entry.state != EntryState::Applying
                                && entry.state != EntryState::Applied),
                        "{where_}, {pass}: {name}"
                    );
                }
            }
        }
    }

    /// A repair applied by an earlier build created its new links directly
    /// (`CreateSymlink`). Such a receipt and its records still undo.
    #[test]
    fn a_repair_applied_by_an_earlier_build_is_still_undone() {
        let fx = fixture();
        let before = listing(&fx.games);
        let root = fx.root.join("usbdrive/games");
        let plan = plan_link_changes(&root, &retargets(&fx));
        let cancel = AtomicBool::new(false);
        let mut hold = transaction(
            &root,
            plan.changes
                .iter()
                .map(|change| {
                    entry(
                        change.link.clone(),
                        change.held_as.clone(),
                        TransactionOperation::RenameMove,
                    )
                    .unwrap()
                })
                .collect(),
        );
        let roots = TrustedRoots::from_paths([&root]);
        run(&mut hold, roots, &fx.journals, &cancel, true).unwrap();
        let mut create = transaction(
            &root,
            plan.changes
                .iter()
                .map(|change| {
                    let target = change.new_target.clone().unwrap();
                    entry(
                        target.clone(),
                        change.link.clone(),
                        TransactionOperation::CreateSymlink {
                            expected_target: target,
                            destination_root: root.clone(),
                        },
                    )
                    .unwrap()
                })
                .collect(),
        );
        let roots = TrustedRoots::from_paths([root.clone(), fx.moved.clone()]);
        let created = run(&mut create, roots, &fx.journals, &cancel, false).unwrap();
        assert_eq!(created, plan.changes.len());
        assert_ne!(listing(&fx.games), before);
        let receipt: LinkRepairReceipt = serde_json::from_value(serde_json::json!({
            "hold_transaction": hold.transaction_id,
            "create_transaction": create.transaction_id,
            "changed": created,
        }))
        .unwrap();
        undo_link_changes(&receipt, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), before);
    }

    /// A receipt written before repairs were applied in parts still undoes.
    #[test]
    fn an_older_receipt_without_parts_is_still_read() {
        let receipt: LinkRepairReceipt = serde_json::from_str(
            r#"{"hold_transaction":"1-0","create_transaction":"1-1","changed":2}"#,
        )
        .unwrap();
        assert!(receipt.more.is_empty());
    }

    #[test]
    fn unsafe_requests_are_refused_at_planning() {
        let fx = fixture();
        std::fs::write(fx.moved.join("empty.st"), b"").unwrap();
        let plan = plan_link_changes(
            &fx.root.join("usbdrive/games"),
            &[
                LinkChange {
                    link: fx.games.join("Alpha.st"),
                    new_target: Some(fx.moved.join("empty.st")),
                    ..Default::default()
                },
                LinkChange {
                    link: fx.games.join("Beta.st"),
                    new_target: Some(PathBuf::from("/proc/self/status")),
                    ..Default::default()
                },
                LinkChange {
                    link: fx.root.join("elsewhere/link"),
                    new_target: None,
                    ..Default::default()
                },
            ],
        );
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        assert_eq!(plan.refused.len(), 3);
    }

    /// A plan whose links are kept under the names earlier versions used.
    fn as_planned_by_an_earlier_version(mut plan: LinkRepairPlan) -> LinkRepairPlan {
        for change in &mut plan.changes {
            let held = change.held_as.to_str().unwrap();
            change.held_as = held.strip_suffix(HELD_LINK_SUFFIX).unwrap().into();
        }
        plan
    }

    #[test]
    fn a_repair_by_an_earlier_version_still_undoes_and_finalises_by_its_old_names() {
        let fx = fixture();
        let before = listing(&fx.games);
        let root = fx.root.join("usbdrive/games");
        let repair = || {
            let plan = as_planned_by_an_earlier_version(plan_link_changes(&root, &retargets(&fx)));
            repair_links(&plan, &fx.journals, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            let kept = retained_links(&fx.games);
            assert_eq!(kept.len(), 2, "the old names are recognised as kept links");
            assert!(
                kept.iter()
                    .all(|link| link.extension().is_some_and(|end| end == "st")),
                "these are the names earlier versions wrote: {kept:?}"
            );
            latest_link_repair(&fx.journals).unwrap().0
        };
        undo_link_repair(&repair(), &mut |_, _| {}).unwrap();
        assert_eq!(listing(&fx.games), before, "every link exactly as it was");

        let outcome = finalise_link_repair(&repair()).unwrap();
        assert_eq!((outcome.removed, outcome.kept.len()), (2, 0));
        assert!(retained_links(&fx.games).is_empty());
        for name in ["Alpha.st", "Beta.st"] {
            assert!(fx.games.join(name).exists(), "{name} stays repaired");
        }
    }

    #[test]
    fn an_earlier_versions_interrupted_repair_is_cleaned_up_by_its_old_names() {
        let fx = fixture();
        let before = listing(&fx.games);
        let plan = as_planned_by_an_earlier_version(plan_link_changes(
            &fx.root.join("usbdrive/games"),
            &retargets(&fx),
        ));
        let receipt = apply_link_changes(&plan, &fx.journals, &AtomicBool::new(false)).unwrap();
        // A new link that version had made and not yet moved into place.
        let change = &plan.changes[0];
        let staged = staged_new_link(&change.link, &change.held_as).unwrap();
        assert_eq!(
            staged.file_name().unwrap().to_str().unwrap(),
            change
                .held_as
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .replace(".Alpha.st", "+Alpha.st"),
            "the staged name that version used"
        );
        undo_link_changes(&receipt, &fx.journals).unwrap();
        symlink(fx.moved.join("Alpha.st"), &staged).unwrap();
        remove_staged_new_links(&load(&fx.journals, &receipt.hold_transaction).unwrap());
        assert_eq!(listing(&fx.games), before);
    }

    #[test]
    fn a_kept_link_never_ends_like_a_game_and_both_name_forms_are_told_apart() {
        let fx = fixture();
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &retargets(&fx));
        apply_link_changes(&plan, &fx.journals, &AtomicBool::new(false)).unwrap();
        let kept = retained_links(&fx.games);
        assert_eq!(kept.len(), 2);
        for link in &kept {
            let name = link.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(HELD_LINK_PREFIX));
            assert_eq!(link.extension().unwrap(), "emuwiz-kept", "{name}");
        }
        for (link, held, staged) in [
            ("A.st", "1f.A.st.emuwiz-kept", "1f+A.st.emuwiz-kept"),
            ("A.st", "1f.A.st", "1f+A.st"),
            // A link that itself ends in the suffix, kept by either version.
            (
                "A.emuwiz-kept",
                "1f.A.emuwiz-kept.emuwiz-kept",
                "1f+A.emuwiz-kept.emuwiz-kept",
            ),
            ("A.emuwiz-kept", "1f.A.emuwiz-kept", "1f+A.emuwiz-kept"),
        ] {
            let name = |rest: &str| PathBuf::from(format!("/g/{HELD_LINK_PREFIX}{rest}"));
            assert_eq!(
                staged_new_link(&Path::new("/g").join(link), &name(held)),
                Some(name(staged)),
                "{held}"
            );
        }
        for wrong in ["B.st.emuwiz-kept", ".A.st.emuwiz-kept", "1f.B.st"] {
            let held = PathBuf::from(format!("/g/{HELD_LINK_PREFIX}{wrong}"));
            assert_eq!(staged_new_link(Path::new("/g/A.st"), &held), None);
        }
    }

    #[test]
    fn a_link_whose_name_leaves_no_room_for_the_kept_name_is_refused_with_why() {
        let fx = fixture();
        let old = fx.root.join("downloads/jdownloader2/output/Atari ST");
        // 203 bytes is the longest name in the owner's broken links.
        let changes: Vec<LinkChange> = [203, 240]
            .iter()
            .map(|length| {
                let name = format!("{}.st", "n".repeat(length - 3));
                std::fs::write(fx.moved.join(&name), "disk").unwrap();
                symlink(old.join(&name), fx.games.join(&name)).unwrap();
                LinkChange {
                    link: fx.games.join(&name),
                    new_target: Some(fx.moved.join(&name)),
                    ..Default::default()
                }
            })
            .collect();
        let before = listing(&fx.games);
        let plan = plan_link_changes(&fx.root.join("usbdrive/games"), &changes);
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.refused.len(), 1);
        assert_eq!(plan.refused[0].0, changes[1].link);
        assert!(plan.refused[0].1.contains("too long"));
        let receipt = apply_link_changes(&plan, &fx.journals, &AtomicBool::new(false)).unwrap();
        assert!(changes[0].link.exists());
        undo_link_changes(&receipt, &fx.journals).unwrap();
        assert_eq!(listing(&fx.games), before);
    }
}
