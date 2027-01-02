//! Which old catalogue rows are confidently represented by a current row.
//!
//! A library that was reorganised leaves rows at their old paths flagged
//! missing next to rows for the same files at their new paths. This module
//! derives, from rows already in the catalogue and from EmuWiz's own applied
//! rename journals, which missing rows are *superseded* by exactly one current
//! row. It is pure: it reads no file, writes nothing and deletes nothing, so the
//! historical rows stay in the database as provenance and callers decide how
//! to present them.
//!
//! Only strong evidence supersedes a row (first match wins):
//!
//! 1. an applied rename journal entry from the old path to a current row;
//! 2. an old raw arcade member whose parent folder is a current arcade set row;
//! 3. the same file name and the same size as exactly one current row;
//! 4. a path that differs only by letter case from exactly one current row of
//!    the same size;
//! 5. no current row with the same file name, but exactly one with the same
//!    extension, the same size and the same name once case and punctuation are
//!    ignored.
//!
//! A row from a configured source is only compared inside its own source folder.
//! A row from a source that is no longer configured (an old library location) is
//! compared with every current row, and then both platforms must be known and equal.
//! Journal links excepted, two known platforms must agree, and anything ambiguous - several candidates,
//! the same title alone, a different size - is left unresolved so it keeps
//! appearing, and counting, as an ordinary row. The one exception is
//! [`retire_absent_old_location_rows`]: an unresolved row of a source that is no
//! longer configured, whose old path is confirmed absent, is reported as
//! retired (with whether a same-named copy exists) so it is not listed as a
//! live game. It is never deleted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::PersistedArchive;

const MAX_JOURNAL_HOPS: usize = 8;
const ARCADE_SET_KIND: &str = "arcade_set_directory";

/// Why a row is considered superseded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SupersessionEvidence {
    /// EmuWiz's own applied rename journal moved the file to the current path.
    JournalRename,
    /// A raw member of an arcade set that is now catalogued as one set.
    ArcadeSetMember,
    /// Same file name and size as exactly one current row.
    SameNameAndSize,
    /// The same file name and size, recorded for another system: more than a
    /// name, so it is kept for review, but not a likely move either.
    SameNameAndSizeOtherSystem,
    /// Same path apart from letter case, same size, one current row.
    CaseOnlyDifference,
    /// Same extension and size, same name ignoring case and punctuation, and no
    /// current row with the exact file name.
    NormalisedNameAndSize,
    /// The whole folder has another name now (several of its files are there
    /// under their old names, at their old sizes), and there EmuWiz renamed a
    /// file of this name into a current row of the same size.
    FolderThenJournalRename,
    /// EmuWiz renamed a file of this name at another path into a current row.
    /// Never proof: the file there may be another copy. Given only by
    /// [`successors`], never by [`derive_supersessions`].
    NameInRenameHistory,
    /// The same stored checksum: the same file.
    SameStoredChecksum,
    /// The same file name only (another size or system).
    NameOnly,
    /// A file name many games share ("Disk 1.zip"): says nothing by itself.
    CommonNameOnly,
    /// Stored checksums differ: another file with the same name.
    ChecksumsDiffer,
}

impl SupersessionEvidence {
    /// Plain-language reason for Advanced details.
    pub fn describe(self) -> &'static str {
        match self {
            Self::JournalRename => "EmuWiz's own rename history records the move",
            Self::ArcadeSetMember => "this file is now part of an arcade game set",
            Self::SameNameAndSize => "the same file name and size exist at the new location",
            Self::SameNameAndSizeOtherSystem => {
                "the same file name and size exist elsewhere, recorded for another system"
            }
            Self::CaseOnlyDifference => "the same file exists with different capital letters",
            Self::NormalisedNameAndSize => {
                "the same size and a matching name exist at the new location"
            }
            Self::FolderThenJournalRename => {
                "its folder has another name now, and EmuWiz's own rename history records its new name there"
            }
            Self::NameInRenameHistory => {
                "EmuWiz renamed a file of this name in another folder into a listed file of the same size and system"
            }
            Self::SameStoredChecksum => "the same stored checksum",
            Self::NameOnly => "the same file name only, at another size or for another system",
            Self::CommonNameOnly => "only a file name many games share",
            Self::ChecksumsDiffer => "the stored checksums differ",
        }
    }
}

/// An old row and the one current row that replaces it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Supersession {
    pub old_id: i64,
    pub current_id: i64,
    pub evidence: SupersessionEvidence,
}

/// The `(old path, new path)` of every applied move recorded by the rename
/// journals in `dir`. Unreadable journals are skipped here (they are reported
/// by the History pages), and nothing is modified. Only a journal that changed
/// since the last call is read again.
pub fn applied_renames_from_journals(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    journal_folders(dir)
        .iter()
        .flat_map(|dir| crate::dat::rename_apply::applied_moves::applied_moves(dir))
        .collect()
}

/// [`applied_renames_from_journals`] in the order the moves were made: where a
/// file is after several of them depends on it.
pub(crate) fn applied_renames_in_order(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    crate::dat::rename_apply::applied_moves::applied_moves_in_order(&journal_folders(dir))
}

/// Until the answer is dropped, this thread reads each folder of rename
/// journals once and answers from that: for one look or one clean-up, which
/// asks for the history many times. Every change to a record is still checked
/// against the library itself when it is written.
pub(crate) fn read_journals_once() -> crate::dat::rename_apply::applied_moves::ReadOnce {
    crate::dat::rename_apply::applied_moves::ReadOnce::start()
}

/// `dir` and, beside the sealed journal folder, the one used before seals
/// existed: what EmuWiz moved then is still where the files went. Its
/// journals are only ever read.
fn journal_folders(dir: &Path) -> Vec<PathBuf> {
    use crate::dat::rename_apply::{
        LEGACY_RENAME_TRANSACTIONS_DIRECTORY, RENAME_TRANSACTIONS_DIRECTORY,
    };
    let older = (dir.file_name() == Some(OsStr::new(RENAME_TRANSACTIONS_DIRECTORY)))
        .then(|| dir.with_file_name(LEGACY_RENAME_TRANSACTIONS_DIRECTORY));
    std::iter::once(dir.to_path_buf()).chain(older).collect()
}

/// The files the rename journals beside the library at `database_path`
/// describe, by the paths they had.
pub(crate) fn recorded_files(
    database_path: &Path,
) -> HashMap<PathBuf, crate::dat::rename_apply::applied_moves::RecordedFile> {
    database_path
        .parent()
        .map(|dir| {
            crate::dat::rename_apply::applied_moves::recorded_files(&journal_folders(
                &dir.join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
            ))
        })
        .unwrap_or_default()
}

/// The applied moves the rename journals RECORD, read without looking at any
/// drive (nothing about where the folders are now was checked). For showing
/// the Library sooner only: it deliberately offers nothing a writing path
/// accepts. [`applied_renames_from_journals`] is the checked answer and
/// replaces it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordedRenames(Vec<(PathBuf, PathBuf)>);

