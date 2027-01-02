//! Which floppy images inside an archive make up one home-computer game.
//!
//! These systems save into their disks, so a set is only ever played from a
//! persistent copy (`launch::game_working_copy`). Selection reads names and
//! sizes alone. A set is refused, never trimmed, when a file in it is not a
//! disk image of the system, a disk or the set is too large, or the disks do
//! not all name one game. The one exception is a folder named `alts`: the
//! Neo Kobe collections keep spare dumps of the same disks there, and the
//! main dump beside it is the one taken.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::dat::archive::ArchiveMemberSourceError;
use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::sevenz::SevenZArchiveSource;
use crate::game_identity::MAX_LOOSE_ROM_BYTES;
use crate::scan_links::library_link_roots;
use crate::zip_floppy_set::{
    MAX_FLOPPY_DISK_BYTES, MAX_FLOPPY_DISKS, MAX_FLOPPY_SET_BYTES, boot_order,
};

/// The most files and folders looked at in one archive.
const MAX_ARCHIVE_ENTRIES: usize = 256;

pub const X68000: &str = "Sharp X68000";
pub const PC_8801: &str = "NEC PC-8801";

/// The disk image formats a zipped game of this system is staged for.
pub fn formats(platform_id: &str) -> Option<&'static [&'static str]> {
    match platform_id {
        // Formats both the platform registry and the PX68k core know.
        X68000 => Some(&["hdm", "xdf", "dim", "d88"]),
        PC_8801 => Some(&["d88"]),
        _ => None,
    }
}

/// Whether `path` is an archive whose disks would be staged for `platform_id`.
pub fn is_request(path: &Path, platform_id: &str) -> bool {
    formats(platform_id).is_some()
        && path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            e.eq_ignore_ascii_case("zip")
                || (platform_id == PC_8801 && e.eq_ignore_ascii_case("7z"))
        })
}

/// Whether `path` is a 7z archive.
pub(crate) fn is_7z(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("7z"))
}

/// Whether the 7z at `path` holds one game's disks. An archive that is beyond
/// what EmuWiz reads by itself answers `None`: Play may be offered and decides
/// once the archive is mounted, but it rules no other system out.
pub(crate) fn sevenz_fits(path: &Path, platform_id: &str) -> Option<bool> {
    if !crate::archive_mount_stage::ratarmount_installed() {
        return Some(false);
    }
    match SevenZArchiveSource::open(
        path,
        &library_link_roots(path),
        ArchiveLimits::default(),
        &AtomicBool::new(false),
    ) {
        Ok(archive) => {
            let entries: Vec<(&str, u64)> = archive.member_metadata().collect();
            Some(select(&entries, platform_id).is_ok())
        }
        Err(ArchiveMemberSourceError::Unsupported { .. }) => None,
        Err(_) => Some(false),
    }
}

/// The set's disks inside a mounted archive, in drive order, with the sizes
/// they were chosen by. Only plain files and folders may be there, so no name
/// leads out of the mount.
pub(crate) fn select_mounted(
    root: &Path,
    platform_id: &str,
) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut entries: Vec<(String, u64)> = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let listing = std::fs::read_dir(root.join(&folder))
            .map_err(|e| format!("the mounted archive could not be listed: {e}"))?;
        for entry in listing {
            let entry = entry.map_err(|e| e.to_string())?;
            let inside = folder.join(entry.file_name());
            let meta = std::fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
            if entries.len() + folders.len() >= MAX_ARCHIVE_ENTRIES {
                return Err("it holds more files than one game may have".into());
            }
            if meta.is_dir() {
                folders.push(inside);
            } else if let (true, Some(name)) = (meta.is_file(), inside.to_str()) {
                entries.push((name.to_string(), meta.len()));
            } else {
                return Err("it holds something that is not a plain file".into());
            }
        }
    }
    // Folders are listed in no particular order.
    entries.sort();
    let names: Vec<(&str, u64)> = entries
        .iter()
        .map(|(n, size)| (n.as_str(), *size))
        .collect();
    Ok(select(&names, platform_id)?
        .into_iter()
        .map(|(at, _)| (PathBuf::from(&entries[at].0), entries[at].1))
        .collect())
}

/// Drops trailing `{...}` and `[...]` notes, which follow the disk label.
fn without_notes(mut stem: &str) -> &str {
    loop {
        let trimmed = stem.trim_end();
        let open = match trimmed.as_bytes().last() {
            Some(b'}') => trimmed.rfind(" {"),
            Some(b']') => trimmed.rfind(" ["),
            _ => None,
        };
        match open {
            Some(at) if at > 0 => stem = &trimmed[..at],
            _ => return trimmed,
        }
    }
}

