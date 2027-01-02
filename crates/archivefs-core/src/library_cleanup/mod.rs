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
pub mod empty_records;
pub mod folders;
pub mod kept_reasons;
pub(crate) mod one_copy;
mod recorded_files;
pub mod relocation;
pub(crate) mod romm_checksums;
pub mod romm_import;
pub mod scummvm_parts;

pub(crate) use recorded_files::describes as describes_recorded_file;

pub use crate::database::combine_records::{CombineRun, combine_runs};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use crate::bounded_paths::{PathGate, Storage};
use crate::catalogue_health::{FolderState, SourceRootBinding};
use crate::storage_state::{StorageState, look_for_all};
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
        .filter(|m| m.basis.is_proof())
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

/// Follows a long look: says what it is doing and how far it is, ends it when
/// the person stops it, and remembers how long each step took.
pub(crate) struct Follow<'a> {
    cancel: &'a AtomicBool,
    say: &'a dyn Fn(CleanupProgress),
    now: std::cell::Cell<Option<(&'static str, std::time::Instant)>>,
    took: std::cell::RefCell<Vec<(&'static str, u128)>>,
}

impl<'a> Follow<'a> {
    pub(crate) fn new(cancel: &'a AtomicBool, say: &'a dyn Fn(CleanupProgress)) -> Self {
        Self {
            cancel,
            say,
            now: std::cell::Cell::new(None),
            took: std::cell::RefCell::default(),
        }
    }

    pub(crate) fn at(&self, step: &'static str, done: usize, total: usize) -> Result<()> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ArchiveFsError::Config(
                "Stopped. Nothing was changed.".into(),
            ));
        }
        if self.now.get().is_none_or(|(before, _)| before != step) {
            self.end_step();
            self.now.set(Some((step, std::time::Instant::now())));
        }
        (self.say)(CleanupProgress { done, total, step });
        Ok(())
    }

    fn end_step(&self) {
        if let Some((step, since)) = self.now.take() {
            self.took
                .borrow_mut()
                .push((step, since.elapsed().as_millis()));
        }
    }

    /// Each step with how long it took, for the log.
    pub(crate) fn times(&self) -> String {
        self.end_step();
        self.took
            .borrow()
            .iter()
            .map(|(step, ms)| format!("{step} {ms} ms"))
            .collect::<Vec<_>>()
            .join(", ")
    }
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
    let _once = crate::catalogue_supersession::read_journals_once();
    let mut marks: Vec<(&str, u128)> = Vec::new();
    let mut mark = |what, since: &mut std::time::Instant| {
        marks.push((what, since.elapsed().as_millis()));
        *since = std::time::Instant::now();
    };
    let mut since = started;
    let (rows, active, roots) = relocation::load_rows(db)?;
    mark("records", &mut since);
    let renames = crate::catalogue_supersession::rename_history(db.path());
    let mut found = relocation::classify_with_renames(
        &rows,
        &active,
        &renames,
        &crate::catalogue_supersession::recorded_files(db.path()),
    );
    mark("matches", &mut since);
    recorded_files::add_proven(db, gate, &rows, &active, &roots, &mut found)?;
    // RomM's checksums show no move here: following them is the person's own
    // choice in Clean Up Everything. They still tell copies apart.
    let read = romm_checksums::RommChecksums::for_records(db.path(), &rows, &active, None);
    one_copy::keep_single_copies(db, &rows, &active, &read, false, &mut found)?;
    drop_unproven_old_places(db, &mut found, &rows, &active, &roots, gate)?;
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
            if found_match.basis.is_proof() {
                verified += 1;
            } else {
                probable += 1;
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
        let gone = gate.ask(&folder, move || {
            probe
                .symlink_metadata()
                .is_err_and(|error| Storage::from_error(&error) == Storage::Missing)
        });
        if gone == Some(true) {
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

/// Keeps only the matches whose old file is seen to be gone now. A folder
/// taken out of the settings is never scanned again: its drive, when one was
/// recorded, must be there and not hold the file ([`look_for_all`]). A folder
/// of the settings was judged by its scan, the drives mounted inside it too;
/// here a file that came back since, or a drive that gives no clear answer,
/// holds the match. The same contents alone are no proof of a move: for those
/// a drive must have been recorded for the folder, in the settings or not, and
/// be there now.
fn drop_unproven_old_places(
    db: &Database,
    found: &mut relocation::Relocation,
    rows: &[relocation::Row],
    active: &std::collections::HashSet<i64>,
    roots: &std::collections::HashMap<i64, PathBuf>,
    gate: &PathGate,
) -> Result<()> {
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        rows.iter().map(|row| (row.id, row)).collect();
    // One bounded look for each folder, not one for each record.
    let mut asked: std::collections::BTreeMap<(i64, bool), (Vec<i64>, Vec<PathBuf>)> =
        std::collections::BTreeMap::new();
    for m in &found.clear {
        if let Some(old) = by_id.get(&m.old) {
            let by_contents = matches!(
                m.basis,
                relocation::Basis::SameChecksum | relocation::Basis::SameContentsByRomm
            );
            let (ids, paths) = asked.entry((old.source_id, by_contents)).or_default();
            ids.push(old.id);
            paths.push(old.path.clone());
        }
    }
    let mut gone: std::collections::HashSet<i64> = std::collections::HashSet::new();
    for ((source, by_contents), (ids, paths)) in asked {
        let Some(root) = roots.get(&source).cloned() else {
            continue;
        };
        let folder = root.clone();
        let in_settings = active.contains(&source);
        let states = if in_settings && !by_contents {
            gate.ask_while_progressing(&root, move |progress| {
                let gone_now = |path: &PathBuf| {
                    progress.tick();
                    match path.symlink_metadata() {
                        Ok(_) => StorageState::Available,
                        Err(error) => match Storage::from_error(&error) {
                            Storage::Missing => StorageState::Missing,
                            _ => StorageState::TimedOut,
                        },
                    }
                };
                paths.iter().map(gone_now).collect()
            })
        } else {
            let recorded = db
                .catalogue_source_binding(source)?
                .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
            gate.ask_while_progressing(&root, move |progress| {
                let looked =
                    look_for_all(&folder, recorded.as_ref(), in_settings, &paths, &mut || {
                        progress.tick()
                    });
                let proven = looked.drive_proven || !by_contents;
                let states = looked.states.into_iter();
                states.map(|s| s.on_recorded_drive(proven)).collect()
            })
        };
        let states: Vec<StorageState> = states.unwrap_or_default();
        let seen = ids.into_iter().zip(states);
        gone.extend(seen.filter(|(_, s)| s.confirmed_gone()).map(|(id, _)| id));
    }
    found.clear.retain(|m| gone.contains(&m.old));
    Ok(())
}

/// The pairs whose old file is still seen to be gone.
fn still_gone(
    db: &Database,
    gate: &PathGate,
    pairs: Vec<crate::database::combine_records::CombinePair>,
) -> Result<Vec<crate::database::combine_records::CombinePair>> {
    let ids: Vec<i64> = pairs.iter().map(|pair| pair.old).collect();
    let (rows, active, roots) = relocation::load_rows_by_id(db, &ids)?;
    let clear = pairs.iter().map(|pair| relocation::Match {
        old: pair.old,
        twin: pair.twin,
        basis: pair.basis,
    });
    let mut found = relocation::Relocation {
        clear: clear.collect(),
        ..Default::default()
    };
    drop_unproven_old_places(db, &mut found, &rows, &active, &roots, gate)?;
    let gone: std::collections::HashSet<i64> = found.clear.iter().map(|m| m.old).collect();
    Ok(pairs
        .into_iter()
        .filter(|pair| gone.contains(&pair.old))
        .collect())
}

fn pair_of(found: &relocation::Match) -> crate::database::combine_records::CombinePair {
    crate::database::combine_records::CombinePair {
        old: found.old,
        twin: found.twin,
        basis: found.basis,
    }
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
    let never = AtomicBool::new(false);
    let looked = classified(db, gate, only, false, None, &Follow::new(&never, &|_| {}))?;
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        looked.rows.iter().map(|row| (row.id, row)).collect();
    let wanted_checked = group == CleanupGroup::RelocatedClear;
    let clear: Vec<&relocation::Match> = looked
        .clear
        .iter()
        .filter(|found| found.basis.is_proof() == wanted_checked)
        .collect();
    let mut pairs: Vec<Pair> = clear.iter().map(|found| pair_of(found)).collect();
    pairs.sort_by_key(|p| (p.old, p.twin));
    let sample = clear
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

/// The library's records and the matches that may be combined.
struct Classified {
    rows: Vec<relocation::Row>,
    active: std::collections::HashSet<i64>,
    /// Neither side on storage that is away, and the records do not disagree.
    clear: Vec<relocation::Match>,
    /// Old records whose contents several present files have: copies.
    copies: std::collections::HashSet<i64>,
}

/// Every match among the records (or the given ones), proven or probable.
/// `follow_romm`: also the moves only RomM's checksums show, which are never
/// combined unless the person chose it. `more`: checksums to count as well,
/// for a preview.
fn classified(
    db: &Database,
    gate: &PathGate,
    only: Option<&[i64]>,
    follow_romm: bool,
    more: Option<&crate::identity_source::earlier_checksums::KeptFile>,
    follow: &Follow,
) -> Result<Classified> {
    follow.at("Reading your library's records", 0, 0)?;
    let (rows, active, roots) = match only {
        None => relocation::load_rows(db)?,
        Some(ids) => relocation::load_rows_by_id(db, ids)?,
    };
    let renames = crate::catalogue_supersession::rename_history(db.path());
    let mut found = relocation::classify_with_renames(
        &rows,
        &active,
        &renames,
        &crate::catalogue_supersession::recorded_files(db.path()),
    );
    follow.at("Following EmuWiz's rename history", 0, 0)?;
    recorded_files::add_proven(db, gate, &rows, &active, &roots, &mut found)?;
    follow.at("Comparing the checksums RomM read", 0, 0)?;
    let read = romm_checksums::RommChecksums::for_records(db.path(), &rows, &active, more);
    if follow_romm {
        romm_checksums::add_proven(db, &rows, &active, &read, &mut found)?;
    }
    let copies =
        one_copy::keep_single_copies(db, &rows, &active, &read, only.is_some(), &mut found)?;
    drop_unproven_old_places(db, &mut found, &rows, &active, &roots, gate)?;
    let by_id: std::collections::HashMap<i64, &relocation::Row> =
        rows.iter().map(|row| (row.id, row)).collect();
    follow.at("Looking whether the drives are there", 0, 0)?;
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
    let mut clear = Vec::new();
    for found_match in std::mem::take(&mut found.clear) {
        if !db.combine_conflicts(pair_of(&found_match))? {
            clear.push(found_match);
        }
    }
    drop(by_id);
    Ok(Classified {
        rows,
        active,
        clear,
        copies,
    })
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
    if result.combined == 0 && result.changed > 0 {
        return Err(ArchiveFsError::Config(
            "The library changed since you looked. Nothing was changed; look again.".into(),
        ));
    }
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
