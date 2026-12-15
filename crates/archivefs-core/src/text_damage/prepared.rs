//! The folder ScummVM reads a repaired game from.
//!
//! `<cache>/emuwiz/scummvm-play/emuwiz-repaired-<folder>-<hash>/<folder>/`
//! holds the rebuilt files and a link to each untouched one. A few kilobytes:
//! nothing large is copied, and the game folder is never written to. It is
//! used again while the game is unchanged, made anew when it is not, and can
//! be deleted at any time. Saves are not in it: ScummVM keeps them by game.

use super::Rebuilt;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const PREFIX: &str = "emuwiz-repaired-";
const UNFINISHED: &str = "making-";
/// Most repaired games kept; the ones made longest ago go first.
const KEPT: usize = 200;
/// Most remembered answers kept, one small file each.
const RECORDS_KEPT: usize = 4_000;
const MAX_ENTRIES: usize = 4_096;

#[cfg(test)]
thread_local! {
    /// Tests never touch the real cache.
    pub(super) static TEST_PLACE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn play_folder() -> Result<PathBuf, String> {
    #[cfg(test)]
    let test_place = TEST_PLACE.with_borrow(Clone::clone);
    #[cfg(not(test))]
    let test_place = None;
    let folder = match test_place {
        Some(place) => place,
        None => crate::disc_zip_stage::disc_play_folder()?.with_file_name("scummvm-play"),
    };
    std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)))
        .map_err(|error| format!("the cache folder could not be made: {error}"))?;
    Ok(folder)
}

pub(super) fn hash_of(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    Sha256::digest(path.as_os_str().as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn home_for(place: &Path, game: &Path) -> PathBuf {
    let name: String = game
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(|letter| letter.is_ascii_alphanumeric())
        .take(24)
        .collect();
    place.join(format!("{PREFIX}{name}-{}", hash_of(game)))
}

/// What the folder holds: links, and the rebuilt files in place of theirs.
fn links(game: &Path, rebuilt: &[Rebuilt]) -> std::io::Result<Vec<(std::ffi::OsString, PathBuf)>> {
    let mut links = Vec::new();
    for entry in std::fs::read_dir(game)? {
        let entry = entry?;
        let name = entry.file_name();
        if !rebuilt
            .iter()
            .any(|file| name.eq_ignore_ascii_case(&file.name))
        {
            links.push((name, entry.path()));
        }
        if links.len() > MAX_ENTRIES {
            return Err(std::io::Error::other(
                "the game folder holds too many files",
            ));
        }
    }
    links.sort();
    Ok(links)
}

/// Makes (or finds unchanged) the folder for `game` and returns it.
pub(super) fn prepare(place: &Path, game: &Path, rebuilt: &[Rebuilt]) -> std::io::Result<PathBuf> {
    let place = place.canonicalize()?;
    let game = game.canonicalize()?;
    if place.starts_with(&game) || game.starts_with(&place) {
        return Err(std::io::Error::other(
            "the cache folder and the game folder are inside each other",
        ));
    }
    let home = home_for(&place, &game);
    let inside = home.join(game.file_name().unwrap_or_default());
    let links = links(&game, rebuilt)?;
    if matches(&inside, &links, rebuilt) {
        return Ok(inside);
    }
    sweep(&place);
    keep_newest(&place, PREFIX, KEPT - 1);
    keep_newest(&place, super::RECORD, RECORDS_KEPT);
    let fresh = tempfile::Builder::new()
        .prefix(UNFINISHED)
        .tempdir_in(&place)?;
    let making = fresh.path().join(game.file_name().unwrap_or_default());
    std::fs::create_dir(&making)?;
    for (name, source) in &links {
        symlink(source, making.join(name))?;
    }
    for file in rebuilt {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o400)
            .open(making.join(&file.name))?
            .write_all(&file.bytes)?;
    }
    remove_folder(&home)?;
    std::fs::rename(fresh.path(), &home)?;
    // Renamed away: there is nothing left for the guard to delete.
    let _ = fresh.keep();
    Ok(inside)
}

fn matches(inside: &Path, links: &[(std::ffi::OsString, PathBuf)], rebuilt: &[Rebuilt]) -> bool {
    let count = std::fs::read_dir(inside).map_or(0, |entries| entries.count());
    count == links.len() + rebuilt.len()
        && links.iter().all(|(name, source)| {
            std::fs::read_link(inside.join(name)).is_ok_and(|to| to == *source)
        })
        && rebuilt.iter().all(|file| {
            let path = inside.join(&file.name);
            std::fs::symlink_metadata(&path)
                .is_ok_and(|meta| meta.is_file() && meta.len() == file.bytes.len() as u64)
                && std::fs::read(&path).is_ok_and(|bytes| bytes == file.bytes)
        })
}

/// Removes a folder made here. Its links are removed, never followed.
fn remove_folder(home: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(home) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(home),
        Ok(_) => Err(std::io::Error::other("not a folder EmuWiz made")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The repaired folder is of no use: it goes.
pub(super) fn remove(place: &Path, game: &Path) {
    if let (Ok(place), Ok(game)) = (place.canonicalize(), game.canonicalize()) {
        let _ = remove_folder(&home_for(&place, &game));
    }
}

fn entries(place: &Path, prefix: &str) -> Vec<(std::time::SystemTime, PathBuf)> {
    std::fs::read_dir(place)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect()
}

fn keep_newest(place: &Path, prefix: &str, limit: usize) {
    let mut made = entries(place, prefix);
    made.sort();
    let excess = made.len().saturating_sub(limit);
    for (_, path) in &made[..excess] {
        let _ = remove_folder(path).or_else(|_| std::fs::remove_file(path));
    }
}

/// Removes folders a crash left unfinished.
fn sweep(place: &Path) {
    for (time, path) in entries(place, UNFINISHED) {
        if time.elapsed().is_ok_and(|age| age.as_secs() > 3_600) {
            let _ = remove_folder(&path);
        }
    }
}