fn label_says(stem: &str, words: &[&str]) -> bool {
    stem.rsplit_once(" (").is_some_and(|(_, label)| {
        label
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| words.iter().any(|w| w.eq_ignore_ascii_case(word)))
    })
}

fn is_user_disk(stem: &str) -> bool {
    label_says(stem, &["user", "save"])
}

/// A disk named for starting the game, as Ys II's "Program disk" is beside
/// its "Disk A", which starts nothing.
fn is_boot_disk(stem: &str) -> bool {
    label_says(stem, &["program", "system", "boot", "startup"]) && !is_user_disk(stem)
}

/// The set's members in drive order, as indexes into `entries`, given as
/// `(name, size)`.
fn is_alternate(name: &str) -> bool {
    Path::new(name).parent().is_some_and(|folder| {
        folder
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case("alts"))
    })
}

/// An X68000 game installed on its own hard-disk image: the one `.hdf` in the
/// archive, with nothing beside it.
fn hard_disk(entries: &[(&str, u64)]) -> Option<usize> {
    let mut files = entries
        .iter()
        .enumerate()
        .filter(|(_, (name, _))| !is_alternate(name));
    let (index, (name, size)) = files.next()?;
    let is_image = Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("hdf"));
    (files.next().is_none() && is_image && *size > 0 && *size <= MAX_LOOSE_ROM_BYTES)
        .then_some(index)
}

