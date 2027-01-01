//! Loose files under a folder named for a system EmuWiz can only name.
//!
//! Some systems are recognised from their folder name alone (the platform
//! registry holds no signature, extension or emulator route for them). A file
//! a person keeps in such a folder is still theirs, so it is LISTED: as
//! "<System>, not verified", taken from the folder's name and nothing else. It
//! is never identified from its bytes, never offered Play, and never given a
//! system by a content guess.
//!
//! Name-only and bounded: one table lookup per file, no file is read, nothing
//! is written. Only the extensions below are listed, so a folder of data files
//! (textures, text, pictures, audio) is not turned into game rows.

use std::path::Path;

/// System id (as in the platform registry) and the file endings listed under a
/// folder that names it. Kept short on purpose: raw cartridge, disk and
/// package dumps the owner's collection really holds there.
const LISTED: &[(&str, &[&str])] = &[
    ("Channel F", &["bin"]),
    ("CreatiVision", &["bin", "rom"]),
    ("Famicom Disk System", &["qd"]),
    ("Game Pocket Computer", &["bin"]),
    ("Game.com", &["tgc"]),
    ("Leapster", &["bin"]),
    ("Mega Duck", &["bin"]),
    ("NUON", &["cd"]),
    ("Pasopia", &["bin"]),
    ("Project EGG", &["bin"]),
    ("RCA Studio II", &["bin"]),
    ("SC-3000", &["sc", "sf"]),
    ("SG-1000", &["sg"]),
    ("Sanyo MBC-550", &["raw"]),
    ("TI-99/4A", &["a2r"]),
    ("Telenova Compis", &["raw"]),
    ("V.Smile", &["bin"]),
    ("Videopac G7400", &["bin"]),
    ("Visicom", &["rom"]),
    ("Yamaha Copera", &["bin", "md"]),
];

/// The systems the registry holds by folder name alone: no signature, no
/// emulator route. A folder that names one of them names games with no system
/// yet or a path guess; from a system that can be played it takes only a
/// detector guess on a file whose ending belongs to it alone
/// (`confirmed_folders::folder_name_may_set`, `platform::detect`).
const NAME_ONLY: &[&str] = &[
    "Aleck 64",
    "Channel F",
    "CreatiVision",
    "Famicom Disk System",
    "Game Pocket Computer",
    "Game.com",
    "Gizmondo",
    "Leapster",
    "Mega Duck",
    "My Vision",
    "NUON",
    "Nintendo DSi",
    "Nintendo DSiWare",
    "Pasopia",
    "Project EGG",
    "RCA Studio II",
    "SC-3000",
    "SG-1000",
    "Sanyo MBC-550",
    "Sharp MZ",
    "Sharp MZ-2200",
    "Sharp X1",
    "Sufami Turbo",
    "TI-99/4A",
    "Telenova Compis",
    "V.Smile",
    "Videopac G7400",
    "Visicom",
    "Yamaha Copera",
    "Zeebo",
];

/// Whether the registry knows `platform` by its folder name alone.
pub(crate) fn is_name_only(platform: &str) -> bool {
    NAME_ONLY.contains(&platform)
}

/// The file endings listed under a folder that names `platform`.
pub(crate) fn endings_for(platform: &str) -> &'static [&'static str] {
    LISTED
        .iter()
        .find(|(id, _)| *id == platform)
        .map_or(&[], |(_, endings)| *endings)
}

/// Archive endings: never a system's own, whatever a table says.
const ARCHIVE_ENDINGS: &[&str] = &["zip", "7z", "rar", "gz", "tar", "xz", "bz2", "zst"];

/// Whether `ending` (lower case, no dot) is one of `platform`'s listed endings
/// AND belongs to that system alone: no system EmuWiz can play uses it as a
/// file ending, and it is not an archive (owner, 31 Dec 2026: never `.bin`,
/// `.md`, `.zip`, `.7z` or any ending a playable system also uses).
pub(crate) fn is_own_ending(platform: &str, ending: &str) -> bool {
    endings_for(platform).contains(&ending)
        && !ARCHIVE_ENDINGS.contains(&ending)
        && !crate::platform::PLATFORMS.iter().any(|other| {
            other.id != platform
                && !is_name_only(other.id)
                && (other.has_strong_extension(ending) || other.has_weak_extension(ending))
        })
}

