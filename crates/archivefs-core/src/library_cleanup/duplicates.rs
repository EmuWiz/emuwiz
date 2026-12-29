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
    /// The system of the group's files (the first one that has one).
    pub system: Option<String>,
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

    /// Per system, largest proven savings first. Groups with no system are
    /// listed as "Unknown system".
    pub fn by_system(&self) -> Vec<SystemSavings> {
        let mut by: BTreeMap<String, SystemSavings> = BTreeMap::new();
        let mut add = |group: &DuplicateGroup, proven: bool| {
            let system = group
                .system
                .clone()
                .unwrap_or_else(|| "Unknown system".to_owned());
            let entry = by.entry(system.clone()).or_insert_with(|| SystemSavings {
                system,
                ..SystemSavings::default()
            });
            if proven {
                entry.proven_files += group.extra_files();
                entry.proven_bytes += group.extra_bytes();
            } else {
                entry.unproven_files += group.extra_files();
                entry.unproven_bytes += group.extra_bytes();
            }
        };
        self.proven.iter().for_each(|group| add(group, true));
        self.unproven.iter().for_each(|group| add(group, false));
        let mut out: Vec<SystemSavings> = by.into_values().collect();
        out.sort_by(|a, b| {
            (b.proven_bytes, b.unproven_bytes)
                .cmp(&(a.proven_bytes, a.unproven_bytes))
                .then_with(|| a.system.cmp(&b.system))
        });
        out
    }
}

/// One system's line of [`DuplicateFiles::by_system`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemSavings {
    pub system: String,
    pub proven_files: usize,
    pub proven_bytes: u64,
    pub unproven_files: usize,
    pub unproven_bytes: u64,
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
    let system = files.iter().find_map(|file| file.platform.clone());
    (listed.len() > 1).then_some(DuplicateGroup {
        files: listed,
        system,
    })
}

/// `files` as they may be compared: Switch files whose names state different
/// title IDs (a base game, its update, its DLC) are never copies of each
/// other, whatever else is the same. Files that state none stay together with
/// the others unless those disagree, as nothing then says which they are.
fn apart_by_title_id<'a>(files: &[&'a PresentFile]) -> Vec<Vec<&'a PresentFile>> {
    let mut by_id: BTreeMap<u64, Vec<&PresentFile>> = BTreeMap::new();
    for file in files {
        if let Some(id) = crate::dat::rom_organisation::switch_kind::title_id_of(
            &file.path,
            file.platform.as_deref(),
        ) {
            by_id.entry(id).or_default().push(file);
        }
    }
    if by_id.len() > 1 {
        by_id.into_values().collect()
    } else {
        vec![files.to_vec()]
    }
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
    let proven: Vec<DuplicateGroup> = by_sha1
        .values()
        .flat_map(|files| apart_by_title_id(files))
        .filter_map(|files| group(&files))
        .collect();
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
            platform: path.split('/').nth(2).map(str::to_owned),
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
    fn a_switch_update_or_dlc_is_never_a_copy_of_its_base_game() {
        let base = "/g/Switch/Made Up Game [0100AAAAAAAA8000][v0].nsp";
        let update = "/g/Switch/Made Up Game [0100AAAAAAAA8800][v65536].nsp";
        let again = "/new/Switch/Made Up Game [0100AAAAAAAA8800][v65536].nsp";
        // Even where the checked contents are recorded as the same.
        let files = [
            file(1, base, 10, Some("aa")),
            file(2, update, 10, Some("aa")),
        ];
        assert_eq!(group_duplicates(&files), DuplicateFiles::default());
        // A second copy of the update itself is still a copy.
        let files = [
            file(1, base, 10, Some("aa")),
            file(2, update, 10, Some("aa")),
            file(3, again, 10, Some("aa")),
        ];
        let found = group_duplicates(&files);
        assert_eq!(found.proven.len(), 1, "{found:?}");
        assert!(
            found.proven[0]
                .files
                .iter()
                .all(|(path, _)| path.as_path() != Path::new(base))
        );
        // Files that state no kind are compared as before.
        let files = [
            file(1, "/g/Switch/Made Up Game.nsp", 10, Some("aa")),
            file(2, base, 10, Some("aa")),
        ];
        assert_eq!(group_duplicates(&files).proven_extra_files(), 1);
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

    #[test]
    fn savings_are_given_per_system_with_proven_apart_from_unproven() {
        let files = [
            file(1, "/g/bbc/3D Tanx (Europe).zip", 5232, Some("aa")),
            file(2, "/g/bbc/3D Tanx (1984)(DKtronics).zip", 5300, Some("aa")),
            file(3, "/g/sms/Alex Kidd.zip", 50, None),
            file(4, "/g/sms/x/Alex Kidd.zip", 50, None),
        ];
        let lines = group_duplicates(&files).by_system();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(
            (
                lines[0].system.as_str(),
                lines[0].proven_files,
                lines[0].proven_bytes
            ),
            ("bbc", 1, 5232)
        );
        assert_eq!(
            (
                lines[1].system.as_str(),
                lines[1].unproven_files,
                lines[1].unproven_bytes
            ),
            ("sms", 1, 50)
        );
    }
}
