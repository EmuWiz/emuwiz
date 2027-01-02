//! Carries out what [`super::picture_listing::list_pictures`] proposes, once a
//! person has approved it: there is one planner, so the preview shows what
//! the repair does.
//!
//! Nothing is overwritten and nothing is deleted. A redundant original (one
//! that must give up its name, or a duplicate) is moved into EmuWiz's
//! quarantine folder, and only once an identical copy is in place under the
//! correct name. Disposing of quarantined files is a separate, approved step. The whole
//! plan is saved before the first change, with each file's checksum, so a
//! repair that was cut short carries on from what is on disk, running it
//! again does nothing, and Undo puts every file back. Rename journals are
//! only read.

use super::picture_listing::{
    Action, Approved, PictureListing, digest_of, list_pictures_approving, list_pictures_by_size,
};
use crate::dat::rename_apply::noclobber::rename_noreplace;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const PASSING: &str = ".repairing";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepKind {
    /// Makes `to` a new copy of `from`.
    Copy,
    /// Renames `from` to `to`, in the same folder.
    Move,
    /// Moves the redundant original `from` into quarantine; `to` is a verified
    /// identical copy under its correct name.
    GiveWay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub kind: StepKind,
    pub from: PathBuf,
    pub to: PathBuf,
    /// Of the file as it was planned.
    pub sha256: String,
    /// Where a redundant original is kept.
    #[serde(default)]
    pub quarantine: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairPlan {
    pub operation: String,
    /// Each step it starts and finishes is written down (see `carry_out`).
    #[serde(default)]
    pub recorded: bool,
    pub steps: Vec<Step>,
    /// Files left exactly as they are because their place holds something
    /// different; told to the person, never hidden.
    pub conflicts: Vec<(PathBuf, PathBuf)>,
    /// (the name, the different picture kept beside it): for a later choice.
    #[serde(default)]
    pub alternatives: Vec<(PathBuf, PathBuf)>,
    /// (picture, why) of those the plan leaves where they are: kept in
    /// History, never recorded as dealt with.
    #[serde(default)]
    pub left: Vec<(PathBuf, String)>,
    /// Pictures at ordinary names the plan does not touch because a picture of
    /// the same size is already at the name they would have.
    #[serde(default)]
    pub same_size_there: Vec<PathBuf>,
    /// Every step was made: a later repair plans afresh.
    #[serde(default)]
    pub finished: bool,
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn checksum(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        hash.update(&chunk[..read]);
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// The quarantine place of a picture or manual: directly beneath the folder
/// that holds its media folder. `None` when it has no such folder or name.
fn kept_at(from: &Path, sha256: &str) -> Option<PathBuf> {
    crate::repair::quarantine::quarantine_path(from.parent()?.parent()?, sha256, from).ok()
}

/// The steps for `listing`, in the order they can be made.
#[must_use]
pub fn steps_of(operation: &str, listing: &PictureListing) -> RepairPlan {
    let mut plan = RepairPlan {
        operation: operation.to_string(),
        recorded: true,
        ..RepairPlan::default()
    };
    let step = |kind, from: &Path, to: PathBuf| {
        digest_of(from).map(|sha256| Step {
            kind,
            from: from.to_path_buf(),
            to,
            sha256,
            quarantine: None,
        })
    };
    // Copies first, while every original is where it was.
    for line in &listing.lines {
        match (line.action, &line.to) {
            (Action::Copy | Action::AlternativeCopy, Some(to)) => {
                plan.steps
                    .extend(step(StepKind::Copy, &line.from, to.clone()));
            }
            (Action::Conflict, Some(to)) => {
                plan.conflicts.push((line.from.clone(), to.clone()));
            }
            _ => {}
        }
    }
    // Names that will be free: only when every copy of the original is in
    // the plan or already there, byte for byte.
    let mut freed = BTreeSet::new();
    for line in &listing.lines {
        if line.action != Action::GiveWay {
            continue;
        }
        let Some(sha256) = digest_of(&line.from) else {
            continue;
        };
        let its_own = listing.lines.iter().filter(|other| other.from == line.from);
        let kept = its_own.into_iter().find_map(|other| {
            let to = other.to.as_ref()?;
            let copied = matches!(other.action, Action::Copy | Action::AlternativeCopy)
                || (other.action == Action::Reuse
                    && (digest_of(to).as_ref() == Some(&sha256)
                        || plan
                            .steps
                            .iter()
                            .any(|made| &made.to == to && made.sha256 == sha256)));
            copied.then(|| to.clone())
        });
        if let Some(to) = kept {
            freed.insert(line.from.clone());
            plan.steps.push(Step {
                kind: StepKind::GiveWay,
                from: line.from.clone(),
                to,
                quarantine: kept_at(&line.from, &sha256),
                sha256,
            });
        }
    }
    let mut waiting: Vec<(PathBuf, PathBuf, PathBuf)> = listing
        .moves
        .iter()
        .map(|(from, to)| (from.clone(), from.clone(), to.clone()))
        .collect();
    let mut taken = BTreeSet::new();
    loop {
        let sources: BTreeSet<PathBuf> = waiting.iter().map(|(_, at, _)| at.clone()).collect();
        let before = waiting.len();
        waiting.retain(|(original, at, to)| {
            let free = !taken.contains(to) && (!there(to) || freed.contains(to));
            if !free {
                return true;
            }
            if let Some(sha256) = digest_of(original) {
                plan.steps.push(Step {
                    kind: StepKind::Move,
                    from: at.clone(),
                    to: to.clone(),
                    sha256,
                    quarantine: None,
                });
                taken.insert(to.clone());
                freed.insert(at.clone());
            }
            false
        });
        if waiting.is_empty() {
            break;
        }
        if waiting.len() < before {
            continue;
        }
        // Nothing could go: a ring of names. Step one file aside, or give up
        // on those whose place no move will ever free.
        let ring = waiting.iter().position(|(_, at, to)| {
            sources.contains(to) && !taken.contains(to) && !there(&with_suffix(at, PASSING))
        });
        let Some(number) = ring else { break };
        let (original, at, _) = waiting[number].clone();
        if at != original {
            break;
        }
        let aside = with_suffix(&at, PASSING);
        let Some(found) = step(StepKind::Move, &at, aside.clone()) else {
            break;
        };
        plan.steps.push(found);
        freed.insert(at);
        waiting[number].1 = aside;
    }
    for (original, at, to) in waiting {
        // One stepped aside and then stuck goes back to its own name.
        if at != original
            && let Some(sha256) = digest_of(&original)
        {
            plan.steps.push(Step {
                kind: StepKind::Move,
                from: at,
                to: original.clone(),
                sha256,
                quarantine: None,
            });
        }
        plan.conflicts.push((original, to));
    }
    // A duplicate goes only after the identical picture has taken the name.
    for line in &listing.lines {
        if line.action == Action::Duplicate
            && let Some(to) = &line.to
            && (taken.contains(to)
                || plan.steps.iter().any(|made| &made.to == to)
                || digest_of(to).is_some_and(|sum| Some(sum) == digest_of(&line.from)))
        {
            plan.steps.extend(
                step(StepKind::GiveWay, &line.from, to.clone()).map(|mut gives| {
                    gives.quarantine = kept_at(&gives.from, &gives.sha256);
                    gives
                }),
            );
        }
    }
    plan.steps = in_doable_order(plan.steps);
    plan.left = left_by(listing, &plan);
    plan.same_size_there = same_size_there(listing, &plan);
    plan.alternatives.clone_from(&listing.alternatives);
    plan.conflicts.sort();
    plan.conflicts.dedup();
    plan
}

const LEFT_SHARED: &str = "its name is also the name of a game that was not renamed";
const LEFT_CONFLICT: &str = "a different picture has the name";
const LEFT_PROBABLE: &str = "matched by file name only";
const LEFT_UNKNOWN: &str = "whose picture it is could not be told";

fn under_temporary_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().contains(" (swapping"))
}

/// The pictures of `listing` that no step of `plan` takes from where they are
/// and that still want something, each with the first reason that applies.
fn left_by(listing: &PictureListing, plan: &RepairPlan) -> Vec<(PathBuf, String)> {
    let of = |action: Action| {
        listing
            .lines
            .iter()
            .filter(move |line| line.action == action)
            .map(|line| &line.from)
    };
    let why = listing
        .name_shared
        .iter()
        .map(|from| (from, LEFT_SHARED))
        .chain(of(Action::Conflict).map(|from| (from, LEFT_CONFLICT)))
        .chain(plan.conflicts.iter().map(|(from, _)| (from, LEFT_CONFLICT)))
        .chain(listing.probable.iter().map(|l| (&l.from, LEFT_PROBABLE)))
        .chain(
            of(Action::Retain)
                .filter(|from| under_temporary_name(from))
                .map(|from| (from, LEFT_UNKNOWN)),
        );
    let taken: BTreeSet<&PathBuf> = plan.steps.iter().map(|step| &step.from).collect();
    let mut left = std::collections::BTreeMap::new();
    for (from, reason) in why.filter(|(from, _)| !taken.contains(from)) {
        left.entry(from.clone())
            .or_insert_with(|| reason.to_string());
    }
    left.into_iter().collect()
}

fn same_size_there(listing: &PictureListing, plan: &RepairPlan) -> Vec<PathBuf> {
    let not: BTreeSet<&PathBuf> = plan
        .steps
        .iter()
        .map(|step| &step.from)
        .chain(plan.left.iter().map(|(from, _)| from))
        .collect();
    let there: BTreeSet<&PathBuf> = listing
        .lines
        .iter()
        .filter(|line| line.action == Action::Reuse)
        .map(|line| &line.from)
        .filter(|from| !not.contains(from) && !under_temporary_name(from))
        .collect();
    there.into_iter().cloned().collect()
}

fn saved_at(journal_dir: &Path, operation: &str) -> Result<PathBuf, String> {
    if operation.is_empty()
        || !operation
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err("That is not a rename's name.".to_string());
    }
    let folder = super::playlist_follow::record_folder(journal_dir);
    Ok(folder.join(format!("{operation}.picture-repair")))
}

