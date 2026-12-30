//! The same contents are not the same copy (owner, r11). A checksum says that
//! two files hold one game; whether a file moved, or is one of several copies
//! kept on purpose, it does not say. So a match by contents counts as a move
//! only when the library has exactly one present file of those contents,
//! whatever its name, folder or date. That the old file has gone from storage
//! that is there is checked for every match, on its own.

use std::collections::{HashMap, HashSet};

use super::relocation::{self, Basis, Relocation, Row};
use super::romm_checksums::RommChecksums;
use crate::catalogue_reconciliation::{StrongHash, StrongHashAlgorithm};
use crate::{Database, Result};

fn hashes_of(row: &Row, romm: Option<&str>) -> Vec<StrongHash> {
    let mut out = row.hashes.clone();
    out.extend(romm.and_then(|hex| StrongHash::new(StrongHashAlgorithm::Sha1, hex)));
    out
}

/// Takes out of `found.clear` every match by contents of which there are
/// several present files, and returns the old records with such contents.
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
    let olds: Vec<(i64, Vec<StrongHash>)> = rows
        .iter()
        .filter(|row| row.missing && !row.installed && !moved.contains(&row.id))
        .map(|row| {
            let was = row.size.and_then(|size| read.at_old_place(&row.path, size));
            (row.id, hashes_of(row, was))
        })
        .filter(|(_, hashes)| !hashes.is_empty())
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
    let wanted: HashSet<&StrongHash> = olds.iter().flat_map(|(_, hashes)| hashes).collect();
    let mut present: HashMap<StrongHash, HashSet<i64>> = HashMap::new();
    for row in rows
        .iter()
        .filter(|row| !row.missing && !row.installed && active.contains(&row.source_id))
    {
        let now = row.size.and_then(|size| read.now_at(&row.path, size));
        for hash in hashes_of(row, now) {
            if wanted.contains(&hash) {
                present.entry(hash).or_default().insert(row.id);
            }
        }
    }
    let several: HashSet<i64> = olds
        .iter()
        .filter(|(_, hashes)| {
            let copies: HashSet<i64> = hashes
                .iter()
                .filter_map(|hash| present.get(hash))
                .flatten()
                .copied()
                .collect();
            copies.len() > 1
        })
        .map(|(id, _)| *id)
        .collect();
    let (out, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut found.clear)
        .into_iter()
        .partition(|m| several.contains(&m.old) && m.basis.is_proof());
    found.clear = kept;
    found
        .ambiguous
        .extend(out.into_iter().map(|m| (m.old, vec![m.twin])));
    Ok(several)
}
