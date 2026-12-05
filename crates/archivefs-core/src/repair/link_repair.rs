//! Repairing and removing game-file links, journalled with Undo, through the
//! shared rename executor (`dat::rename_apply`). Nothing here reads, moves or
//! deletes a link's target: only link objects are renamed or created.
//!
//! - **Remove link**: the link object is renamed, in its own folder, to a
//!   hidden held name (`.emuwiz-held-link.<id>.<name>`), never deleted. The
//!   scanner ignores held names. Undo renames it back.
//! - **Retarget**: two transactions under one receipt. First the old link is
//!   held as above; then a new link pointing at the new target is created at
//!   the original path (the executor's `CreateSymlink`). If the second step
//!   does not complete, both are rolled back before the error is reported, so
//!   the original link is back where it was. Undo rolls back the creation,
//!   then the hold.
//!
//! The held name is in the link's own folder, so the hold is a rename on the
//! link's own filesystem, never a copy.

use std::collections::{BTreeSet, HashSet};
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

/// Whether a file name is a link held by a remove or retarget.
///
/// Also true for the hidden Undo tombstones the shared rename executor leaves
/// when it rolls back a created link (`.emuwiz-undone-<dev>-<ino>`): a
/// tombstone that could not be retired is never listed as a game either.
pub fn is_held_link_name(name: &str) -> bool {
    name.starts_with(HELD_LINK_PREFIX) || name.starts_with(".emuwiz-undone-")
}

/// One requested change: retarget `link` at `new_target`, or remove it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkChange {
    pub link: PathBuf,
    /// `None` removes the link (it is held, not deleted).
    pub new_target: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedLinkChange {
    pub link: PathBuf,
    /// The link text exactly as stored now.
    pub stored_target: PathBuf,
    pub new_target: Option<PathBuf>,
    pub held_as: PathBuf,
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
}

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
    let name = link
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the link name is not valid text")?;
    if is_held_link_name(name) {
        return Err("this is a held link from an earlier change".into());
    }
    let held_as = link.with_file_name(format!("{HELD_LINK_PREFIX}{id}.{name}"));
    if std::fs::symlink_metadata(&held_as).is_ok() {
        return Err(format!("{} already exists", held_as.display()));
    }
    if let Some(target) = &change.new_target {
        if !target.is_absolute() {
            return Err("the new target is not absolute".into());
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
    }
    Ok(PlannedLinkChange {
        link: link.clone(),
        stored_target,
        new_target: change.new_target.clone(),
        held_as,
    })
}

/// Validates the requested changes under `source_root` (read-only).
pub fn plan_link_changes(source_root: &Path, changes: &[LinkChange]) -> LinkRepairPlan {
    let id = short_id();
    let mut planned = Vec::new();
    let mut refused = Vec::new();
    let mut seen = HashSet::new();
    for change in changes {
        if !seen.insert(change.link.clone()) {
            refused.push((change.link.clone(), "requested twice".into()));
            continue;
        }
        match validate(source_root, change, &id) {
            Ok(change) => planned.push(change),
            Err(why) => refused.push((change.link.clone(), why)),
        }
    }
    LinkRepairPlan {
        source_root: source_root.to_path_buf(),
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
    let root = &plan.source_root;
    // Step 1: hold every link (rename in its own folder).
    let hold_entries = plan
        .changes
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
    let applied = run(
        &mut hold,
        TrustedRoots::from_paths([root]),
        journal_dir,
        cancel,
        true,
    )?;
    if applied != plan.changes.len() {
        roll_back(&mut hold, journal_dir)?;
        return Err(format!(
            "only {applied} of {} links could be set aside; all were put back",
            plan.changes.len()
        ));
    }
    // Step 2: create the new links at the original paths.
    let retargets: Vec<&PlannedLinkChange> = plan
        .changes
        .iter()
        .filter(|change| change.new_target.is_some())
        .collect();
    let mut create_id = None;
    if !retargets.is_empty() {
        let created = (|| -> Result<RenameTransaction, String> {
            let entries = retargets
                .iter()
                .map(|change| {
                    let target = change.new_target.clone().expect("filtered");
                    entry(
                        target.clone(),
                        change.link.clone(),
                        TransactionOperation::CreateSymlink {
                            expected_target: target,
                            destination_root: root.clone(),
                        },
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            if entries
                .iter()
                .any(|e| e.identity.kind != ObjectKind::RegularFile)
            {
                return Err("a new target is no longer a regular file".into());
            }
            let folders: BTreeSet<PathBuf> = retargets
                .iter()
                .filter_map(|change| change.new_target.as_ref()?.parent().map(Path::to_path_buf))
                .collect();
            let mut create = transaction(root, entries);
            let applied = run(
                &mut create,
                TrustedRoots::from_paths(std::iter::once(root.clone()).chain(folders)),
                journal_dir,
                cancel,
                false,
            )?;
            if applied != retargets.len() {
                roll_back(&mut create, journal_dir)?;
                return Err(format!(
                    "only {applied} of {} new links could be created",
                    retargets.len()
                ));
            }
            Ok(create)
        })();
        match created {
            Ok(create) => create_id = Some(create.transaction_id),
            Err(why) => {
                // Put the original links back before reporting.
                roll_back(&mut hold, journal_dir)
                    .map_err(|undo| format!("{why}; putting the links back failed: {undo}"))?;
                return Err(format!("{why}; the original links were put back"));
            }
        }
    }
    let receipt = LinkRepairReceipt {
        hold_transaction: hold.transaction_id.clone(),
        create_transaction: create_id,
        changed: plan.changes.len(),
    };
    let path = receipt_path(journal_dir, &receipt.hold_transaction);
    let text = serde_json::to_vec_pretty(&receipt).map_err(|error| error.to_string())?;
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        file.write_all(&text)
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(receipt)
}

fn load(journal_dir: &Path, id: &str) -> Result<RenameTransaction, String> {
    let path = journal_path(journal_dir, id).ok_or("the journal name is not valid")?;
    read_journal(&path).map_err(|error| error.to_string())
}

/// Undoes an applied plan: removes the created links (only while they still
/// point where they were created to), then puts the held links back.
pub fn undo_link_changes(receipt: &LinkRepairReceipt, journal_dir: &Path) -> Result<(), String> {
    if let Some(create) = &receipt.create_transaction {
        let mut create = load(journal_dir, create)?;
        roll_back(&mut create, journal_dir)?;
    }
    let mut hold = load(journal_dir, &receipt.hold_transaction)?;
    roll_back(&mut hold, journal_dir)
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
            })
            .collect()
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
                },
                LinkChange {
                    link: fx.games.join("Real.st"),
                    new_target: None,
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
                },
                LinkChange {
                    link: fx.games.join("Beta.st"),
                    new_target: Some(PathBuf::from("/proc/self/status")),
                },
                LinkChange {
                    link: fx.root.join("elsewhere/link"),
                    new_target: None,
                },
            ],
        );
        assert!(plan.changes.is_empty(), "{:?}", plan.changes);
        assert_eq!(plan.refused.len(), 3);
    }
}
