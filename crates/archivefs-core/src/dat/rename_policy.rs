//! Which files may get another file name.
//!
//! Owner decision (26 November 2026, restated 23 December 2026): a ZIP may take
//! a verified catalogue name; a 7z or RAR archive keeps the file name it has,
//! and only the title the library shows may change. Since 28 December 2026 the
//! one-game rename and Rename by rule may rename one checked archive, on the
//! evidence of [`super::single_archive_rename`]. The decision is made here,
//! once, and every route that renames a game file asks it: the single-game
//! rename (typed names too), Bulk Rename, Rename by rule, the DAT plans and
//! the Organise planner. It is asked while previewing AND again when a
//! transaction is built, so an old preview or a saved approval renames no 7z or
//! RAR after an update.
//!
//! Only the forward direction asks. Undo, crash recovery and reading a journal
//! never do: a 7z or RAR renamed by an earlier version can always be undone.
//!
//! Nothing here renames, opens or changes a file; it reads at most the first
//! few bytes, so a file whose content is 7z or RAR is recognised even under a
//! different extension.

use std::io::Read;
use std::path::Path;

/// 7z signature (`7z\xBC\xAF\x27\x1C`).
const SEVEN_ZIP_MAGIC: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
/// RAR signature, both generations (`Rar!\x1A\x07`).
const RAR_MAGIC: [u8; 6] = [0x52, 0x61, 0x72, 0x21, 0x1A, 0x07];

/// The plain-English reason shown where a row is "title only".
pub const KEEPS_ITS_NAME: &str = "Title only, the file keeps its name";

/// Why a 7z or RAR file does not get another name, for a message beside it.
pub const KEEPS_ITS_NAME_WHY: &str = "a 7z or RAR file gets another name only in Rename Games, and only when EmuWiz has matched it to one game; otherwise only the title EmuWiz shows can change";

/// Why the program file of a game kept as a folder does not get another name.
pub const FIXED_NAME_WHY: &str = "this is the program file inside a game's own folder, and the game only starts under that name; only the title EmuWiz shows can change";

/// Whether `name` is a file a console looks for by exactly that name inside a
/// game's folder: the Xbox and Xbox 360 program, the PSP, PS3 and PS4 one, and
/// the file that describes the game.
#[must_use]
pub fn name_is_fixed(name: &str) -> bool {
    [
        "default.xbe",
        "default.xex",
        "eboot.pbp",
        "eboot.bin",
        "param.sfo",
    ]
    .iter()
    .any(|fixed| name.eq_ignore_ascii_case(fixed))
}

/// Why one part of a package that comes in parts does not get another name.
pub const SPLIT_PACKAGE_WHY: &str = "this is one part of a package that comes in several files, which are only found together by their names; only the title EmuWiz shows can change";

/// Whether `name` is one part of a PlayStation package that comes in parts:
/// `<content ID>-A0100-V0100_0.pkg`, `..._1.pkg` and so on, the names the
/// parts are published under. By that whole shape, so `Made Up Game_2.pkg` is
/// not taken for a part.
#[must_use]
pub fn name_says_split_package(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some((stem, part)) = lower
        .strip_suffix(".pkg")
        .and_then(|stem| stem.rsplit_once('_'))
    else {
        return false;
    };
    let version = |text: &str, letter: char| {
        text.strip_prefix(letter)
            .is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut fields = stem.rsplit('-');
    !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && fields.next().is_some_and(|field| version(field, 'v'))
        && fields.next().is_some_and(|field| version(field, 'a'))
        && fields.next().is_some_and(|field| !field.is_empty())
}

/// Why a compressed Switch file does not get another name.
pub const COMPRESSED_SWITCH_WHY: &str =
    "EmuWiz does not rename NSZ and XCZ files yet; only the title EmuWiz shows can change";

/// Whether `name` is a compressed Switch file (`.nsz`, `.xcz`).
#[must_use]
pub fn name_says_compressed_switch(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        extension.eq_ignore_ascii_case("nsz") || extension.eq_ignore_ascii_case("xcz")
    })
}

/// Why the file named so keeps its name for what it is in its game, `None`
/// for any other name (7z and RAR have their own rule).
fn held_by_its_part(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    if name_is_fixed(name) {
        Some(FIXED_NAME_WHY)
    } else if name_says_split_package(name) {
        Some(SPLIT_PACKAGE_WHY)
    } else if name_says_compressed_switch(name) {
        Some(COMPRESSED_SWITCH_WHY)
    } else {
        None
    }
}