/// The repairs of `operation`, the latest last.
pub fn rounds(journal_dir: &Path, operation: &str) -> Result<Vec<RepairPlan>, String> {
    // No repair can be saved under a name that is not a rename's.
    let Ok(path) = saved_at(journal_dir, operation) else {
        return Ok(Vec::new());
    };
    match std::fs::read(path) {
        Ok(text) => serde_json::from_slice(&text)
            .map_err(|error| format!("The saved repair could not be read: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("The saved repair could not be read: {error}")),
    }
}

/// The latest repair of `operation`, when one was started.
pub fn saved_plan(journal_dir: &Path, operation: &str) -> Result<Option<RepairPlan>, String> {
    Ok(rounds(journal_dir, operation)?.pop())
}

/// Saves `plan` as the latest repair: in place of an unfinished one, else as a
/// further one.
fn save(journal_dir: &Path, plan: &RepairPlan) -> Result<(), String> {
    let mut all = rounds(journal_dir, &plan.operation)?;
    if all.last().is_some_and(|last| !last.finished) {
        all.pop();
    } else {
        // A new round starts with an empty record of its own.
        clear_record(journal_dir, &plan.operation)?;
    }
    all.push(plan.clone());
    write_rounds(journal_dir, &plan.operation, &all)
}

fn write_rounds(journal_dir: &Path, operation: &str, all: &[RepairPlan]) -> Result<(), String> {
    let path = saved_at(journal_dir, operation)?;
    let fail = |error: std::io::Error| format!("The repair could not be saved first: {error}");
    let folder = path.parent().unwrap_or(journal_dir);
    std::fs::create_dir_all(folder).map_err(fail)?;
    let partial = with_suffix(&path, ".partial");
    let mut file = std::fs::File::create(&partial).map_err(fail)?;
    file.write_all(&serde_json::to_vec(all).map_err(|error| error.to_string())?)
        .map_err(fail)?;
    file.sync_all().map_err(fail)?;
    std::fs::rename(&partial, &path).map_err(fail)?;
    std::fs::File::open(folder)
        .and_then(|folder| folder.sync_all())
        .map_err(fail)
}

/// Where earlier repairs of `operation` left pictures. Those are settled: a
/// later look never takes one for an old picture of the game whose former name
/// it now has.
pub(super) fn placed(journal_dir: &Path, operation: &str) -> BTreeSet<PathBuf> {
    let mut placed = BTreeSet::new();
    for step in rounds(journal_dir, operation)
        .unwrap_or_default()
        .iter()
        .flat_map(|plan| &plan.steps)
    {
        match step.kind {
            StepKind::Copy => {
                placed.insert(step.to.clone());
            }
            StepKind::Move => {
                placed.remove(&step.from);
                // Stepping aside, and back from there, places nothing.
                if step.to != with_suffix(&step.from, PASSING)
                    && step.from != with_suffix(&step.to, PASSING)
                {
                    placed.insert(step.to.clone());
                }
            }
            StepKind::GiveWay => {
                placed.remove(&step.from);
            }
        }
    }
    placed
}

fn copy_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let partial = with_suffix(to, PASSING);
    // Never through anything already there. Only the cut-short start of this
    // very copy is cleared away.
    let mut fresh = std::fs::File::options();
    fresh.write(true).create_new(true);
    let mut out = match fresh.open(&partial) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let ours = std::fs::symlink_metadata(&partial)?.is_file()
                && std::fs::read(from)?.starts_with(&std::fs::read(&partial)?);
            if !ours {
                return Err(error);
            }
            std::fs::remove_file(&partial)?;
            fresh.open(&partial)?
        }
        opened => opened?,
    };
    std::io::copy(&mut std::fs::File::open(from)?, &mut out)?;
    out.sync_all()?;
    rename_noreplace(&partial, to).map_err(std::io::Error::other)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairReport {
    /// Changes made by this run.
    pub made: usize,
    /// Changes that were already in place.
    pub already: usize,
    /// Steps that could not be made, with why. Nothing was overwritten.
    pub failed: Vec<(PathBuf, String)>,
    /// Steps not made because a file is not what the preview took it for;
    /// each stays exactly as it is and is no part of this repair or its Undo.
    pub left: Vec<(PathBuf, String)>,
    pub conflicts: Vec<(PathBuf, PathBuf)>,
    /// Files the preview took as the same by their size that are not; both
    /// were kept.
    pub differed: usize,
    /// Of the pictures History had as skipped and no longer shows as waiting:
    /// those not touched because a same-size picture is at the wanted name,
    /// and the others, which needed nothing.
    pub same_size_there: usize,
    pub needed_nothing: usize,
}

