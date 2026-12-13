//! Finds the content MAME wants in the arcade folders. Reads only.
//!
//! Order: the set itself, its parent, BIOS, devices and other versions of the
//! same game; the extra folders' own files; hashes the library's arcade check
//! already read; then the file index of the whole collection.
//!
//! What counts as the same file: for a ZIP member, the size and CRC32 its
//! directory records (no data is read; MAME checks the content afterwards).
//! For a loose file, size, CRC32 and, when MAME gives one, SHA-1. For a disk
//! image, the SHA-1 in its CHD header.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::places::real_place;
use super::{Wanted, rom_index};
use crate::dat::arcade_member_hashes::{FileFingerprint, MemberHashCache};
use crate::dat::mame_arcade_join::PhysicalReader;
use crate::identity_source::hashing::{is_remote, storage_is_weak};
use crate::repair::duplicate_storage::{StorageClass, StorageMap};

/// Whether a file may be looked at and linked for a set. Network, FUSE and
/// archive-mounted storage may stop answering, and then so would everything
/// that follows the link: such a file is used only for a set on that same
/// mount, which needs it anyway. Told from the mount table: nothing is touched.
pub(super) struct Reachable {
    storage: StorageMap,
    home: Option<PathBuf>,
}

impl Reachable {
    pub(super) fn from(storage: StorageMap, own: &Path) -> Self {
        let home = storage.mount_point_of(own).map(Path::to_path_buf);
        Self { storage, home }
    }

    pub(super) fn allows(&self, path: &Path) -> bool {
        !may_hang(&self.storage, path)
            || self.home.is_some() && self.storage.mount_point_of(path) == self.home.as_deref()
    }

    /// A step on the way to the set's own mount is as good as allowed.
    fn passes(&self, step: &Path) -> bool {
        self.allows(step)
            || self
                .home
                .as_ref()
                .is_some_and(|home| home.starts_with(step))
    }

    /// Like [`Self::allows`], for where the path really leads.
    fn reaches(&self, path: &Path) -> bool {
        real_place(path, |step| self.passes(step)).is_some()
    }

    /// Whether there is something at `path` that may not be looked at.
    fn refuses(&self, path: &Path) -> bool {
        let refused = std::cell::Cell::new(false);
        let place = real_place(path, |step| {
            refused.set(!self.passes(step));
            !refused.get()
        });
        place.is_none() && refused.get()
    }
}

fn may_hang(storage: &StorageMap, path: &Path) -> bool {
    matches!(
        storage.class_of(path),
        StorageClass::Network | StorageClass::Virtual
    )
}

/// Most bytes read outside the set's own folder in one search.
const READ_ELSEWHERE: u64 = 256 * 1024 * 1024;
/// The same for a set on network or archive-mounted storage, all files.
const READ_REMOTE: u64 = 32 * 1024 * 1024;
/// Most loose files read outside the set's own folder.
const FILES_ELSEWHERE: usize = 400;
/// Most members read from one ZIP directory.
pub(super) const ZIP_MEMBERS: usize = 20_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Place {
    File(PathBuf),
    /// A member of this ZIP; MAME finds it there by its CRC32.
    Zip(PathBuf),
}

#[derive(Default)]
pub(super) struct Found {
    /// By position in the wanted list.
    pub(super) places: BTreeMap<usize, Place>,
    /// Sizes of the set's own loose files that are no file MAME wants.
    pub(super) own_sizes: Vec<u64>,
    /// Something is missing and the collection's index is not up to date.
    pub(super) look_further: bool,
    /// Given up before the end.
    pub(super) unfinished: bool,
    /// Arcade folders left alone because their storage may not answer.
    pub(super) not_searched: Vec<PathBuf>,
}

pub(super) struct Search {
    pub(super) wanted: Vec<Wanted>,
    /// Size and CRC32 of every file the set uses, found or not.
    pub(super) required: BTreeSet<(u64, String)>,
    pub(super) near: Vec<String>,
    pub(super) own: PathBuf,
    pub(super) roots: Vec<PathBuf>,
    pub(super) library: Option<PathBuf>,
    pub(super) index: Option<PathBuf>,
    pub(super) stop: Arc<AtomicBool>,
}

struct Reader {
    remembered: PhysicalReader,
    direct: PhysicalReader,
    seen: BTreeSet<PathBuf>,
    bytes_left: u64,
    files_left: usize,
    remote: bool,
}

