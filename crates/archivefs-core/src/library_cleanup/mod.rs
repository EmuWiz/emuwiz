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

pub mod duplicates;
pub mod folders;
pub mod relocation;

pub use crate::database::combine_records::{CombineRun, PersonsAnswer, combine_runs};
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
    matches!(
        group,
        CleanupGroup::RelocatedClear | CleanupGroup::RelocatedProbable
    )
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
    /// Plain wording, for example "probable: ..., not content-checked" or
    /// "same checksum".
    pub reason: String,
}

/// Games whose files are no longer where EmuWiz last saw them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelocatedSummary {
    /// Content-checked: a stored checksum is the same on both records.
    pub clear: usize,
    /// One twin by file name, size and system; not content-checked.
    pub probable: usize,
    /// Matches held back because the two records disagree.
    pub conflicting: usize,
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

/// A game folder taken out of the settings and what is known of its records,
/// each in the first class that fits. Only `proven` ones moved for certain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedFolder {
    pub folder: PathBuf,
    pub records: usize,
    /// The same checksum, or EmuWiz's own rename, at a game listed now.
    pub proven: usize,
    /// A game listed now has the same file name and size.
    pub same_name_and_size: usize,
    /// A game listed now has the same file name, but another size.
    pub same_name: usize,
    /// Nothing listed now compares.
    pub no_match: usize,
}

