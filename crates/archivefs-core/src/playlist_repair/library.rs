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

/// Reads the evidence. `journal_dir` is the rename journals' folder.
pub fn evidence(database: &Path, journal_dir: &Path) -> Result<Evidence, String> {
    let mut evidence = Evidence::default();
    // A source with two different destinations is not followed.
    let mut seen: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    for (from, to) in crate::catalogue_supersession::applied_renames_from_journals(journal_dir) {
        match seen.get(&from) {
            None => {
                seen.insert(from, Some(to));
            }
            Some(Some(known)) if *known == to => {}
            Some(_) => {
                seen.insert(from, None);
            }
        }
    }
    evidence.renamed = seen
        .into_iter()
        .filter_map(|(from, to)| Some((from, to?)))
        .collect();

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