/// How a file's name may be treated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePolicy {
    /// The file may get another name (a ZIP, a loose file, anything not a 7z or RAR).
    MayRename,
    /// A 7z or RAR archive, or a part of one, a game's program file with a
    /// fixed name, a part of a split package or a compressed
    /// Switch file: the name stays; the title may change.
    KeepsItsName,
}

/// Whether `name` (a file name, no folder) is a 7z or RAR archive, or one part of
/// a split one, by its name alone: `.7z`, `.rar`, `.7z.001`, `.part1.rar`, `.r00`.
#[must_use]
pub fn name_says_7z_or_rar(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some((stem, extension)) = lower.rsplit_once('.') else {
        return false;
    };
    match extension {
        "7z" | "rar" => true,
        // `.7z.001`, `.7z.002`, ...
        digits if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            stem.ends_with(".7z")
        }
        // `.r00`, `.r01`, ... the old RAR volume names.
        volume if volume.len() == 3 && volume.starts_with('r') => {
            volume[1..].bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    }
}

/// Whether the first bytes of the file at `path` are a 7z or RAR signature.
/// `false` when the file cannot be read: the name decides then (see
/// [`name_policy`]).
pub(crate) fn content_says_7z_or_rar(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0_u8; 6];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    head == SEVEN_ZIP_MAGIC || head == RAR_MAGIC
}

/// The question a preview asks: by the file name alone. No file is opened, so
/// no sleeping drive is woken for a library of many thousands of rows.
#[must_use]
pub fn name_policy_by_name(path: &Path) -> NamePolicy {
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name_says_7z_or_rar(name) || held_by_its_part(path).is_some())
    {
        NamePolicy::KeepsItsName
    } else {
        NamePolicy::MayRename
    }
}

/// [`name_policy_by_name`] as the words a refusal carries.
#[must_use]
pub fn keeps_its_name_by_name(path: &Path) -> Option<&'static str> {
    if let Some(why) = held_by_its_part(path) {
        return Some(why);
    }
    (name_policy_by_name(path) == NamePolicy::KeepsItsName).then_some(KEEPS_ITS_NAME_WHY)
}

/// The question Apply asks, on a worker: by the name, and by the first bytes
/// where the file can be read, so a 7z or RAR under another extension is
/// recognised too.
#[must_use]
pub fn name_policy(path: &Path) -> NamePolicy {
    let by_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name_says_7z_or_rar(name) || held_by_its_part(path).is_some());
    // A file that cannot be opened (drive away, no permission) cannot be
    // proved to be a ZIP either: a ".zip" name is not trusted then, so the
    // file keeps its name (it could not be renamed safely anyway).
    let unreadable_zip = std::fs::File::open(path).is_err()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
    if by_name || unreadable_zip || content_says_7z_or_rar(path) {
        NamePolicy::KeepsItsName
    } else {
        NamePolicy::MayRename
    }
}

/// [`name_policy`] as the words a refusal carries, `None` when the file may be renamed.
#[must_use]
pub fn keeps_its_name(path: &Path) -> Option<&'static str> {
    if let Some(why) = held_by_its_part(path) {
        return Some(why);
    }
    if name_policy(path) != NamePolicy::KeepsItsName {
        return None;
    }
    // A ".zip" that cannot be read is not called a 7z: its own reason.
    if !name_says_7z_or_rar(
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default(),
    ) && std::fs::File::open(path).is_err()
    {
        return Some(UNREADABLE_WHY);
    }
    Some(KEEPS_ITS_NAME_WHY)
}

/// Why a game on an arcade-machine system keeps its file name.
pub const SYSTEM_KEEPS_ITS_NAME_WHY: &str = "arcade machine games keep the file name they have, because the emulator finds the game by it; only the title EmuWiz shows can change";

/// Whether the games of `platform` keep their file names whatever the file is:
/// an arcade machine (and so a laserdisc arcade game) is started by its set
/// name, and its parent, clone, BIOS, CHD and video files are found by theirs.
/// Decided by the game's system, never by the folder it sits in. Neo Geo CD
/// is a disc system, not an arcade machine system, and is not listed.
#[must_use]
pub fn system_keeps_file_names(platform: Option<&str>) -> bool {
    platform
        .and_then(crate::canonical_platform_for_alias)
        .is_some_and(|system| {
            super::identity::ARCADE_MACHINE_SYSTEMS
                .iter()
                .any(|own| super::catalogue_recognition::same_platform(own, system))
        })
}

