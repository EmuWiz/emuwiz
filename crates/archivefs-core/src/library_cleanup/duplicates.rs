//! Clean Up Library's "Review duplicate files" and "Potential storage
//! savings": present game files that are copies of each other. Read-only,
//! and nothing here deletes, moves or merges anything: physical duplicate
//! removal is a separate, explicit action elsewhere (owner 2026-12-28).
//!
//! * **Proven**: two or more present files whose checked contents have the
//!   same SHA-1 (a current, verified check of that very file). The same game
//!   data, possibly in a different container (a .zip and a .7z of one ROM).
//! * **Unproven**: two or more present files with the same file name and
//!   size and no proof either way. Never called duplicates without the check.
//!
//! The savings are what removing all but one file of each group would free,
//! stated as potential, proven and unproven apart.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::Result;
use crate::database::{Database, PresentFile};

/// One group of files that are copies of each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// Path and size of each file, in path order.
    pub files: Vec<(PathBuf, u64)>,
}

impl DuplicateGroup {
    /// What all but the largest file of the group take up.
    pub fn extra_bytes(&self) -> u64 {
        let total: u64 = self.files.iter().map(|(_, size)| size).sum();
        let largest = self.files.iter().map(|(_, size)| *size).max().unwrap_or(0);
        total - largest
    }

    /// The files beyond the first.
    pub fn extra_files(&self) -> usize {
        self.files.len().saturating_sub(1)
    }
}

/// The duplicate files of the library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateFiles {
    pub proven: Vec<DuplicateGroup>,
    pub unproven: Vec<DuplicateGroup>,
}

impl DuplicateFiles {
    pub fn proven_extra_files(&self) -> usize {
        self.proven.iter().map(DuplicateGroup::extra_files).sum()
    }
    pub fn proven_extra_bytes(&self) -> u64 {
        self.proven.iter().map(DuplicateGroup::extra_bytes).sum()
    }
    pub fn unproven_extra_files(&self) -> usize {
        self.unproven.iter().map(DuplicateGroup::extra_files).sum()
    }
    pub fn unproven_extra_bytes(&self) -> u64 {
        self.unproven.iter().map(DuplicateGroup::extra_bytes).sum()
    }
}

/// Reads the library's present files and groups them.
pub fn find_duplicate_files(db: &Database) -> Result<DuplicateFiles> {
    Ok(group_duplicates(&db.present_files_for_duplicates()?))
}

fn group(files: &[&PresentFile]) -> Option<DuplicateGroup> {
    let mut seen = HashSet::new();
    let mut listed: Vec<(PathBuf, u64)> = files
        .iter()
        .filter(|file| seen.insert(file.path.clone()))
        .map(|file| (file.path.clone(), file.size_bytes))
        .collect();
    listed.sort();
    (listed.len() > 1).then_some(DuplicateGroup { files: listed })
}

/// Pure: the groups among `files`. A file in a proven group is never also
/// counted in an unproven one.
pub fn group_duplicates(files: &[PresentFile]) -> DuplicateFiles {
    let mut by_sha1: BTreeMap<&str, Vec<&PresentFile>> = BTreeMap::new();
    for file in files {
        if let Some(sha1) = file.checked_sha1.as_deref().filter(|sha1| !sha1.is_empty()) {
            by_sha1.entry(sha1).or_default().push(file);
        }
    }
    let proven: Vec<DuplicateGroup> = by_sha1.values().filter_map(|files| group(files)).collect();
    let in_proven: HashSet<&Path> = proven
        .iter()
        .flat_map(|group| group.files.iter().map(|(path, _)| path.as_path()))
        .collect();
    let mut by_name_size: BTreeMap<(&std::ffi::OsStr, u64), Vec<&PresentFile>> = BTreeMap::new();
    for file in files {
        if in_proven.contains(file.path.as_path()) {
            continue;
        }
        if let Some(name) = file.path.file_name() {
            by_name_size
                .entry((name, file.size_bytes))
                .or_default()
                .push(file);
        }
    }
    let unproven = by_name_size
        .values()
        // Two checked files with different contents are not copies.
        .filter(|files| {
            let checked: HashSet<&str> = files
                .iter()
                .filter_map(|file| file.checked_sha1.as_deref())
                .collect();
            checked.len() <= 1
        })
        .filter_map(|files| group(files))
        .collect();
    DuplicateFiles { proven, unproven }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: i64, path: &str, size: u64, sha1: Option<&str>) -> PresentFile {
        PresentFile {
            id,
            path: PathBuf::from(path),
            size_bytes: size,
            checked_sha1: sha1.map(str::to_owned),
        }
    }

    #[test]
    fn checked_copies_are_proven_and_same_name_and_size_only_unproven() {
        let files = [
            // The same ROM in two containers: proven by its checked contents.
            file(1, "/g/tg16/1943 Kai (Japan).zip", 300, Some("aa")),
            file(2, "/new/PCE/1943 Kai (Japan).7z", 200, Some("aa")),
            // Same name and size, never checked: unproven.
            file(3, "/g/sms/Alex Kidd.zip", 50, None),
            file(4, "/new/SMS/Alex Kidd.zip", 50, None),
            // Same name and size, but checked to different contents: not copies.
            file(5, "/g/a/Game.zip", 10, Some("bb")),
            file(6, "/g/b/Game.zip", 10, Some("cc")),
            // Alone.
            file(7, "/g/c/Only.zip", 10, None),
        ];
        let found = group_duplicates(&files);
        assert_eq!(found.proven.len(), 1);
        assert_eq!(found.proven_extra_files(), 1);
        assert_eq!(found.proven_extra_bytes(), 200, "all but the largest");
        assert_eq!(found.unproven.len(), 1);
        assert_eq!(
            found.unproven[0].files,
            vec![
                (PathBuf::from("/g/sms/Alex Kidd.zip"), 50),
                (PathBuf::from("/new/SMS/Alex Kidd.zip"), 50)
            ]
        );
        assert_eq!(found.unproven_extra_bytes(), 50);
    }

    #[test]
    fn a_file_in_a_proven_group_is_not_counted_again_by_name() {
        let files = [
            file(1, "/g/x/Same.zip", 10, Some("aa")),
            file(2, "/g/y/Same.zip", 10, Some("aa")),
            file(3, "/g/z/Same.zip", 10, None),
        ];
        let found = group_duplicates(&files);
        assert_eq!(found.proven_extra_files(), 1);
        assert!(
            found.unproven.is_empty(),
            "one unchecked file is no group: {found:?}"
        );
    }

    #[test]
    fn one_file_listed_twice_is_no_duplicate() {
        let files = [
            file(1, "/g/x/Same.zip", 10, Some("aa")),
            file(2, "/g/x/Same.zip", 10, Some("aa")),
        ];
        assert_eq!(group_duplicates(&files), DuplicateFiles::default());
    }
}