impl RecordedRenames {
    /// What to hide on screen until the checked answer is in.
    pub fn for_display(&self) -> &[(PathBuf, PathBuf)] {
        &self.0
    }
}

/// [`applied_renames_from_journals`] from the journals' own records, with no
/// drive looked at: see [`RecordedRenames`].
pub fn applied_renames_recorded(dir: &Path) -> RecordedRenames {
    let _unchecked = crate::dat::rename_apply::journal::display_read::DisplayRead::records_only();
    RecordedRenames(applied_renames_from_journals(dir))
}

/// The applied moves to show the Library by: checked as
/// [`applied_renames_from_journals`] checks them, except that a drive that did
/// not answer in time changes nothing. A busy or sleeping drive is no reason
/// to list every renamed game a second time as missing; a folder that is
/// known to be redirected still holds its records back.
pub fn applied_renames_shown(dir: &Path) -> RecordedRenames {
    let read = crate::dat::rename_apply::journal::display_read::DisplayRead::silent_as_recorded();
    let renames = applied_renames_from_journals(dir);
    log::debug!(
        "library: renames checked, {} folders looked at",
        read.folders_looked_at()
    );
    RecordedRenames(renames)
}

fn is_missing(archive: &PersistedArchive) -> bool {
    archive.last_verified_missing_at.is_some()
}

fn file_name(archive: &PersistedArchive) -> &OsStr {
    archive
        .relative_path
        .file_name()
        .unwrap_or_else(|| archive.relative_path.as_os_str())
}