/// [`name_policy`] for a game whose system is known (`None` when it is not).
#[must_use]
pub fn name_policy_for(path: &Path, platform: Option<&str>) -> NamePolicy {
    if system_keeps_file_names(platform) {
        NamePolicy::KeepsItsName
    } else {
        name_policy(path)
    }
}

/// [`name_policy_by_name`] for a game whose system is known.
#[must_use]
pub fn name_policy_by_name_for(path: &Path, platform: Option<&str>) -> NamePolicy {
    if system_keeps_file_names(platform) {
        NamePolicy::KeepsItsName
    } else {
        name_policy_by_name(path)
    }
}

/// [`keeps_its_name`] for a game whose system is known.
#[must_use]
pub fn keeps_its_name_for(path: &Path, platform: Option<&str>) -> Option<&'static str> {
    if system_keeps_file_names(platform) {
        return Some(SYSTEM_KEEPS_ITS_NAME_WHY);
    }
    keeps_its_name(path)
}

/// [`keeps_its_name_by_name`] for a game whose system is known.
#[must_use]
pub fn keeps_its_name_by_name_for(path: &Path, platform: Option<&str>) -> Option<&'static str> {
    if system_keeps_file_names(platform) {
        return Some(SYSTEM_KEEPS_ITS_NAME_WHY);
    }
    keeps_its_name_by_name(path)
}

/// Why a file that cannot be opened is left alone.
pub const UNREADABLE_WHY: &str = "this file cannot be read right now, so EmuWiz cannot tell what kind of archive it is and leaves its name alone";

#[cfg(test)]
mod tests {

    #[test]
    fn the_words_say_7z_and_rar_are_not_renamed_yet_and_promise_no_date() {
        assert_eq!(
            KEEPS_ITS_NAME_WHY,
            "a 7z or RAR file gets another name only in Rename Games, and only when EmuWiz has matched it to one game; otherwise only the title EmuWiz shows can change"
        );
        assert_eq!(
            crate::dat::rom_organisation::name_sources::KEEPS_ITS_NAME_ROW,
            "Title only: a 7z or RAR archive in several files is only found by the names of its parts."
        );
    }
    use super::*;

    #[test]
    fn arcade_machine_systems_keep_their_file_names_wherever_the_file_is() {
        for system in ["Arcade", "NeoGeo", "NeoGeo64", "Daphne"] {
            for path in [
                "/games/arcade/sf2.zip",
                "/anywhere/odd folder/Street Fighter II.zip",
                "/games/daphne/roms/cliff.zip",
            ] {
                let path = Path::new(path);
                assert_eq!(
                    name_policy_for(path, Some(system)),
                    NamePolicy::KeepsItsName,
                    "{system} {path:?}"
                );
                assert_eq!(
                    name_policy_by_name_for(path, Some(system)),
                    NamePolicy::KeepsItsName
                );
                assert_eq!(
                    keeps_its_name_for(path, Some(system)),
                    Some(SYSTEM_KEEPS_ITS_NAME_WHY)
                );
                assert_eq!(
                    keeps_its_name_by_name_for(path, Some(system)),
                    Some(SYSTEM_KEEPS_ITS_NAME_WHY)
                );
            }
        }
    }

    #[test]
    fn other_systems_and_unknown_systems_are_not_held_by_their_system() {
        let path = Path::new("/games/x/Game.zip");
        for system in [
            Some("NES"),
            Some("Sony PlayStation"),
            Some("NeoGeo CD"),
            Some("Neo Geo CD"),
            None,
        ] {
            assert!(!system_keeps_file_names(system), "{system:?}");
            assert_eq!(
                name_policy_by_name_for(path, system),
                NamePolicy::MayRename,
                "{system:?}"
            );
        }
        // A 7z or RAR is held whatever its system.
        assert_eq!(
            name_policy_by_name_for(Path::new("/g/Game.7z"), Some("NES")),
            NamePolicy::KeepsItsName
        );
    }

    #[test]
    fn a_games_program_file_keeps_the_name_the_console_looks_for() {
        for name in ["default.xbe", "Default.XEX", "EBOOT.PBP", "EBOOT.BIN"] {
            let path = Path::new("/games/x/Made Up Game").join(name);
            assert_eq!(name_policy_by_name(&path), NamePolicy::KeepsItsName);
            assert_eq!(name_policy(&path), NamePolicy::KeepsItsName);
            assert_eq!(keeps_its_name(&path), Some(FIXED_NAME_WHY));
            assert_eq!(
                keeps_its_name_by_name_for(&path, Some("Xbox")),
                Some(FIXED_NAME_WHY)
            );
        }
        for name in ["Made Up Game.xbe", "default.iso", "Eboot Story.pbp"] {
            assert_eq!(
                name_policy_by_name(Path::new(name)),
                NamePolicy::MayRename,
                "{name}"
            );
        }
    }

