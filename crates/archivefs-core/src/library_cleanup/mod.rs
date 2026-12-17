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

pub mod relocation;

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
    db: &Database,
    gate: &PathGate,
    cancel: &AtomicBool,
) -> Result<CleanupSummary> {
    use std::collections::HashMap;
    use std::sync::atomic::Ordering;

    let (rows, active, roots) = relocation::load_rows(db)?;
    let found = relocation::classify(&rows, &active);
    let by_id: HashMap<i64, &relocation::Row> = rows.iter().map(|row| (row.id, row)).collect();

    // Storage that is not connected, not answering or not confirmed: its
    // games are reported and left alone, never counted as missing.
    let findings = crate::catalogue_health::storage_findings(db, gate)?;
    let away: Vec<&crate::catalogue_health::FolderFinding> = findings
        .iter()
        .filter(|finding| {
            !matches!(
                finding.state,
                FolderState::FolderGone | FolderState::FolderEmpty
            )
        })
        .collect();
    let under_away = |path: &std::path::Path| away.iter().any(|f| path.starts_with(&f.folder));
    let temporarily_unavailable: Vec<UnavailableGroup> = away
        .iter()
        .map(|finding| UnavailableGroup {
            folder: finding.folder.clone(),
            state: finding.state,
            games: rows
                .iter()
                .filter(|row| row.path.starts_with(&finding.folder))
                .count(),
        })
        .filter(|group| group.games > 0)
        .collect();

    let sample = found
        .clear
        .iter()
        .take(SAMPLE_PAIRS)
        .filter_map(|pair| {
            let (old, twin) = (by_id.get(&pair.old)?, by_id.get(&pair.twin)?);
            Some(CombinePair {
                old_path: old.path.clone(),
                new_path: twin.path.clone(),
                size_bytes: twin.size.unwrap_or(0),
                modified_unix: twin.modified.unwrap_or(0),
                reason: pair.basis.label().to_string(),
            })
        })
        .collect();

    // Files really gone: stale, no twin, and not on storage that is away.
    let missing_ids: Vec<&relocation::Row> = found
        .no_twin
        .iter()
        .filter_map(|id| by_id.get(id).copied())
        .filter(|row| !under_away(&row.path))
        .collect();
    // Folders that hold stale records and are not there any more. A folder
    // that does not answer in time is not counted.
    let mut folders: Vec<PathBuf> = missing_ids
        .iter()
        .filter_map(|row| row.path.parent().map(PathBuf::from))
        .collect();
    folders.sort();
    folders.dedup();
    let mut missing_directories = 0;
    for folder in folders.into_iter().take(MAX_FOLDERS_CHECKED) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let probe = folder.clone();
        if gate.ask(&folder, move || probe.symlink_metadata().is_err()) == Some(true) {
            missing_directories += 1;
        }
    }
    // Records of source folders taken out of the library.
    let removed_sources: std::collections::HashSet<i64> = roots
        .keys()
        .copied()
        .filter(|id| !active.contains(id))
        .collect();
    let obsolete_records = rows
        .iter()
        .filter(|row| removed_sources.contains(&row.source_id))
        .count();
    let empty_or_removed_sources = removed_sources
        .iter()
        .filter(|id| rows.iter().any(|row| row.source_id == **id))
        .count()
        + findings
            .iter()
            .filter(|finding| {
                matches!(
                    finding.state,
                    FolderState::FolderGone | FolderState::FolderEmpty
                )
            })
            .count();

    let resolvable_total = found.clear.len() + missing_ids.len() + obsolete_records;
    Ok(CleanupSummary {
        checked_at: crate::database::now_utc_string(),
        missing_directories,
        missing_files: missing_ids.len(),
        obsolete_records,
        relocated: RelocatedSummary {
            clear: found.clear.len(),
            ambiguous: found.ambiguous.len(),
            name_size_only: found.name_size_only.len(),
            no_twin: found.no_twin.len(),
            sample,
        },
        empty_or_removed_sources,
        temporarily_unavailable,
        resolvable_total,
    })
}

/// The most folders whose existence one summary checks.
const MAX_FOLDERS_CHECKED: usize = 2000;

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
    }

    #[test]
    fn the_summary_tells_moved_games_from_gone_ones_and_never_counts_unavailable_storage_as_missing()
     {
        use crate::{Config, scan_and_persist};
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        fs::create_dir(&games).unwrap();
        let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        let fill = |folder: &str, count: usize| {
            fs::create_dir_all(games.join(folder)).unwrap();
            for number in 0..count {
                fs::write(
                    games
                        .join(folder)
                        .join(format!("{folder} game {number}.zip")),
                    format!("{folder} {number}"),
                )
                .unwrap();
            }
        };
        fill("old-name", 8);
        fill("doomed", 5);
        fill("steady", 40);
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![games.clone()],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        scan_and_persist(&mut db, &config, "first").unwrap();
        // One folder was renamed, one deleted.
        fs::rename(games.join("old-name"), games.join("new-name")).unwrap();
        fs::remove_dir_all(games.join("doomed")).unwrap();
        scan_and_persist(&mut db, &config, "second").unwrap();

        let cancel = AtomicBool::new(false);
        let summary = summarize_library_cleanup(&db, &PathGate::new(), &cancel).unwrap();
        // The renamed folder's games have a twin each (clear or, with no platform
        // known, ambiguous): they are never "missing files".
        let moved = summary.relocated.clear
            + summary.relocated.ambiguous
            + summary.relocated.name_size_only;
        assert_eq!(moved, 8, "{summary:?}");
        // The deleted folder is gone for real, and its directory too.
        assert_eq!(summary.missing_files, 5, "{summary:?}");
        assert_eq!(summary.relocated.no_twin, 5);
        assert_eq!(summary.missing_directories, 1);
        assert!(summary.temporarily_unavailable.is_empty());
        assert!(summary.relocated.sample.len() <= SAMPLE_PAIRS);
    }
}