const NOT_AS_SHOWN: &str = "it is not the file the preview showed; left as it is";
const NO_COPY: &str = "its copy is not in place; it stays";
const IN_THE_WAY: &str = "a different file is in its place; both are kept";

/// Whether `path` is known not to be the planned file: it can be read and is
/// another, or its folder can be read and it is not there. A file or folder
/// that cannot be read (a drive that went away) is not known to differ.
fn differs_for_good(path: &Path, sha256: &str) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => checksum(path).is_some_and(|sum| sum != sha256),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => path
            .parent()
            .is_some_and(|folder| std::fs::read_dir(folder).is_ok()),
        Err(_) => false,
    }
}

/// Whether the files show step `number` of `plan` as made.
fn shows(plan: &RepairPlan, number: usize) -> bool {
    let step = &plan.steps[number];
    let has = |path: &Path| checksum(path).as_deref() == Some(step.sha256.as_str());
    match step.kind {
        StepKind::GiveWay => step.quarantine.as_deref().is_some_and(has),
        _ => has(&step.to),
    }
}

/// The steps of a recorded `plan` that its record shows this repair made: one
/// it finished, or one it began whose result is there.
fn made_by_record(plan: &RepairPlan, record: &Path) -> BTreeSet<usize> {
    let text = std::fs::read_to_string(record).unwrap_or_default();
    let numbers = |mark: char| -> BTreeSet<usize> {
        text.lines()
            .filter_map(|line| line.strip_prefix(mark)?.parse().ok())
            .filter(|number| *number < plan.steps.len())
            .collect()
    };
    let (began, mut made) = (numbers('b'), numbers('d'));
    for number in began {
        let step = &plan.steps[number];
        if shows(plan, number) && (step.kind == StepKind::Copy || !there(&step.from)) {
            made.insert(number);
        }
    }
    made
}