    #[test]
    fn a_compressed_switch_file_keeps_its_name() {
        for name in ["Made Up Game [0100AAAAAAAA8000][v0].nsz", "Made Up.XCZ"] {
            let path = Path::new("/games/switch").join(name);
            assert_eq!(name_policy_by_name(&path), NamePolicy::KeepsItsName);
            assert_eq!(name_policy(&path), NamePolicy::KeepsItsName);
            assert_eq!(keeps_its_name(&path), Some(COMPRESSED_SWITCH_WHY));
        }
        let plain = Path::new("/games/switch/Made Up Game.nsp");
        assert_eq!(name_policy_by_name(plain), NamePolicy::MayRename);
    }

    #[test]
    fn a_part_of_a_split_package_keeps_its_name() {
        for name in [
            "UP0000-CUSA00000_00-MADEUPGAME000000-A0100-V0100_0.pkg",
            "UP0000-CUSA00000_00-MADEUPGAME000000-A0100-V0100_12.PKG",
        ] {
            let path = Path::new("/games/ps4").join(name);
            assert_eq!(name_policy_by_name(&path), NamePolicy::KeepsItsName);
            assert_eq!(name_policy(&path), NamePolicy::KeepsItsName);
            assert_eq!(keeps_its_name(&path), Some(SPLIT_PACKAGE_WHY), "{name}");
            assert_eq!(keeps_its_name_by_name(&path), Some(SPLIT_PACKAGE_WHY));
        }
        for name in [
            "Made Up Game_2.pkg",
            "UP0000-CUSA00000_00-MADEUPGAME000000-A0100-V0100.pkg",
            "UP0000-CUSA00000_00-MADEUPGAME000000-A0100-V0100_x.pkg",
            "-A0100-V0100_0.iso",
        ] {
            assert_eq!(
                name_policy_by_name(Path::new(name)),
                NamePolicy::MayRename,
                "{name}"
            );
        }
    }

    #[test]
    fn names_of_7z_and_rar_and_their_parts_keep_their_name() {
        for name in [
            "Game.7z",
            "Game.RAR",
            "Game.rar",
            "Game.part1.rar",
            "Game.part01.RAR",
            "Game.r00",
            "Game.R17",
            "Game.7z.001",
            "Game.7z.012",
        ] {
            assert!(name_says_7z_or_rar(name), "{name}");
        }
        for name in [
            "Game.zip", "Game.ZIP", "Game.z01", "Game.nes", "Game.chd", "Game.iso", "Game.001",
            "Game.r0", "Game.rom", "Game",
        ] {
            assert!(!name_says_7z_or_rar(name), "{name}");
        }
    }

    #[test]
    fn content_decides_when_the_name_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let sevenz = dir.path().join("Game.bin");
        std::fs::write(&sevenz, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 0]).unwrap();
        let rar = dir.path().join("Other.dat");
        std::fs::write(&rar, b"Rar!\x1A\x07\x01\x00....").unwrap();
        let zip = dir.path().join("Zipped.bin");
        std::fs::write(&zip, b"PK\x03\x04....").unwrap();
        let rom = dir.path().join("Plain.nes");
        std::fs::write(&rom, b"NES\x1A....").unwrap();
        assert_eq!(name_policy(&sevenz), NamePolicy::KeepsItsName);
        assert_eq!(name_policy(&rar), NamePolicy::KeepsItsName);
        assert_eq!(name_policy(&zip), NamePolicy::MayRename);
        assert_eq!(name_policy(&rom), NamePolicy::MayRename);
        // A file that does not exist: the name alone decides.
        assert_eq!(
            name_policy(&dir.path().join("Gone.7z")),
            NamePolicy::KeepsItsName
        );
        // Cannot be read: a ".zip" name is not trusted, never guessed to be a ZIP.
        assert_eq!(
            name_policy(&dir.path().join("Gone.zip")),
            NamePolicy::KeepsItsName
        );
        assert_eq!(
            name_policy(&dir.path().join("Gone.nes")),
            NamePolicy::MayRename
        );
        // A 7z called .zip keeps its name too.
        let disguised = dir.path().join("Lies.zip");
        std::fs::write(&disguised, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0]).unwrap();
        assert_eq!(name_policy(&disguised), NamePolicy::KeepsItsName);
        assert!(keeps_its_name(&rar).is_some());
        assert!(keeps_its_name(&zip).is_none());
    }
}
