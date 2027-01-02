//! What a Nintendo Switch package (`.nsp`) says it is, read from its own
//! unencrypted file table. No key is used and nothing encrypted is looked at.
//!
//! A package can hold a small `.cnmt.xml` that states its title ID and type in
//! plain text, and its ticket is named after the title ID. Neither has to be
//! there. What they say is a statement of the file about itself, like its
//! name: never verification.
//!
//! The file is not trusted: every count and size is limited, and a package
//! that is broken, holds several titles or contradicts itself says nothing.
//!
//! Answers are kept in a notes file beside the library, as the library itself
//! takes no new tables (see `database/inside_titles.rs`). A note stands while
//! the library has the same size and modification time for the file. The notes
//! can be removed at any time: the packages are then read once more.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::io::Read as _;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use super::switch_kind::{SwitchKind, kind_of_id};
use crate::safe_read::{SafeFile, TrustedRoots, open_bounded_read};
use crate::scan_links::LinkResolver;

/// More files than any package has: every DLC of a game in one is some hundreds.
const MOST_FILES: u32 = 4096;
const MOST_NAME_BYTES: u32 = 512 * 1024;
const MOST_XML_BYTES: u64 = 64 * 1024;
const MOST_XML_FILES: usize = 16;
const MOST_NOTE_BYTES: u64 = 64 * 1024 * 1024;
const SAVE_EVERY: usize = 200;
/// Raised when the reader learns to understand more; older notes are dropped.
const VERSION: u32 = 1;

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let bytes = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let bytes = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// The one title ID the package states, `None` when it states none, several,
/// or is not a package that can be understood.
fn stated_id(file: &mut SafeFile) -> Option<u64> {
    let header = file.read_exact_at(0, 16, 16)?;
    if !header.starts_with(b"PFS0") {
        return None;
    }
    let (count, name_bytes) = (u32_at(&header, 4)?, u32_at(&header, 8)?);
    if count == 0 || count > MOST_FILES || name_bytes == 0 || name_bytes > MOST_NAME_BYTES {
        return None;
    }
    let entries_len = count as usize * 24;
    let entries = file.read_exact_at(16, entries_len, MOST_FILES as usize * 24)?;
    let names_at = 16 + entries_len as u64;
    let names = file.read_exact_at(names_at, name_bytes as usize, MOST_NAME_BYTES as usize)?;
    let data_at = names_at + u64::from(name_bytes);

    let mut statements = Vec::new();
    let mut tickets = BTreeSet::new();
    for entry in entries.chunks_exact(24) {
        let name = names.get(u32_at(entry, 16)? as usize..)?;
        let name = &name[..name.iter().position(|byte| *byte == 0)?];
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        let name = name.to_ascii_lowercase();
        if name.ends_with(".cnmt.xml") {
            statements.push((u64_at(entry, 0)?, u64_at(entry, 8)?));
        } else if let Some(rights) = name.strip_suffix(".tik") {
            tickets.insert(id_of_ticket(rights)?);
        }
    }
    if statements.is_empty() {
        let id = tickets.pop_first()?;
        return tickets.is_empty().then_some(id);
    }
    if statements.len() > MOST_XML_FILES {
        return None;
    }
    let mut ids = BTreeSet::new();
    for (offset, size) in statements {
        if size > MOST_XML_BYTES {
            return None;
        }
        let at = data_at.checked_add(offset)?;
        let xml = file.read_exact_at(at, size as usize, MOST_XML_BYTES as usize)?;
        ids.insert(id_in_xml(&xml)?);
    }
    let id = ids.pop_first()?;
    ids.is_empty().then_some(id)
}

/// A ticket is named by its rights ID: the title ID and the key generation,
/// 16 hexadecimal digits each.
fn id_of_ticket(rights: &str) -> Option<u64> {
    if rights.len() != 32 || !rights.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let id = u64::from_str_radix(rights.get(..16)?, 16).ok()?;
    is_switch_id(id).then_some(id)
}

fn is_switch_id(id: u64) -> bool {
    id >> 56 == 1
}

