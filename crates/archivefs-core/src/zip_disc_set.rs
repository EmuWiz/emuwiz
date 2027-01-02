//! A disc kept as a CUE sheet with its track files inside one ZIP (a PlayStation
//! game as `.cue` + `.bin`), made openable for one play.
//!
//! The emulator takes a file path, and Ratarmount reads a ZIP member through
//! Python's `zipfile` (see [`crate::archive_play_route`]), so the disc is
//! unpacked into a private folder that is removed when the emulator exits. The
//! ZIP is only ever read. Everything is decided from the ZIP's directory and the
//! CUE sheet before a single byte of a track is written: which sheet, which files
//! it names, whether they are all there, and how much space the copy needs.
//!
//! Names are kept exactly as the ZIP has them: the CUE sheet and its tracks are
//! never renamed, because the emulator names a game's memory card after the file
//! it was started from, and a renamed file would be a different game's card.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::game_identity::{StableFileMetadata, open_read_only_regular, still_same_file};
use crate::scan_links::library_link_roots;
use crate::zip_cartridge_stage::StagedCartridge;

/// Space left free after unpacking.
const RESERVE_BYTES: u64 = 1024 * 1024 * 1024;
/// A disc played from a ZIP is never unpacked if that would leave less than
/// this free on the drive it is unpacked to.
pub const FLOOR_AFTER_UNPACKING_BYTES: u64 = 30_000_000_000;

/// The mounted drive `folder` lives on, as its mount point (`/` for the system
/// drive). `None` when it cannot be told.
pub fn drive_of(folder: &Path) -> Option<String> {
    let real = std::fs::canonicalize(folder)
        .or_else(|_| {
            folder
                .parent()
                .map_or(Err(std::io::Error::other("none")), std::fs::canonicalize)
        })
        .ok()?;
    let table = std::fs::read_to_string("/proc/self/mounts").ok()?;
    table
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(|point| point.replace("\\040", " "))
        .filter(|point| real.starts_with(point))
        .max_by_key(|point| point.len())
}

/// Whether a copy of `copy_bytes` may be unpacked into `folder`: it must leave
/// at least `floor_bytes` free there. The refusal names the drive, what is
/// needed and what is free, and points at the Keep folder when one is set.
/// Nothing is written.
pub fn check_room_after_unpacking(
    folder: &Path,
    copy_bytes: u64,
    floor_bytes: u64,
    keep_folder: Option<&Path>,
) -> Result<(), String> {
    let free = crate::recovery::prepared_media::available_bytes(folder)?;
    let needed = copy_bytes.saturating_add(floor_bytes);
    if free >= needed {
        return Ok(());
    }
    let drive = drive_of(folder).unwrap_or_else(|| "the drive for temporary copies".into());
    let gb = |bytes: u64| bytes.div_ceil(1_000_000_000);
    let mut message = format!(
        "There is not enough room on {drive} to unpack this disc: it needs {} GB and EmuWiz keeps {} GB free, so {} GB must be free and {} GB is. Nothing was unpacked.",
        gb(copy_bytes),
        gb(floor_bytes),
        gb(needed),
        free / 1_000_000_000
    );
    if keep_folder.is_some() {
        message.push_str(
            " You have a Keep folder set: choose Keep copies in the settings for playing from a ZIP to unpack the disc there instead.",
        );
    }
    Err(message)
}

/// A CUE sheet is a few hundred bytes; anything larger is not one.
const MAX_CUE_BYTES: u64 = 1024 * 1024;

/// One CUE sheet in a ZIP with every file it names, all found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscSetInZip {
    /// The sheet's name inside the ZIP.
    pub cue: String,
    /// The sheet and its tracks: name inside the ZIP, size.
    files: Vec<(String, u64)>,
}

impl DiscSetInZip {
    /// The size of the unpacked copy.
    pub fn copy_bytes(&self) -> u64 {
        self.files.iter().map(|(_, size)| *size).sum()
    }

    /// Names of the files the copy holds, the sheet first.
    pub fn file_names(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|(name, _)| name.as_str())
    }
}