fn extension_lower(archive: &PersistedArchive) -> String {
    archive
        .relative_path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn normalised_stem(archive: &PersistedArchive) -> String {
    let name = file_name(archive).to_string_lossy().to_lowercase();
    let stem = match name.rsplit_once('.') {
        Some((stem, _)) => stem,
        None => name.as_str(),
    };
    stem.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Two known platforms must agree; an unknown one does not conflict.
fn platforms_compatible(old: &PersistedArchive, current: &PersistedArchive) -> bool {
    let canonical = |platform: &Option<String>| {
        platform
            .as_deref()
            .map(str::trim)
            .filter(|platform| !platform.is_empty())
            .map(|platform| {
                crate::canonical_platform_for_alias(platform)
                    .unwrap_or(platform)
                    .to_lowercase()
            })
    };
    match (canonical(&old.platform), canonical(&current.platform)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Whether the row's system is known at all.
fn system_known(archive: &PersistedArchive) -> bool {
    archive
        .platform
        .as_deref()
        .is_some_and(|platform| !platform.trim().is_empty())
}

/// Both platforms known and equal (used when crossing source folders).
fn platforms_known_equal(old: &PersistedArchive, current: &PersistedArchive) -> bool {
    let canonical = |platform: &Option<String>| {
        platform
            .as_deref()
            .map(str::trim)
            .filter(|platform| !platform.is_empty())
            .map(|platform| {
                crate::canonical_platform_for_alias(platform)
                    .unwrap_or(platform)
                    .to_lowercase()
            })
    };
    matches!((canonical(&old.platform), canonical(&current.platform)), (Some(a), Some(b)) if a == b)
}

fn single<T: Copy>(candidates: &[T]) -> Option<T> {
    (candidates.len() == 1).then(|| candidates[0])
}

/// Derives, deterministically and without side effects, which old rows are
/// superseded by exactly one current row. A row is *old* when it is flagged
/// missing or belongs to a source that is no longer configured
/// (`configured_sources`; `None` treats every source as configured); a row is
/// *current* when it is neither. `renames` are applied moves from
/// [`applied_renames_from_journals`] (pass an empty slice for none).
pub fn derive_supersessions(
    archives: &[PersistedArchive],
    renames: &[(PathBuf, PathBuf)],
    configured_sources: Option<&HashSet<i64>>,
) -> BTreeMap<i64, Supersession> {
    let configured = |archive: &PersistedArchive| {
        configured_sources.is_none_or(|sources| sources.contains(&archive.source_folder_id))
    };
    let is_old = |archive: &PersistedArchive| is_missing(archive) || !configured(archive);
    // No row can be superseded unless it is old. Avoid building several
    // full-catalogue path/name indexes for the common all-current snapshot.
    if !archives.iter().any(is_old) {
        return BTreeMap::new();
    }
    let current: Vec<&PersistedArchive> = archives.iter().filter(|a| !is_old(a)).collect();
    let by_absolute: HashMap<&Path, &PersistedArchive> = current
        .iter()
        .map(|archive| (archive.absolute_path.as_path(), *archive))
        .collect();
    let mut by_name: HashMap<(i64, &OsStr), Vec<&PersistedArchive>> = HashMap::new();
    let mut by_lower_path: HashMap<(i64, String), Vec<&PersistedArchive>> = HashMap::new();
    let mut by_norm: HashMap<(i64, String), Vec<&PersistedArchive>> = HashMap::new();
    let mut name_any: HashMap<&OsStr, Vec<&PersistedArchive>> = HashMap::new();
    let mut norm_any: HashMap<String, Vec<&PersistedArchive>> = HashMap::new();
    let mut arcade_sets: HashMap<(i64, &Path), &PersistedArchive> = HashMap::new();
    for archive in &current {
        by_name
            .entry((archive.source_folder_id, file_name(archive)))
            .or_default()
            .push(archive);
        by_lower_path
            .entry((
                archive.source_folder_id,
                archive.relative_path.to_string_lossy().to_lowercase(),
            ))
            .or_default()
            .push(archive);
        by_norm
            .entry((archive.source_folder_id, normalised_stem(archive)))
            .or_default()
            .push(archive);
        name_any
            .entry(file_name(archive))
            .or_default()
            .push(archive);
        norm_any
            .entry(normalised_stem(archive))
            .or_default()
            .push(archive);
        if archive.archive_kind == ARCADE_SET_KIND {
            arcade_sets.insert(
                (archive.source_folder_id, archive.relative_path.as_path()),
                archive,
            );
        }
    }

    let moves = RenameMoves::new(renames);
    let journal_target = |start: &Path| -> Option<&PersistedArchive> {
        moves
            .destination(start, |at| by_absolute.contains_key(at))
            .and_then(|at| by_absolute.get(at).copied())
    };

    let mut result = BTreeMap::new();
    for old in archives.iter().filter(|a| is_old(a)) {
        let source = old.source_folder_id;
        // A row from a source that is no longer configured is compared with
        // every current row; any other row only with its own source.
        let cross = !configured(old);
        let compatible = |c: &PersistedArchive| {
            if cross {
                platforms_known_equal(old, c)
            } else {
                platforms_compatible(old, c)
            }
        };
        let exact_name: Vec<&PersistedArchive> = if cross {
            name_any.get(file_name(old)).cloned().unwrap_or_default()
        } else {
            by_name
                .get(&(source, file_name(old)))
                .cloned()
                .unwrap_or_default()
        };
        let found = journal_target(&old.absolute_path)
            .filter(|current| current.id != old.id && compatible(current))
            .map(|current| (current, SupersessionEvidence::JournalRename))
            .or_else(|| {
                if cross || old.archive_kind == ARCADE_SET_KIND {
                    return None;
                }
                let parent = old.relative_path.parent()?;
                arcade_sets
                    .get(&(source, parent))
                    .map(|set| (*set, SupersessionEvidence::ArcadeSetMember))
            })
            .or_else(|| {
                let size = old.size_bytes?;
                let same_size: Vec<&PersistedArchive> = exact_name
                    .iter()
                    .copied()
                    .filter(|c| c.size_bytes == Some(size) && compatible(c))
                    .collect();
                single(&same_size).map(|c| (c, SupersessionEvidence::SameNameAndSize))
            })
            .or_else(|| {
                if cross {
                    return None;
                }
                let size = old.size_bytes?;
                let key = (source, old.relative_path.to_string_lossy().to_lowercase());
                let same_path: Vec<&PersistedArchive> = by_lower_path
                    .get(&key)
                    .map(Vec::as_slice)
                    .unwrap_or(&[])
                    .iter()
                    .copied()
                    .filter(|c| c.size_bytes == Some(size) && compatible(c))
                    .collect();
                single(&same_path).map(|c| (c, SupersessionEvidence::CaseOnlyDifference))
            })
            .or_else(|| {
                let size = old.size_bytes?;
                // Any current row with the exact name (whatever its size) makes
                // the match ambiguous rather than "strong".
                if !exact_name.is_empty() {
                    return None;
                }
                let norm = normalised_stem(old);
                if norm.is_empty() {
                    return None;
                }
                let ext = extension_lower(old);
                let pool: &[&PersistedArchive] = if cross {
                    norm_any.get(&norm).map(Vec::as_slice).unwrap_or(&[])
                } else {
                    by_norm
                        .get(&(source, norm))
                        .map(Vec::as_slice)
                        .unwrap_or(&[])
                };
                let similar: Vec<&PersistedArchive> = pool
                    .iter()
                    .copied()
                    .filter(|c| {
                        c.size_bytes == Some(size) && extension_lower(c) == ext && compatible(c)
                    })
                    .collect();
                single(&similar).map(|c| (c, SupersessionEvidence::NormalisedNameAndSize))
            });
        if let Some((current, evidence)) = found
            && current.id != old.id
        {
            result.insert(
                old.id,
                Supersession {
                    old_id: old.id,
                    current_id: current.id,
                    evidence,
                },
            );
        }
    }
    let renamed = through_renamed_folders(archives, &result, &is_old, &configured, &journal_target);
    result.extend(renamed);
    result
}

/// The links of [`derive_supersessions`] by which an old row may be left out
/// of a list of games. A path can hold another game later: a recorded rename
/// of that path hides a row only when nothing the two rows say of their file
/// (size, date) differs. The others stay listed as what they are, while
/// everything that could remove a record goes on holding them back.
pub fn hiding_supersessions(
    archives: &[PersistedArchive],
    renames: &[(PathBuf, PathBuf)],
    configured_sources: Option<&HashSet<i64>>,
) -> BTreeMap<i64, Supersession> {
    let mut links = derive_supersessions(archives, renames, configured_sources);
    let by_id: HashMap<i64, &PersistedArchive> = archives.iter().map(|a| (a.id, a)).collect();
    fn differ<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
        matches!((a, b), (Some(a), Some(b)) if a != b)
    }
    links.retain(|_, link| {
        if !matches!(
            link.evidence,
            SupersessionEvidence::JournalRename | SupersessionEvidence::FolderThenJournalRename
        ) {
            return true;
        }
        let (Some(old), Some(current)) = (by_id.get(&link.old_id), by_id.get(&link.current_id))
        else {
            return false;
        };
        !differ(old.size_bytes, current.size_bytes)
            && !differ(
                old.modified_time_unix_seconds,
                current.modified_time_unix_seconds,
            )
    });
    links
}

/// How many files must be in a folder's new place, under their old names and
/// at their old sizes, before the folder itself counts as renamed.
const FILES_THAT_SHOW_A_RENAMED_FOLDER: usize = 3;

/// Old rows `found` does not explain whose folder was renamed outside EmuWiz
/// and whose file EmuWiz renamed there afterwards. The folder's new place comes
/// from the files that kept their names; if they do not all agree on one, or
/// are too few, nothing is concluded. The size must still be the same.
fn through_renamed_folders<'a>(
    archives: &'a [PersistedArchive],
    found: &BTreeMap<i64, Supersession>,
    is_old: &dyn Fn(&PersistedArchive) -> bool,
    configured: &dyn Fn(&PersistedArchive) -> bool,
    renamed_to: &dyn Fn(&Path) -> Option<&'a PersistedArchive>,
) -> Vec<(i64, Supersession)> {
    let by_id: HashMap<i64, &PersistedArchive> = archives.iter().map(|a| (a.id, a)).collect();
    let mut places: HashMap<(i64, &Path), Option<(&Path, usize)>> = HashMap::new();
    for link in found.values() {
        if link.evidence != SupersessionEvidence::SameNameAndSize {
            continue;
        }
        let (Some(old), Some(current)) = (by_id.get(&link.old_id), by_id.get(&link.current_id))
        else {
            continue;
        };
        let (Some(from), Some(to)) = (old.absolute_path.parent(), current.absolute_path.parent())
        else {
            continue;
        };
        if old.source_folder_id != current.source_folder_id || from == to {
            continue;
        }
        places
            .entry((old.source_folder_id, from))
            .and_modify(|place| {
                *place = place
                    .filter(|(known, _)| *known == to)
                    .map(|(known, files)| (known, files + 1));
            })
            .or_insert(Some((to, 1)));
    }
    if places.is_empty() {
        return Vec::new();
    }
    archives
        .iter()
        .filter(|old| is_old(old) && configured(old) && !found.contains_key(&old.id))
        .filter_map(|old| {
            let from = old.absolute_path.parent()?;
            let (to, files) = (*places.get(&(old.source_folder_id, from))?)?;
            if files < FILES_THAT_SHOW_A_RENAMED_FOLDER {
                return None;
            }
            let current = renamed_to(&to.join(old.absolute_path.file_name()?))?;
            let same = current.id != old.id
                && current.source_folder_id == old.source_folder_id
                && old.size_bytes.is_some()
                && current.size_bytes == old.size_bytes
                && platforms_compatible(old, current);
            same.then_some((
                old.id,
                Supersession {
                    old_id: old.id,
                    current_id: current.id,
                    evidence: SupersessionEvidence::FolderThenJournalRename,
                },
            ))
        })
        .collect()
}

/// Applied moves indexed by where they started: the one way every caller
/// follows EmuWiz's rename history through multi-step renames. A path moved
/// to two different places is ambiguous and leads nowhere.
pub struct RenameMoves<'a> {
    moves: HashMap<&'a Path, Vec<&'a Path>>,
}

impl<'a> RenameMoves<'a> {
    pub fn new(renames: &'a [(PathBuf, PathBuf)]) -> Self {
        let mut moves: HashMap<&Path, Vec<&Path>> = HashMap::new();
        for (from, to) in renames {
            let entry = moves.entry(from.as_path()).or_default();
            if !entry.contains(&to.as_path()) {
                entry.push(to.as_path());
            }
        }
        Self { moves }
    }

    /// The first path along `start`'s recorded moves that `is_current`
    /// accepts, within a bounded number of hops.
    pub fn destination(
        &self,
        start: &Path,
        is_current: impl Fn(&Path) -> bool,
    ) -> Option<&'a Path> {
        let mut at: &'a Path = single(self.moves.get(start)?)?;
        for _ in 1..MAX_JOURNAL_HOPS {
            if is_current(at) {
                return Some(at);
            }
            at = single(self.moves.get(at)?)?;
        }
        is_current(at).then_some(at)
    }

    /// Whether the history moves `from` to exactly `to`.
    pub fn leads_to(&self, from: &Path, to: &Path) -> bool {
        self.destination(from, |at| at == to).is_some()
    }
}