fn removed_folders(
    rows: &[relocation::Row],
    active: &std::collections::HashSet<i64>,
    roots: &std::collections::HashMap<i64, PathBuf>,
    found: &relocation::Relocation,
) -> Vec<RemovedFolder> {
    use std::collections::{BTreeMap, HashMap, HashSet};
    let proven: HashSet<i64> = found
        .clear
        .iter()
        .filter(|m| {
            matches!(
                m.basis,
                relocation::Basis::SameChecksum | relocation::Basis::RenamedByEmuWiz
            )
        })
        .map(|m| m.old)
        .collect();
    let mut listed: HashMap<&std::ffi::OsStr, Vec<Option<u64>>> = HashMap::new();
    for row in rows {
        if active.contains(&row.source_id)
            && !row.missing
            && let Some(name) = row.path.file_name()
        {
            listed.entry(name).or_default().push(row.size);
        }
    }
    let mut out: BTreeMap<i64, RemovedFolder> = BTreeMap::new();
    for row in rows.iter().filter(|row| !active.contains(&row.source_id)) {
        let Some(root) = roots.get(&row.source_id) else {
            continue;
        };
        let folder = out.entry(row.source_id).or_insert_with(|| RemovedFolder {
            folder: root.clone(),
            ..RemovedFolder::default()
        });
        folder.records += 1;
        let same_name = row.path.file_name().and_then(|name| listed.get(name));
        if proven.contains(&row.id) {
            folder.proven += 1;
        } else if same_name.is_some_and(|sizes| row.size.is_some() && sizes.contains(&row.size)) {
            folder.same_name_and_size += 1;
        } else if same_name.is_some() {
            folder.same_name += 1;
        } else {
            folder.no_match += 1;
        }
    }
    let mut out: Vec<RemovedFolder> = out.into_values().collect();
    out.sort_by(|a, b| {
        b.records
            .cmp(&a.records)
            .then_with(|| a.folder.cmp(&b.folder))
    });
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupSummary {
    pub checked_at: String,
    /// Folders of the missing files that are not there any more.
    pub missing_directories: usize,
    pub missing_files: usize,
    /// Of `missing_files`, those that were in one of `missing_directories`.
    pub missing_in_gone_folders: usize,
    /// Records of game folders taken out of the settings.
    pub obsolete_records: usize,
    /// Of `obsolete_records`, those also counted as a moved game
    /// (`relocated.clear` or `relocated.probable`).
    pub obsolete_also_moved: usize,
    /// The same records by folder, the largest first.
    pub removed_folders: Vec<RemovedFolder>,
    pub relocated: RelocatedSummary,
    pub empty_or_removed_sources: usize,
    pub temporarily_unavailable: Vec<UnavailableGroup>,
    /// Everything `CleanupGroup::All` would resolve.
    pub resolvable_total: usize,
}

impl CleanupSummary {
    /// Old records in all, each counted once: the moved games, the uncertain
    /// ones, the missing files and the removed folders' records.
    #[must_use]
    pub fn old_records(&self) -> usize {
        let r = &self.relocated;
        r.clear
            + r.probable
            + r.ambiguous
            + r.name_size_only
            + self.missing_files
            + self.obsolete_records
            - self.obsolete_also_moved
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CleanupGroup {
    MissingFiles,
    ObsoleteRecords,
    RelocatedClear,
    /// Moved games matched without any content check.
    RelocatedProbable,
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

/// The summary: counts, the sample, and the unavailable groups. Reads only.
pub fn summarize_library_cleanup(
    db: &Database,
    gate: &PathGate,
    cancel: &AtomicBool,
) -> Result<CleanupSummary> {
    use std::collections::HashMap;
    use std::sync::atomic::Ordering;

    let started = std::time::Instant::now();
    let mut marks: Vec<(&str, u128)> = Vec::new();
    let mut mark = |what, since: &mut std::time::Instant| {
        marks.push((what, since.elapsed().as_millis()));
        *since = std::time::Instant::now();
    };
    let mut since = started;
    let (rows, active, roots) = relocation::load_rows(db)?;
    mark("records", &mut since);
    let renames = crate::catalogue_supersession::rename_history(db.path());
    let mut found = relocation::classify_with_renames(&rows, &active, &renames);
    mark("matches", &mut since);
    let unknown = drop_unproven_removed(db, &mut found, &rows, &active, &roots, gate)?;
    // Their files may be on a drive that is not connected: only the review
    // page shows them, and the person answers there.
    found.clear.retain(|m| !unknown.contains(&m.old));
    mark("old places", &mut since);
    let by_id: HashMap<i64, &relocation::Row> = rows.iter().map(|row| (row.id, row)).collect();

    // Storage that is not connected, not answering or not confirmed: its
    // games are reported and left alone, never counted as missing.
    let findings = crate::catalogue_health::storage_findings(db, gate)?;
    mark("storage", &mut since);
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
    let (mut verified, mut probable, mut conflicting) = (0, 0, 0);
    let mut kept = Vec::new();
    for found_match in std::mem::take(&mut found.clear) {
        if db.combine_conflicts(pair_of(&found_match))? {
            conflicting += 1;
        } else {
            match found_match.basis {
                relocation::Basis::SameChecksum | relocation::Basis::RenamedByEmuWiz => {
                    verified += 1
                }
                _ => probable += 1,
            }
            kept.push(found_match);
        }
    }
    found.clear = kept;
    mark("conflicts", &mut since);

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
    let mut missing_in_gone_folders = 0;
    for folder in folders.into_iter().take(MAX_FOLDERS_CHECKED) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let probe = folder.clone();
        if gate.ask(&folder, move || probe.symlink_metadata().is_err()) == Some(true) {
            missing_directories += 1;
            missing_in_gone_folders += missing_ids
                .iter()
                .filter(|row| row.path.parent() == Some(folder.as_path()))
                .count();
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

    // A moved game's old record can be one of a removed folder: counted once.
    let obsolete_also_moved = found
        .clear
        .iter()
        .filter(|m| {
            by_id
                .get(&m.old)
                .is_some_and(|row| removed_sources.contains(&row.source_id))
        })
        .count();
    let removed_folders = removed_folders(&rows, &active, &roots, &found);
    // A removed folder's other records wait for the person.
    let resolvable_total = found.clear.len() + missing_ids.len();
    mark("folders", &mut since);
    log::info!(
        "clean up library summary: {} ms ({})",
        started.elapsed().as_millis(),
        marks
            .iter()
            .map(|(what, ms)| format!("{what} {ms} ms"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(CleanupSummary {
        checked_at: crate::database::now_utc_string(),
        missing_directories,
        missing_files: missing_ids.len(),
        missing_in_gone_folders,
        obsolete_records,
        obsolete_also_moved,
        removed_folders,
        relocated: RelocatedSummary {
            clear: verified,
            probable,
            conflicting,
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

/// A removed folder that is there and holds something, as one look saw it.
#[derive(PartialEq, Eq)]
struct RemovedThere {
    storage: crate::catalogue_health::SourceRootBinding,
    /// That is the storage recorded for the folder; `false` when none ever was.
    recorded: bool,
    /// Remembered drives below it that are not there as they were.
    away: Vec<PathBuf>,
}

/// `None` when the folder is away, empty, on another drive than the recorded
/// one, or did not answer.
fn removed_folder_there(
    db: &Database,
    source: i64,
    root: &std::path::Path,
    gate: &PathGate,
) -> Result<Option<RemovedThere>> {
    use crate::catalogue_health::{SourceRootBinding, look_at_source, nested_mount_states};
    let recorded = db
        .catalogue_source_binding(source)?
        .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
    let known = recorded.is_some();
    let folder = root.to_path_buf();
    let look = gate.ask(root, move || {
        let (opened, state) = look_at_source(&folder, recorded.as_ref());
        (opened.map(std::sync::Arc::new), state)
    });
    let Some((Some(opened), state)) = look else {
        return Ok(None);
    };
    // Without a record the folder's storage can only be "not confirmed".
    let as_expected = match state {
        None => known,
        Some(FolderState::NotConfirmed) => !known,
        Some(_) => false,
    };
    if !as_expected {
        return Ok(None);
    }
    let away = nested_mount_states(db, source, &opened, gate)?
        .into_iter()
        .filter(|(_, state)| state.is_err())
        .map(|(folder, _)| folder)
        .collect();
    Ok(Some(RemovedThere {
        storage: opened.binding.clone(),
        recorded: known,
        away,
    }))
}

/// A removed folder is never scanned again, so its old record is offered only
/// while that folder can be read, holds something, is on the storage recorded
/// for it, and the file is not in it. The folder is looked at before and
/// after its files: a drive that goes away meanwhile proves nothing.
///
/// Returns the old records whose folder has no storage recorded. There a
/// missing file can also mean that its drive is not connected.
fn drop_unproven_removed(
    db: &Database,
    found: &mut relocation::Relocation,
    rows: &[relocation::Row],
    active: &std::collections::HashSet<i64>,
    roots: &std::collections::HashMap<i64, PathBuf>,
    gate: &PathGate,
) -> Result<std::collections::HashSet<i64>> {
    use std::collections::{HashMap, HashSet};
    let by_id: HashMap<i64, &relocation::Row> = rows.iter().map(|row| (row.id, row)).collect();
    // One bounded look per removed root, not one per record.
    let mut asked: HashMap<i64, Vec<(i64, PathBuf)>> = HashMap::new();
    for m in &found.clear {
        if let Some(old) = by_id.get(&m.old)
            && !active.contains(&old.source_id)
        {
            asked
                .entry(old.source_id)
                .or_default()
                .push((old.id, old.path.clone()));
        }
    }
    let mut gone: HashSet<i64> = HashSet::new();
    let mut storage_unknown: HashSet<i64> = HashSet::new();
    for (source, mut olds) in asked {
        let Some(root) = roots.get(&source) else {
            continue;
        };
        let Some(before) = removed_folder_there(db, source, root, gate)? else {
            continue;
        };
        olds.retain(|(_, path)| !before.away.iter().any(|folder| path.starts_with(folder)));
        let answer = gate
            .ask_while_progressing(root, move |progress| {
                olds.into_iter()
                    .filter(|(_, path)| {
                        progress.tick();
                        path.symlink_metadata()
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    })
                    .map(|(id, _)| id)
                    .collect::<Vec<i64>>()
            })
            .unwrap_or_default();
        let recorded = before.recorded;
        if removed_folder_there(db, source, root, gate)? != Some(before) {
            continue;
        }
        if !recorded {
            storage_unknown.extend(answer.iter().copied());
        }
        gone.extend(answer);
    }
    found.clear.retain(|m| {
        let Some(old) = by_id.get(&m.old) else {
            return false;
        };
        active.contains(&old.source_id) || gone.contains(&old.id)
    });
    Ok(storage_unknown)
}

fn pair_of(found: &relocation::Match) -> crate::database::combine_records::CombinePair {
    crate::database::combine_records::CombinePair {
        old: found.old,
        twin: found.twin,
        date_may_differ: matches!(
            found.basis,
            relocation::Basis::NameSizeSystem | relocation::Basis::NameSizeOnly
        ),
        renamed: found.basis == relocation::Basis::RenamedByEmuWiz,
        seen_gone: false,
    }
}

/// Which matches [`matches_now`] returns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// By checksum or EmuWiz's own rename.
    Proven,
    /// By name, size and system.
    Probable,
    /// The probable ones and those whose systems differ: only for a person
    /// who looks at them.
    ForReview,
}

struct Current {
    matches: Vec<relocation::Match>,
    rows: Vec<relocation::Row>,
    active: std::collections::HashSet<i64>,
    roots: std::collections::HashMap<i64, PathBuf>,
    /// Records of removed folders that no scan has marked missing.
    unmarked: std::collections::HashSet<i64>,
    /// Old records whose removed folder has no storage recorded.
    storage_unknown: std::collections::HashSet<i64>,
}

/// The wanted matches from a fresh classification, without those on storage
/// that is away and those whose two records disagree.
fn matches_now(
    db: &Database,
    gate: &PathGate,
    wanted: Wanted,
    only: Option<&[i64]>,
) -> Result<Current> {
    let (mut rows, active, roots) = match only {
        None => relocation::load_rows(db)?,
        Some(ids) => relocation::load_rows_by_id(db, ids)?,
    };
    // No scan looks at a removed folder again, so its records may never have
    // been marked missing. For a review they count as old records;
    // `drop_unproven_removed` looks for each file and drops it when it, or
    // its folder's answer, is there or not certain.
    let mut unmarked = std::collections::HashSet::new();
    if wanted == Wanted::ForReview {
        for row in &mut rows {
            if !row.missing && !row.installed && !active.contains(&row.source_id) {
                row.missing = true;
                unmarked.insert(row.id);
            }
        }
    }
    let renames = crate::catalogue_supersession::rename_history(db.path());
    let mut found = relocation::classify_with_renames(&rows, &active, &renames);
    if wanted == Wanted::ForReview {
        found.clear.append(&mut found.other_system);
    }
    let storage_unknown = drop_unproven_removed(db, &mut found, &rows, &active, &roots, gate)?;
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        rows.iter().map(|row| (row.id, row)).collect();
    // A pair with either side on storage that is away is never offered.
    let away: Vec<PathBuf> = crate::catalogue_health::storage_findings(db, gate)?
        .into_iter()
        .filter(|f| !matches!(f.state, FolderState::FolderGone | FolderState::FolderEmpty))
        .map(|f| f.folder)
        .collect();
    let mut matches = Vec::new();
    for found_match in found.clear {
        let reachable = [found_match.old, found_match.twin].iter().all(|id| {
            by_id
                .get(id)
                .is_some_and(|row| !away.iter().any(|folder| row.path.starts_with(folder)))
        });
        let proven = matches!(
            found_match.basis,
            relocation::Basis::SameChecksum | relocation::Basis::RenamedByEmuWiz
        );
        let drive_known = !storage_unknown.contains(&found_match.old);
        if reachable
            && (drive_known || wanted == Wanted::ForReview)
            && proven == (wanted == Wanted::Proven)
            && !db.combine_conflicts(pair_of(&found_match))?
        {
            matches.push(found_match);
        }
    }
    Ok(Current {
        matches,
        rows,
        active,
        roots,
        unmarked,
        storage_unknown,
    })
}

/// One old record that may be a game listed elsewhere now, for a person to
/// judge. Name and size agree; the contents were never compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbableMatch {
    pub old: i64,
    pub old_path: PathBuf,
    pub new_path: PathBuf,
    /// The folder of the game's system, directly in its game folder, before
    /// and now: what a person decides about, not each game's own subfolder.
    pub old_folder: PathBuf,
    pub new_folder: PathBuf,
    pub size_bytes: u64,
    /// Both records carry the same file date.
    pub same_date: bool,
    /// The systems as recorded. They are shown, never taken as agreement.
    pub old_system: Option<String>,
    pub new_system: Option<String>,
    /// The game folder taken out of EmuWiz that the old record belongs to.
    pub removed_folder: Option<PathBuf>,
    /// EmuWiz never recorded which drive `removed_folder` was on: the file
    /// may be gone, or its drive may not be connected. Only the person knows.
    pub storage_unknown: bool,
}

/// `root/snes` for `root/snes/Game/Game.zip`, `root` for `root/Game.zip`.
fn system_folder(root: Option<&PathBuf>, path: &std::path::Path) -> PathBuf {
    let parent = path.parent().unwrap_or(path);
    let first = root.and_then(|root| {
        let below = parent.strip_prefix(root).ok()?.components().next();
        Some(below.map_or_else(|| root.clone(), |name| root.join(name)))
    });
    first.unwrap_or_else(|| parent.to_path_buf())
}

/// Every match a person may look through, by old path. Reads only.
pub fn probable_matches(db: &Database, gate: &PathGate) -> Result<Vec<ProbableMatch>> {
    Ok(review_list(db, gate)?
        .into_iter()
        .map(|(shown, _)| shown)
        .collect())
}

/// [`probable_matches`] with the pair each one stands for.
fn review_list(
    db: &Database,
    gate: &PathGate,
) -> Result<Vec<(ProbableMatch, crate::database::combine_records::CombinePair)>> {
    let found = matches_now(db, gate, Wanted::ForReview, None)?;
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        found.rows.iter().map(|row| (row.id, row)).collect();
    let mut out: Vec<_> = found
        .matches
        .iter()
        .filter_map(|m| {
            let (old, twin) = (by_id.get(&m.old)?, by_id.get(&m.twin)?);
            let shown = ProbableMatch {
                old: old.id,
                old_path: old.path.clone(),
                new_path: twin.path.clone(),
                old_folder: system_folder(found.roots.get(&old.source_id), &old.path),
                new_folder: system_folder(found.roots.get(&twin.source_id), &twin.path),
                size_bytes: twin.size.unwrap_or(0),
                same_date: old.modified.is_some() && old.modified == twin.modified,
                old_system: old.platform.clone(),
                new_system: twin.platform.clone(),
                removed_folder: (!found.active.contains(&old.source_id))
                    .then(|| found.roots.get(&old.source_id).cloned())
                    .flatten(),
                storage_unknown: found.storage_unknown.contains(&m.old),
            };
            let mut pair = pair_of(m);
            pair.seen_gone = found.unmarked.contains(&m.old);
            Some((shown, pair))
        })
        .collect();
    out.sort_by(|a, b| a.0.old_path.cmp(&b.0.old_path));
    Ok(out)
}

/// Combines the old records in `chosen`, each picked by the person from
/// [`probable_matches`], and no others: one verified backup, a receipt, Undo.
/// Refuses when any of them no longer has the match that was shown, and any
/// whose drive is unknown unless the person said, for that folder, that its
/// drive is connected and the files are gone (`said_gone`).
pub fn combine_chosen(
    db: &mut Database,
    chosen: &[ProbableMatch],
    said_gone: &[PathBuf],
    progress: &mut dyn FnMut(CleanupProgress),
    cancel: &AtomicBool,
) -> Result<CleanupReceipt> {
    let unanswered = chosen.iter().any(|shown| {
        shown.storage_unknown
            && !shown
                .removed_folder
                .as_ref()
                .is_some_and(|folder| said_gone.contains(folder))
    });
    if unanswered {
        return Err(ArchiveFsError::Config(
            "EmuWiz does not know whether the old files are gone or their drive is not \
             connected. Nothing was changed."
                .into(),
        ));
    }
    let picked: std::collections::HashMap<i64, &ProbableMatch> =
        chosen.iter().map(|shown| (shown.old, shown)).collect();
    let mut pairs: Vec<_> = review_list(db, &PathGate::new())?
        .into_iter()
        .filter(|(shown, _)| picked.get(&shown.old) == Some(&shown))
        .map(|(_, pair)| pair)
        .collect();
    if pairs.len() != chosen.len() {
        return Err(library_changed());
    }
    pairs.sort_by_key(|pair| (pair.old, pair.twin));
    // Only the folders these records are of: an answer given for nothing
    // that was picked is no part of what was done.
    let answer = PersonsAnswer {
        said_gone: said_gone
            .iter()
            .filter(|folder| {
                chosen.iter().any(|shown| {
                    shown.storage_unknown && shown.removed_folder.as_ref() == Some(folder)
                })
            })
            .cloned()
            .collect(),
        other_system: chosen
            .iter()
            .filter(|shown| shown.old_system != shown.new_system)
            .count(),
    };
    apply_pairs(db, &pairs, Some(&answer), progress, cancel)
}

fn library_changed() -> ArchiveFsError {
    ArchiveFsError::Config(
        "The library changed since you looked. Nothing was changed; look again.".into(),
    )
}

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
    pairs_among(db, gate, group, None)
}

/// [`pairs_for`] among the given records only (`None`: all of them). The
/// records must include, for each old record, every current record that
/// shares its file name, so "one twin" means the same as over the library.
fn pairs_among(
    db: &Database,
    gate: &PathGate,
    group: CleanupGroup,
    only: Option<&[i64]>,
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
    let wanted = match group {
        CleanupGroup::RelocatedClear => Wanted::Proven,
        _ => Wanted::Probable,
    };
    let found = matches_now(db, gate, wanted, only)?;
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        found.rows.iter().map(|row| (row.id, row)).collect();
    let mut pairs: Vec<Pair> = found.matches.iter().map(pair_of).collect();
    pairs.sort_by_key(|p| (p.old, p.twin));
    let sample = found
        .matches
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
        return Err(library_changed());
    }
    apply_pairs(db, &pairs, None, progress, cancel)
}

/// One verified backup, then the pairs in batches.
fn apply_pairs(
    db: &mut Database,
    pairs: &[crate::database::combine_records::CombinePair],
    answer: Option<&PersonsAnswer>,
    progress: &mut dyn FnMut(CleanupProgress),
    cancel: &AtomicBool,
) -> Result<CleanupReceipt> {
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
    let result = db.combine_records_answered(
        pairs,
        &backup.backup_path,
        answer,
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
#[path = "cleanup_tests.rs"]
mod tests;
