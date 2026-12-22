//! Official TOSEC catalogues whose header forgets to name the project.
//!
//! About a hundred catalogues of the 2025-03-13 release leave out
//! `<homepage>TOSEC</homepage>`. Such a file is accepted only when two
//! independent things hold: its file name and header follow the release
//! convention exactly, and it lies in a release whose other catalogues do
//! identify themselves. A name alone never suffices.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::dat::model::ParsedDat;

/// Catalogues in the same folder that must identify themselves.
const MIN_RECOGNISED_NEIGHBOURS: usize = 50;
/// Bounds on the look at the folder, whatever it holds.
const MAX_ENTRIES_EXAMINED: usize = 20_000;
const MAX_HEADERS_READ: usize = 500;
/// The longest header in the 2025-03-13 release ends before 1 KiB.
const MAX_HEADER_BYTES: u64 = 8 * 1024;

pub(super) fn is_release_member(path: &Path, dat: &ParsedDat) -> bool {
    follows_release_convention(path, dat)
        && (is_managed_copy(path) || has_recognised_neighbours(path))
}

/// `NAME (TOSEC-vYYYY-MM-DD)` in the description, NAME and the date in their
/// own fields, an author, and the same text as the file name (which may add a
/// build suffix, `_CM`).
fn follows_release_convention(path: &Path, dat: &ParsedDat) -> bool {
    let source = &dat.source;
    let (Some(name), Some(description), Some(version), Some(author), Some(stem)) = (
        source.name.as_deref(),
        source.description.as_deref(),
        source.version.as_deref(),
        source.author.as_deref(),
        path.file_stem().and_then(|stem| stem.to_str()),
    ) else {
        return false;
    };
    if author.trim().is_empty() || !name.contains(" - ") || !is_release_date(version) {
        return false;
    }
    let base = format!("{name} (TOSEC-v{version}");
    let suffix_is_fine = |rest: &str| {
        rest == ")"
            || rest
                .strip_prefix('_')
                .and_then(|rest| rest.strip_suffix(')'))
                .is_some_and(|build| {
                    !build.is_empty() && build.chars().all(|c| c.is_ascii_uppercase())
                })
    };
    description.strip_prefix(&base) == Some(")")
        && stem.strip_prefix(&base).is_some_and(suffix_is_fine)
}

fn is_release_date(version: &str) -> bool {
    version.len() == 10
        && version.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 4 | 7) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
}

/// EmuWiz's own copy of a release already accepted:
/// `<store>/materialized/<sha256>/...`, for which the store holds both the
/// snapshot record and its content. Only catalogues that passed the import
/// from the release itself are ever put there, so a selection too small to
/// show its neighbours stays usable.
fn is_managed_copy(path: &Path) -> bool {
    let is_file = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    };
    path.ancestors().skip(1).any(|folder| {
        let (Some(digest), Some(parent)) = (
            folder.file_name().and_then(|name| name.to_str()),
            folder.parent(),
        ) else {
            return false;
        };
        if digest.len() != 64
            || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            || parent.file_name().is_none_or(|name| name != "materialized")
        {
            return false;
        }
        let Some(store) = parent.parent().map(|root| root.join("tosec-release-pack")) else {
            return false;
        };
        is_file(&store.join("snapshots").join(format!("{digest}.json")))
            && is_file(&store.join("objects").join(digest))
    })
}

fn has_recognised_neighbours(path: &Path) -> bool {
    let Some(entries) = path.parent().and_then(|folder| folder.read_dir().ok()) else {
        return false;
    };
    entries
        .take(MAX_ENTRIES_EXAMINED)
        .flatten()
        .filter(|entry| {
            // Never through a link: it could lead out of the release.
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && Some(entry.file_name().as_os_str()) != path.file_name()
                && entry.file_name().to_str().is_some_and(|name| {
                    name.contains(" (TOSEC-v") && name.to_ascii_lowercase().ends_with(".dat")
                })
        })
        .take(MAX_HEADERS_READ)
        .filter(|entry| header_names_tosec(&entry.path()))
        .take(MIN_RECOGNISED_NEIGHBOURS)
        .count()
        == MIN_RECOGNISED_NEIGHBOURS
}

/// Whether the header's own homepage field names the project. Reads only the
/// start of the file; the full import still parses each catalogue by itself.
fn header_names_tosec(path: &Path) -> bool {
    let mut start = Vec::new();
    let read = File::open(path)
        .and_then(|file| file.take(MAX_HEADER_BYTES).read_to_end(&mut start))
        .is_ok();
    let start = String::from_utf8_lossy(&start).to_ascii_lowercase();
    read && start
        .split_once("</header>")
        .and_then(|(header, _)| header.split_once("<homepage>"))
        .and_then(|(_, rest)| rest.split_once("</homepage>"))
        .is_some_and(|(homepage, _)| {
            let homepage = homepage.trim();
            homepage == "tosec" || homepage.contains("tosecdev.org")
        })
}