pub(super) fn run(search: &Search) -> Found {
    let cache = |library: &PathBuf| MemberHashCache::open_beside(library);
    let remote = is_remote(&search.own);
    let mut reader = Reader {
        remembered: search
            .library
            .as_ref()
            .map(|library| PhysicalReader::with_cache(cache(library)))
            .unwrap_or_default(),
        direct: PhysicalReader::default(),
        seen: BTreeSet::new(),
        bytes_left: if remote { READ_REMOTE } else { READ_ELSEWHERE },
        files_left: FILES_ELSEWHERE,
        remote,
    };
    let mut found = Found::default();
    look(search, &mut reader, &mut found);
    if let Some(cache) = reader.remembered.cache.as_mut() {
        cache.save();
    }
    found
}

fn look(search: &Search, reader: &mut Reader, found: &mut Found) {
    let reachable = Reachable::from(StorageMap::load(), &search.own);
    let done = |found: &Found| {
        found.places.len() == search.wanted.len() || search.stop.load(Ordering::Relaxed)
    };
    // The set's own files first, and which of them are something else.
    if search.own.is_dir() {
        let mut unknown = Vec::new();
        for (path, size) in files_in(&search.own, None) {
            if done(found) {
                break;
            }
            if let Some(crc32) = try_file(search, reader, found, &path, size, true)
                && !search.required.contains(&(size, crc32))
            {
                unknown.push(size);
            }
        }
        found.own_sizes = unknown;
    } else {
        try_zip(search, found, &search.own);
    }
    for name in &search.near {
        for root in search.roots.iter().filter(|root| reachable.reaches(root)) {
            if done(found) {
                return;
            }
            let folder = root.join(name);
            if folder != search.own && reachable.reaches(&folder) {
                for (path, size) in files_in(&folder, Some(&reachable)) {
                    try_file(search, reader, found, &path, size, false);
                }
            }
            let zip = root.join(format!("{name}.zip"));
            if zip != search.own && reachable.reaches(&zip) {
                try_zip(search, found, &zip);
            }
        }
    }
    // The extra folders are the person's own BIOS folders: small, and their
    // archives may have any name.
    for root in search
        .roots
        .iter()
        .skip(1)
        .filter(|root| reachable.reaches(root))
    {
        for (path, size) in files_in(root, Some(&reachable)) {
            if done(found) {
                return;
            }
            if is_zip(&path) {
                try_zip(search, found, &path);
            } else {
                try_file(search, reader, found, &path, size, false);
            }
        }
    }
    if let Some(cache) = &reader.remembered.cache {
        let known: Vec<(usize, PathBuf)> = missing(search, found)
            .filter_map(|(at, item)| {
                let path = cache.holding(item.crc32.as_deref()?, item.sha1.as_deref()?)?;
                reachable.reaches(&path).then_some((at, path))
            })
            .collect();
        for (_, path) in known {
            if let Ok(meta) = std::fs::metadata(&path) {
                try_file(search, reader, found, &path, meta.len(), false);
            }
        }
    }
    let Some(index) = &search.index else { return };
    if done(found) {
        return;
    }
    let wanted: Vec<(usize, Wanted)> = missing(search, found)
        .map(|(at, item)| (at, item.clone()))
        .collect();
    for (at, item) in wanted {
        let places = if item.disk {
            rom_index::disk_candidates(index, &item.name)
        } else {
            rom_index::candidates(index, &item.name, item.size, item.crc32.as_deref())
        };
        for place in places {
            if search.stop.load(Ordering::Relaxed) || found.places.contains_key(&at) {
                break;
            }
            if !reachable.reaches(&place) {
                continue;
            }
            if is_zip(&place) {
                try_zip(search, found, &place);
            } else if let Ok(meta) = std::fs::metadata(&place) {
                try_file(search, reader, found, &place, meta.len(), false);
            }
        }
    }
    found.look_further =
        found.places.len() < search.wanted.len() && !rom_index::is_fresh(index, &search.roots);
    if found.places.len() < search.wanted.len() {
        found.not_searched = rom_index::not_searched(index);
        for root in &search.roots {
            if !found.not_searched.contains(root) && reachable.refuses(root) {
                found.not_searched.push(root.clone());
            }
        }
    }
}

