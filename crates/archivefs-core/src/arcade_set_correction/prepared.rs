//! The folder of links MAME reads a corrected set from.
//!
//! `<cache>/emuwiz/arcade-play/emuwiz-arcade-set-<set>-<hash>/`
//! - `files/<set>/<name MAME expects>` links to a loose file;
//! - `zip-N/<set>.zip` links to a ZIP holding files MAME finds by CRC32.
//!
//! Only links: nothing is extracted, so no space is needed and the original
//! stays the one copy. A folder is kept while its set still needs it, made
//! anew when the links would differ, and removed when they are of no use.
//! Deleting the whole cache only means they are made again.

use std::collections::BTreeSet;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::search::Place;
use super::{CorrectionRequest, Wanted};

const PREFIX: &str = "emuwiz-arcade-set-";
/// Most prepared sets kept. They are links of a few bytes; the limit keeps the
/// folder from growing for ever. The ones made longest ago go first, and are
/// made again when their game is opened.
const KEPT: usize = 2000;

pub(super) struct Prepared {
    pub(super) rompaths: Vec<PathBuf>,
    pub(super) links: Vec<PathBuf>,
}

/// Whether a ROM path is inside a folder made here. Those are searched before
/// the collection, which may hold another file under the same name. Told from
/// where the path really leads, so neither a name nor a link can pass for one.
pub(crate) fn is_prepared(path: &Path) -> bool {
    let Some(own) = own_folder().and_then(|folder| folder.canonicalize().ok()) else {
        return false;
    };
    let Ok(real) = path.canonicalize() else {
        return false;
    };
    let Some(set) = real.parent() else {
        return false;
    };
    set.parent() == Some(own.as_path())
        && set
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(PREFIX))
}

#[cfg(not(test))]
fn own_folder() -> Option<PathBuf> {
    folder_name().ok()
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FOLDER: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn own_folder() -> Option<PathBuf> {
    TEST_FOLDER.with(|folder| folder.borrow().clone())
}

fn folder_name() -> Result<PathBuf, String> {
    Ok(crate::disc_zip_stage::emuwiz_cache()?.join("arcade-play"))
}

/// Where prepared folders go: in the cache, beside the unpacked discs.
pub fn play_folder() -> Result<PathBuf, String> {
    let folder = folder_name()?;
    std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)))
        .map_err(|error| format!("the cache folder could not be made: {error}"))?;
    Ok(folder)
}

fn name_for(request: &CorrectionRequest<'_>) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let mut hash = Sha256::new();
    for path in [request.executable, request.set_path]
        .into_iter()
        .chain(request.extra_rompaths.iter().map(PathBuf::as_path))
    {
        hash.update(path.as_os_str().as_bytes());
        hash.update([0]);
    }
    let hash: String = hash
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{PREFIX}{}-{hash}", request.set)
}

/// Link path inside the folder, and what it points at.
fn plan(
    set: &str,
    wanted: &[Wanted],
    places: &std::collections::BTreeMap<usize, Place>,
    good: &[(String, PathBuf)],
) -> std::io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut links = Vec::new();
    let mut zips: Vec<&PathBuf> = Vec::new();
    let mut taken = BTreeSet::new();
    for (at, place) in places {
        let item = &wanted[*at];
        match place {
            Place::File(source) => {
                let name = if item.disk {
                    format!("{}.chd", item.name)
                } else {
                    item.name.clone()
                };
                let link = Path::new("files").join(&item.folder).join(name);
                if taken.insert(link.clone()) {
                    links.push((link, std::fs::canonicalize(source)?));
                }
            }
            Place::Zip(zip) if !zips.contains(&zip) => zips.push(zip),
            Place::Zip(_) => {}
        }
    }
    // MAME falls back on a ZIP member of the right name and the wrong content,
    // so another set's ZIP must not come before the set's own good files.
    for (name, source) in good.iter().filter(|_| !zips.is_empty()) {
        let link = Path::new("files").join(set).join(name);
        if taken.insert(link.clone()) {
            links.push((link, std::fs::canonicalize(source)?));
        }
    }
    // "files" is searched first: it has to be the first of the ROM paths.
    links.sort_by_key(|(link, _)| !link.starts_with("files"));
    for (number, zip) in zips.into_iter().enumerate() {
        links.push((
            Path::new(&format!("zip-{number}")).join(format!("{set}.zip")),
            std::fs::canonicalize(zip)?,
        ));
    }
    Ok(links)
}