/// What a run of a plan came to.
struct Run {
    report: RepairReport,
    /// The steps that are made now, by this run or before it.
    made: BTreeSet<usize>,
    /// Every step not made is one no later run of this plan can make.
    settled: bool,
}

/// `record` is the file that says which steps this repair itself started and
/// finished: a picture that merely looks like a step's result proves nothing.
fn carry_out(plan: &RepairPlan, record: &Path) -> Run {
    let mut report = RepairReport {
        conflicts: plan.conflicts.clone(),
        ..RepairReport::default()
    };
    let mut made = BTreeSet::new();
    let mut settled = true;
    let by_record = plan.recorded.then(|| made_by_record(plan, record));
    let shows = |number: usize| shows(plan, number);
    // A plan saved before there was a record is still read by what is there.
    let moved_on = |number: usize, path: &Path| {
        plan.steps[number + 1..]
            .iter()
            .any(|later| later.kind == StepKind::Move && later.from == path)
    };
    let reached = (!plan.recorded)
        .then(|| {
            (0..plan.steps.len())
                .rev()
                .find(|&n| shows(n) && !moved_on(n, &plan.steps[n].to))
        })
        .flatten();
    for (number, step) in plan.steps.iter().enumerate() {
        let done = match &by_record {
            Some(made) => made.contains(&number),
            None => {
                shows(number)
                    || reached.is_some_and(|last| number < last && moved_on(number, &step.to))
            }
        };
        if done {
            report.already += 1;
            made.insert(number);
            continue;
        }
        if checksum(&step.from).as_deref() != Some(step.sha256.as_str()) {
            settled &= differs_for_good(&step.from, &step.sha256);
            report
                .failed
                .push((step.from.clone(), NOT_AS_SHOWN.to_string()));
            continue;
        }
        let ready = match step.kind {
            StepKind::GiveWay if checksum(&step.to).as_deref() != Some(step.sha256.as_str()) => {
                settled &= differs_for_good(&step.to, &step.sha256);
                Err(NO_COPY)
            }
            StepKind::Copy | StepKind::Move if there(&step.to) => Err(IN_THE_WAY),
            _ => Ok(()),
        };
        if let Err(why) = ready {
            report.failed.push((step.from.clone(), why.to_string()));
            continue;
        }
        let result = note(record, 'b', number)
            .and_then(|()| match step.kind {
                StepKind::GiveWay => quarantine(step),
                StepKind::Copy => copy_new(&step.from, &step.to).map_err(|error| error.to_string()),
                StepKind::Move => {
                    rename_noreplace(&step.from, &step.to).map_err(|error| error.to_string())
                }
            })
            .and_then(|()| note(record, 'd', number));
        match result {
            Ok(()) => {
                report.made += 1;
                made.insert(number);
            }
            Err(why) => {
                // The drive or the record may be back later: run it again.
                settled = false;
                report.failed.push((step.from.clone(), why));
            }
        }
    }
    Run {
        report,
        made,
        settled,
    }
}

