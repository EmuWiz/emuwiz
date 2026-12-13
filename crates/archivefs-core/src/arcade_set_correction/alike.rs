//! Finds missing files that the collection holds under another name.
//!
//! A loose file's content is known only once it was read, and reading the
//! whole collection would take hours. So only the few files that may well be
//! one of the missing ones are read; their checksums are remembered, which
//! also lets Play find them.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use super::overview::{Machine, Rom, set_name};
use super::rom_index::Held;
use crate::dat::arcade_member_hashes::MemberHashCache;
use crate::dat::mame_arcade_join::PhysicalReader;

/// All unread files of a missing file's size are read when they are no more
/// than this many, and no more than this many bytes.
const GROUP_FILES: usize = 1_000;
const GROUP_BYTES: u64 = 16 * 1024 * 1024;

/// What one overview may still read.
pub(super) struct Budget {
    files: usize,
    bytes: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            files: 8_000,
            bytes: 512 * 1024 * 1024,
        }
    }
}

type Collection = HashMap<PathBuf, (String, Vec<Held>)>;

/// The checksum a file should have: it carries the name and size of one of the
/// files its own set needs.
fn expected<'a>(
    machines: &'a HashMap<String, Machine>,
    container: &Path,
) -> HashMap<(&'a str, u64), &'a str> {
    let machine = set_name(container).and_then(|name| machines.get(name));
    let devices = machine.into_iter().flat_map(|machine| &machine.devices);
    machine
        .into_iter()
        .chain(devices.filter_map(|device| machines.get(device)))
        .flat_map(|machine| &machine.roms)
        .map(|rom| ((rom.name.as_str(), rom.size), rom.crc32.as_str()))
        .collect()
}

/// The name without its ending, for comparing: chips are often named alike
/// with another ending or a board's name in front.
fn stem(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.to_ascii_lowercase()
}

fn named_alike(one: &str, other: &str) -> bool {
    let (short, long) = if one.len() < other.len() {
        (one, other)
    } else {
        (other, one)
    };
    short == long || short.len() >= 3 && long.contains(short)
}

/// The unread files that may be one of `gaps`, the likeliest first.
fn candidates(
    gaps: &[&Rom],
    machines: &HashMap<String, Machine>,
    held: &Collection,
) -> Vec<(PathBuf, String, u64)> {
    let mut wanted: HashMap<u64, Vec<(&str, String)>> = HashMap::new();
    for gap in gaps {
        wanted
            .entry(gap.size)
            .or_default()
            .push((gap.crc32.as_str(), stem(&gap.name)));
    }
    let mut containers: Vec<_> = held.iter().collect();
    containers.sort_unstable_by_key(|(path, _)| *path);
    let mut lenders = Vec::new();
    let mut lent: BTreeSet<(u64, &str)> = BTreeSet::new();
    let mut groups: HashMap<u64, Vec<(PathBuf, String, u64)>> = HashMap::new();
    for (container, (_, files)) in containers {
        let expected = expected(machines, container);
        for file in files.iter().filter(|file| file.crc32.is_none()) {
            let Some(gaps) = wanted.get(&file.size) else {
                continue;
            };
            let found = || (container.clone(), file.name.clone(), file.size);
            match expected.get(&(file.name.as_str(), file.size)) {
                Some(crc32) => {
                    if gaps.iter().any(|(gap, _)| gap == crc32) && lent.insert((file.size, *crc32))
                    {
                        lenders.push(found());
                    }
                }
                None => groups.entry(file.size).or_default().push(found()),
            }
        }
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_unstable_by_key(|(size, files)| size.saturating_mul(files.len() as u64));
    for (size, mut files) in groups {
        let bytes = size.saturating_mul(files.len() as u64);
        if files.len() > GROUP_FILES || bytes > GROUP_BYTES {
            let names: BTreeSet<&str> = wanted
                .get(&size)
                .into_iter()
                .flatten()
                .map(|(_, name)| name.as_str())
                .collect();
            files.retain(|(_, name, _)| {
                let name = stem(name);
                names.iter().any(|gap| named_alike(gap, &name))
            });
        }
        lenders.append(&mut files);
    }
    lenders
}

/// Reads the files that may be one of `gaps`. Whether any was read.
pub(super) fn read(
    gaps: &[&Rom],
    machines: &HashMap<String, Machine>,
    held: &mut Collection,
    budget: &mut Budget,
    (library, cancel): (Option<&Path>, &AtomicBool),
    progress: &mut dyn FnMut(&str),
) -> bool {
    let files = candidates(gaps, machines, held);
    let mut reader = library
        .map(|library| PhysicalReader::with_cache(MemberHashCache::open_beside(library)))
        .unwrap_or_default();
    let mut any = false;
    for (at, (container, name, size)) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) || budget.files == 0 {
            break;
        }
        if *size > budget.bytes {
            continue;
        }
        if at % 50 == 0 {
            progress(&format!(
                "Looking for missing files under other names: {at} of {} read",
                files.len()
            ));
        }
        budget.files -= 1;
        budget.bytes -= size;
        let Some((_, crc32)) = reader.content_of(&container.join(name)) else {
            continue;
        };
        let file = held
            .get_mut(container)
            .and_then(|(_, files)| files.iter_mut().find(|file| file.name == *name));
        if let Some(file) = file {
            file.crc32 = Some(crc32);
            any = true;
        }
    }
    if let Some(cache) = reader.cache.as_mut() {
        cache.save();
    }
    any
}
