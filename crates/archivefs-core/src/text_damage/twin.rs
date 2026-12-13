//! Finds the healthy copy of a damaged game in the library.
//!
//! No name or title is trusted: a folder is the same game when applying the
//! text-mode copy to its files gives every damaged file byte for byte.

use super::line_endings::copied_as_text;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Most bytes compared with one folder.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// Damaged files compared. A match on this many needs no more proof.
const ENOUGH: usize = 12;

fn files(folder: &Path) -> BTreeMap<String, (PathBuf, u64)> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .take(4_096)
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let name = entry.file_name().to_str()?.to_ascii_lowercase();
            meta.is_file().then(|| (name, (entry.path(), meta.len())))
        })
        .collect()
}

/// The first of `candidates` that is a healthy copy of `folder`, whose
/// `damaged` files are named.
pub fn healthy_copy(folder: &Path, damaged: &[String], candidates: &[PathBuf]) -> Option<PathBuf> {
    if damaged.is_empty() {
        return None;
    }
    let here = files(folder);
    let mut wanted: Vec<(String, &(PathBuf, u64))> = Vec::new();
    let mut total = 0;
    for name in damaged.iter().take(ENOUGH) {
        let name = name.to_ascii_lowercase();
        let file = here.get(&name)?;
        total += file.1;
        if total > MAX_BYTES {
            break;
        }
        wanted.push((name, file));
    }
    if wanted.is_empty() {
        return None;
    }
    let mut damaged_bytes: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    candidates
        .iter()
        .filter(|candidate| candidate.as_path() != folder)
        .find(|candidate| {
            let there = files(candidate);
            // Cheap first: every file is there, and no larger than its
            // damaged form, which only ever grew.
            let possible = wanted.iter().all(|(name, (_, size))| {
                there
                    .get(name)
                    .is_some_and(|(_, healthy)| healthy <= size && size - healthy <= *healthy)
            });
            possible
                && wanted.iter().all(|(name, (path, _))| {
                    let Ok(healthy) = std::fs::read(&there[name].0) else {
                        return false;
                    };
                    if !damaged_bytes.contains_key(name.as_str()) {
                        let Ok(bytes) = std::fs::read(path) else {
                            return false;
                        };
                        damaged_bytes.insert(name, bytes);
                    }
                    let damaged = &damaged_bytes[name.as_str()];
                    healthy != *damaged && copied_as_text(&healthy) == *damaged
                })
        })
        .cloned()
}