/// Takes out of `plan` every step that is not in `made`.
fn keep_made(plan: &mut RepairPlan, made: &BTreeSet<usize>) {
    let mut number = 0;
    plan.steps.retain(|_| {
        number += 1;
        made.contains(&(number - 1))
    });
}

/// Adds one line to the record, on disk before anything else happens.
fn note(record: &Path, mark: char, number: usize) -> Result<(), String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(record)
        .and_then(|mut file| {
            file.write_all(format!("{mark}{number}\n").as_bytes())?;
            file.sync_data()
        })
        .map_err(|error| format!("The repair could not be recorded: {error}"))
}

fn record_of(journal_dir: &Path, operation: &str) -> Result<PathBuf, String> {
    Ok(saved_at(journal_dir, operation)?.with_extension("picture-repair-ran"))
}

fn clear_record(journal_dir: &Path, operation: &str) -> Result<(), String> {
    match std::fs::remove_file(record_of(journal_dir, operation)?) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("The repair's record could not be cleared: {error}"))
        }
        _ => Ok(()),
    }
}

/// The steps in an order in which each can be done: a file gives way only
/// once its copy is in place, also where a later move puts it there.
fn in_doable_order(steps: Vec<Step>) -> Vec<Step> {
    let mut at: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    for step in &steps {
        for path in [&step.from, &step.to] {
            at.entry(path.clone()).or_insert_with(|| digest_of(path));
        }
    }
    let mut waiting: Vec<Option<Step>> = steps.into_iter().map(Some).collect();
    let mut order = Vec::with_capacity(waiting.len());
    let mut first = 0;
    loop {
        while waiting.get(first).is_some_and(Option::is_none) {
            first += 1;
        }
        let next = (first..waiting.len()).find(|&n| {
            let Some(step) = &waiting[n] else {
                return false;
            };
            let holds = |path: &Path| at.get(path).and_then(Option::as_ref) == Some(&step.sha256);
            let empty = |path: &Path| at.get(path).is_none_or(Option::is_none);
            holds(&step.from)
                && match step.kind {
                    StepKind::GiveWay => {
                        holds(&step.to)
                            && !waiting.iter().flatten().any(|other| {
                                other.kind == StepKind::Copy && other.from == step.from
                            })
                    }
                    StepKind::Copy | StepKind::Move => empty(&step.to),
                }
        });
        let Some(step) = next.and_then(|n| waiting[n].take()) else {
            break;
        };
        if step.kind != StepKind::Copy {
            at.insert(step.from.clone(), None);
        }
        if step.kind != StepKind::GiveWay {
            at.insert(step.to.clone(), Some(step.sha256.clone()));
        }
        order.push(step);
    }
    // What cannot be done in any order stays last and is reported.
    order.extend(waiting.into_iter().flatten());
    order
}

/// Moves a redundant original into its quarantine place, never over a file
/// there and never through a link.
fn quarantine(step: &Step) -> Result<(), String> {
    let Some(kept) = &step.quarantine else {
        return Err("it has no quarantine place; it stays".to_string());
    };
    let folders: Vec<&Path> = kept.ancestors().skip(1).take(2).collect();
    for folder in folders.into_iter().rev() {
        match std::fs::create_dir(folder) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
        if !std::fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
            return Err("the quarantine folder is not a plain folder; it stays".to_string());
        }
    }
    rename_noreplace(&step.from, kept).map_err(|error| error.to_string())
}

