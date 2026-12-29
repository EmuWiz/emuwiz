//! Why old records are kept: each one counted under the one thing the records
//! say about it, so a large number of old records can be understood. Reads
//! the records only, no file.

use std::collections::{HashMap, HashSet};

use super::relocation::Row;
use crate::{Database, Result};

/// Old records a clean-up leaves as they are, by the first reason that fits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeptReasons {
    /// The file is part of an arcade game now listed as one folder.
    pub part_of_a_game: usize,
    /// One present game has the same name, size and date.
    pub same_name_size_date: usize,
    /// The same, but both were in the library side by side for a time.
    pub was_a_copy: usize,
    /// One present game has the same name, size and date, and the date is
    /// the one some archive tools give every file: it says nothing.
    pub common_date: usize,
    /// Several present games have the same name and size.
    pub several: usize,
    /// One present game has the same name and size, and another date.
    pub other_date: usize,
    /// Only games of another name have the same size and date.
    pub other_name: usize,
    /// Nothing in the library compares.
    pub nothing_like_it: usize,
}

impl KeptReasons {
    #[must_use]
    pub fn total(&self) -> usize {
        self.part_of_a_game
            + self.same_name_size_date
            + self.was_a_copy
            + self.common_date
            + self.several
            + self.other_date
            + self.other_name
            + self.nothing_like_it
    }
}

/// TorrentZip and tools like it date every archive 24 December 1996, in the
/// time zone of the computer that wrote it.
const fn common_date(modified: i64) -> bool {
    851_299_200 <= modified && modified <= 851_558_400
}

/// Counts the old records of `rows` (missing, or of a folder taken out of the
/// library) that are not in `settled`.
pub(super) fn count(
    db: &Database,
    rows: &[Row],
    active: &HashSet<i64>,
    settled: &HashSet<i64>,
) -> Result<KeptReasons> {
    let is_old = |row: &Row| row.missing || !active.contains(&row.source_id);
    let mut by_name: HashMap<(&std::ffi::OsStr, u64), Vec<&Row>> = HashMap::new();
    let mut by_date: HashSet<(u64, i64)> = HashSet::new();
    let mut paths: HashSet<&std::path::Path> = HashSet::new();
    for row in rows.iter().filter(|row| !row.installed && !is_old(row)) {
        paths.insert(row.path.as_path());
        let (Some(name), Some(size)) = (row.path.file_name(), row.size) else {
            continue;
        };
        by_name.entry((name, size)).or_default().push(row);
        if let Some(modified) = row.modified {
            by_date.insert((size, modified));
        }
    }
    let mut out = KeptReasons::default();
    for old in rows
        .iter()
        .filter(|row| !row.installed && is_old(row) && !settled.contains(&row.id))
    {
        if old
            .path
            .parent()
            .is_some_and(|folder| paths.contains(folder))
        {
            out.part_of_a_game += 1;
            continue;
        }
        let named = match (old.path.file_name(), old.size) {
            (Some(name), Some(size)) => by_name.get(&(name, size)).map(Vec::as_slice),
            _ => None,
        }
        .unwrap_or_default();
        let dated: Vec<&&Row> = named
            .iter()
            .filter(|twin| old.modified.is_some() && twin.modified == old.modified)
            .collect();
        match (dated.as_slice(), named) {
            ([twin], _) => {
                if old.modified.is_some_and(common_date) {
                    out.common_date += 1;
                } else if super::folders::separate_copy(db, old.id, twin.id)? {
                    out.was_a_copy += 1;
                } else {
                    out.same_name_size_date += 1;
                }
            }
            ([], [_]) => out.other_date += 1,
            ([], []) => {
                let alike = old.size.zip(old.modified);
                if alike.is_some_and(|alike| by_date.contains(&alike)) {
                    out.other_name += 1;
                } else {
                    out.nothing_like_it += 1;
                }
            }
            _ => out.several += 1,
        }
    }
    Ok(out)
}
