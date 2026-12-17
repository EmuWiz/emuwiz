//! Clean Up Library: one summary of what is out of date in the library and
//! one reviewed, backed-up, undoable way to resolve it.
//!
//! **UNFINISHED.** This file is the agreed API (owner via ORACLE 2026-12-17)
//! so the page can be built against it. The summary is empty and
//! [`apply_cleanup`] and [`undo_cleanup`] refuse with
//! [`CLEANUP_NOT_AVAILABLE`] until the real implementation is wired; the page
//! must hide its buttons while [`cleanup_available`] is false.
//!
//! Rules that the implementation keeps (owner, permanent):
//! * Nothing is removed merely because a drive, share or archive mount is
//!   not connected: those games are reported under `temporarily_unavailable`
//!   and no apply touches them.
//! * A game file or save on disk is never written, moved or deleted.
//! * Combining a stale record into its twin carries over what the old record
//!   holds and the twin lacks; it never overwrites a verified identity.
//! * One verified database backup is taken before a bulk apply and named in
//!   the receipt that Undo uses.
//! * Every function here is for a worker thread; none belongs on the GUI
//!   thread.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use crate::bounded_paths::PathGate;
use crate::catalogue_health::FolderState;
use crate::{ArchiveFsError, Database, Result};

/// The refusal every apply path returns until the real implementation lands.
pub const CLEANUP_NOT_AVAILABLE: &str = "Clean Up Library is not available yet.";

/// Whether the apply path is wired. The page hides its buttons while false.
pub const fn cleanup_available() -> bool {
    false
}

/// How many example pairs a summary and a plan carry.
pub const SAMPLE_PAIRS: usize = 20;

/// One old record and the record that now lists the same game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CombinePair {
    pub old_path: PathBuf,
    pub new_path: PathBuf,
    pub size_bytes: u64,
    pub modified_unix: i64,
    /// Plain wording, for example "matched by file name, size and date, not
    /// proven" or "same checksum".
    pub reason: String,
}

/// Games whose files are no longer where EmuWiz last saw them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelocatedSummary {
    /// Exactly one twin, same platform, no contradicting checksum.
    pub clear: usize,
    /// Several possible twins: listed for separate review, never combined here.
    pub ambiguous: usize,
    /// A twin matched by file name and size only (the date differs).
    pub name_size_only: usize,
    /// No twin found: left untouched.
    pub no_twin: usize,
    /// Up to [`SAMPLE_PAIRS`] clear pairs, for the person to look at first.
    pub sample: Vec<CombinePair>,
}

/// Storage that is not connected, not answering or not confirmed. Never
/// touched by any apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableGroup {
    pub folder: PathBuf,
    pub state: FolderState,
    pub games: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupSummary {
    pub checked_at: String,
    pub missing_directories: usize,
    pub missing_files: usize,
    pub obsolete_records: usize,
    pub relocated: RelocatedSummary,
    pub empty_or_removed_sources: usize,
    pub temporarily_unavailable: Vec<UnavailableGroup>,
    /// Everything `CleanupGroup::All` would resolve.
    pub resolvable_total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CleanupGroup {
    MissingFiles,
    ObsoleteRecords,
    RelocatedClear,
    EmptyOrRemovedSources,
    /// Every resolvable group; never the unavailable ones, never ambiguous.
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupCounts {
    pub remove: usize,
    pub combine: usize,
    pub keep: usize,
}

/// Apply refuses a plan whose token no longer matches the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanToken(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPlan {
    pub group: CleanupGroup,
    pub counts: CleanupCounts,
    pub sample: Vec<CombinePair>,
    pub token: PlanToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupProgress {
    pub done: usize,
    pub total: usize,
    pub step: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupReceipt {
    pub path: PathBuf,
    /// The verified database backup taken before the bulk apply.
    pub backup: PathBuf,
    pub removed: usize,
    pub merged: usize,
}

fn not_available() -> ArchiveFsError {
    ArchiveFsError::Config(CLEANUP_NOT_AVAILABLE.into())
}

/// The summary: counts, the sample, and the unavailable groups. Reads only.
pub fn summarize_library_cleanup(
    _db: &Database,
    _gate: &PathGate,
    _cancel: &AtomicBool,
) -> Result<CleanupSummary> {
    Ok(CleanupSummary::default())
}

/// What applying `group` would do. Reads only.
pub fn preview_cleanup(
    _db: &Database,
    _gate: &PathGate,
    group: CleanupGroup,
    _cancel: &AtomicBool,
) -> Result<CleanupPlan> {
    Ok(CleanupPlan {
        group,
        counts: CleanupCounts::default(),
        sample: Vec::new(),
        token: PlanToken::default(),
    })
}

/// Applies a previewed plan: one verified backup first, batches, cancellable
/// between batches, receipt for Undo.
pub fn apply_cleanup(
    _db: &mut Database,
    _plan: &CleanupPlan,
    _progress: &mut dyn FnMut(CleanupProgress),
    _cancel: &AtomicBool,
) -> Result<CleanupReceipt> {
    Err(not_available())
}

/// Puts back what a receipt's apply changed.
pub fn undo_cleanup(
    _db: &mut Database,
    _receipt: &CleanupReceipt,
    _cancel: &AtomicBool,
) -> Result<usize> {
    Err(not_available())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unfinished_apply_path_refuses_and_the_page_is_told_to_hide_its_buttons() {
        assert!(!cleanup_available());
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open_or_create(dir.path().join("db")).unwrap();
        let cancel = AtomicBool::new(false);
        let plan = preview_cleanup(&db, &PathGate::new(), CleanupGroup::All, &cancel).unwrap();
        let refused = apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).unwrap_err();
        assert!(
            refused.to_string().contains(CLEANUP_NOT_AVAILABLE),
            "{refused}"
        );
        assert!(
            undo_cleanup(
                &mut db,
                &CleanupReceipt {
                    path: PathBuf::new(),
                    backup: PathBuf::new(),
                    removed: 0,
                    merged: 0,
                },
                &cancel
            )
            .is_err()
        );
        assert_eq!(
            summarize_library_cleanup(&db, &PathGate::new(), &cancel).unwrap(),
            CleanupSummary::default()
        );
    }
}