/// The ID in a `.cnmt.xml`, when its type is the one the ID itself stands for.
/// Only the `Type` and `Id` directly under the root count: the contents listed
/// further down have their own.
fn id_in_xml(xml: &[u8]) -> Option<u64> {
    use quick_xml::{Reader, events::Event};
    let text = std::str::from_utf8(xml).ok()?;
    let mut reader = Reader::from_str(text.trim_start_matches('\u{feff}'));
    let mut open: Vec<String> = Vec::new();
    let (mut kind, mut id) = (None::<String>, None::<String>);
    loop {
        match reader.read_event().ok()? {
            Event::Start(start) => {
                let name = std::str::from_utf8(start.name().as_ref()).ok()?.to_owned();
                match (open.len(), name.as_str()) {
                    (0, "ContentMeta") => {}
                    (0, _) => return None,
                    (1, "Type") if kind.is_none() => kind = Some(String::new()),
                    (1, "Id") if id.is_none() => id = Some(String::new()),
                    (1, "Type" | "Id") => return None,
                    _ => {}
                }
                open.push(name);
            }
            Event::Text(said) if open.len() == 2 => {
                let into = match open[1].as_str() {
                    "Type" => kind.as_mut()?,
                    "Id" => id.as_mut()?,
                    _ => continue,
                };
                into.push_str(&said.decode().ok()?);
            }
            Event::End(_) => {
                open.pop()?;
            }
            Event::DocType(_) | Event::CData(_) | Event::GeneralRef(_) => return None,
            Event::Eof if open.is_empty() => break,
            Event::Eof => return None,
            _ => {}
        }
    }
    let id = id?;
    let digits = id.trim();
    let digits = digits.strip_prefix("0x").unwrap_or(digits);
    if digits.len() != 16 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let id = u64::from_str_radix(digits, 16).ok()?;
    let stated = match kind?.trim() {
        "Application" => SwitchKind::Base,
        "Patch" => SwitchKind::Update,
        "AddOnContent" => SwitchKind::Dlc,
        _ => return None,
    };
    (is_switch_id(id) && kind_of_id(id) == Some(stated)).then_some(id)
}

/// Outer `None`: the file could not be opened, which says nothing about it.
fn read_package(row: &Path) -> Option<Option<u64>> {
    let real = crate::ps3_packages::package_read_location(row)?;
    let mut file = open_bounded_read(&real, &TrustedRoots::from_paths(real.parent())).ok()?;
    Some(stated_id(&mut file))
}

/// Whether `row`, or the file it links to, is on a network or FUSE mount by
/// the mount table. Neither that storage nor the file is asked, so storage
/// that stopped answering cannot hold this up.
fn is_on_remote_mount(row: &Path, storage: &LinkResolver) -> bool {
    storage.is_remote(row)
        || std::fs::read_link(row).is_ok_and(|target| {
            storage.is_remote(&row.parent().unwrap_or(Path::new("/")).join(target))
        })
}

fn is_package(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("nsp"))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Notes {
    version: u32,
    packages: HashMap<String, Note>,
}

/// What one package said (`None`: nothing) when it had this size and time.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Note {
    file: String,
    title_id: Option<u64>,
}

fn notes_path(library: &Path) -> PathBuf {
    let mut name = library.as_os_str().to_os_string();
    name.push(".switch-contents.json");
    PathBuf::from(name)
}

/// None to use (missing, damaged, another version) is no notes.
fn read_notes(library: &Path) -> HashMap<String, Note> {
    let read = || {
        let mut text = Vec::new();
        std::fs::File::open(notes_path(library))
            .ok()?
            .take(MOST_NOTE_BYTES)
            .read_to_end(&mut text)
            .ok()?;
        let notes: Notes = serde_json::from_slice(&text).ok()?;
        (notes.version == VERSION).then_some(notes.packages)
    };
    read().unwrap_or_default()
}

fn save_notes(library: &Path, packages: &HashMap<String, Note>) {
    let notes = Notes {
        version: VERSION,
        packages: packages.clone(),
    };
    let saved = serde_json::to_string(&notes)
        .map_err(|error| error.to_string())
        .and_then(|text| {
            crate::atomic_write_text(&notes_path(library), &text).map_err(|error| error.to_string())
        });
    if let Err(error) = saved {
        log::warn!("what Switch packages say about themselves was not kept: {error}");
    }
}

/// A package of the library: its path and its size and time as the library has
/// them. One whose path is not plain text is left out: notes cannot name it.
struct Listed {
    path: PathBuf,
    key: String,
    file: String,
    missing: bool,
}

fn listed(library: &Path) -> rusqlite::Result<Vec<Listed>> {
    let connection = Connection::open_with_flags(
        library,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    let mut statement = connection.prepare(
        "SELECT absolute_path_cached, size_bytes, modified_time_unix_seconds, \
                last_verified_missing_at IS NOT NULL \
         FROM archives WHERE size_bytes IS NOT NULL AND modified_time_unix_seconds IS NOT NULL \
         AND lower(substr(CAST(absolute_path_cached AS TEXT), -4)) = '.nsp' ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        let path = PathBuf::from(OsString::from_vec(row.get(0)?));
        let (size, modified): (i64, i64) = (row.get(1)?, row.get(2)?);
        Ok((path, format!("{size}:{modified}"), row.get(3)?))
    })?;
    let mut all = Vec::new();
    for row in rows {
        let (path, file, missing) = row?;
        if let Some(key) = path.to_str().map(str::to_owned) {
            all.push(Listed {
                path,
                key,
                file,
                missing,
            });
        }
    }
    Ok(all)
}