/// Reads only the ZIP's directory and its CUE sheet(s). One usable disc: that
/// disc. More than one: an error that names them (the person is never given
/// the first by silence). Nothing usable: the first sheet's own reason.
pub fn disc_set_in_zip(zip: &Path) -> Result<DiscSetInZip, String> {
    let file = open_read_only_regular(zip, &library_link_roots(zip))?;
    let mut sets = disc_sets_in(file)?;
    let usable: Vec<&DiscSetInZip> = sets.iter().filter_map(|set| set.as_ref().ok()).collect();
    match usable.len() {
        1 => Ok(usable[0].clone()),
        0 => Err(sets
            .swap_remove(0)
            .expect_err("no usable disc, so an error")),
        _ => Err(format!(
            "This ZIP holds {} discs ({}). EmuWiz cannot yet ask which one to start, so it \
             starts none of them. Put each disc in its own ZIP to play it.",
            usable.len(),
            usable
                .iter()
                .map(|set| set.cue.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Every CUE sheet in the ZIP: its disc, or the plain reason it cannot be one.
fn disc_sets_in(file: File) -> Result<Vec<Result<DiscSetInZip, String>>, String> {
    let mut archive = crate::zip_open::open_zip_for_use(file)
        .map_err(|error| format!("the ZIP could not be read: {error}"))?;
    let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
    for index in 0..archive.len() {
        let member = archive
            .by_index_raw(index)
            .map_err(|error| format!("the ZIP could not be read: {error}"))?;
        if member.is_dir() {
            continue;
        }
        let name = crate::zip_member_name::owned(member.name())
            .map_err(|_| "a file name in this ZIP cannot be read".to_string())?;
        if !safe_name(&name) {
            return Err(format!("the ZIP holds a file with an unsafe name ({name})"));
        }
        sizes.insert(name, member.size());
    }
    let cues: Vec<String> = sizes
        .keys()
        .filter(|name| name.to_ascii_lowercase().ends_with(".cue"))
        .cloned()
        .collect();
    if cues.is_empty() {
        return Err("the ZIP holds no .cue sheet".into());
    }
    let mut out = Vec::new();
    for cue in cues {
        let size = sizes[&cue];
        if size > MAX_CUE_BYTES {
            out.push(Err(format!("{cue} is too large to be a CUE sheet")));
            continue;
        }
        let mut text = Vec::new();
        archive
            .by_name(&cue)
            .map_err(|error| format!("{cue} could not be opened: {error}"))?
            .take(MAX_CUE_BYTES)
            .read_to_end(&mut text)
            .map_err(|error| format!("the ZIP is damaged: {error}"))?;
        out.push(set_for(&cue, &String::from_utf8_lossy(&text), &sizes));
    }
    Ok(out)
}

/// The disc a sheet describes, or why it cannot be played from this ZIP.
fn set_for(cue: &str, text: &str, sizes: &BTreeMap<String, u64>) -> Result<DiscSetInZip, String> {
    let folder = cue.rsplit_once('/').map_or("", |(folder, _)| folder);
    let mut files = vec![(cue.to_owned(), sizes[cue])];
    let mut named = 0;
    for name in cue_file_names(text) {
        named += 1;
        if name.contains(['/', '\\']) || name == ".." || name.is_empty() {
            return Err(format!(
                "{cue} names a file in another folder ({name}), which EmuWiz does not unpack"
            ));
        }
        let member = if folder.is_empty() {
            name.clone()
        } else {
            format!("{folder}/{name}")
        };
        match sizes.get(&member) {
            Some(size) => {
                if !files.iter().any(|(have, _)| *have == member) {
                    files.push((member, *size));
                }
            }
            None => {
                let other_case = sizes
                    .keys()
                    .find(|have| have.eq_ignore_ascii_case(&member))
                    .map(|have| have.rsplit('/').next().unwrap_or(have).to_owned());
                return Err(match other_case {
                    Some(actual) => format!(
                        "{cue} names {name}, but the ZIP holds {actual}: the capital letters differ. \
                         EmuWiz does not rename files, and the emulator would not find it."
                    ),
                    None => format!("{cue} names {name}, which is not in the ZIP"),
                });
            }
        }
    }
    if named == 0 {
        return Err(format!("{cue} names no track file"));
    }
    Ok(DiscSetInZip {
        cue: cue.to_owned(),
        files,
    })
}

/// The file names after `FILE` in a sheet, quoted or not.
fn cue_file_names(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches('\u{feff}');
            let rest = line
                .get(..4)
                .filter(|word| word.eq_ignore_ascii_case("FILE"))?;
            let rest = line[rest.len()..].trim_start();
            if let Some(quoted) = rest.strip_prefix('"') {
                Some(quoted[..quoted.find('"')?].to_owned())
            } else {
                rest.split_whitespace().next().map(str::to_owned)
            }
        })
        .collect()
}

fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['\\', '\0'])
        && Path::new(name)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !name.rsplit('/').next().unwrap_or("").starts_with('.')
}

/// Unpacks the set into a private folder in `folder`. Space is asked first,
/// with the real size; `cancel` stops it and leaves nothing behind; a folder
/// left by an earlier crash is removed first when its maker is gone and no
/// process has anything in it. Slow: never call it on the GUI thread.
pub fn stage_set_for_play(
    zip: &Path,
    set: &DiscSetInZip,
    folder: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<StagedCartridge, String> {
    let file = open_read_only_regular(zip, &library_link_roots(zip))?;
    let before = StableFileMetadata::from_file(&file).map_err(|error| error.to_string())?;
    drop(file);
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    crate::disc_zip_stage::sweep_abandoned(folder);
    let total = set.copy_bytes();
    let needed = total.saturating_add(RESERVE_BYTES);
    let free = crate::recovery::prepared_media::available_bytes(folder)?;
    if free < needed {
        return Err(format!(
            "not enough free space to unpack this disc: {} GB needed, {} GB free",
            needed.div_ceil(1_000_000_000),
            free / 1_000_000_000
        ));
    }
    // A private folder removes itself when dropped, so a failure or a Cancel
    // leaves nothing behind.
    let dir = crate::disc_zip_stage::private_play_folder(folder)?;
    let mut done = 0_u64;
    for (name, size) in &set.files {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("the copy could not be made: {error}"))?;
        }
        done = unpack_member(zip, name, *size, &path, cancel, progress, done, total)?;
    }
    if !still_same_file(zip, &library_link_roots(zip), &before) {
        return Err("the ZIP changed while it was unpacked".into());
    }
    let cue = dir.path().join(&set.cue);
    Ok(StagedCartridge::copied(dir, cue))
}

#[allow(clippy::too_many_arguments)]
fn unpack_member(
    zip: &Path,
    name: &str,
    size: u64,
    path: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
    mut done: u64,
    total: u64,
) -> Result<u64, String> {
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("the copy could not be created: {error}"))?;
    let file = open_read_only_regular(zip, &library_link_roots(zip))?;
    let mut archive = crate::zip_open::open_zip_for_use(file)
        .map_err(|error| format!("the ZIP could not be read: {error}"))?;
    let mut member = archive
        .by_name(name)
        .map_err(|error| format!("{name} could not be opened: {error}"))?;
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut read_total = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        // Reading to the end is what makes the ZIP's checksum be checked.
        let read = member
            .read(&mut buffer)
            .map_err(|error| format!("the ZIP is damaged: {error}"))?;
        if read == 0 {
            break;
        }
        read_total += read as u64;
        if read_total > size {
            return Err(format!("{name} is larger than the ZIP says"));
        }
        out.write_all(&buffer[..read])
            .map_err(|error| format!("the copy could not be written: {error}"))?;
        done += read as u64;
        progress(done, total);
    }
    if read_total != size {
        return Err(format!("{name} is shorter than the ZIP says"));
    }
    Ok(done)
}

#[cfg(test)]
mod tests;
