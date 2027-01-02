//! Which stale records are old locations of games that are listed elsewhere.
//!
//! Read-only. A record counts as stale when a complete scan found its file
//! gone. Its *twin* is a record that is present now, in a source folder that
//! is still in the library, with the same file name and size. The evidence is
//! graded and always labelled for what it is:
//!
//! * a stored strong hash on both sides: equal makes it a clear match
//!   ("same checksum"); different blocks the pair outright;
//! * otherwise the same modification date and the same platform, with exactly
//!   one such twin, is a clear match "matched by file name, size and date,
//!   not proven" - a rename or move keeps the date;
//! * several possible twins is ambiguous: listed, never combined here;
//! * a twin by name and size whose date differs is name-and-size only;
//! * no twin leaves the record alone.
//!
//! Nothing here reads a file or writes anything.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::catalogue_reconciliation::StrongHash;
use crate::dat::rename_apply::applied_moves::RecordedFile;

/// What the classification needs to know about one catalogue record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    pub source_id: i64,
    pub path: PathBuf,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub platform: Option<String>,
    /// A complete scan found the file gone.
    pub missing: bool,
    pub hashes: Vec<StrongHash>,
    /// An installed game: never combined.
    pub installed: bool,
    /// The system was taken from the folder name alone.
    pub platform_from_folder: bool,
}

impl Row {
    /// A record of what was: its file was found gone, or its folder was taken
    /// out of the settings, where no scan looks for its file any more. That
    /// the file has gone is still to be shown.
    pub(crate) fn is_old(&self, active: &HashSet<i64>) -> bool {
        !self.installed && (self.missing || !active.contains(&self.source_id))
    }