/// Makes (or finds unchanged) the folder for this set.
pub(super) fn prepare(
    folder: &Path,
    request: &CorrectionRequest<'_>,
    wanted: &[Wanted],
    places: &std::collections::BTreeMap<usize, Place>,
    good: &[(String, PathBuf)],
) -> std::io::Result<Prepared> {
    let folder = folder.canonicalize()?;
    sweep(&folder);
    keep_newest(&folder, KEPT - 1);
    let links = plan(request.set, wanted, places, good)?;
    let home = folder.join(name_for(request));
    if !matches(&home, &links) {
        let fresh = tempfile::Builder::new()
            .prefix("making-")
            .tempdir_in(&folder)?;
        for (link, source) in &links {
            let link = fresh.path().join(link);
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent)?;
            }
            symlink(source, link)?;
        }
        remove_folder(&home)?;
        std::fs::rename(fresh.keep(), &home)?;
    }
    let mut rompaths: Vec<PathBuf> = Vec::new();
    for (link, _) in &links {
        if let Some(top) = link.components().next() {
            let path = home.join(top);
            if !rompaths.contains(&path) {
                rompaths.push(path);
            }
        }
    }
    Ok(Prepared {
        rompaths,
        links: links.iter().map(|(link, _)| home.join(link)).collect(),
    })
}

/// Whether `home` holds exactly these links.
fn matches(home: &Path, links: &[(PathBuf, PathBuf)]) -> bool {
    if !links
        .iter()
        .all(|(link, source)| std::fs::read_link(home.join(link)).is_ok_and(|to| to == *source))
    {
        return false;
    }
    links_in(home).len() == links.len()
}

/// Every entry that is not a folder, not following links.
fn links_in(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![(home.to_path_buf(), 0)];
    while let Some((folder, depth)) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && depth < 3 => folders.push((entry.path(), depth + 1)),
                _ => found.push(entry.path()),
            }
        }
    }
    found
}

/// Removes one folder made here. It holds links, which are removed and never
/// followed.
fn remove_folder(home: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(home) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(home),
        Ok(_) => Err(std::io::Error::other("not a folder EmuWiz made")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The set is of no use to MAME this way: its folder goes.
pub(super) fn remove(folder: &Path, request: &CorrectionRequest<'_>) {
    if let Ok(folder) = folder.canonicalize() {
        let _ = remove_folder(&folder.join(name_for(request)));
    }
}

/// Leaves at most `limit` prepared sets, the ones made last.
pub(super) fn keep_newest(folder: &Path, limit: usize) {
    let mut sets: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(PREFIX))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if sets.len() <= limit {
        return;
    }
    sets.sort();
    let excess = sets.len() - limit;
    for (_, path) in &sets[..excess] {
        let _ = remove_folder(path);
    }
}

/// Removes folders whose files are all gone, and ones never finished (a crash
/// while the links were made).
fn sweep(folder: &Path) {
    let old = |path: &Path| {
        std::fs::symlink_metadata(path)
            .and_then(|meta| meta.modified())
            .is_ok_and(|time| time.elapsed().is_ok_and(|age| age.as_secs() > 3600))
    };
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        let unfinished = name.starts_with("making-") && old(&path);
        let useless = name.starts_with(PREFIX)
            && old(&path)
            && !links_in(&path).iter().any(|link| {
                // Only a link is looked at, and a drive that is away says
                // "not found" too: the folder is then simply made again.
                link.exists()
            });
        if unfinished || useless {
            let _ = remove_folder(&path);
        }
    }
}