/// Every alternative picture a repair has kept: (the name, the file beside
/// it), from the saved repairs, for the artwork page to list and offer.
#[must_use]
pub fn alternatives_of(journal_dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let folder = super::playlist_follow::record_folder(journal_dir);
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<(PathBuf, PathBuf)> = entries
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|x| x == "picture-repair")
        })
        .filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok())
        .flat_map(|all: Vec<RepairPlan>| all)
        .flat_map(|plan| plan.alternatives)
        .filter(|(_, beside)| there(beside))
        .collect();
    found.sort();
    found.dedup();
    found
}

fn next_plan(
    journal_dir: &Path,
    operation: &str,
    approved: &Approved,
) -> Result<RepairPlan, String> {
    Ok(match saved_plan(journal_dir, operation)? {
        Some(plan) if !plan.finished => plan,
        _ => steps_of(
            operation,
            &list_pictures_approving(journal_dir, operation, approved),
        ),
    })
}

/// Repairs the pictures and manuals of the rename `operation`: finishes a
/// repair that was cut short, else does what is still outstanding as a further
/// repair with its own Undo. With nothing outstanding nothing is changed or
/// recorded.
pub fn repair(
    journal_dir: &Path,
    operation: &str,
    approved: &Approved,
) -> Result<RepairReport, String> {
    let mut plan = next_plan(journal_dir, operation, approved)?;
    if plan.steps.is_empty() {
        return Ok(RepairReport {
            conflicts: plan.conflicts,
            ..RepairReport::default()
        });
    }
    save(journal_dir, &plan)?;
    let run = carry_out(&plan, &record_of(journal_dir, operation)?);
    let mut report = run.report;
    if !report.failed.is_empty() && !run.settled {
        // Something may work on another run: the repair stays unfinished.
        return Ok(report);
    }
    // A step whose files are not what the preview took them for can never be
    // made as planned. It is left as it is, with why, and is no step of this
    // repair: the repair ends, its Undo takes back exactly what it made, and
    // a later preview plans afresh for what is still outstanding.
    report.left = std::mem::take(&mut report.failed);
    if !report.left.is_empty() {
        keep_made(&mut plan, &run.made);
        for (file, why) in &report.left {
            if !plan.left.iter().any(|(left, _)| left == file) {
                plan.left.push((file.clone(), why.clone()));
            }
        }
        plan.left.sort();
        save(journal_dir, &plan)?;
    }
    // Settled first: cut short here, the next run resumes this repair and
    // settles again.
    let dropped = settle::settle(journal_dir, &plan)?;
    let there: BTreeSet<&PathBuf> = plan.same_size_there.iter().collect();
    report.same_size_there = dropped.iter().filter(|file| there.contains(file)).count();
    report.needed_nothing = dropped.len() - report.same_size_there;
    plan.finished = true;
    save(journal_dir, &plan)?;
    Ok(report)
}

