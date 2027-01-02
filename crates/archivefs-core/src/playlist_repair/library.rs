//! The evidence for [`super::preview`] from the rename journals and the
//! library's records, read only. Nothing is scanned: the library is read as
//! it is, and only the files a playlist's entries name are looked at later.

use super::{Evidence, RecordedFile};
use crate::database::open_read_only_connection;
use rusqlite::types::ValueRef;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

fn path_of(value: ValueRef<'_>) -> Option<PathBuf> {
    let bytes = value.as_bytes().ok()?;
    (!bytes.is_empty()).then(|| PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

/// The checksum a catalogue audit saved for a file (`audited_hashes.crc32`).
fn crc_in(facts: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(facts).ok()?;
    let crc = value.get("audited_hashes")?.get("crc32")?.as_str()?;
    (crc.len() <= 8 && crc.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| format!("{:0>8}", crc.to_ascii_uppercase()))
}

/// Where the file that left each path is after every recorded move, played in
/// the order they were made (`moves`, earliest first). Joined without their
/// order, B to C followed by A to B would send A's file to C, which is another
/// game. Not in the answer: a path that different files left and that are in
/// different places now, and a file whose place another one took since.
#[must_use]
pub fn where_files_went(moves: &[(PathBuf, PathBuf)]) -> BTreeMap<PathBuf, PathBuf> {
    // Each departure: the path left, and where that file is now.
    let mut left: Vec<(&PathBuf, Option<&PathBuf>)> = Vec::new();
    // The departures whose file is at a path now.
    let mut at: BTreeMap<&PathBuf, Vec<usize>> = BTreeMap::new();
    for (from, to) in moves {
        let mut file = at.remove(from).unwrap_or_default();
        file.push(left.len());
        left.push((from, None));
        if let Some(before) = at.remove(to) {
            // The same game renamed the same way once more stays known.
            if before
                .iter()
                .any(|old| file.iter().any(|new| left[*old].0 == left[*new].0))
            {
                file.extend(before);
            } else {
                for gone in before {
                    left[gone].1 = None;
                }
            }
        }
        for departure in &file {
            left[*departure].1 = Some(to);
        }
        at.insert(to, file);
    }
    let mut found: BTreeMap<&PathBuf, Option<&PathBuf>> = BTreeMap::new();
    for (from, now) in left {
        found
            .entry(from)
            .and_modify(|known| *known = known.filter(|known| Some(*known) == now))
            .or_insert(now);
    }
    found
        .into_iter()
        .filter_map(|(from, now)| Some((from.clone(), now?.clone())))
        .filter(|(from, now)| from != now)
        .collect()
}

/// Reads the evidence. `journal_dir` is the rename journals' folder.
pub fn evidence(database: &Path, journal_dir: &Path) -> Result<Evidence, String> {
    let moves = crate::catalogue_supersession::applied_renames_in_order(journal_dir);
    let mut evidence = Evidence {
        renamed: where_files_went(&moves),
        ..Evidence::default()
    };

    let connection = open_read_only_connection(database).map_err(|error| error.to_string())?;
    let mut ids: BTreeMap<i64, PathBuf> = BTreeMap::new();
    {
        let mut statement = connection
            .prepare("SELECT id, absolute_path_cached, size_bytes FROM archives")
            .map_err(|error| error.to_string())?;
        let mut rows = statement.query([]).map_err(|error| error.to_string())?;
        while let Some(row) = rows.next().map_err(|error| error.to_string())? {
            let id: i64 = row.get(0).map_err(|error| error.to_string())?;
            let Some(path) = path_of(row.get_ref(1).map_err(|error| error.to_string())?) else {
                continue;
            };
            let size: Option<i64> = row.get(2).map_err(|error| error.to_string())?;
            evidence.files.insert(
                path.clone(),
                RecordedFile {
                    size: size.and_then(|size| u64::try_from(size).ok()),
                    ..RecordedFile::default()
                },
            );
            ids.insert(id, path);
        }
    }
    let mut statement = connection
        .prepare("SELECT archive_id, verification_state, facts_json FROM library_dat_identities")
        .map_err(|error| error.to_string())?;
    let mut rows = statement.query([]).map_err(|error| error.to_string())?;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let id: i64 = row.get(0).map_err(|error| error.to_string())?;
        let state: String = row.get(1).map_err(|error| error.to_string())?;
        let Some(record) = ids.get(&id).and_then(|path| evidence.files.get_mut(path)) else {
            continue;
        };
        if state == "verified_single_match" {
            record.catalogued = true;
            if let Some(crc) = row
                .get_ref(2)
                .ok()
                .and_then(|facts| facts.as_bytes().ok())
                .and_then(crc_in)
            {
                record.crcs.insert(crc);
            }
        }
    }
    Ok(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn went(moves: &[(&str, &str)]) -> Vec<(String, String)> {
        let moves: Vec<(PathBuf, PathBuf)> = moves
            .iter()
            .map(|(from, to)| (PathBuf::from(from), PathBuf::from(to)))
            .collect();
        where_files_went(&moves)
            .into_iter()
            .map(|(from, to)| (from.display().to_string(), to.display().to_string()))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(from, to)| ((*from).to_string(), (*to).to_string()))
            .collect()
    }

    #[test]
    fn renames_are_played_in_the_order_they_were_made() {
        // The game at /b went to /c first; another one took the name /b later.
        assert_eq!(
            went(&[("/b", "/c"), ("/a", "/b")]),
            pairs(&[("/a", "/b"), ("/b", "/c")])
        );
        // The other way round it is one game renamed twice.
        assert_eq!(
            went(&[("/a", "/b"), ("/b", "/c")]),
            pairs(&[("/a", "/c"), ("/b", "/c")])
        );
        // Two games left /a and are in two places: neither is chosen.
        assert_eq!(went(&[("/a", "/b"), ("/a", "/c")]), pairs(&[]));
        // The same rename made again is still that game; there and back is home.
        assert_eq!(went(&[("/a", "/b"), ("/a", "/b")]), pairs(&[("/a", "/b")]));
        assert_eq!(went(&[("/a", "/b"), ("/b", "/a")]), pairs(&[("/b", "/a")]));
        // Another game took the place since: where the first is, is not known.
        assert_eq!(went(&[("/a", "/c"), ("/b", "/c")]), pairs(&[("/b", "/c")]));
    }
}