/// The rename history of the library at `database_path`: every applied move
/// EmuWiz's own rename journals record, beside the database. The one loader
/// for every page and command that asks where a missing game went.
pub fn rename_history(database_path: &Path) -> Vec<(PathBuf, PathBuf)> {
    database_path
        .parent()
        .map(|dir| {
            applied_renames_from_journals(
                &dir.join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
            )
        })
        .unwrap_or_default()
}

/// How sure the library is that an old row's game is at a current row.
/// Only `Proven`, `Likely` and `Ambiguous` protect a record from removal; a
/// weak or contradicted candidate is reported with its reason and nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SuccessorGrade {
    /// The same stored checksum, EmuWiz's own rename of this very path, or a
    /// member of a current arcade set: may be reconciled, with Undo.
    Proven,
    /// One current row with the same name and size on a compatible system, or
    /// one EmuWiz renamed a file of this name into elsewhere, of the same size.
    /// The person confirms it.
    Likely,
    /// Several rows are equally good candidates: reviewed one at a time.
    Ambiguous,
    /// A file name alone (another size or system, or a name many games use):
    /// not evidence that the game moved. Said, never acted on.
    Weak,
    /// A candidate whose stored checksum differs: another file.
    Contradicted,
}

impl SuccessorGrade {
    /// Whether this grade keeps a record from being removed.
    pub fn protects(self) -> bool {
        matches!(self, Self::Proven | Self::Likely | Self::Ambiguous)
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Proven => "moved (proven)",
            Self::Likely => "probably moved (likely, not proven)",
            Self::Ambiguous => "unclear (several files could be it)",
            Self::Weak => {
                "a file of the same name exists elsewhere (weak: a name alone proves nothing)"
            }
            Self::Contradicted => {
                "a file of the same name exists elsewhere, but its checksum differs"
            }
        }
    }
}

/// What the records say about where an old row's game went. A missing row
/// without one is genuinely missing as far as the records tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Successor {
    pub old_id: i64,
    /// The current rows it may be.
    pub candidates: Vec<i64>,
    pub evidence: SupersessionEvidence,
    pub grade: SuccessorGrade,
    /// The system of the old row or of a candidate is not known, so the
    /// systems could not be compared: said beside the reason.
    pub system_unknown: bool,
}

impl Successor {
    /// Grade and evidence in words, for the reason shown beside the record.
    pub fn reason(&self) -> String {
        let unknown = if self.system_unknown {
            "; the system of one of them is not known, so it was not compared"
        } else {
            ""
        };
        format!(
            "{}: {}{unknown}",
            self.grade.describe(),
            self.evidence.describe()
        )
    }
}

/// Stored checksums of rows, by row id (from the catalogue's own index).
pub type StoredChecksums = HashMap<i64, Vec<crate::catalogue_reconciliation::StrongHash>>;

/// A file name too common to say anything by itself: shared by several
/// current rows, or a disk/side/part label or a very short name.
fn generic_name(name: &OsStr, rows_with_name: usize) -> bool {
    if rows_with_name >= 3 {
        return true;
    }
    let name = name.to_string_lossy().to_lowercase();
    let stem = name
        .rsplit_once('.')
        .map_or(name.as_str(), |(stem, _)| stem);
    let letters: String = stem.chars().filter(|c| c.is_alphanumeric()).collect();
    if letters.len() <= 3 || letters.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    let word = letters.trim_end_matches(|c: char| c.is_ascii_digit() || c == 'a' || c == 'b');
    matches!(
        word,
        "disk"
            | "disc"
            | "side"
            | "cd"
            | "dvd"
            | "track"
            | "part"
            | "tape"
            | "game"
            | "rom"
            | "install"
            | "setup"
            | "data"
            | "boot"
    )
}

