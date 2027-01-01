//! The one answer to "which files are copies of each other", for Clean Up
//! Library and for Duplicates alike. Read-only: nothing here deletes, moves or
//! merges anything.
//!
//! Every present game file is in at most one group and every group in exactly
//! one [`CopyKind`], so the figures add up. The one exception: of files that
//! are identical, the first may also stand for them in a group of the same
//! contents packed differently. The strongest evidence goes first: what the
//! byte-for-byte check and the disc check found ([`CopyEvidence`]), then the
//! saved catalogue checks, then file name and size.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::Result;
use crate::database::{Database, PresentFile};

/// What a group of files has in common.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CopyKind {
    /// Every byte is the same: read completely, or by the checksum of the
    /// whole file that a check saved ([`DuplicateGroup::by_checksum`]).
    #[default]
    Identical,
    /// The same checked game data inside files that are not the same.
    Container,
    /// One disc or cartridge in different file formats (CUE/BIN and CHD).
    DiscForm,
    /// One title in files that are not the same: another region, revision or
    /// version. Never copies of each other.
    Release,
    /// One release in several file formats that nothing proves to hold the
    /// same, or a playable copy beside its original.
    Format,
    /// Same file name and size, contents never compared.
    Unproven,
    /// Copies something needs exactly where they are.
    Protected,
}

impl CopyKind {
    pub const ALL: [CopyKind; 7] = [
        CopyKind::Identical,
        CopyKind::Container,
        CopyKind::DiscForm,
        CopyKind::Release,
        CopyKind::Format,
        CopyKind::Unproven,
        CopyKind::Protected,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Identical => "Identical files",
            Self::Container => "Same game contents, packed differently",
            Self::DiscForm => "Same disc in another format",
            Self::Release => "Different releases",
            Self::Format => "Different formats",
            Self::Unproven => "Maybe the same, not proven",
            Self::Protected => "Protected copies",
        }
    }
    pub fn meaning(self) -> &'static str {
        match self {
            Self::Identical => {
                "Every byte is the same. Find duplicates reads the files again before an extra copy can be moved to quarantine."
            }
            Self::Container => {
                "The game data is identical, but the files are not (for example a .zip and the unpacked game). All are kept; nothing is selected."
            }
            Self::DiscForm => {
                "Proven to hold the same disc or cartridge. Reviewed one by one, never moved together."
            }
            Self::Release => {
                "One title, but not the same file: another region, revision or version. All are kept."
            }
            Self::Format => {
                "One release in several file formats. Nothing proves that they hold the same. All are kept."
            }
            Self::Unproven => {
                "Only the file name and size agree. EmuWiz removes nothing on that alone."
            }
            Self::Protected => {
                "Something needs these exactly where they are. They are never offered."
            }
        }
    }
    /// Whether the extra files of such a group are stored needlessly.
    pub fn is_extra(self) -> bool {
        matches!(self, Self::Identical | Self::Container | Self::DiscForm)
    }
}

/// One group of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub kind: CopyKind,
    /// Path and size of each file, in path order.
    pub files: Vec<(PathBuf, u64)>,
    /// The system of the group's files (the first one that has one).
    pub system: Option<String>,
    /// Why a protected group is protected, or what connects kept versions.
    pub why: Option<String>,
    /// Known by the saved checksum of each whole file; not compared byte for
    /// byte yet.
    pub by_checksum: bool,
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

/// What the checks that read files found, as they stand now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyEvidence {
    /// The byte-for-byte check ran.
    pub compared: bool,
    /// Its groups; with why, when the group is protected.
    pub identical: Vec<(Vec<PathBuf>, Option<String>)>,
    /// One disc or cartridge in different formats.
    pub disc_forms: Vec<Vec<PathBuf>>,
    /// The same checked game contents in files that are not the same.
    pub packed: Vec<Vec<PathBuf>>,
    /// An original and the playable copy that was made from it, as recorded
    /// when it was made: versions of one game, both kept.
    pub playable_copies: Vec<(PathBuf, PathBuf)>,
    /// Where files were that are in quarantine now: the library still has
    /// them there, and they are no copies of anything any more.
    pub set_aside: std::collections::BTreeSet<PathBuf>,
}