    fn file_name(&self) -> Option<&std::ffi::OsStr> {
        self.path.file_name()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// A stored strong hash is equal on both sides.
    SameChecksum,
    /// File name, size and date equal, one twin, same platform. Not proof.
    NameSizeDate,
    /// File name, size and platform equal and only one twin; dates differ.
    NameSizeSystem,
    /// EmuWiz's own rename history moved this file to the twin's path, and
    /// the sizes agree. Proof of a move, not of the content.
    RenamedByEmuWiz,
    /// An earlier RomM import read, at the old path, a file of the same size
    /// and SHA-1 as the twin's, whose date is the old record's. Proof of the
    /// content.
    SameContentsByRomm,
    /// EmuWiz's rename history describes this very file (its number on the
    /// drive, size and date), and it is the twin's file now. Proof of a
    /// move, not of the content.
    SameRecordedFile,
    /// The old record is a file inside the folder of the twin, a game ScummVM
    /// recognised: a part of that game, not a game of its own. Not a move, and
    /// nothing read from the file says anything about the game.
    PartOfScummVmGame,
}

impl Basis {
    /// Whether it shows that the game moved; the others are probable only.
    pub const fn is_proof(self) -> bool {
        matches!(
            self,
            Self::SameChecksum
                | Self::RenamedByEmuWiz
                | Self::SameRecordedFile
                | Self::SameContentsByRomm
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SameChecksum => "same checksum",
            Self::NameSizeDate => {
                "probable: same file name, size, date and system, not content-checked"
            }
            Self::NameSizeSystem => {
                "probable: same file name, size and system (dates differ), not content-checked"
            }
            Self::RenamedByEmuWiz => "moved: EmuWiz's own rename history records the move",
            Self::SameContentsByRomm => {
                "same contents: the checksum RomM read at the old place is this file's"
            }
            Self::SameRecordedFile => {
                "moved: the same file on the drive, by the number EmuWiz recorded when it renamed it"
            }
            Self::PartOfScummVmGame => "a file of this ScummVM game",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub old: i64,
    pub twin: i64,
    pub basis: Basis,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relocation {
    /// Safe to combine after the person confirms the batch.
    pub clear: Vec<Match>,
    /// Several possible twins: old record, then its candidates.
    pub ambiguous: Vec<(i64, Vec<i64>)>,
    /// Old record and its twins found by name and size only.
    pub name_size_only: Vec<(i64, Vec<i64>)>,
    /// Old records with no twin; nothing is done to them.
    pub no_twin: Vec<i64>,
    /// Pairs a stored checksum shows to be different files.
    pub contradicted: usize,
}

impl Relocation {
    /// Puts `matches` in place of whatever was found for their old records.
    pub(crate) fn replace_with(&mut self, mut matches: Vec<Match>) {
        let added: HashSet<i64> = matches.iter().map(|m| m.old).collect();
        self.clear.retain(|m| !added.contains(&m.old));
        self.clear.append(&mut matches);
        self.ambiguous.retain(|(old, _)| !added.contains(old));
        self.name_size_only.retain(|(old, _)| !added.contains(old));
        self.no_twin.retain(|old| !added.contains(old));
    }
}

pub(crate) fn same_hash(a: &[StrongHash], b: &[StrongHash]) -> Option<bool> {
    let mut compared = false;
    for left in a {
        for right in b {
            if left.algorithm == right.algorithm {
                if left.hex == right.hex {
                    return Some(true);
                }
                compared = true;
            }
        }
    }
    compared.then_some(false)
}

/// The same system, or an old NES/SNES label that only ever came from the
/// folder name against the other of the two for the file found now.
fn same_system(old: &Row, twin: &Row) -> bool {
    let (Some(was), Some(now)) = (old.platform.as_deref(), twin.platform.as_deref()) else {
        return false;
    };
    was == now
        || (old.platform_from_folder && matches!((was, now), ("NES", "SNES") | ("SNES", "NES")))
}

/// Classifies every missing record in `rows` whose source is in `active`.
/// Twins are present records in an `active` source; a record never twins
/// itself.
pub fn classify(rows: &[Row], active: &HashSet<i64>) -> Relocation {
    classify_with_renames(rows, active, &[], &HashMap::new())
}

/// [`classify`], with EmuWiz's own rename history first: a missing record
/// whose path the history moves to a present record of the same size is a
/// proven move, whatever the names (unless stored checksums disagree). The
/// history must be about this record's file: a path can hold another game of
/// the same size later, so the size and date it recorded must be those of
/// both records.
pub(crate) fn classify_with_renames(
    rows: &[Row],
    active: &HashSet<i64>,
    renames: &[(PathBuf, PathBuf)],
    files: &HashMap<PathBuf, RecordedFile>,
) -> Relocation {
    let moves = crate::catalogue_supersession::RenameMoves::new(renames);
    let mut present: HashMap<(&std::ffi::OsStr, u64), Vec<&Row>> = HashMap::new();
    for row in rows
        .iter()
        .filter(|r| !r.missing && !r.installed && active.contains(&r.source_id))
    {
        if let (Some(name), Some(size)) = (row.file_name(), row.size) {
            present.entry((name, size)).or_default().push(row);
        }
    }
    let mut out = Relocation::default();
    let mut stale: Vec<&Row> = rows
        .iter()
        // An old record may belong to a folder since taken out of the
        // library: that is where a moved collection's records are left.
        .filter(|r| r.is_old(active))
        .collect();
    stale.sort_by_key(|r| r.id);
    let by_path: HashMap<&std::path::Path, &Row> = rows
        .iter()
        .filter(|r| !r.missing && !r.installed && active.contains(&r.source_id))
        .map(|r| (r.path.as_path(), r))
        .collect();
    for old in stale {
        if let Some(twin) = moves
            .destination(&old.path, |at| by_path.contains_key(at))
            .and_then(|at| by_path.get(at).copied())
            && twin.id != old.id
            && old.size.is_some()
            && twin.size == old.size
            && twin.modified == old.modified
            && files
                .get(&old.path)
                .is_some_and(|file| super::describes_recorded_file(file, old.size, old.modified))
            && same_hash(&old.hashes, &twin.hashes) != Some(false)
        {
            out.clear.push(Match {
                old: old.id,
                twin: twin.id,
                basis: Basis::RenamedByEmuWiz,
            });
            continue;
        }
        // From a removed folder only a clear match is worth anything: the
        // rest is history nobody asked to have reported.
        let reported = active.contains(&old.source_id);
        let candidates = match (old.file_name(), old.size) {
            (Some(name), Some(size)) => present.get(&(name, size)),
            _ => None,
        };
        let Some(candidates) = candidates else {
            if reported {
                out.no_twin.push(old.id);
            }
            continue;
        };
        // A stored checksum that differs rules a twin out; one that agrees
        // makes it a clear match whatever the date.
        let mut viable: Vec<&Row> = Vec::new();
        let mut checksum: Vec<&Row> = Vec::new();
        for twin in candidates {
            match same_hash(&old.hashes, &twin.hashes) {
                Some(false) => out.contradicted += 1,
                Some(true) => {
                    checksum.push(twin);
                    viable.push(twin);
                }
                None => viable.push(twin),
            }
        }
        if viable.is_empty() {
            if reported {
                out.no_twin.push(old.id);
            }
            continue;
        }
        if let [only] = checksum.as_slice() {
            out.clear.push(Match {
                old: old.id,
                twin: only.id,
                basis: Basis::SameChecksum,
            });
            continue;
        }
        let dated: Vec<&Row> = viable
            .iter()
            .copied()
            .filter(|t| old.modified.is_some() && t.modified == old.modified)
            .collect();
        let ids = |list: &[&Row]| -> Vec<i64> {
            let mut ids: Vec<i64> = list.iter().map(|r| r.id).collect();
            ids.sort_unstable();
            ids
        };
        match dated.as_slice() {
            [] => match viable.as_slice() {
                [only] if same_system(old, only) => out.clear.push(Match {
                    old: old.id,
                    twin: only.id,
                    basis: Basis::NameSizeSystem,
                }),
                _ if reported => out.name_size_only.push((old.id, ids(&viable))),
                _ => {}
            },
            [only] if same_system(old, only) => out.clear.push(Match {
                old: old.id,
                twin: only.id,
                basis: Basis::NameSizeDate,
            }),
            // One twin, but the platform differs or is unknown: not clear.
            [only] if reported => out.ambiguous.push((old.id, vec![only.id])),
            several if reported => out.ambiguous.push((old.id, ids(several))),
            _ => {}
        }
    }
    // Nobody saw that these files are gone: of them only a proof is taken.
    let unseen: HashSet<i64> = rows.iter().filter(|r| !r.missing).map(|r| r.id).collect();
    out.clear
        .retain(|m| m.basis.is_proof() || !unseen.contains(&m.old));
    out
}

/// The catalogue's records as [`Row`]s, with the strong hashes it already
/// holds, and the source folders that are still in the library.
/// The records, the ids of the active game sources, and every source root by id.
pub(crate) type Loaded = (Vec<Row>, HashSet<i64>, HashMap<i64, PathBuf>);

pub(crate) fn load_rows(db: &crate::Database) -> crate::Result<Loaded> {
    let hashes = db.reconciliation_row_hashes()?;
    let sources = db.reconciliation_sources()?;
    let active: HashSet<i64> = sources
        .iter()
        .filter(|source| source.games_role && !source.removed_from_config)
        .map(|source| source.id)
        .collect();
    let roots = sources
        .into_iter()
        .map(|source| (source.id, source.path))
        .collect();
    let guessed = db.folder_guessed_platform_ids()?;
    let rows = db
        .load_archives()?
        .into_iter()
        .map(|archive| Row {
            id: archive.id,
            source_id: archive.source_folder_id,
            path: archive.absolute_path,
            size: archive.size_bytes,
            modified: archive.modified_time_unix_seconds,
            platform_from_folder: guessed.contains(&archive.id),
            platform: archive.platform,
            missing: archive.last_verified_missing_at.is_some(),
            hashes: hashes.get(&archive.id).cloned().unwrap_or_default(),
            installed: archive.archive_kind == "installed_game",
        })
        .collect();
    Ok((rows, active, roots))
}

/// [`load_rows`] for the given record ids only.
pub(crate) fn load_rows_by_id(db: &crate::Database, ids: &[i64]) -> crate::Result<Loaded> {
    let hashes = db.reconciliation_row_hashes_for(ids)?;
    let sources = db.reconciliation_sources()?;
    let active: HashSet<i64> = sources
        .iter()
        .filter(|source| source.games_role && !source.removed_from_config)
        .map(|source| source.id)
        .collect();
    let roots = sources
        .into_iter()
        .map(|source| (source.id, source.path))
        .collect();
    let guessed = db.folder_guessed_platform_ids_for(ids)?;
    let rows = db
        .records_by_id_without_reports(ids)?
        .into_iter()
        .map(|archive| Row {
            id: archive.id,
            source_id: archive.source_folder_id,
            path: archive.absolute_path,
            size: archive.size_bytes,
            modified: archive.modified_time_unix_seconds,
            platform_from_folder: guessed.contains(&archive.id),
            platform: archive.platform,
            missing: archive.last_verified_missing_at.is_some(),
            hashes: hashes.get(&archive.id).cloned().unwrap_or_default(),
            installed: archive.archive_kind == "installed_game",
        })
        .collect();
    Ok((rows, active, roots))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue_reconciliation::StrongHashAlgorithm;

    fn row(id: i64, path: &str, missing: bool) -> Row {
        Row {
            id,
            source_id: 1,
            path: PathBuf::from(path),
            size: Some(100),
            modified: Some(1000),
            platform: Some("gb".into()),
            platform_from_folder: false,
            missing,
            hashes: Vec::new(),
            installed: false,
        }
    }

    fn active() -> HashSet<i64> {
        HashSet::from([1])
    }

    #[test]
    fn a_moved_game_with_one_twin_by_name_size_date_and_platform_is_clear_and_labelled_unproven() {
        let rows = [row(1, "/g/gameboy/A.gb", true), row(2, "/g/gb/A.gb", false)];
        let found = classify(&rows, &active());
        assert_eq!(
            found.clear,
            [Match {
                old: 1,
                twin: 2,
                basis: Basis::NameSizeDate
            }]
        );
        assert_eq!(
            found.clear[0].basis.label(),
            "probable: same file name, size, date and system, not content-checked"
        );
    }

    #[test]
    fn several_twins_are_ambiguous_and_never_clear() {
        let rows = [
            row(1, "/g/old/A.gb", true),
            row(2, "/g/a/A.gb", false),
            row(3, "/g/b/A.gb", false),
        ];
        let found = classify(&rows, &active());
        assert!(found.clear.is_empty());
        assert_eq!(found.ambiguous, [(1, vec![2, 3])]);
    }

    #[test]
    fn a_twin_with_another_date_is_name_and_size_only_and_other_names_have_no_twin() {
        let mut twin = row(2, "/g/gb/A.gb", false);
        twin.modified = Some(2000);
        let rows = [
            row(1, "/g/old/A.gb", true),
            twin,
            row(3, "/g/old/Other.gb", true),
        ];
        let found = classify(&rows, &active());
        assert_eq!(found.clear[0].basis, Basis::NameSizeSystem);
        assert_eq!(found.no_twin, [3]);
    }

    #[test]
    fn an_old_nes_or_snes_label_from_the_folder_alone_does_not_block_a_probable_match() {
        let mut old = row(1, "/g/snes/A.zip", true);
        old.platform = Some("SNES".into());
        let mut twin = row(2, "/g/nes/A.zip", false);
        twin.platform = Some("NES".into());
        let found = classify(&[old.clone(), twin.clone()], &active());
        assert!(
            found.clear.is_empty(),
            "a chosen or detected system is respected"
        );
        old.platform_from_folder = true;
        let found = classify(&[old, twin], &active());
        assert_eq!(found.clear.len(), 1);
    }

    #[test]
    fn a_different_platform_or_size_is_never_clear() {
        let mut other_platform = row(2, "/g/gb/A.gb", false);
        other_platform.platform = Some("gbc".into());
        let mut other_size = row(4, "/g/gb/B.gb", false);
        other_size.size = Some(101);
        let rows = [
            row(1, "/g/old/A.gb", true),
            other_platform,
            row(3, "/g/old/B.gb", true),
            other_size,
        ];
        let found = classify(&rows, &active());
        assert!(found.clear.is_empty());
        assert_eq!(found.ambiguous, [(1, vec![2])]);
        assert_eq!(found.no_twin, [3]);
    }

    #[test]
    fn a_stored_checksum_decides_over_the_date() {
        let hash = |hex: &str| StrongHash::new(StrongHashAlgorithm::Sha1, hex).unwrap();
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let mut old = row(1, "/g/old/A.gb", true);
        old.hashes = vec![hash(&a)];
        let mut same = row(2, "/g/new/A.gb", false);
        same.hashes = vec![hash(&a)];
        same.modified = Some(5); // date differs, checksum agrees
        let mut other = row(3, "/g/other/A.gb", false);
        other.hashes = vec![hash(&b)]; // same name, size and date, other file
        let found = classify(&[old.clone(), same, other.clone()], &active());
        assert_eq!(
            found.clear,
            [Match {
                old: 1,
                twin: 2,
                basis: Basis::SameChecksum
            }]
        );
        assert_eq!(found.contradicted, 1);
        // Only a contradicting twin: ruled out, nothing combined.
        let found = classify(&[old, other], &active());
        assert!(found.clear.is_empty());
        assert_eq!(found.no_twin, [1]);
        assert_eq!(found.contradicted, 1);
    }

    #[test]
    fn records_of_removed_sources_are_neither_stale_nor_twins() {
        let mut gone = row(1, "/g/old/A.gb", true);
        gone.source_id = 9;
        let mut twin = row(2, "/g/new/A.gb", false);
        twin.source_id = 9;
        let found = classify(&[gone, twin, row(3, "/g/x/A.gb", true)], &active());
        assert_eq!(found.no_twin, [3]);
        assert!(found.clear.is_empty() && found.ambiguous.is_empty());
    }
}