/// Every old row (missing, or of a source no longer configured) with what
/// the records say about where its game went, graded. Reads no file: the
/// rows, the rename history and the stored checksums only. Rows it leaves
/// out have no candidate at all. [`derive_supersessions`] is unchanged.
pub fn successors(
    archives: &[PersistedArchive],
    renames: &[(PathBuf, PathBuf)],
    configured_sources: Option<&HashSet<i64>>,
    checksums: &StoredChecksums,
) -> BTreeMap<i64, Successor> {
    use crate::library_cleanup::relocation::same_hash;
    let configured = |archive: &PersistedArchive| {
        configured_sources.is_none_or(|sources| sources.contains(&archive.source_folder_id))
    };
    let is_old = |archive: &PersistedArchive| is_missing(archive) || !configured(archive);
    if !archives.iter().any(is_old) {
        return BTreeMap::new();
    }
    let none = Vec::new();
    let sums = |id: i64| checksums.get(&id).unwrap_or(&none);
    let by_id: HashMap<i64, &PersistedArchive> = archives.iter().map(|a| (a.id, a)).collect();
    let current: Vec<&PersistedArchive> = archives.iter().filter(|a| !is_old(a)).collect();
    let by_absolute: HashMap<&Path, i64> = current
        .iter()
        .map(|archive| (archive.absolute_path.as_path(), archive.id))
        .collect();
    let mut name_any: HashMap<&OsStr, Vec<&PersistedArchive>> = HashMap::new();
    for archive in &current {
        name_any
            .entry(file_name(archive))
            .or_default()
            .push(archive);
    }
    let mut by_checksum: HashMap<&str, Vec<i64>> = HashMap::new();
    for archive in &current {
        for sum in sums(archive.id) {
            by_checksum
                .entry(sum.hex.as_str())
                .or_default()
                .push(archive.id);
        }
    }
    let mut renamed_into: HashMap<&OsStr, Vec<i64>> = HashMap::new();
    for (from, to) in renames {
        if let (Some(name), Some(id)) = (from.file_name(), by_absolute.get(to.as_path())) {
            let ids = renamed_into.entry(name).or_default();
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
    }
    let links = derive_supersessions(archives, renames, configured_sources);
    let mut result = BTreeMap::new();
    for old in archives.iter().filter(|a| is_old(a)) {
        let differs = |id: i64| same_hash(sums(old.id), sums(id)) == Some(false);
        let same_content = |id: i64| same_hash(sums(old.id), sums(id)) == Some(true);
        let grade_of = |candidates: Vec<i64>, evidence, grade| Successor {
            old_id: old.id,
            system_unknown: candidates.iter().any(|id| {
                by_id
                    .get(id)
                    .is_some_and(|candidate| !system_known(old) || !system_known(candidate))
            }),
            candidates,
            evidence,
            grade,
        };
        // 1. A link the strong rules found, checked against stored checksums.
        if let Some(link) = links.get(&old.id) {
            let found = if differs(link.current_id) {
                grade_of(
                    vec![link.current_id],
                    SupersessionEvidence::ChecksumsDiffer,
                    SuccessorGrade::Contradicted,
                )
            } else if same_content(link.current_id) {
                grade_of(
                    vec![link.current_id],
                    SupersessionEvidence::SameStoredChecksum,
                    SuccessorGrade::Proven,
                )
            } else {
                let grade = match link.evidence {
                    SupersessionEvidence::JournalRename | SupersessionEvidence::ArcadeSetMember => {
                        SuccessorGrade::Proven
                    }
                    _ => SuccessorGrade::Likely,
                };
                grade_of(vec![link.current_id], link.evidence, grade)
            };
            result.insert(old.id, found);
            continue;
        }
        // 2. The same stored checksum on a current row.
        let mut same: Vec<i64> = sums(old.id)
            .iter()
            .flat_map(|sum| {
                by_checksum
                    .get(sum.hex.as_str())
                    .into_iter()
                    .flatten()
                    .copied()
            })
            .filter(|id| *id != old.id && same_content(*id))
            .collect();
        same.sort_unstable();
        same.dedup();
        if !same.is_empty() {
            let grade = if same.len() == 1 {
                SuccessorGrade::Proven
            } else {
                SuccessorGrade::Ambiguous
            };
            result.insert(
                old.id,
                grade_of(same, SupersessionEvidence::SameStoredChecksum, grade),
            );
            continue;
        }
        let name = file_name(old);
        let named = name_any.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let fits = |id: i64| {
            by_id.get(&id).is_some_and(|c| {
                c.id != old.id
                    && old.size_bytes.is_some()
                    && c.size_bytes == old.size_bytes
                    && platforms_compatible(old, c)
                    && !differs(c.id)
            })
        };
        // 3. EmuWiz renamed a file of this name elsewhere into a listed row of
        //    the same size and a compatible system.
        let renamed: Vec<i64> = renamed_into
            .get(name)
            .map(|ids| ids.iter().copied().filter(|id| fits(*id)).collect())
            .unwrap_or_default();
        if !renamed.is_empty() {
            let grade = if renamed.len() == 1 {
                SuccessorGrade::Likely
            } else {
                SuccessorGrade::Ambiguous
            };
            result.insert(
                old.id,
                grade_of(renamed, SupersessionEvidence::NameInRenameHistory, grade),
            );
            continue;
        }
        // 4. The same name: same size and system (several: ambiguous), or
        //    weak, or contradicted.
        let others: Vec<&PersistedArchive> =
            named.iter().copied().filter(|c| c.id != old.id).collect();
        if others.is_empty() {
            continue;
        }
        let fitting: Vec<i64> = others.iter().map(|c| c.id).filter(|id| fits(*id)).collect();
        let found = if fitting.len() > 1 {
            grade_of(
                fitting,
                SupersessionEvidence::SameNameAndSize,
                SuccessorGrade::Ambiguous,
            )
        } else if let [only] = fitting.as_slice() {
            grade_of(
                vec![*only],
                SupersessionEvidence::SameNameAndSize,
                SuccessorGrade::Likely,
            )
        } else if let other_system @ [_, ..] = others
            .iter()
            .filter(|c| {
                old.size_bytes.is_some() && c.size_bytes == old.size_bytes && !differs(c.id)
            })
            .map(|c| c.id)
            .collect::<Vec<_>>()
            .as_slice()
        {
            // Same name and size, but another recorded system (a regional
            // name of the same console, perhaps, or another game): kept for
            // review, never offered on a system label alone.
            grade_of(
                other_system.to_vec(),
                SupersessionEvidence::SameNameAndSizeOtherSystem,
                SuccessorGrade::Ambiguous,
            )
        } else if others.iter().all(|c| differs(c.id)) {
            grade_of(
                others.iter().map(|c| c.id).collect(),
                SupersessionEvidence::ChecksumsDiffer,
                SuccessorGrade::Contradicted,
            )
        } else {
            let evidence = if generic_name(name, others.len()) {
                SupersessionEvidence::CommonNameOnly
            } else {
                SupersessionEvidence::NameOnly
            };
            grade_of(
                others.iter().map(|c| c.id).collect(),
                evidence,
                SuccessorGrade::Weak,
            )
        };
        result.insert(old.id, found);
    }
    result
}

/// Why a row from an old library location, with no confident replacement, is
/// no longer listed as a game. The row itself stays in the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Retirement {
    /// A file with the same name exists at a current location, but not as one
    /// confident replacement (several copies, another size or another system).
    UnresolvedCopies,
    /// No current row has the same file name: the file appears to be gone.
    NotFoundAnywhere,
}

impl Retirement {
    /// Plain-language reason.
    pub fn describe(self) -> &'static str {
        match self {
            Self::UnresolvedCopies => {
                "an old library location; the file is no longer there and a file with the same name elsewhere could not be confirmed as the same game"
            }
            Self::NotFoundAnywhere => {
                "an old library location; the file is no longer there and was not found in the current library"
            }
        }
    }
}