pub(crate) fn select(
    entries: &[(&str, u64)],
    platform_id: &str,
) -> Result<Vec<(usize, &'static str)>, String> {
    let formats = formats(platform_id).ok_or("this system's disks are not staged")?;
    if platform_id == X68000
        && let Some(index) = hard_disk(entries)
    {
        return Ok(vec![(index, "hdf")]);
    }
    let mut disks = Vec::new();
    let mut stems = Vec::new();
    let mut total = 0u64;
    for (index, (name, size)) in entries.iter().enumerate() {
        let path = Path::new(name);
        if is_alternate(name) {
            continue;
        }
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let (Some(format), Some(stem)) = (
            formats
                .iter()
                .copied()
                .find(|format| format.eq_ignore_ascii_case(extension)),
            path.file_stem().and_then(|s| s.to_str()),
        ) else {
            return Err(
                "it holds a file that is not a disk image of this system; nothing was selected"
                    .into(),
            );
        };
        if *size == 0 || *size > MAX_FLOPPY_DISK_BYTES {
            return Err("one of its disk images is empty or too large".into());
        }
        total = total.saturating_add(*size);
        disks.push((index, format));
        stems.push(without_notes(stem));
    }
    if disks.is_empty() {
        return Err("it holds no disk image of this system".into());
    }
    if disks.len() > MAX_FLOPPY_DISKS || total > MAX_FLOPPY_SET_BYTES {
        return Err("it holds more disks than one game may have".into());
    }
    let order = boot_order(&stems)
        .ok_or("its disks do not all name the same game (or repeat a disk); none was selected")?;
    let mut distinct = stems.clone();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() != stems.len() {
        return Err("two of its disks have the same name; none was selected".into());
    }
    let mut order = order;
    let mut boots = order.iter().enumerate();
    if let Some((at, _)) = boots.find(|(_, disk)| is_boot_disk(stems[**disk]))
        && !boots.any(|(_, disk)| is_boot_disk(stems[*disk]))
    {
        let boot = order.remove(at);
        order.insert(0, boot);
    }
    // A PC-8801 game asks for its user disk in drive 2 and writes to whatever
    // is there, which must not be one of its program disks.
    if platform_id == PC_8801
        && let Some(at) = order.iter().position(|&disk| is_user_disk(stems[disk]))
        && at > 1
    {
        let user = order.remove(at);
        order.insert(1, user);
    }
    Ok(order.into_iter().map(|at| disks[at]).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The archive kept elsewhere, with a link to it in the library.
    #[test]
    fn a_7z_floppy_game_that_is_a_link_fits_like_the_file_it_leads_to() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["library", "elsewhere"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        let (real, link) = (root.join("elsewhere/g.7z"), root.join("library/g.7z"));
        let disk = vec![0_u8; 1_261_568];
        crate::archive_mount_stage::tests::write_7z(
            &real,
            &[("Game (Disk 1).xdf", &disk), ("Game (Disk 2).xdf", &disk)],
        );
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(sevenz_fits(&link, X68000), sevenz_fits(&real, X68000));
        if crate::archive_mount_stage::ratarmount_installed() {
            assert_eq!(sevenz_fits(&link, X68000), Some(true));
        } else {
            eprintln!("only compared: Ratarmount is not installed here");
        }
    }

    fn pick<'a>(names: &[&'a str]) -> Result<Vec<&'a str>, String> {
        let entries: Vec<(&str, u64)> = names.iter().map(|n| (*n, 1_261_568)).collect();
        select(&entries, X68000).map(|set| set.into_iter().map(|(index, _)| names[index]).collect())
    }

    #[test]
    fn every_disk_format_staged_for_a_system_passes_that_systems_launch_check() {
        for platform in [X68000, PC_8801] {
            for extension in formats(platform).unwrap() {
                assert!(
                    crate::launch::unverified_media::platform_lists_extension(platform, extension),
                    "{platform} stages .{extension} but would refuse to start it"
                );
            }
        }
    }

    #[test]
    fn one_game_s_disks_are_ordered_and_spare_dumps_left_out() {
        assert_eq!(
            pick(&[
                "alts/Ys (Disk B) [Alt 1].hdm",
                "Ys (Disk B).hdm",
                "Ys (Disk A).hdm",
            ])
            .unwrap(),
            ["Ys (Disk A).hdm", "Ys (Disk B).hdm"]
        );
        assert_eq!(
            pick(&["DM (User disk).hdm", "DM (Game disk).hdm"]).unwrap(),
            ["DM (Game disk).hdm", "DM (User disk).hdm"]
        );
        assert_eq!(
            pick(&["G [Set 1] (Disk B) {V2 mode}.XDF", "G [Set 1] (Disk A).xdf"]).unwrap()[0],
            "G [Set 1] (Disk A).xdf"
        );
        assert_eq!(pick(&["Solo [FD].dim"]).unwrap(), ["Solo [FD].dim"]);
    }

    #[test]
    fn a_pc8801_user_disk_goes_in_the_second_drive() {
        let names = ["Ys (Disk A).d88", "Ys (Disk B).d88", "Ys (User disk).d88"];
        let entries: Vec<(&str, u64)> = names.iter().map(|n| (*n, 348_848)).collect();
        let order: Vec<usize> = select(&entries, PC_8801)
            .unwrap()
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        assert_eq!(order, [0, 2, 1]);
        // The game starts from the disk named for it, not from "Disk A".
        let names = [
            "Ys II (Disk A).d88",
            "Ys II (Disk B).d88",
            "Ys II (Program disk).d88",
            "Ys II (User disk).d88",
        ];
        let entries: Vec<(&str, u64)> = names.iter().map(|n| (*n, 348_848)).collect();
        let order: Vec<usize> = select(&entries, PC_8801)
            .unwrap()
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        assert_eq!(order, [2, 3, 0, 1]);
    }

    #[test]
    fn anything_else_is_refused() {
        assert!(pick(&[]).is_err());
        assert!(pick(&["alts/Only (Disk A).hdm"]).is_err());
        assert!(pick(&["Game (Disk 1).hdm", "readme.txt"]).is_err());
        assert!(pick(&["One (Disk 1).hdm", "Two (Disk 2).hdm"]).is_err());
        assert!(pick(&["G (Disk A) [a].hdm", "G (Disk A) [b].hdm"]).is_err());
        assert_eq!(pick(&["Game.hdf"]).unwrap(), ["Game.hdf"]);
        assert!(pick(&["One.hdf", "Two.hdf"]).is_err());
        assert!(pick(&["Game.hdf", "Game.hdm"]).is_err());
        assert!(select(&[("Game.hdf", MAX_LOOSE_ROM_BYTES + 1)], X68000).is_err());
        assert!(select(&[("Game.hdm", MAX_FLOPPY_DISK_BYTES + 1)], X68000).is_err());
        assert!(!is_request(Path::new("/r/g.zip"), "Amiga"));
        assert!(!is_request(Path::new("/r/g.hdm"), X68000));
        assert!(!is_request(Path::new("/r/g.7z"), X68000));
        assert!(is_request(Path::new("/r/g.7z"), PC_8801));
    }

    #[test]
    fn a_mounted_archive_with_a_link_in_it_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("alts")).unwrap();
        std::fs::write(dir.path().join("alts/G (Disk A) [Alt 1].d88"), b"x").unwrap();
        std::fs::write(dir.path().join("G (Disk A).d88"), b"disk").unwrap();
        assert_eq!(
            select_mounted(dir.path(), PC_8801).unwrap(),
            [(PathBuf::from("G (Disk A).d88"), 4)]
        );
        std::os::unix::fs::symlink("/etc/hostname", dir.path().join("G (Disk B).d88")).unwrap();
        assert!(select_mounted(dir.path(), PC_8801).is_err());
    }
}
