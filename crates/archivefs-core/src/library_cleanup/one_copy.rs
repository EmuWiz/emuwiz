//! The same contents are not the same copy (owner, r11). A checksum says that
//! two files hold one game; whether a file moved, or is one of several copies
//! kept on purpose, it does not say. So a match by contents counts as a move
//! only when the library has exactly one present file of those contents,
//! whatever its name, folder or date. That the old file has gone from storage
//! that is there is checked for every match, on its own.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::relocation::{self, Basis, Relocation, Row};
use super::romm_checksums::RommChecksums;
use crate::catalogue_reconciliation::{StrongHash, StrongHashAlgorithm};
use crate::{Database, Result};

pub(crate) fn with_romm(mut out: Vec<StrongHash>, romm: Option<&str>) -> Vec<StrongHash> {
    out.extend(romm.and_then(|hex| StrongHash::new(StrongHashAlgorithm::Sha1, hex)));
    out
}

/// The present files that have, or may have, the contents of an old record.
#[derive(Debug, Default)]
pub(crate) struct Holders {
    /// Those whose checksum is the old record's.
    pub(crate) same: HashSet<i64>,
    /// Another present file has its size and no checksum to compare: it may
    /// be a copy, so nobody can say that there is only one.
    pub(crate) unread: bool,
}

/// The present files with the contents of `olds` (id, size, checksums), by
/// old record. `present`: id, path, size and stored checksums of each present game file.
pub(crate) fn holders<'a>(
    olds: &[(i64, Option<u64>, Vec<StrongHash>)],
    present: impl Iterator<Item = (i64, &'a Path, Option<u64>, Vec<StrongHash>)>,
    read: &RommChecksums,
) -> HashMap<i64, Holders> {
    let wanted: HashSet<&StrongHash> = olds.iter().flat_map(|(_, _, hashes)| hashes).collect();
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (at, (_, size, _)) in olds.iter().enumerate() {
        if let Some(size) = size {
            by_size.entry(*size).or_default().push(at);
        }
    }
    let mut unread = vec![false; olds.len()];
    let mut by_hash: HashMap<StrongHash, HashSet<i64>> = HashMap::new();
    for (id, path, size, hashes) in present {
        let now = size.and_then(|size| read.now_at(path, size));
        let hashes = with_romm(hashes, now);
        for &at in size
            .and_then(|size| by_size.get(&size))
            .into_iter()
            .flatten()
        {
            let comparable = |hash: &StrongHash| {
                let was = &olds[at].2;
                was.iter().any(|was| was.algorithm == hash.algorithm)
            };
            unread[at] = unread[at] || !hashes.iter().any(comparable);
        }
        for hash in hashes {
            if wanted.contains(&hash) {
                by_hash.entry(hash).or_default().insert(id);
            }
        }
    }
    olds.iter()
        .zip(unread)
        .map(|((old, _, hashes), unread)| {
            let held = hashes.iter().filter_map(|hash| by_hash.get(hash));
            let same = held.flatten().copied().collect();
            (*old, Holders { same, unread })
        })
        .collect()
}

/// Takes out of `found.clear` every match by contents of which there are
/// several present files, and returns the old records with such contents. A
/// match also goes when another file was never read and may be a copy.
/// `part`: `rows` are not the whole library, which is then read for this.
pub(crate) fn keep_single_copies(
    db: &Database,
    rows: &[Row],
    active: &HashSet<i64>,
    read: &RommChecksums,
    part: bool,
    found: &mut Relocation,
) -> Result<HashSet<i64>> {
    let moved: HashSet<i64> = found
        .clear
        .iter()
        .filter(|m| matches!(m.basis, Basis::RenamedByEmuWiz | Basis::SameRecordedFile))
        .map(|m| m.old)
        .collect();
    let olds: Vec<(i64, Option<u64>, Vec<StrongHash>)> = rows
        .iter()
        .filter(|row| row.is_old(active) && !moved.contains(&row.id))
        .map(|row| {
            let was = row.size.and_then(|size| read.at_old_place(&row.path, size));
            (row.id, row.size, with_romm(row.hashes.clone(), was))
        })
        .filter(|(_, _, hashes)| !hashes.is_empty())
        .collect();
    if olds.is_empty() {
        return Ok(HashSet::new());
    }
    let whole = if part {
        Some(relocation::load_rows(db)?)
    } else {
        None
    };
    let (rows, active) = whole.as_ref().map_or((rows, active), |(rows, active, _)| {
        (rows.as_slice(), active)
    });
    let present = rows
        .iter()
        .filter(|row| !row.missing && !row.installed && active.contains(&row.source_id))
        .map(|row| (row.id, row.path.as_path(), row.size, row.hashes.clone()));
    let held = holders(&olds, present, read);
    let several: HashSet<i64> = held
        .iter()
        .filter(|(_, held)| held.same.len() > 1)
        .map(|(id, _)| *id)
        .collect();
    let may_be_several = |m: &relocation::Match| {
        matches!(m.basis, Basis::SameChecksum | Basis::SameContentsByRomm)
            && held.get(&m.old).is_some_and(|held| held.unread)
    };
    let (out, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut found.clear)
        .into_iter()
        .partition(|m| (several.contains(&m.old) && m.basis.is_proof()) || may_be_several(m));
    found.clear = kept;
    found
        .ambiguous
        .extend(out.into_iter().map(|m| (m.old, vec![m.twin])));
    Ok(several)
}