/// Rows of sources that are no longer configured, that no current row
/// supersedes, and whose old path `is_absent` reports as gone. Rows of a
/// configured source are never retired here (a scan of that source decides),
/// and a row whose old path still exists stays listed. Apart from what
/// `is_absent` does, this reads nothing; it writes and deletes nothing.
pub fn retire_absent_old_location_rows(
    archives: &[PersistedArchive],
    superseded: &BTreeMap<i64, Supersession>,
    configured_sources: &HashSet<i64>,
    is_absent: impl Fn(&Path) -> bool,
) -> BTreeMap<i64, Retirement> {
    let configured =
        |archive: &PersistedArchive| configured_sources.contains(&archive.source_folder_id);
    let current_names: HashSet<&OsStr> = archives
        .iter()
        .filter(|archive| configured(archive) && !is_missing(archive))
        .map(file_name)
        .collect();
    archives
        .iter()
        .filter(|archive| !configured(archive) && !superseded.contains_key(&archive.id))
        .filter(|archive| is_absent(&archive.absolute_path))
        .map(|archive| {
            let reason = if current_names.contains(file_name(archive)) {
                Retirement::UnresolvedCopies
            } else {
                Retirement::NotFoundAnywhere
            };
            (archive.id, reason)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_absent_unreplaced_rows_of_removed_sources_are_retired_and_kept_apart() {
        let removed = |id, rel: &str, size, platform| {
            let mut row = row(id, rel, size, false, Some(platform));
            row.source_folder_id = 5;
            row.absolute_path = Path::new("/old").join(rel);
            row
        };
        let rows = vec![
            // Moved with the same system: superseded, not retired.
            removed(1, "genesis/Sonic.md", 10, "Genesis"),
            row(2, "genesis/Sonic.md", 10, false, Some("Genesis")),
            // Moved and re-labelled (the snes -> nes case): same name, other system.
            removed(3, "snes/Mario.nes", 20, "SNES"),
            row(4, "nes/Mario.nes", 20, false, Some("NES")),
            // Gone everywhere.
            removed(5, "snes/Lost.sfc", 30, "SNES"),
            // Old path still on disk: stays listed.
            removed(6, "snes/Still.sfc", 40, "SNES"),
            // Configured source, never flagged: a scan decides, not this.
            row(7, "atari2600/Gone.a26", 50, false, Some("Atari 2600")),
        ];
        let configured = HashSet::from([1]);
        let links = derive_supersessions(&rows, &[], Some(&configured));
        assert_eq!(links.keys().copied().collect::<Vec<_>>(), vec![1]);
        let retired = retire_absent_old_location_rows(&rows, &links, &configured, |path| {
            !path.ends_with("snes/Still.sfc") && !path.starts_with("/games")
        });
        assert_eq!(
            retired.into_iter().collect::<Vec<_>>(),
            vec![
                (3, Retirement::UnresolvedCopies),
                (5, Retirement::NotFoundAnywhere)
            ]
        );
    }

    /// A folder renamed outside EmuWiz, some of whose games EmuWiz then
    /// renamed: every old record is one of the games in the new folder.
    #[test]
    fn games_renamed_after_their_folder_was_renamed_are_the_same_games() {
        let system = Some("AmigaCD32");
        let mut rows = vec![
            row(1, "Old.Name/A.zip", 10, true, system),
            row(2, "Old.Name/B.zip", 20, true, system),
            row(3, "Old.Name/C.zip", 30, true, system),
            row(4, "Old.Name/Long title.zip", 40, true, system),
            row(5, "Old.Name/Other size.zip", 50, true, system),
            row(6, "Old.Name/Never renamed.zip", 60, true, system),
            row(11, "new-name/A.zip", 10, false, system),
            row(12, "new-name/B.zip", 20, false, system),
            row(13, "new-name/C.zip", 30, false, system),
            row(14, "new-name/Short.zip", 40, false, system),
            row(15, "new-name/Changed.zip", 51, false, system),
        ];
        let moved = |from: &str, to: &str| {
            let root = Path::new("/games/new-name");
            (root.join(from), root.join(to))
        };
        let renames = [
            moved("Long title.zip", "Short.zip"),
            moved("Other size.zip", "Changed.zip"),
        ];
        let links = derive_supersessions(&rows, &renames, None);
        assert_eq!(links.keys().copied().collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(links[&4].current_id, 14);
        assert_eq!(
            links[&4].evidence,
            SupersessionEvidence::FolderThenJournalRename
        );

        // Without the rename history nothing says where it went.
        assert!(!derive_supersessions(&rows, &[], None).contains_key(&4));
        // The files that kept their names must all be in one folder.
        rows[8].absolute_path = "/games/elsewhere/C.zip".into();
        rows[8].relative_path = "elsewhere/C.zip".into();
        assert!(!derive_supersessions(&rows, &renames, None).contains_key(&4));
        // Two files are too few.
        rows.remove(8);
        assert!(!derive_supersessions(&rows, &renames, None).contains_key(&4));
    }

    fn row(
        id: i64,
        rel: &str,
        size: u64,
        missing: bool,
        platform: Option<&str>,
    ) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: rel.into(),
            absolute_path: Path::new("/games").join(rel),
            archive_kind: "zip".into(),
            display_name: rel.into(),
            normalized_name: rel.to_lowercase(),
            size_bytes: Some(size),
            modified_time_unix_seconds: Some(1),
            platform: platform.map(str::to_string),
            platform_source: None,
            last_known_health: "Pending".into(),
            last_seen_at: "x".into(),
            last_verified_missing_at: missing.then(|| "2026-01-01T00:00:00Z".into()),
            identity_report: None,
        }
    }

    #[test]
    fn another_game_later_at_a_renamed_path_is_held_back_but_never_hidden() {
        let renames = [(PathBuf::from("/games/a.adf"), PathBuf::from("/games/b.adf"))];
        let mut rows = vec![
            row(1, "a.adf", 901_120, true, None),
            row(2, "b.adf", 901_120, false, None),
        ];
        assert_eq!(hiding_supersessions(&rows, &renames, None).len(), 1);
        rows[0].modified_time_unix_seconds = Some(2);
        assert!(hiding_supersessions(&rows, &renames, None).is_empty());
        assert_eq!(derive_supersessions(&rows, &renames, None).len(), 1);
        rows[0].modified_time_unix_seconds = None;
        assert_eq!(hiding_supersessions(&rows, &renames, None).len(), 1);
        rows[0].size_bytes = Some(5);
        assert!(hiding_supersessions(&rows, &renames, None).is_empty());
    }

    fn derive(rows: &[PersistedArchive]) -> BTreeMap<i64, Supersession> {
        derive_supersessions(rows, &[], None)
    }

    #[test]
    fn all_current_fast_path_does_not_apply_journals_but_unconfigured_rows_still_resolve() {
        let mut old = row(1, "old/game.st", 10, false, Some("AtariST"));
        old.source_folder_id = 2;
        let current = row(2, "new/game.st", 10, false, Some("AtariST"));
        let renames = vec![(old.absolute_path.clone(), current.absolute_path.clone())];
        let rows = vec![old, current];
        assert!(derive_supersessions(&rows, &renames, None).is_empty());
        let configured = HashSet::from([1]);
        assert_eq!(
            derive_supersessions(&rows, &renames, Some(&configured))[&1].current_id,
            2
        );
    }

    #[test]
    fn a_unique_same_name_and_size_move_is_superseded() {
        let rows = [
            row(1, "gameboy/Tetris.gb", 32768, true, Some("Game Boy")),
            row(2, "gb/Tetris.gb", 32768, false, Some("Game Boy")),
        ];
        let result = derive(&rows);
        assert_eq!(result[&1].current_id, 2);
        assert_eq!(result[&1].evidence, SupersessionEvidence::SameNameAndSize);
        assert!(
            !result.contains_key(&2),
            "a current row is never superseded"
        );
    }

    /// The grades: a name alone (another size, or a name many games share)
    /// is weak and protects nothing; a differing stored checksum contradicts;
    /// the same stored checksum proves; the same name and size on a system
    /// that is not known says so.
    #[test]
    fn successors_are_graded_by_their_evidence_and_a_name_alone_protects_nothing() {
        use crate::catalogue_reconciliation::{StrongHash, StrongHashAlgorithm};
        let sha = |c: char| {
            StrongHash::new(StrongHashAlgorithm::Sha1, &c.to_string().repeat(40)).unwrap()
        };
        let rows = [
            row(1, "old/Tetris.gb", 100, true, Some("Game Boy")),
            row(2, "gb/Tetris.gb", 999, false, Some("Game Boy")),
            row(3, "old/Disk 1.zip", 50, true, Some("Amiga")),
            row(4, "a/Disk 1.zip", 60, false, Some("Amiga")),
            row(5, "old/Elite.ssd", 70, true, Some("BBC Micro")),
            row(6, "bbc/Elite.ssd", 70, false, Some("BBC Micro")),
            row(7, "old/Exile.ssd", 80, true, Some("BBC Micro")),
            row(8, "renamed/Exile (1988).ssd", 80, false, Some("BBC Micro")),
            row(9, "old/Mystery.bin", 90, true, Some("NES")),
            row(10, "new/Mystery.bin", 90, false, None),
            row(11, "old/Bonk.pce", 40, true, Some("PC Engine")),
            row(12, "tg16/Bonk.pce", 40, false, Some("ZX Spectrum")),
        ];
        let checksums: StoredChecksums = [
            (5, vec![sha('a')]),
            (6, vec![sha('b')]),
            (7, vec![sha('c')]),
            (8, vec![sha('c')]),
        ]
        .into_iter()
        .collect();
        let graded = successors(&rows, &[], None, &checksums);
        let grade = |id: i64| graded.get(&id).map(|s| s.grade);
        assert_eq!(grade(1), Some(SuccessorGrade::Weak), "another size");
        assert_eq!(
            grade(3),
            Some(SuccessorGrade::Weak),
            "a name many games share"
        );
        assert_eq!(graded[&3].evidence, SupersessionEvidence::CommonNameOnly);
        assert_eq!(grade(5), Some(SuccessorGrade::Contradicted));
        assert_eq!(grade(7), Some(SuccessorGrade::Proven));
        assert_eq!(grade(9), Some(SuccessorGrade::Likely));
        assert!(
            graded[&9].reason().contains("not known"),
            "{}",
            graded[&9].reason()
        );
        // Same name and size, recorded for another system: kept for review.
        assert_eq!(grade(11), Some(SuccessorGrade::Ambiguous));
        assert_eq!(
            graded[&11].evidence,
            SupersessionEvidence::SameNameAndSizeOtherSystem
        );
        for id in [1, 3, 5] {
            assert!(!graded[&id].grade.protects(), "{id} protects nothing");
        }
        assert!(graded[&7].grade.protects() && graded[&9].grade.protects());
        assert!(!graded[&7].reason().contains("not known"));
    }

    #[test]
    fn an_ambiguous_duplicate_name_does_not_supersede() {
        let rows = [
            row(1, "old/Tetris.gb", 32768, true, None),
            row(2, "gb/Tetris.gb", 32768, false, None),
            row(3, "backup/Tetris.gb", 32768, false, None),
        ];
        assert!(derive(&rows).is_empty());
    }

    #[test]
    fn a_different_size_or_the_same_title_alone_does_not_supersede() {
        let rows = [
            row(1, "old/Tetris.gb", 32768, true, None),
            row(2, "gb/Tetris.gb", 40000, false, None),
            row(3, "old/Mario Land (USA).gb", 65536, true, None),
            row(4, "gb/Mario Land (Europe).gb", 65536, false, None),
            row(5, "old/Zelda.gb", 1, true, None),
            row(6, "gb/Zelda Remake.gb", 1, false, None),
        ];
        assert!(derive(&rows).is_empty());
    }

    #[test]
    fn two_known_platforms_must_agree() {
        let rows = [
            row(1, "old/Game.zip", 10, true, Some("SNES")),
            row(2, "new/Game.zip", 10, false, Some("NES")),
        ];
        assert!(derive(&rows).is_empty());
        let rows = [
            row(1, "old/Game.zip", 10, true, None),
            row(2, "new/Game.zip", 10, false, Some("NES")),
        ];
        assert_eq!(
            derive(&rows).len(),
            1,
            "an unknown platform does not conflict"
        );
    }

    #[test]
    fn rows_in_other_sources_are_not_compared() {
        let mut other = row(2, "gb/Tetris.gb", 32768, false, None);
        other.source_folder_id = 2;
        let rows = [row(1, "gameboy/Tetris.gb", 32768, true, None), other];
        assert!(derive(&rows).is_empty());
    }

    #[test]
    fn a_case_only_difference_is_superseded_when_unique_and_equal() {
        let rows = [
            row(
                1,
                "snes/RoboCop versus The Terminator (USA).zip",
                139289,
                true,
                None,
            ),
            row(
                2,
                "snes/RoboCop Versus The Terminator (USA).zip",
                139289,
                false,
                None,
            ),
        ];
        let result = derive(&rows);
        assert_eq!(
            result[&1].evidence,
            SupersessionEvidence::CaseOnlyDifference
        );
        let different_size = [
            row(1, "snes/Robocop.zip", 1, true, None),
            row(2, "snes/RoboCop.zip", 2, false, None),
        ];
        assert!(derive(&different_size).is_empty());
    }

    #[test]
    fn a_normalised_name_needs_the_same_size_extension_and_no_exact_name() {
        let rows = [
            row(
                1,
                "pcengine/Pachio Kun - Juuban Shoubu (Japan).zip",
                349042,
                true,
                None,
            ),
            row(
                2,
                "tg16/Pachio-kun - Juuban Shoubu (Japan).zip",
                349042,
                false,
                None,
            ),
        ];
        assert_eq!(
            derive(&rows)[&1].evidence,
            SupersessionEvidence::NormalisedNameAndSize
        );
        let other_extension = [
            row(1, "a/Game One.zip", 5, true, None),
            row(2, "b/Game-One.7z", 5, false, None),
        ];
        assert!(derive(&other_extension).is_empty());
        // An exact-name row of another size makes it ambiguous, not strong.
        let exact_name_elsewhere = [
            row(1, "a/Game One.zip", 5, true, None),
            row(2, "b/Game-One.zip", 5, false, None),
            row(3, "c/Game One.zip", 9, false, None),
        ];
        assert!(derive(&exact_name_elsewhere).is_empty());
        // Two similar candidates are ambiguous.
        let two = [
            row(1, "a/Game One.zip", 5, true, None),
            row(2, "b/Game-One.zip", 5, false, None),
            row(3, "c/Game_One.zip", 5, false, None),
        ];
        assert!(derive(&two).is_empty());
    }

    #[test]
    fn an_old_raw_arcade_member_is_replaced_by_its_set() {
        let mut set = row(2, "arcade/blackbdb", 0, false, None);
        set.archive_kind = ARCADE_SET_KIND.into();
        let mut member = row(
            1,
            "arcade/blackbdb/blackbeard  ru_04b.img",
            65142784,
            true,
            None,
        );
        member.archive_kind = "direct_game_image".into();
        let present_member = row(3, "arcade/blackbdb/other.img", 1, false, None);
        let result = derive(&[member, set, present_member]);
        assert_eq!(result.len(), 1);
        assert_eq!(result[&1].current_id, 2);
        assert_eq!(result[&1].evidence, SupersessionEvidence::ArcadeSetMember);
    }

    #[test]
    fn a_journalled_rename_links_old_to_new_even_with_a_different_name() {
        let rows = [
            row(
                1,
                "atari2600/A-Team, The (USA) (Proto).zip",
                100,
                true,
                None,
            ),
            row(
                2,
                "atari2600/A-Team, The (1984)(Atari).zip",
                100,
                false,
                None,
            ),
        ];
        let renames = [(
            PathBuf::from("/games/atari2600/A-Team, The (USA) (Proto).zip"),
            PathBuf::from("/games/atari2600/A-Team, The (1984)(Atari).zip"),
        )];
        let result = derive_supersessions(&rows, &renames, None);
        assert_eq!(result[&1].evidence, SupersessionEvidence::JournalRename);
        // Multi-step renames are followed.
        let steps = [
            (PathBuf::from("/games/a.zip"), PathBuf::from("/games/b.zip")),
            (PathBuf::from("/games/b.zip"), PathBuf::from("/games/c.zip")),
        ];
        let rows = [
            row(1, "a.zip", 1, true, None),
            row(2, "c.zip", 1, false, None),
        ];
        assert_eq!(derive_supersessions(&rows, &steps, None)[&1].current_id, 2);
        // A source with two different destinations is ambiguous.
        let forked = [
            (PathBuf::from("/games/a.zip"), PathBuf::from("/games/c.zip")),
            (PathBuf::from("/games/a.zip"), PathBuf::from("/games/d.zip")),
        ];
        let rows = [
            row(1, "a.zip", 1, true, None),
            row(2, "c.zip", 2, false, None),
            row(3, "d.zip", 3, false, None),
        ];
        assert!(derive_supersessions(&rows, &forked, None).is_empty());
        // A rename whose destination is not a current row proves nothing.
        let rows = [row(1, "a.zip", 1, true, None)];
        assert!(derive_supersessions(&rows, &steps, None).is_empty());
    }

    #[test]
    fn a_row_from_a_source_that_is_no_longer_configured_needs_a_unique_current_match() {
        let mut old = row(1, "roms/snes/Game.sfc", 10, false, Some("SNES"));
        old.source_folder_id = 9;
        let mut current = row(2, "snes/Game.sfc", 10, false, Some("SNES"));
        current.source_folder_id = 1;
        let configured: HashSet<i64> = HashSet::from([1]);
        let rows = [old.clone(), current.clone()];
        let result = derive_supersessions(&rows, &[], Some(&configured));
        assert_eq!(result[&1].current_id, 2);
        assert_eq!(result[&1].evidence, SupersessionEvidence::SameNameAndSize);
        assert!(!result.contains_key(&2), "a configured row is current");
        // The same two rows are unrelated when both sources are configured.
        let both: HashSet<i64> = HashSet::from([1, 9]);
        assert!(derive_supersessions(&rows, &[], Some(&both)).is_empty());
        // Cross-source matches need both platforms known and equal.
        let mut unknown = old.clone();
        unknown.platform = None;
        assert!(
            derive_supersessions(&[unknown, current.clone()], &[], Some(&configured)).is_empty()
        );
        let mut other = old.clone();
        other.platform = Some("NES".into());
        assert!(derive_supersessions(&[other, current.clone()], &[], Some(&configured)).is_empty());
        // Two current copies make it ambiguous; an old row is never a target.
        let mut twin = current.clone();
        twin.id = 3;
        twin.relative_path = "elsewhere/Game.sfc".into();
        twin.absolute_path = "/games/elsewhere/Game.sfc".into();
        assert!(
            derive_supersessions(
                &[old.clone(), current.clone(), twin],
                &[],
                Some(&configured)
            )
            .is_empty()
        );
        let mut second_old = old.clone();
        second_old.id = 4;
        second_old.relative_path = "more/Game.sfc".into();
        let both_old = derive_supersessions(&[old, second_old, current], &[], Some(&configured));
        assert_eq!(
            both_old.len(),
            2,
            "several old rows may share one current row"
        );
    }

    #[test]
    fn derivation_is_deterministic_and_changes_nothing() {
        let rows = [
            row(1, "old/Tetris.gb", 32768, true, None),
            row(2, "gb/Tetris.gb", 32768, false, None),
        ];
        let before = format!("{rows:?}");
        assert_eq!(derive(&rows), derive(&rows));
        assert_eq!(before, format!("{rows:?}"));
    }

    #[test]
    fn only_applied_move_entries_in_journals_count() {
        use crate::dat::rename_apply::journal::write_journal;
        use crate::dat::rename_apply::model::RenameTransaction;
        let dir = tempfile::tempdir().unwrap();
        let entry = |from: &str, to: &str, state: &str| -> serde_json::Value {
            serde_json::json!({
                "source_path": from, "destination_path": to,
                "original_basename": "x", "proposed_basename": "y",
                "identity": {"size_bytes": 1, "modified_unix": 1, "kind": "regular_file"},
                "state": state
            })
        };
        let transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
            "transaction_id": "1-0", "plan_generation": 0, "created_at_unix": 1,
            "source_scan_root": "/games", "state": "applied",
            "entries": [
                entry("/games/a.zip", "/games/b.zip", "applied"),
                entry("/games/c.zip", "/games/d.zip", "rolled_back"),
                entry("/games/e.zip", "/games/f.zip", "planned"),
            ]
        }))
        .unwrap();
        write_journal(dir.path(), &transaction).unwrap();
        let renames = applied_renames_from_journals(dir.path());
        assert_eq!(
            renames,
            vec![(PathBuf::from("/games/a.zip"), PathBuf::from("/games/b.zip"))]
        );
        assert!(applied_renames_from_journals(&dir.path().join("missing")).is_empty());
    }
}