/// What a preview shows it will do, as one short value: the same files with
/// the same bytes going to the same places give the same fingerprint.
#[must_use]
pub fn fingerprint(plan: &RepairPlan) -> String {
    let mut said: Vec<String> = plan
        .steps
        .iter()
        .map(|step| serde_json::to_string(step).unwrap_or_default())
        .chain(plan.alternatives.iter().map(|pair| format!("{pair:?}")))
        .chain(plan.conflicts.iter().map(|pair| format!("{pair:?}")))
        .collect();
    said.sort();
    let mut hash = Sha256::new();
    hash.update(plan.operation.as_bytes());
    for one in said {
        hash.update(one.as_bytes());
        hash.update([0]);
    }
    hash.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The fingerprint of what a preview showed, without opening a file: what
/// goes where, and each file's size and change time.
fn fingerprint_listing(operation: &str, listing: &PictureListing) -> String {
    use std::os::unix::fs::MetadataExt;
    let state = |path: &Path| {
        std::fs::symlink_metadata(path)
            .map(|meta| (meta.len(), meta.ctime(), meta.ctime_nsec()))
            .ok()
    };
    let mut said: Vec<String> = listing
        .lines
        .iter()
        .map(|line| {
            format!(
                "{line:?} {:?} {:?}",
                state(&line.from),
                line.to.as_deref().and_then(state)
            )
        })
        .collect();
    said.sort();
    let mut hash = Sha256::new();
    hash.update(operation.as_bytes());
    for one in said {
        hash.update(one.as_bytes());
        hash.update([0]);
    }
    hash.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The fingerprint of what [`apply`] would do now.
pub fn preview_fingerprint(
    journal_dir: &Path,
    operation: &str,
    approved: &Approved,
) -> Result<String, String> {
    match saved_plan(journal_dir, operation)? {
        Some(plan) if !plan.finished => Ok(fingerprint(&plan)),
        _ => {
            let listing = list_pictures_by_size(journal_dir, operation, approved);
            Ok(fingerprint_listing(operation, &listing))
        }
    }
}

/// [`preview_fingerprint`] from a listing already made: one look, not two.
pub fn fingerprint_of(
    journal_dir: &Path,
    operation: &str,
    listing: &PictureListing,
) -> Result<String, String> {
    Ok(match saved_plan(journal_dir, operation)? {
        Some(plan) if !plan.finished => fingerprint(&plan),
        _ => fingerprint_listing(operation, listing),
    })
}

/// How many files the preview took as the same by their size that the
/// repair, reading them, does not.
fn differing(journal_dir: &Path, operation: &str, approved: &Approved) -> Result<usize, String> {
    if saved_plan(journal_dir, operation)?.is_some_and(|plan| !plan.finished) {
        return Ok(0);
    }
    let same = |listing: PictureListing| {
        listing
            .lines
            .into_iter()
            .filter(|line| matches!(line.action, Action::Reuse | Action::Duplicate))
            .map(|line| (line.from, line.to))
            .collect::<BTreeSet<_>>()
    };
    let shown = same(list_pictures_by_size(journal_dir, operation, approved));
    let read = same(list_pictures_approving(journal_dir, operation, approved));
    Ok(shown.difference(&read).count())
}

/// Whether anything that reads or writes these files is open.
fn may_change() -> Result<(), String> {
    crate::dat::rename_apply::writer_gate::check()?;
    if crate::es_de_gamelist_relink::es_de_may_be_running() {
        return Err("ES-DE is open. Close it first; nothing was changed.".to_string());
    }
    if crate::retroarch_playlist_relink::retroarch_is_running() {
        return Err("RetroArch is open. Close it first; nothing was changed.".to_string());
    }
    Ok(())
}

const BUSY: &str = "A rename is still being finished; try again shortly. Nothing was changed.";

/// [`repair`] as a person runs it: only what the preview with `expected`
/// showed, with no other writer at work.
pub fn apply(
    journal_dir: &Path,
    operation: &str,
    expected: &str,
    approved: &Approved,
) -> Result<RepairReport, String> {
    may_change()?;
    let _turn = super::playlist_follow::follow_turn(journal_dir).ok_or(BUSY)?;
    if preview_fingerprint(journal_dir, operation, approved)? != expected {
        return Err(
            "This is not what the preview showed (the files or the ticked folders have \
                    changed). Preview again; nothing was changed."
                .to_string(),
        );
    }
    let differed = differing(journal_dir, operation, approved)?;
    let mut report = repair(journal_dir, operation, approved)?;
    report.differed = differed;
    Ok(report)
}

/// [`undo`] as a person runs it.
pub fn take_back(journal_dir: &Path, operation: &str) -> Result<RepairReport, String> {
    may_change()?;
    let _turn = super::playlist_follow::follow_turn(journal_dir).ok_or(BUSY)?;
    undo(journal_dir, operation)
}

/// Takes back the latest repair of `operation`; earlier ones stay until it is
/// their turn. Puts back everything that repair made: moved files return to
/// their names, and a copy it made is removed only while it is still that copy.
pub fn undo(journal_dir: &Path, operation: &str) -> Result<RepairReport, String> {
    let mut all = rounds(journal_dir, operation)?;
    let Some(mut plan) = all.pop() else {
        return Ok(RepairReport::default());
    };
    if !plan.finished && plan.recorded {
        // A repair cut short: only what its record shows it made is put back.
        let made = made_by_record(&plan, &record_of(journal_dir, operation)?);
        keep_made(&mut plan, &made);
    } else if !plan.finished
        // One saved before there was a record is finished first: which of
        // its steps ran cannot be told from the files once two of them hold
        // the same bytes.
        && let Some((file, why)) = carry_out(&plan, &record_of(journal_dir, operation)?)
            .report
            .failed
            .first()
    {
        return Err(format!(
            "The interrupted repair could not be finished ({}: {why}), so nothing was \
             undone. Run the repair again until nothing fails, then Undo.",
            file.display()
        ));
    }
    let mut report = RepairReport::default();
    for step in plan.steps.iter().rev() {
        let has = |path: &Path| checksum(path).as_deref() == Some(step.sha256.as_str());
        if step.kind == StepKind::GiveWay {
            let kept = step.quarantine.as_deref();
            match kept {
                Some(kept) if has(kept) && !there(&step.from) => {
                    match rename_noreplace(kept, &step.from) {
                        Ok(()) => report.made += 1,
                        Err(why) => report.failed.push((kept.into(), why.to_string())),
                    }
                }
                // Never moved.
                _ if has(&step.from) => {}
                _ => {
                    let why = "it could not be taken back from quarantine";
                    report.failed.push((step.from.clone(), why.to_string()));
                }
            }
            continue;
        }
        if !has(&step.to) {
            // Never made, or a copy since changed (it stays). A moved or
            // taken file that is at neither place did not come back.
            if step.kind != StepKind::Copy && !has(&step.from) {
                let why = "it is no longer what the repair left; not put back";
                report.failed.push((step.from.clone(), why.to_string()));
            }
            continue;
        }
        let result = match step.kind {
            StepKind::GiveWay => continue,
            StepKind::Copy => std::fs::remove_file(&step.to).map_err(|error| error.to_string()),
            StepKind::Move => {
                rename_noreplace(&step.to, &step.from).map_err(|error| error.to_string())
            }
        };
        match result {
            Ok(()) => report.made += 1,
            Err(why) => report.failed.push((step.to.clone(), why)),
        }
    }
    if report.failed.is_empty() {
        if all.is_empty() {
            settle::unsettle(journal_dir, operation)?;
            std::fs::remove_file(saved_at(journal_dir, operation)?)
                .map_err(|error| format!("The saved repair could not be cleared: {error}"))?;
        } else {
            write_rounds(journal_dir, operation, &all)?;
        }
        clear_record(journal_dir, operation)?;
    }
    Ok(report)
}

/// Everything the repairs of one rename did, for one History entry and one
/// notice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairSummary {
    pub operation: String,
    /// Whether the latest repair got to its end.
    pub finished: bool,
    pub when: Option<u64>,
    /// The system's name, from the folders its files are in.
    pub system: Option<String>,
    pub moved: usize,
    pub copied: usize,
    /// Originals kept in recovery storage.
    pub recovered: usize,
    /// (why, files) of what the latest repair left where it is.
    pub left: Vec<(String, usize)>,
    pub conflicts: usize,
    /// Whether its notice has been put away.
    pub seen: bool,
    /// How many repairs it covers.
    pub rounds: usize,
}

/// One summary for each rename that has a saved repair, the newest first.
/// Reads only the records, never a game's drive.
#[must_use]
pub fn summaries(journal_dir: &Path) -> Vec<RepairSummary> {
    let folder = super::playlist_follow::record_folder(journal_dir);
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(operation) = name.strip_suffix(".picture-repair") else {
            continue;
        };
        let Ok(all) = rounds(journal_dir, operation) else {
            continue;
        };
        let Some(latest) = all.last() else {
            continue;
        };
        let count = |kind| {
            all.iter()
                .flat_map(|plan| &plan.steps)
                .filter(|step| step.kind == kind)
                .count()
        };
        let mut left: BTreeMap<String, usize> = BTreeMap::new();
        for (_, why) in &latest.left {
            *left.entry(why.clone()).or_default() += 1;
        }
        let system = latest.steps.first().and_then(|step| {
            let names: Vec<String> = step
                .from
                .ancestors()
                .skip(1)
                .filter_map(|above| above.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            crate::platform::detect::nearest_platform_folder(&names)
                .map(|(platform, _)| crate::platform::display_name_for(platform.id).to_owned())
        });
        let seen = std::fs::read_to_string(entry.path().with_extension("picture-repair-seen"))
            .is_ok_and(|text| text == all.len().to_string());
        found.push(RepairSummary {
            operation: operation.to_string(),
            finished: latest.finished,
            when: entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_secs()),
            system,
            moved: count(StepKind::Move),
            copied: count(StepKind::Copy),
            recovered: count(StepKind::GiveWay),
            left: left.into_iter().collect(),
            conflicts: latest.conflicts.len(),
            seen,
            rounds: all.len(),
        });
    }
    found.sort_by(|a, b| (b.when, &b.operation).cmp(&(a.when, &a.operation)));
    found
}

/// Puts the notice of this repair away for good; a further repair of the same
/// rename has a notice of its own.
pub fn mark_seen(journal_dir: &Path, summary: &RepairSummary) -> Result<(), String> {
    let path = saved_at(journal_dir, &summary.operation)?.with_extension("picture-repair-seen");
    std::fs::write(path, summary.rounds.to_string())
        .map_err(|error| format!("The notice could not be put away: {error}"))
}

mod settle;
#[cfg(test)]
mod tests;