/// Whether `path` ends in one of `platform`'s own endings ([`is_own_ending`]).
/// A system with no entry has none, so no file has them.
pub(crate) fn has_listed_ending(platform: &str, path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ending| is_own_ending(platform, &ending.to_ascii_lowercase()))
}

/// Whether the nearest folder above `path` (inside `source_root`) names a
/// system listed here and `path` ends in one of that system's endings.
pub(crate) fn lists(path: &Path, source_root: &Path) -> bool {
    let Some(ending) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    let ending = ending.to_ascii_lowercase();
    crate::detect_platform_from_folder_alias_with_match(path, source_root)
        .is_some_and(|(platform, _)| endings_for(platform).contains(&ending.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{PLATFORMS, platform_by_id};

    #[test]
    fn every_listed_system_is_a_registry_system_with_no_emulator_route() {
        for (id, endings) in LISTED {
            let platform = platform_by_id(id).unwrap_or_else(|| panic!("{id} is not registered"));
            assert!(platform.preferred_emulator.is_none(), "{id}");
            assert!(!endings.is_empty(), "{id}");
            assert!(
                endings.iter().all(|ending| ending
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())),
                "{id} endings are lower case letters or digits, no dot"
            );
            assert!(PLATFORMS.iter().any(|p| p.id == *id));
        }
        let mut ids: Vec<&str> = LISTED.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), LISTED.len(), "a system is listed twice");
    }

    #[test]
    fn the_name_only_systems_are_registry_systems_without_an_emulator_route() {
        for id in NAME_ONLY {
            let platform = platform_by_id(id).unwrap_or_else(|| panic!("{id} is not registered"));
            assert!(platform.preferred_emulator.is_none(), "{id}");
            assert!(platform.magic.is_empty(), "{id} has a signature");
        }
        assert_eq!(NAME_ONLY.len(), 30);
        for (id, _) in LISTED {
            assert!(is_name_only(id), "{id} is listed but not name-only");
        }
    }

    #[test]
    fn a_file_is_listed_only_for_its_systems_own_endings() {
        let root = Path::new("/lib");
        assert!(lists(Path::new("/lib/project-egg/Pkg.bin"), root));
        assert!(lists(Path::new("/lib/project-egg/deep/er/Pkg.BIN"), root));
        assert!(lists(Path::new("/lib/sg1000/Game.sg"), root));
        assert!(lists(Path::new("/lib/yamaha-copera/Game.md"), root));
        assert!(lists(Path::new("/lib/Sega SG-1000/Game.sg"), root));
        // A data file in a data folder is not a game.
        assert!(!lists(Path::new("/lib/zeebo/art/Texture.dds"), root));
        assert!(!lists(Path::new("/lib/gizmondo/readme.txt"), root));
        // Audio in a tape-computer folder is not a game either.
        assert!(!lists(Path::new("/lib/x1/Tape.wav"), root));
        // Another system's ending is not listed under this system.
        assert!(!lists(Path::new("/lib/sg1000/Game.bin"), root));
        // No folder, or a folder that names nothing: not listed here.
        assert!(!lists(Path::new("/lib/Pkg.bin"), root));
        assert!(!lists(Path::new("/lib/unsorted/Pkg.bin"), root));
        // Nothing above the source root takes part.
        assert!(!lists(
            Path::new("/project-egg/lib/Pkg.bin"),
            Path::new("/project-egg/lib")
        ));
    }

    #[test]
    fn a_file_an_earlier_scan_skipped_is_looked_at_again_once_the_table_lists_it() {
        let root = Path::new("/lib");
        let current = crate::non_archive_verdict_is_still_current_in_root;
        // Noted "unsupported" or "ambiguous" before, now listed: not current.
        assert!(!current(
            Path::new("/lib/sg1000/Game.sg"),
            root,
            "unsupported"
        ));
        assert!(!current(
            Path::new("/lib/project-egg/Pkg.bin"),
            root,
            "ambiguous"
        ));
        // The same endings elsewhere, and other endings here, stay as noted.
        assert!(current(
            Path::new("/lib/unsorted/Game.sg"),
            root,
            "unsupported"
        ));
        assert!(current(
            Path::new("/lib/sg1000/Game.xyz"),
            root,
            "unsupported"
        ));
        assert!(current(
            Path::new("/lib/zeebo/art/Texture.xyz"),
            root,
            "unsupported"
        ));
    }
}
