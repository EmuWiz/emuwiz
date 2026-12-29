//! Old records whose very file EmuWiz's rename journals describe.
//!
//! A journal entry holds the file's own number on its drive (the inode), its
//! size and its date. Moving a file about on one drive changes none of them,
//! so an old record can be followed to where its file is now even when the
//! move itself was made outside EmuWiz. This says which record a file belongs
//! to and nothing about what the file is: no file is read, only looked at.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::relocation::{Basis, Match, Relocation, Row, same_hash};
use crate::bounded_paths::PathGate;
use crate::dat::rename_apply::applied_moves::RecordedFile;
use crate::{Database, Result};

/// One old record, and the present records of its recorded size and date.
struct Question {
    old: i64,
    old_path: PathBuf,
    file: RecordedFile,
    candidates: Vec<(i64, PathBuf)>,
}

/// Whether the record is of the file the journals describe: its own size and
/// date agree with theirs.
pub(crate) fn describes(file: &RecordedFile, size: Option<u64>, modified: Option<i64>) -> bool {
    size == Some(file.size) && modified == Some(file.modified)
}

/// Adds to `found.clear` every old record of a file the journals describe
/// that is, now, exactly one present record's file in the same game folder,
/// and takes it out of the uncertain groups. The old path must be gone, the
/// file must have one name only, and the two records must never have been
/// seen side by side (then one is a copy). A drive that does not answer
/// proves nothing.
pub(crate) fn add_proven(
    db: &Database,
    gate: &PathGate,
    rows: &[Row],
    active: &HashSet<i64>,
    roots: &HashMap<i64, PathBuf>,
    found: &mut Relocation,
) -> Result<()> {
    let files = crate::catalogue_supersession::recorded_files(db.path());
    if files.is_empty() {
        return Ok(());
    }
    let proven: HashSet<i64> = found
        .clear
        .iter()
        .filter(|m| m.basis.is_proof())
        .map(|m| m.old)
        .collect();
    let old = |row: &&Row| {
        row.missing
            && !row.installed
            && active.contains(&row.source_id)
            && !proven.contains(&row.id)
    };
    let mut present: HashMap<(i64, u64, i64), Vec<&Row>> = HashMap::new();
    for row in rows
        .iter()
        .filter(|row| !row.missing && !row.installed && active.contains(&row.source_id))
    {
        if let (Some(size), Some(modified)) = (row.size, row.modified) {
            present
                .entry((row.source_id, size, modified))
                .or_default()
                .push(row);
        }
    }
    let mut questions: HashMap<i64, Vec<Question>> = HashMap::new();
    for row in rows.iter().filter(old) {
        let Some(file) = files.get(&row.path) else {
            continue;
        };
        if file.inode == 0 || !describes(file, row.size, row.modified) {
            continue;
        }
        let Some(candidates) = present.get(&(row.source_id, file.size, file.modified)) else {
            continue;
        };
        questions.entry(row.source_id).or_default().push(Question {
            old: row.id,
            old_path: row.path.clone(),
            file: *file,
            candidates: candidates
                .iter()
                .filter(|twin| same_hash(&row.hashes, &twin.hashes) != Some(false))
                .map(|twin| (twin.id, twin.path.clone()))
                .collect(),
        });
    }
    let mut pairs = Vec::new();
    for (source, questions) in questions {
        let Some(root) = roots.get(&source).cloned() else {
            continue;
        };
        let folder = root.clone();
        let answer = gate.ask_while_progressing(&root, move |progress| {
            look(&folder, &questions, &mut || progress.tick())
        });
        pairs.extend(answer.unwrap_or_default());
    }
    pairs.sort_unstable();
    let mut matches = Vec::new();
    for (old, twin) in pairs {
        if !super::folders::separate_copy(db, old, twin)? {
            matches.push(Match {
                old,
                twin,
                basis: Basis::SameRecordedFile,
            });
        }
    }
    let added: HashSet<i64> = matches.iter().map(|m| m.old).collect();
    found.clear.retain(|m| !added.contains(&m.old));
    found.clear.append(&mut matches);
    found.ambiguous.retain(|(old, _)| !added.contains(old));
    found.name_size_only.retain(|(old, _)| !added.contains(old));
    found.no_twin.retain(|old| !added.contains(old));
    Ok(())
}

/// The questions with exactly one answer: `(old, present)`.
#[cfg(unix)]
fn look(
    folder: &std::path::Path,
    questions: &[Question],
    tick: &mut dyn FnMut(),
) -> Vec<(i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let Ok(drive) = std::fs::metadata(folder).map(|meta| meta.dev()) else {
        return Vec::new();
    };
    // Several old records can lead to one file: each is looked at once.
    let mut seen: HashMap<&std::path::Path, Option<RecordedFile>> = HashMap::new();
    let mut out = Vec::new();
    for question in questions {
        tick();
        if !question
            .old_path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            continue;
        }
        let mut same = Vec::new();
        for (id, path) in &question.candidates {
            let now = *seen.entry(path.as_path()).or_insert_with(|| {
                tick();
                let meta = path.symlink_metadata().ok()?;
                (meta.is_file() && meta.dev() == drive && meta.nlink() == 1).then(|| RecordedFile {
                    inode: meta.ino(),
                    size: meta.size(),
                    modified: meta.mtime(),
                })
            });
            if now == Some(question.file) {
                same.push(*id);
            }
        }
        if let [only] = same.as_slice() {
            out.push((question.old, *only));
        }
    }
    out
}

#[cfg(not(unix))]
fn look(_: &std::path::Path, _: &[Question], _: &mut dyn FnMut()) -> Vec<(i64, i64)> {
    Vec::new()
}

#[cfg(test)]
#[path = "recorded_files_tests.rs"]
mod tests;
