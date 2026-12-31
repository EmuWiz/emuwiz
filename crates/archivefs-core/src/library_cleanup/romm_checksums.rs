//! Old records whose contents RomM read while the file was still there.
//!
//! An earlier RomM import holds the SHA-1 RomM took of the file at a path.
//! When a record's file has gone from that very path, and one present record
//! has the same size, the same date and the same SHA-1, the contents were
//! compared: it is the same game, wherever it is now and whatever moved it.
//! No game file is read here.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::relocation::{Basis, Match, Relocation, Row, same_hash};
use crate::catalogue_reconciliation::{StrongHash, StrongHashAlgorithm};
use crate::identity_source::earlier_checksums::{Checksums, EarlierChecksums, KeptFile};
use crate::{Database, Result};

/// The checksums RomM read, of earlier imports and of the current one.
#[derive(Debug, Default)]
pub(crate) struct RommChecksums {
    earlier: Checksums,
    now: Checksums,
}

impl RommChecksums {
    /// Reads those beside the library at `database`; `wanted` says whether
    /// any of the earlier ones matters, as the current import can be large.
    /// `more` counts as one of the earlier ones, for a preview.
    pub(crate) fn load(
        database: &Path,
        more: Option<&KeptFile>,
        wanted: impl Fn(&Checksums) -> bool,
    ) -> Self {
        let Some(kept) = EarlierChecksums::beside(database) else {
            return Self::default();
        };
        let mut earlier = kept.load();
        if let Some(more) = more {
            earlier.add_all(more);
        }
        if earlier.is_empty() || !wanted(&earlier) {
            return Self::default();
        }
        let now = kept.current_import();
        Self { earlier, now }
    }

    /// [`Self::load`], when one of the old records of `rows` has one.
    pub(crate) fn for_records(
        database: &Path,
        rows: &[Row],
        active: &HashSet<i64>,
        more: Option<&KeptFile>,
    ) -> Self {
        Self::load(database, more, |earlier| {
            rows.iter().filter(|row| row.is_old(active)).any(|old| {
                old.size
                    .is_some_and(|size| earlier.sha1(&old.path, size).is_some())
            })
        })
    }

    /// What RomM read at the place of a file that has gone.
    pub(crate) fn at_old_place(&self, path: &Path, size: u64) -> Option<&str> {
        self.earlier.sha1(path, size)
    }

    /// What RomM read of a file that is there.
    pub(crate) fn now_at(&self, path: &Path, size: u64) -> Option<&str> {
        self.now
            .sha1(path, size)
            .or_else(|| self.earlier.sha1(path, size))
    }

    /// Whether RomM read, at `old`, the contents `twin` has now. The caller
    /// has compared the two sizes (`size`) and dates.
    pub(crate) fn same_contents(
        &self,
        old: &Path,
        twin: &Path,
        size: u64,
        twin_hashes: &[StrongHash],
    ) -> bool {
        let Some(was) = self.earlier.sha1(old, size) else {
            return false;
        };
        twin_hashes
            .iter()
            .any(|hash| hash.algorithm == StrongHashAlgorithm::Sha1 && hash.hex == was)
            || self.now_at(twin, size) == Some(was)
    }
}

/// Adds to `found.clear` every old record whose contents are those of exactly
/// one present record of its size and date, and takes it out of the uncertain
/// groups. That no other copy exists is seen to by [`super::one_copy`].
/// Records once listed side by side are a file and its copy, not a move.
pub(crate) fn add_proven(
    db: &Database,
    rows: &[Row],
    active: &HashSet<i64>,
    read: &RommChecksums,
    found: &mut Relocation,
) -> Result<()> {
    let proven: HashSet<i64> = found
        .clear
        .iter()
        .filter(|m| m.basis.is_proof())
        .map(|m| m.old)
        .collect();
    let olds: Vec<&Row> = rows
        .iter()
        .filter(|row| row.is_old(active) && !proven.contains(&row.id))
        .collect();
    let mut present: HashMap<(u64, i64), Vec<&Row>> = HashMap::new();
    for row in rows
        .iter()
        .filter(|row| !row.missing && !row.installed && active.contains(&row.source_id))
    {
        if let (Some(size), Some(modified)) = (row.size, row.modified) {
            present.entry((size, modified)).or_default().push(row);
        }
    }
    let mut matches = Vec::new();
    for old in olds {
        let (Some(size), Some(modified)) = (old.size, old.modified) else {
            continue;
        };
        let same: Vec<&Row> = present
            .get(&(size, modified))
            .into_iter()
            .flatten()
            .copied()
            .filter(|twin| {
                same_hash(&old.hashes, &twin.hashes) != Some(false)
                    && read.same_contents(&old.path, &twin.path, size, &twin.hashes)
            })
            .collect();
        let [twin] = same.as_slice() else {
            continue;
        };
        if !super::folders::separate_copy(db, old.id, twin.id)? {
            matches.push(Match {
                old: old.id,
                twin: twin.id,
                basis: Basis::SameContentsByRomm,
            });
        }
    }
    found.replace_with(matches);
    Ok(())
}

#[cfg(test)]
#[path = "romm_checksums_tests.rs"]
mod tests;