/// One kind's figure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Figure {
    pub groups: usize,
    pub files: usize,
    pub extra_files: usize,
    pub extra_bytes: u64,
}

/// What is known of a file kept with a number and the file that had its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberedState {
    /// Found by the checks above to belong together, or apart.
    Known(CopyKind),
    /// Nothing has read both files yet.
    NotCompared,
    /// The file that had the name is not in the library any more.
    OtherGone,
}

impl NumberedState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Known(kind) => kind.label(),
            Self::NotCompared => "Not compared yet",
            Self::OtherGone => "The other file is no longer there",
        }
    }
}

/// A file kept with a number, with the file that had the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberedPair {
    pub path: PathBuf,
    pub beside: PathBuf,
    pub state: NumberedState,
}

/// Pure: what the evidence at hand says of each numbered file. Nothing is
/// read, and a number in a name proves nothing.
pub fn numbered_pairs(
    names: &[crate::database::NumberedName],
    files: &[PresentFile],
    groups: &[DuplicateGroup],
) -> Vec<NumberedPair> {
    let by_id: HashMap<i64, &PresentFile> = files.iter().map(|file| (file.id, file)).collect();
    let by_path: HashMap<&Path, &PresentFile> = files
        .iter()
        .map(|file| (file.path.as_path(), file))
        .collect();
    let mut groups_of: HashMap<&Path, Vec<usize>> = HashMap::new();
    for (index, group) in groups.iter().enumerate() {
        for (path, _) in &group.files {
            groups_of.entry(path.as_path()).or_default().push(index);
        }
    }
    names
        .iter()
        .filter_map(|name| {
            let own = by_id.get(&name.archive_id)?;
            // An entry follows its file; the path is for a file without one.
            let beside = match name.beside_archive_id {
                Some(id) => by_id.get(&id),
                None => by_path.get(name.beside_path.as_path()),
            }
            .filter(|beside| beside.id != own.id);
            let state = match beside {
                None => NumberedState::OtherGone,
                Some(beside) => {
                    let of = |file: &PresentFile| {
                        groups_of
                            .get(file.path.as_path())
                            .map_or(&[][..], Vec::as_slice)
                    };
                    let both = of(own)
                        .iter()
                        .find(|&&at| {
                            of(beside).contains(&at) && groups[at].kind != CopyKind::Unproven
                        })
                        .map(|&at| groups[at].kind);
                    let checked = |file: &PresentFile| {
                        file.checked_sha1.clone().filter(|sha1| !sha1.is_empty())
                    };
                    match (both, checked(own), checked(beside)) {
                        (Some(kind), _, _) => NumberedState::Known(kind),
                        (None, Some(a), Some(b)) if a == b => {
                            NumberedState::Known(CopyKind::Identical)
                        }
                        (None, Some(_), Some(_)) => NumberedState::Known(CopyKind::Release),
                        _ => NumberedState::NotCompared,
                    }
                }
            };
            Some(NumberedPair {
                path: own.path.clone(),
                beside: beside.map_or_else(|| name.beside_path.clone(), |file| file.path.clone()),
                state,
            })
        })
        .collect()
}

/// The files of the library that have to do with each other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateFiles {
    pub groups: Vec<DuplicateGroup>,
    /// Whether files were compared byte for byte; without it
    /// [`CopyKind::Identical`] holds only what saved checksums tell.
    pub compared: bool,
    /// Files a rename kept with a number, each beside the file that had the
    /// name. Listed apart: a pair may also be in one of the groups.
    pub numbered: Vec<NumberedPair>,
}

impl DuplicateFiles {
    pub fn of(&self, kind: CopyKind) -> impl Iterator<Item = &DuplicateGroup> {
        self.groups.iter().filter(move |group| group.kind == kind)
    }

    pub fn figure(&self, kind: CopyKind) -> Figure {
        self.of(kind).fold(Figure::default(), |sum, group| Figure {
            groups: sum.groups + 1,
            files: sum.files + group.files.len(),
            extra_files: sum.extra_files + group.extra_files(),
            extra_bytes: sum.extra_bytes + group.extra_bytes(),
        })
    }