fn missing<'a>(
    search: &'a Search,
    found: &Found,
) -> impl Iterator<Item = (usize, &'a Wanted)> + use<'a> {
    let have: BTreeSet<usize> = found.places.keys().copied().collect();
    search
        .wanted
        .iter()
        .enumerate()
        .filter(move |(at, _)| !have.contains(at))
}

/// The files directly in `folder`, by name; those a link or mount takes to
/// storage `reachable` refuses are left out.
fn files_in(folder: &Path, reachable: Option<&Reachable>) -> Vec<(PathBuf, u64)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<(PathBuf, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if reachable.is_some_and(|reachable| !reachable.reaches(&path)) {
                return None;
            }
            let meta = std::fs::metadata(&path).ok()?;
            meta.is_file().then_some((path, meta.len()))
        })
        .collect();
    files.sort();
    files
}

pub(super) fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

/// The file's CRC32 when it was read; a match is noted in `found`.
fn try_file(
    search: &Search,
    reader: &mut Reader,
    found: &mut Found,
    path: &Path,
    size: u64,
    own: bool,
) -> Option<String> {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("chd"))
    {
        try_chd(search, found, path);
        return None;
    }
    let alike = || {
        search
            .wanted
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.disk && item.size == size)
    };
    let have = |at: &usize| found.places.contains_key(at);
    if alike().next().is_none() || (!own && alike().all(|(at, _)| have(&at))) {
        return None;
    }
    if !reader.seen.insert(path.to_path_buf()) {
        return None;
    }
    let weak = storage_is_weak(path);
    let known = !weak
        && reader.remembered.cache.as_ref().is_some_and(|cache| {
            FileFingerprint::observe(path).is_some_and(|now| cache.lookup(&now).is_some())
        });
    if !known && (!own || reader.remote) {
        if reader.files_left == 0 || size > reader.bytes_left {
            return None;
        }
        reader.files_left -= 1;
        reader.bytes_left -= size;
    }
    let source = if weak {
        &mut reader.direct
    } else {
        &mut reader.remembered
    };
    let content = source.content_of(path)?;
    let matches: Vec<usize> = alike()
        .filter(|(_, item)| {
            item.crc32.as_ref().is_none_or(|crc| *crc == content.1)
                && item.sha1.as_ref().is_none_or(|sha1| *sha1 == content.0)
        })
        .map(|(at, _)| at)
        .collect();
    for at in &matches {
        found
            .places
            .entry(*at)
            .or_insert_with(|| Place::File(path.to_path_buf()));
    }
    Some(content.1)
}

fn try_chd(search: &Search, found: &mut Found, path: &Path) {
    let wanted: Vec<(usize, &Wanted)> = missing(search, found)
        .filter(|(_, item)| item.disk)
        .collect();
    if wanted.is_empty() {
        return;
    }
    let Ok(header) = crate::chd_identity::observe_chd_identity_file(path) else {
        return;
    };
    let sha1 = header.combined_sha1_hex();
    for (at, item) in wanted {
        if item.sha1.as_deref() == Some(sha1.as_str()) {
            found.places.insert(at, Place::File(path.to_path_buf()));
        }
    }
}

fn try_zip(search: &Search, found: &mut Found, zip: &Path) {
    let wanted: Vec<(usize, &Wanted)> = missing(search, found)
        .filter(|(_, item)| !item.disk && item.crc32.is_some())
        .collect();
    if wanted.is_empty() {
        return;
    }
    let members = zip_members(zip).unwrap_or_default();
    for (at, item) in wanted {
        if members
            .iter()
            .any(|(_, size, crc)| *size == item.size && Some(crc) == item.crc32.as_ref())
        {
            found.places.insert(at, Place::Zip(zip.to_path_buf()));
        }
    }
}

/// Name, size and CRC32 of each member, from the ZIP's directory alone.
pub(super) fn zip_members(zip: &Path) -> Option<Vec<(String, u64, String)>> {
    if !std::fs::metadata(zip).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(zip).ok()?;
    let mut archive = crate::zip_open::open_zip(file).ok()?;
    if archive.len() > ZIP_MEMBERS {
        return None;
    }
    let mut members = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let Ok(member) = archive.by_index_raw(index) else {
            continue;
        };
        if member.is_dir() || member.encrypted() {
            continue;
        }
        let Ok(name) = crate::zip_member_name::owned(member.name()) else {
            continue;
        };
        members.push((name, member.size(), format!("{:08x}", member.crc32())));
    }
    Some(members)
}
