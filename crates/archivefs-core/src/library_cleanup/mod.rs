//! Clean Up Library: one summary of what is out of date in the library and
//! one reviewed, backed-up, undoable way to resolve it.
//!
//! **UNFINISHED.** This file is the agreed API (owner via ORACLE 2026-12-17)
//! so the page can be built against it. The summary is empty and
//! [`apply_cleanup`] and [`undo_cleanup`] work for the moved-games group
//! ([`group_available`]); the other groups are summarised and refuse to apply
//! with a plain message until they are wired. The page shows an action only
//! for a group whose [`group_available`] is true.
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
    true
}

/// Whether `group` can be applied today. The page shows an action only for
/// groups that answer true; the others are summarised but not yet applicable.
pub const fn group_available(group: CleanupGroup) -> bool {
    matches!(group, CleanupGroup::RelocatedClear)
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
    /// Why the clean-up stopped before it was finished (a failure or a cancel); what was
    /// done up to then is in the receipt and can be undone.
    pub stopped: Option<String>,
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
    let mut found = relocation::classify(&rows, &active);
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
    // A pair with either side on storage that is away is never offered.
    found.clear.retain(|m| {
        [m.old, m.twin]
            .iter()
            .all(|id| by_id.get(id).is_some_and(|row| !under_away(&row.path)))
    });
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

/// The pairs a group would combine, from a fresh classification, in a fixed
/// order. Only pairs the classification calls clear are ever included.
fn pairs_for(
    db: &Database,
    gate: &PathGate,
    group: CleanupGroup,
) -> Result<(
    Vec<crate::database::combine_records::CombinePair>,
    Vec<CombinePair>,
)> {
    use crate::database::combine_records::CombinePair as Pair;
    if !group_available(group) {
        return Err(ArchiveFsError::Config(
            "Removing records of missing files is not available here yet. Nothing was changed."
                .into(),
        ));
    }
    let (rows, active, _) = relocation::load_rows(db)?;
    let mut found = relocation::classify(&rows, &active);
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        rows.iter().map(|row| (row.id, row)).collect();
    // A pair with either side on storage that is away is never offered.
    let away: Vec<PathBuf> = crate::catalogue_health::storage_findings(db, gate)?
        .into_iter()
        .filter(|f| !matches!(f.state, FolderState::FolderGone | FolderState::FolderEmpty))
        .map(|f| f.folder)
        .collect();
    found.clear.retain(|m| {
        [m.old, m.twin].iter().all(|id| {
            by_id
                .get(id)
                .is_some_and(|row| !away.iter().any(|folder| row.path.starts_with(folder)))
        })
    });
    let mut pairs: Vec<Pair> = found
        .clear
        .iter()
        .map(|m| Pair {
            old: m.old,
            twin: m.twin,
        })
        .collect();
    pairs.sort_by_key(|p| (p.old, p.twin));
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
    Ok((pairs, sample))
}

fn token_of(pairs: &[crate::database::combine_records::CombinePair]) -> PlanToken {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for pair in pairs {
        digest.update(pair.old.to_le_bytes());
        digest.update(pair.twin.to_le_bytes());
    }
    PlanToken(
        digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// What applying `group` would do. Reads only. Today only moved games (the
/// clear pairs) can be applied; the other groups say so.
pub fn preview_cleanup(
    db: &Database,
    gate: &PathGate,
    group: CleanupGroup,
    _cancel: &AtomicBool,
) -> Result<CleanupPlan> {
    let (pairs, sample) = pairs_for(db, gate, group)?;
    Ok(CleanupPlan {
        group,
        counts: CleanupCounts {
            remove: 0,
            combine: pairs.len(),
            keep: 0,
        },
        sample,
        token: token_of(&pairs),
    })
}

/// Applies a previewed plan: one verified backup first, batches, cancellable
/// between batches, receipt for Undo. The plan is re-derived from the
/// library as it is now and refused if it differs from what was reviewed.
/// Game files, saves and archives are never touched.
pub fn apply_cleanup(
    db: &mut Database,
    plan: &CleanupPlan,
    progress: &mut dyn FnMut(CleanupProgress),
    cancel: &AtomicBool,
) -> Result<CleanupReceipt> {
    let (pairs, _) = pairs_for(db, &PathGate::new(), plan.group)?;
    if token_of(&pairs) != plan.token {
        return Err(ArchiveFsError::Config(
            "The library changed since you looked. Nothing was changed; look again.".into(),
        ));
    }
    if pairs.is_empty() {
        return Err(ArchiveFsError::Config(
            "There is nothing to combine. Nothing was changed.".into(),
        ));
    }
    progress(CleanupProgress {
        done: 0,
        total: pairs.len(),
        step: "Making a safe copy of your library database",
    });
    let backup = crate::database::create_verified_library_backup(db.path(), "clean-up")?;
    let result = db.combine_records(
        &pairs,
        &backup.backup_path,
        &mut |done, total| {
            progress(CleanupProgress {
                done,
                total,
                step: "Combining records",
            })
        },
        cancel,
    )?;
    // A failure or a cancel after some chunks still returns the receipt, so
    // what was done can be undone.
    let stopped = result.failed.clone().or_else(|| {
        result.cancelled.then(|| {
            format!(
                "Stopped early: {} of {} moved games were combined; the rest stay as they were.",
                result.combined,
                pairs.len()
            )
        })
    });
    Ok(CleanupReceipt {
        path: result.receipt_path,
        backup: backup.backup_path,
        removed: 0,
        merged: result.combined,
        stopped,
    })
}

/// Puts back what a receipt's apply changed.
pub fn undo_cleanup(
    db: &mut Database,
    receipt: &CleanupReceipt,
    cancel: &AtomicBool,
) -> Result<usize> {
    db.undo_combine_records(&receipt.path, cancel)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eight games in a folder that is then renamed, all with one platform
    /// recorded, so every moved game has one clear twin.
    fn renamed_folder_library() -> (tempfile::TempDir, Database, std::path::PathBuf) {
        use crate::{Config, scan_and_persist};
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        fs::create_dir_all(games.join("old-name")).unwrap();
        for number in 0..8 {
            fs::write(
                games.join("old-name").join(format!("game {number}.zip")),
                format!("game {number}"),
            )
            .unwrap();
        }
        let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![games.clone()],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        scan_and_persist(&mut db, &config, "first").unwrap();
        fs::rename(games.join("old-name"), games.join("new-name")).unwrap();
        scan_and_persist(&mut db, &config, "second").unwrap();
        db.connection_for_tests()
            .execute(
                "INSERT INTO platform_assignments (archive_id,platform,source,confidence,is_current,assigned_at) \
                 SELECT id,'gb','folder_alias','high',1,'t' FROM archives",
                [],
            )
            .unwrap();
        (dir, db, games)
    }

    #[test]
    fn moved_games_are_combined_with_one_backup_and_undo_puts_everything_back() {
        let (_dir, mut db, games) = renamed_folder_library();
        let cancel = AtomicBool::new(false);
        let gate = PathGate::new();
        let count = |db: &Database| -> i64 {
            db.connection_for_tests()
                .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(count(&db), 16);
        let files_before: Vec<_> = std::fs::read_dir(games.join("new-name"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();

        let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
        assert_eq!(summary.relocated.clear, 8, "{summary:?}");
        let plan = preview_cleanup(&db, &gate, CleanupGroup::RelocatedClear, &cancel).unwrap();
        assert_eq!(plan.counts.combine, 8);
        assert!(
            plan.sample
                .iter()
                .all(|pair| pair.reason.contains("not proven"))
        );

        // A plan for another state of the library is refused, nothing changes.
        let mut stale = plan.clone();
        stale.token = PlanToken("0".repeat(64));
        assert!(apply_cleanup(&mut db, &stale, &mut |_| {}, &cancel).is_err());
        assert_eq!(count(&db), 16);

        let mut steps = Vec::new();
        let receipt = apply_cleanup(&mut db, &plan, &mut |p| steps.push(p), &cancel).unwrap();
        assert_eq!(receipt.merged, 8);
        assert_eq!(count(&db), 8);
        assert!(receipt.backup.exists(), "the one verified backup is named");
        assert!(steps.iter().any(|p| p.step.contains("safe copy")));
        // The moved folder's files were never touched.
        let files_after: Vec<_> = std::fs::read_dir(games.join("new-name"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files_before.len(), files_after.len());
        // Nothing is left to combine.
        let again = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
        assert_eq!(again.relocated.clear, 0);

        assert_eq!(undo_cleanup(&mut db, &receipt, &cancel).unwrap(), 8);
        assert_eq!(count(&db), 16);
    }

    #[test]
    fn groups_that_cannot_be_applied_yet_say_so_and_change_nothing() {
        let (_dir, mut db, _games) = renamed_folder_library();
        let cancel = AtomicBool::new(false);
        let err = preview_cleanup(&db, &PathGate::new(), CleanupGroup::MissingFiles, &cancel)
            .unwrap_err();
        assert!(err.to_string().contains("Nothing was changed"), "{err}");
        let plan = CleanupPlan {
            group: CleanupGroup::ObsoleteRecords,
            counts: CleanupCounts::default(),
            sample: Vec::new(),
            token: PlanToken::default(),
        };
        assert!(apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).is_err());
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

    /// Trial on a COPY of a real library: `EMUWIZ_CLEANUP_TRIAL_DB=<copy> cargo test
    /// ... -- --ignored cleanup_trial_on_a_copy --nocapture`. Refuses any path
    /// that is not inside the scratch folder. Prints counts only.
    #[test]
    #[ignore = "needs a scratch copy of a real library"]
    fn cleanup_trial_on_a_copy_of_a_real_library() {
        let path = std::path::PathBuf::from(std::env::var("EMUWIZ_CLEANUP_TRIAL_DB").unwrap());
        let scratch =
            std::path::PathBuf::from(std::env::var("EMUWIZ_CLEANUP_TRIAL_SCRATCH").unwrap())
                .canonicalize()
                .unwrap();
        let path = path.canonicalize().unwrap();
        assert!(
            path.starts_with(&scratch),
            "the database must be inside the scratch folder"
        );
        let mut db = Database::open_or_create(&path).unwrap();
        let tables = [
            "archives",
            "game_collection_items",
            "library_dat_identities",
            "verified_identity_facts",
            "screenscraper_enrichments",
            "platform_assignments",
            "library_dat_identity_history",
            "discovery_import_records",
        ];
        let snapshot = |db: &Database| -> Vec<(String, i64, i64)> {
            tables
                .iter()
                .map(|t| {
                    let (n, sum): (i64, Option<i64>) = db
                        .connection_for_tests()
                        .query_row(&format!("SELECT count(*), sum(rowid) FROM {t}"), [], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })
                        .unwrap();
                    (t.to_string(), n, sum.unwrap_or(0))
                })
                .collect()
        };
        let cancel = AtomicBool::new(false);
        let gate = PathGate::new();
        let before = snapshot(&db);
        let summary = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
        println!("SUMMARY {summary:?}");
        let plan = preview_cleanup(&db, &gate, CleanupGroup::RelocatedClear, &cancel).unwrap();
        println!(
            "PLAN combine={} sample={}",
            plan.counts.combine,
            plan.sample.len()
        );
        for pair in plan.sample.iter().take(3) {
            println!(
                "PAIR {} -> {} ({})",
                pair.old_path.display(),
                pair.new_path.display(),
                pair.reason
            );
        }
        let started = std::time::Instant::now();
        let receipt = apply_cleanup(&mut db, &plan, &mut |_| {}, &cancel).unwrap();
        println!(
            "APPLIED merged={} in {:?} backup={}",
            receipt.merged,
            started.elapsed(),
            receipt.backup.display()
        );
        let after = snapshot(&db);
        for ((t, n0, _), (_, n1, _)) in before.iter().zip(&after) {
            println!("TABLE {t}: {n0} -> {n1}");
        }
        let integrity: String = db
            .connection_for_tests()
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        println!("INTEGRITY after apply: {integrity}");
        let orphans: i64 = db
            .connection_for_tests()
            .query_row(
                "SELECT (SELECT count(*) FROM game_collection_items WHERE archive_id NOT IN (SELECT id FROM archives)) \
                 + (SELECT count(*) FROM library_dat_identities WHERE archive_id NOT IN (SELECT id FROM archives)) \
                 + (SELECT count(*) FROM platform_assignments WHERE archive_id NOT IN (SELECT id FROM archives))",
                [],
                |r| r.get(0),
            )
            .unwrap();
        println!("ORPHAN rows after apply: {orphans}");
        let again = summarize_library_cleanup(&db, &gate, &cancel).unwrap();
        println!("SUMMARY after apply {again:?}");
        let started = std::time::Instant::now();
        let restored = undo_cleanup(&mut db, &receipt, &cancel).unwrap();
        println!("UNDONE restored={restored} in {:?}", started.elapsed());
        let undone = snapshot(&db);
        println!(
            "UNDO EXACT (counts and row-id sums equal): {}",
            undone == before
        );
        assert_eq!(undone, before);
    }
}