    /// Per system, largest proven savings first. Groups with no system are
    /// listed as "Unknown system". Only what is stored needlessly, or may be.
    pub fn by_system(&self) -> Vec<SystemSavings> {
        let mut by: BTreeMap<String, SystemSavings> = BTreeMap::new();
        for group in &self.groups {
            if !group.kind.is_extra() && group.kind != CopyKind::Unproven {
                continue;
            }
            let system = group
                .system
                .clone()
                .unwrap_or_else(|| "Unknown system".to_owned());
            let entry = by.entry(system.clone()).or_insert_with(|| SystemSavings {
                system,
                ..SystemSavings::default()
            });
            if group.kind.is_extra() {
                entry.proven_files += group.extra_files();
                entry.proven_bytes += group.extra_bytes();
            } else {
                entry.unproven_files += group.extra_files();
                entry.unproven_bytes += group.extra_bytes();
            }
        }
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

/// Reads the library's present files and groups them. Records that are missing,
/// were replaced by a rename or belong to a folder no longer in the settings
/// are not among them. For a worker thread, never the window's.
pub fn find_duplicate_files(db: &Database, evidence: &CopyEvidence) -> Result<DuplicateFiles> {
    let mut files = db.present_files_for_duplicates()?;
    files.retain(|file| !evidence.set_aside.contains(&file.path));
    let mut evidence = evidence.clone();
    let same = crate::database::group_same_game_contents(&files, &db.verified_game_contents()?);
    evidence.packed.extend(
        same.into_iter()
            .map(|group| group.files.into_iter().map(|file| file.path).collect()),
    );
    let mut found = group_duplicates(&files, &evidence);
    found.numbered = numbered_pairs(&db.numbered_names()?, &files, &found.groups);
    Ok(found)
}

/// Systems whose file names are part of a set's identity: arcade sets depend
/// on each other by name, so identical ones are kept.
pub const SET_NAMED_SYSTEMS: &[&str] = &["Arcade", "NeoGeo"];

pub const ARCADE_KEPT: &str =
    "arcade sets depend on each other by file name, so identical sets are kept";

fn group(kind: CopyKind, files: &[&PresentFile], why: Option<String>) -> Option<DuplicateGroup> {
    let mut seen = HashSet::new();
    let mut listed: Vec<(PathBuf, u64)> = files
        .iter()
        .filter(|file| seen.insert(file.path.clone()))
        .map(|file| (file.path.clone(), file.size_bytes))
        .collect();
    listed.sort();
    let versions = matches!(kind, CopyKind::Release | CopyKind::Format);
    let arcade = !versions
        && files.iter().any(|file| {
            file.platform
                .as_deref()
                .is_some_and(|system| SET_NAMED_SYSTEMS.contains(&system))
        });
    let why = why.or_else(|| arcade.then(|| ARCADE_KEPT.to_owned()));
    let system = files.iter().find_map(|file| file.platform.clone());
    (listed.len() > 1).then_some(DuplicateGroup {
        kind: if why.is_some() && !versions {
            CopyKind::Protected
        } else {
            kind
        },
        files: listed,
        system,
        why,
        by_checksum: false,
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

/// The title without its tags, but with the disc or side a tag names: disc 1
/// and disc 2 are not two releases.
fn title_and_part(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let title = crate::save_library::state_names::plain_name(stem);
    if title.is_empty() {
        return None;
    }
    let part = stem
        .split(['(', '['])
        .skip(1)
        .map(|tag| tag.split([')', ']']).next().unwrap_or("").to_lowercase())
        .filter(|tag| {
            ["disc ", "disk ", "side ", "tape ", "part ", "cd "]
                .iter()
                .any(|word| tag.starts_with(word))
        })
        .collect::<Vec<_>>()
        .join("|");
    Some(format!("{title}|{part}"))
}

/// Pure: the groups among `files`, each file in one of them at most.
pub fn group_duplicates(files: &[PresentFile], evidence: &CopyEvidence) -> DuplicateFiles {
    let by_path: HashMap<&Path, &PresentFile> = files
        .iter()
        .map(|file| (file.path.as_path(), file))
        .collect();
    let mut taken: HashSet<&Path> = HashSet::new();
    let mut groups = Vec::new();
    let derived: Vec<(Vec<PathBuf>, String)> = evidence
        .playable_copies
        .iter()
        .map(|(original, copy)| {
            let name = original.file_name().unwrap_or_default().to_string_lossy();
            (
                vec![original.clone(), copy.clone()],
                format!("playable copy made from {name}; both are kept"),
            )
        })
        .collect();
    // What was read and compared. A copy that is gone since leaves its group.
    // An original and its playable copy go first: neither is then counted as
    // an extra copy of anything else.
    let read = derived
        .iter()
        .map(|(paths, why)| (CopyKind::Format, paths, Some(why.clone())))
        .chain(
            evidence
                .identical
                .iter()
                .map(|(paths, why)| (CopyKind::Identical, paths, why.clone())),
        )
        .chain(
            evidence
                .disc_forms
                .iter()
                .map(|paths| (CopyKind::DiscForm, paths, None)),
        );
    for (kind, paths, why) in read {
        let known: Vec<&PresentFile> = paths
            .iter()
            .filter_map(|path| by_path.get(path.as_path()).copied())
            .filter(|file| !taken.contains(file.path.as_path()))
            .collect();
        if let Some(found) = group(kind, &known, why) {
            taken.extend(known.iter().map(|file| file.path.as_path()));
            groups.push(found);
        }
    }
    // The same checksum of the whole file, as a check saved it.
    let mut by_sha1: BTreeMap<&str, Vec<&PresentFile>> = BTreeMap::new();
    for file in files.iter().filter(|f| !taken.contains(f.path.as_path())) {
        if let Some(sha1) = file.checked_sha1.as_deref().filter(|sha1| !sha1.is_empty()) {
            by_sha1.entry(sha1).or_default().push(file);
        }
    }
    for same in by_sha1.values().flat_map(|files| apart_by_title_id(files)) {
        if let Some(found) = group(CopyKind::Identical, &same, None) {
            taken.extend(same.iter().map(|file| file.path.as_path()));
            groups.push(DuplicateGroup {
                by_checksum: true,
                ..found
            });
        }
    }
    // The same game in files that differ. Identical files are in a group of
    // their own already: the first one stands for them here.
    let mut stands_for: HashMap<&Path, usize> = HashMap::new();
    for (index, found) in groups.iter().enumerate() {
        for (path, _) in &found.files {
            if let Some((path, _)) = by_path.get_key_value(path.as_path()) {
                stands_for.insert(path, index);
            }
        }
    }
    let mut packed = Vec::new();
    for paths in &evidence.packed {
        let known: Vec<&PresentFile> = paths
            .iter()
            .filter_map(|path| by_path.get(path.as_path()).copied())
            .collect();
        for same in apart_by_title_id(&known) {
            let mut seen = HashSet::new();
            let first: Vec<&PresentFile> = same
                .iter()
                .filter(|file| {
                    stands_for
                        .get(file.path.as_path())
                        .is_none_or(|index| seen.insert(*index))
                })
                .copied()
                .collect();
            if let Some(found) = group(CopyKind::Container, &first, None) {
                taken.extend(same.iter().map(|file| file.path.as_path()));
                packed.push(found);
            }
        }
    }
    groups.extend(packed);
    // Same name and size, nothing proven. Two checked files with different
    // contents are not copies.
    let mut by_name_size: BTreeMap<(&std::ffi::OsStr, u64), Vec<&PresentFile>> = BTreeMap::new();
    for file in files.iter().filter(|f| !taken.contains(f.path.as_path())) {
        if let Some(name) = file.path.file_name() {
            by_name_size
                .entry((name, file.size_bytes))
                .or_default()
                .push(file);
        }
    }
    for alike in by_name_size.values() {
        let checked: HashSet<&str> = alike
            .iter()
            .filter_map(|file| file.checked_sha1.as_deref())
            .collect();
        if checked.len() <= 1
            && let Some(found) = group(CopyKind::Unproven, alike, None)
        {
            taken.extend(alike.iter().map(|file| file.path.as_path()));
            groups.push(found);
        }
    }
    // One title of one system, each file checked, no two with one content.
    let mut by_title: BTreeMap<(&str, String), Vec<&PresentFile>> = BTreeMap::new();
    for file in files.iter().filter(|f| !taken.contains(f.path.as_path())) {
        if let (Some(system), Some(_), Some(title)) = (
            file.platform.as_deref(),
            file.checked_sha1.as_deref().filter(|sha1| !sha1.is_empty()),
            title_and_part(&file.path),
        ) {
            by_title.entry((system, title)).or_default().push(file);
        }
    }
    for releases in by_title.values().flat_map(|files| apart_by_title_id(files)) {
        let stems: HashSet<_> = releases.iter().map(|file| file.path.file_stem()).collect();
        let formats: HashSet<_> = releases
            .iter()
            .filter_map(|file| file.path.extension())
            .map(std::ffi::OsStr::to_ascii_lowercase)
            .collect();
        let kind = if stems.len() == 1 && formats.len() > 1 {
            CopyKind::Format
        } else {
            CopyKind::Release
        };
        groups.extend(group(kind, &releases, None));
    }
    DuplicateFiles {
        groups,
        compared: evidence.compared,
        numbered: Vec::new(),
    }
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

    fn count(found: &DuplicateFiles, kind: CopyKind) -> usize {
        found.figure(kind).groups
    }

    #[test]
    fn checked_copies_are_proven_and_same_name_and_size_only_unproven() {
        let files = [
            // One checksum of the whole file: the same file twice.
            file(1, "/g/tg16/1943 Kai (Japan).zip", 200, Some("aa")),
            file(2, "/new/PCE/1943 Kai (J).zip", 200, Some("aa")),
            // Same name and size, never checked: unproven.
            file(3, "/g/sms/Alex Kidd.zip", 50, None),
            file(4, "/new/SMS/Alex Kidd.zip", 50, None),
            // Same name and size, but checked to different contents: not copies.
            file(5, "/g/a/Game.zip", 10, Some("bb")),
            file(6, "/g/b/Game.zip", 10, Some("cc")),
            // Alone.
            file(7, "/g/c/Only.zip", 10, None),
        ];
        let found = group_duplicates(&files, &CopyEvidence::default());
        assert_eq!(count(&found, CopyKind::Identical), 1);
        assert_eq!(found.figure(CopyKind::Identical).extra_files, 1);
        assert_eq!(
            found.figure(CopyKind::Identical).extra_bytes,
            200,
            "all but one"
        );
        assert!(found.of(CopyKind::Identical).all(|group| group.by_checksum));
        assert_eq!(count(&found, CopyKind::Unproven), 1);
        assert_eq!(
            found.of(CopyKind::Unproven).next().unwrap().files,
            vec![
                (PathBuf::from("/g/sms/Alex Kidd.zip"), 50),
                (PathBuf::from("/new/SMS/Alex Kidd.zip"), 50)
            ]
        );
        assert_eq!(found.figure(CopyKind::Unproven).extra_bytes, 50);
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
        assert_eq!(
            group_duplicates(&files, &CopyEvidence::default()),
            DuplicateFiles::default()
        );
        // A second copy of the update itself is still a copy.
        let files = [
            file(1, base, 10, Some("aa")),
            file(2, update, 10, Some("aa")),
            file(3, again, 10, Some("aa")),
        ];
        let found = group_duplicates(&files, &CopyEvidence::default());
        assert_eq!(count(&found, CopyKind::Identical), 1, "{found:?}");
        assert!(
            found
                .of(CopyKind::Identical)
                .next()
                .unwrap()
                .files
                .iter()
                .all(|(path, _)| path.as_path() != Path::new(base))
        );
        // Files that state no kind are compared as before.
        let files = [
            file(1, "/g/Switch/Made Up Game.nsp", 10, Some("aa")),
            file(2, base, 10, Some("aa")),
        ];
        assert_eq!(
            group_duplicates(&files, &CopyEvidence::default())
                .figure(CopyKind::Identical)
                .extra_files,
            1
        );
    }

    #[test]
    fn a_file_in_a_proven_group_is_not_counted_again_by_name() {
        let files = [
            file(1, "/g/x/Same.zip", 10, Some("aa")),
            file(2, "/g/y/Same.zip", 10, Some("aa")),
            file(3, "/g/z/Same.zip", 10, None),
        ];
        let found = group_duplicates(&files, &CopyEvidence::default());
        assert_eq!(found.figure(CopyKind::Identical).extra_files, 1);
        assert!(
            count(&found, CopyKind::Unproven) == 0,
            "one unchecked file is no group: {found:?}"
        );
    }

    #[test]
    fn a_numbered_file_is_told_from_the_evidence_alone() {
        let files = [
            file(1, "/g/A.nes", 10, Some("a")),
            file(2, "/g/A (1).nes", 10, Some("a")),
            file(3, "/g/B.nes", 10, Some("b")),
            file(4, "/g/B (1).nes", 11, Some("c")),
            file(5, "/g/C.nes", 10, None),
            file(6, "/g/C (1).nes", 10, Some("d")),
            file(7, "/g/D (1).nes", 10, None),
            file(9, "/h/E renamed.nes", 10, Some("e")),
            file(8, "/g/E (1).nes", 10, Some("e")),
        ];
        let name = |archive_id, beside: &str, beside_archive_id| crate::database::NumberedName {
            archive_id,
            beside_path: beside.into(),
            beside_archive_id,
        };
        let names = [
            name(2, "/g/A.nes", Some(1)),
            name(4, "/g/B.nes", Some(3)),
            name(6, "/g/C.nes", None),
            name(7, "/g/D.nes", None),
            // The other file was renamed since: its entry leads to it.
            name(8, "/g/E.nes", Some(9)),
            // A numbered file that is gone itself is not listed.
            name(99, "/g/F.nes", None),
        ];
        let found = group_duplicates(&files, &CopyEvidence::default());
        let pairs = numbered_pairs(&names, &files, &found.groups);
        let states: Vec<_> = pairs.iter().map(|pair| pair.state).collect();
        assert_eq!(
            states,
            [
                NumberedState::Known(CopyKind::Identical),
                NumberedState::Known(CopyKind::Release),
                NumberedState::NotCompared,
                NumberedState::OtherGone,
                NumberedState::Known(CopyKind::Identical),
            ]
        );
        assert_eq!(pairs[4].beside, PathBuf::from("/h/E renamed.nes"));
        // Read completely: the strongest answer wins.
        let evidence = CopyEvidence {
            compared: true,
            identical: vec![(vec!["/g/C.nes".into(), "/g/C (1).nes".into()], None)],
            ..CopyEvidence::default()
        };
        let found = group_duplicates(&files, &evidence);
        let pairs = numbered_pairs(&names, &files, &found.groups);
        assert_eq!(pairs[2].state, NumberedState::Known(CopyKind::Identical));
    }

    #[test]
    fn one_file_listed_twice_is_no_duplicate() {
        let files = [
            file(1, "/g/x/Same.zip", 10, Some("aa")),
            file(2, "/g/x/Same.zip", 10, Some("aa")),
        ];
        assert_eq!(
            group_duplicates(&files, &CopyEvidence::default()),
            DuplicateFiles::default()
        );
    }

    #[test]
    fn savings_are_given_per_system_with_proven_apart_from_unproven() {
        let files = [
            file(1, "/g/bbc/3D Tanx (Europe).zip", 5232, Some("aa")),
            file(2, "/g/bbc/3D Tanx (1984)(DKtronics).zip", 5232, Some("aa")),
            file(3, "/g/sms/Alex Kidd.zip", 50, None),
            file(4, "/g/sms/x/Alex Kidd.zip", 50, None),
        ];
        let lines = group_duplicates(&files, &CopyEvidence::default()).by_system();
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

    /// Every kind once, every file in one group at most, and what a check read
    /// goes before what only names or saved checks say.
    #[test]
    fn seven_kinds_and_every_file_in_one_of_them() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let files = [
            file(1, "/g/sms/A.sms", 10, Some("aa")),
            file(2, "/h/sms/A.sms", 10, Some("aa")),
            // The same game once more, zipped, twice: identical to each other.
            file(3, "/g/sms/A.zip", 7, Some("a7")),
            file(4, "/h/sms/A.zip", 7, Some("a7")),
            file(5, "/g/psx/B.cue", 90, None),
            file(6, "/g/psx/B.chd", 40, None),
            file(7, "/g/sms/C (Europe).sms", 10, Some("c1")),
            file(8, "/g/sms/C (USA).sms", 10, Some("c2")),
            file(9, "/g/x/D.zip", 5, None),
            file(10, "/h/x/D.zip", 5, None),
            file(11, "/g/sms/E.sms", 3, None),
            file(12, "/h/sms/E.sms", 3, None),
            file(13, "/g/Arcade/pac.zip", 3, Some("ff")),
            file(14, "/h/Arcade/pac.zip", 3, Some("ff")),
            // Two disks of one game are not two releases.
            file(15, "/g/sms/F (Disk 1).sms", 1, Some("f1")),
            file(16, "/g/sms/F (Disk 2).sms", 1, Some("f2")),
            file(17, "/g/amiga/G.ipf", 9, None),
            file(18, "/g/amiga/G.adf", 8, None),
            // One release, two formats, nothing proven of what they hold.
            file(19, "/g/c64/H (Europe).tap", 5, Some("h1")),
            file(20, "/g/c64/H (Europe).d64", 6, Some("h2")),
        ];
        let evidence = CopyEvidence {
            compared: true,
            identical: vec![
                (paths(&["/g/sms/A.sms", "/h/sms/A.sms"]), None),
                (
                    paths(&["/g/sms/E.sms", "/h/sms/E.sms"]),
                    Some("a playlist names both".into()),
                ),
                // One of the two is gone since the check.
                (paths(&["/g/x/D.zip", "/gone/D.zip"]), None),
            ],
            // A pair recorded as made one from the other is never offered as
            // two forms of one disc.
            disc_forms: vec![
                paths(&["/g/psx/B.cue", "/g/psx/B.chd"]),
                paths(&["/g/amiga/G.ipf", "/g/amiga/G.adf"]),
            ],
            packed: vec![paths(&[
                "/g/sms/A.sms",
                "/g/sms/A.zip",
                "/h/sms/A.sms",
                "/h/sms/A.zip",
            ])],
            playable_copies: vec![("/g/amiga/G.ipf".into(), "/g/amiga/G.adf".into())],
            ..CopyEvidence::default()
        };
        let found = group_duplicates(&files, &evidence);
        assert!(found.compared);
        let figures = CopyKind::ALL.map(|kind| {
            let figure = found.figure(kind);
            (figure.groups, figure.files, figure.extra_files)
        });
        assert_eq!(
            figures,
            [
                (2, 4, 2),
                (1, 2, 1),
                (1, 2, 1),
                (1, 2, 1),
                (2, 4, 2),
                (1, 2, 1),
                (2, 4, 2)
            ],
            "{found:?}"
        );
        let mut seen = HashSet::new();
        let standing = |group: &&DuplicateGroup| group.kind != CopyKind::Container;
        for (path, _) in found
            .groups
            .iter()
            .filter(standing)
            .flat_map(|group| &group.files)
        {
            assert!(seen.insert(path.clone()), "{path:?} is counted twice");
        }
        assert!(
            found
                .of(CopyKind::Protected)
                .all(|group| group.why.is_some())
        );
        let packed = &found.of(CopyKind::Container).next().unwrap().files;
        assert_eq!(
            packed
                .iter()
                .map(|(path, _)| path.clone())
                .collect::<Vec<_>>(),
            paths(&["/g/sms/A.sms", "/g/sms/A.zip"]),
            "the first of the identical ones stands for them"
        );
        assert_eq!(found.figure(CopyKind::DiscForm).extra_bytes, 40);
    }

    #[test]
    fn an_original_with_a_twin_stays_with_its_playable_copy() {
        let files = [
            file(1, "/g/amiga/G.ipf", 9, Some("aa")),
            file(2, "/h/amiga/G.ipf", 9, Some("aa")),
            file(3, "/g/amiga/G.adf", 8, None),
        ];
        let evidence = CopyEvidence {
            compared: true,
            identical: vec![(vec!["/g/amiga/G.ipf".into(), "/h/amiga/G.ipf".into()], None)],
            playable_copies: vec![("/g/amiga/G.ipf".into(), "/g/amiga/G.adf".into())],
            ..CopyEvidence::default()
        };
        let found = group_duplicates(&files, &evidence);
        assert_eq!(found.groups.len(), 1, "{found:?}");
        let pair = &found.groups[0];
        assert_eq!(pair.kind, CopyKind::Format);
        let named: Vec<_> = pair.files.iter().map(|(path, _)| path.clone()).collect();
        assert_eq!(
            named,
            [PathBuf::from("/g/amiga/G.adf"), "/g/amiga/G.ipf".into()]
        );
        assert!(pair.why.as_ref().unwrap().contains("made from G.ipf"));
    }
}