/// Reads the library's packages that are new or changed, for at most `time`,
/// until `cancel` is set or `pause` says so, and keeps what they say. How many
/// of them state a title ID. What was not reached is read by the next run.
///
/// The packages and the library are only read. A file that is not there, is no
/// longer as the library has it, or is on network or mounted storage is passed
/// over without an answer. Reads the disk: never on the window's own thread.
pub fn read_switch_contents(
    library: &Path,
    cancel: &AtomicBool,
    pause: &dyn Fn() -> bool,
    time: Duration,
) -> u64 {
    let started = Instant::now();
    let packages = match listed(library) {
        Ok(packages) => packages,
        Err(error) => {
            log::warn!("the Switch packages of the library were not listed: {error}");
            return 0;
        }
    };
    if packages.is_empty() {
        return 0;
    }
    let mut notes = read_notes(library);
    let (mut unsaved, mut found) = (0, 0);
    let storage = LinkResolver::live(None);
    for package in &packages {
        if cancel.load(Ordering::Relaxed) || pause() || started.elapsed() >= time {
            break;
        }
        let noted = notes.get(&package.key);
        if package.missing || noted.is_some_and(|note| note.file == package.file) {
            continue;
        }
        // Asked before anything about the file itself.
        if is_on_remote_mount(&package.path, &storage)
            || crate::identity_source::hashing::on_network_or_fuse(&package.path)
        {
            continue;
        }
        let as_listed = || {
            std::fs::metadata(&package.path)
                .is_ok_and(|now| crate::ingestion::inside_title_file_key(&now) == package.file)
        };
        if !as_listed() {
            continue;
        }
        let Some(title_id) = read_package(&package.path) else {
            continue;
        };
        if !as_listed() {
            continue;
        }
        found += u64::from(title_id.is_some());
        let file = package.file.clone();
        notes.insert(package.key.clone(), Note { file, title_id });
        unsaved += 1;
        if unsaved >= SAVE_EVERY {
            save_notes(library, &notes);
            unsaved = 0;
        }
    }
    if unsaved > 0 {
        let now: BTreeSet<&str> = packages.iter().map(|one| one.key.as_str()).collect();
        notes.retain(|path, _| now.contains(path.as_str()));
        save_notes(library, &notes);
    }
    found
}

/// What the packages say, by path, with the library each was noted for. The
/// window asks for it while drawing, so it is kept in memory and never read
/// there.
static KNOWN: RwLock<Option<HashMap<PathBuf, (PathBuf, u64)>>> = RwLock::new(None);

/// Takes up what was kept about the packages of `library`: done when the
/// library is read or counted. No package is opened. A note about a file that
/// changed since says nothing.
pub fn use_kept_switch_contents(library: &Path) {
    let notes = read_notes(library);
    let packages = if notes.is_empty() {
        Vec::new()
    } else {
        listed(library).unwrap_or_else(|error| {
            log::warn!("the Switch packages of the library were not listed: {error}");
            Vec::new()
        })
    };
    let mut known = KNOWN.write().unwrap_or_else(PoisonError::into_inner);
    let known = known.get_or_insert_default();
    known.retain(|_, (of, _)| of != library);
    for package in packages {
        if let Some(note) = notes.get(&package.key)
            && note.file == package.file
            && let Some(id) = note.title_id
        {
            known.insert(package.path, (library.to_path_buf(), id));
        }
    }
}

/// The title ID the package at `path` states, when it is known.
pub(super) fn id_in_contents(path: &Path) -> Option<u64> {
    if !is_package(path) {
        return None;
    }
    let known = KNOWN.read().unwrap_or_else(PoisonError::into_inner);
    known.as_ref()?.get(path).map(|(_, id)| *id)
}

#[cfg(test)]
pub(super) fn know_for_test(path: &Path, id: u64) {
    let mut known = KNOWN.write().unwrap_or_else(PoisonError::into_inner);
    known
        .get_or_insert_default()
        .insert(path.to_path_buf(), (PathBuf::from("/test"), id));
}

#[cfg(test)]
#[path = "switch_contents_tests.rs"]
mod tests;
