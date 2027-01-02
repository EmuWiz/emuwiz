//! Folder evidence that a game belongs to another system than the one it is
//! filed under: the nearest folder above it that names a system names a
//! different one (a "microsoft_xbox360_f_part1" folder inside an "xbox"
//! folder). A hint, shown as such: never identity, never applied by itself.
//! Pure: reads the path only, never the disk or the database.
//!
//! The stronger source of the same fact is a match in another system's
//! catalogue ([`crate::dat::platform_discovery`]).

use std::path::Path;

/// The system the nearest system-naming folder above `path` names, and that
/// folder's name, when it is another system than `filed`. `None` when the
/// folder names `filed` (or an equivalent of it), when no folder names a
/// system, or when `filed` is empty.
///
/// The game's own folder is passed over: in "Dragon Slayer (Falcom)" the word
/// is the game's, not the Dragon computer's.
pub fn other_system_from_folders(path: &Path, filed: &str) -> Option<(&'static str, String)> {
    if filed.is_empty() {
        return None;
    }
    let filed = crate::canonical_platform_for_alias(filed).unwrap_or(filed);
    let file = title_letters(&path.file_name()?.to_string_lossy());
    for component in path.parent()?.components().rev() {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let name = name.to_string_lossy();
        let named = systems_named(&name);
        let Some(first) = named.first() else {
            continue;
        };
        let title = title_letters(&name);
        if !title.is_empty() && file.starts_with(&title) {
            continue;
        }
        // One reading of the folder's name that fits is enough: "Nintendo Game
        // Boy Advance" holds "Nintendo Game Boy" too.
        if named.iter().any(|named| same_system(filed, named)) {
            return None;
        }
        return Some((first, name.into_owned()));
    }
    None
}

/// The letters and digits of a name without what stands in brackets (a
/// publisher, a version), to tell a game's own folder by.
fn title_letters(name: &str) -> String {
    let mut depth = 0_usize;
    let outside: String = name
        .chars()
        .filter(|c| match c {
            '(' | '[' => {
                depth += 1;
                false
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect();
    super::normalize_alias(&outside)
}

/// The systems a folder's name can be read as. A folder names a system when
/// its whole name does, or when a run of the words in it does
/// ("microsoft_xbox360_f_part1" names Xbox 360). Only the longest runs that
/// name one count, so "microsoft xbox 360" is never read as "xbox". Runs of
/// fewer than four letters are not trusted: "gb" or "pc" in a folder name is
/// too often something else.
fn systems_named(name: &str) -> Vec<&'static str> {
    if let Some(platform) = super::detect::platform_for_folder_name(name) {
        return vec![platform.id];
    }
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    for length in (1..=words.len().min(3)).rev() {
        let mut found = Vec::new();
        for run in words.windows(length) {
            let joined: String = run.concat();
            if joined.len() < 4 {
                continue;
            }
            if let Some(platform) = super::detect::platform_for_folder_name(&joined) {
                found.push(platform.id);
            }
        }
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

/// Whether two system names are the same system (PC Engine and TurboGrafx-16).
fn same_system(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || super::equivalent_platform_ids(a)
            .into_iter()
            .any(|same| same.eq_ignore_ascii_case(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_xbox_360_folder_inside_the_xbox_folder_names_xbox_360() {
        let path = Path::new("/games/xbox/microsoft_xbox360_f_part1/Fable II (USA, Europe).zip");
        let (platform, folder) = other_system_from_folders(path, "Xbox").unwrap();
        assert_eq!(
            (platform, folder.as_str()),
            ("Xbox360", "microsoft_xbox360_f_part1")
        );
    }

    /// A word of the game's own title is not a system, and a folder one
    /// reading of which fits is not another system's.
    #[test]
    fn a_games_own_folder_and_a_longer_system_name_offer_nothing() {
        for (path, filed) in [
            (
                "/games/pc-8800-series/Dragon Slayer (Falcom)/Dragon Slayer (LOGiN version) [FD].7z",
                "NEC PC-8801",
            ),
            (
                "/games/pc-8800-series/Enterprise (MIA)/Enterprise [CT].7z",
                "NEC PC-8801",
            ),
            (
                "/games/pc-8800-series/[Utility] The Hand Pick (Argus Enterprise)/[Utility] The Hand Pick (Version B1) [FD].7z",
                "NEC PC-8801",
            ),
            (
                "/games/sharp-x68000/Unofficial Famicom ports/Unofficial Famicom ports (Dig Dug) [FD].zip",
                "Sharp X68000",
            ),
            (
                "/games/gba/Nintendo Game Boy Advance Champion Collection/Broken Circle (EU).gba",
                "Game Boy Advance",
            ),
        ] {
            assert_eq!(
                other_system_from_folders(Path::new(path), filed),
                None,
                "{path}"
            );
        }
        // The game's own folder inside another system's folder: that one counts.
        let inside = Path::new("/games/snes/Dragon Slayer (Falcom)/Dragon Slayer [FD].7z");
        assert_eq!(
            other_system_from_folders(inside, "NEC PC-8801"),
            Some(("SNES", "snes".to_owned()))
        );
    }

    #[test]
    fn a_shorter_system_name_inside_a_longer_one_does_not_count() {
        for folder in ["Microsoft Xbox 360 part 1", "my Xbox 360 games"] {
            let path = format!("/games/xbox/{folder}/Made Up Racer (USA).zip");
            assert_eq!(
                other_system_from_folders(Path::new(&path), "Xbox"),
                Some(("Xbox360", folder.to_owned()))
            );
            assert_eq!(other_system_from_folders(Path::new(&path), "Xbox360"), None);
        }
    }

    #[test]
    fn nothing_without_a_folder_naming_another_system() {
        for (path, filed) in [
            ("/games/xbox/Fable - The Lost Chapters (USA).iso", "Xbox"),
            // The nearest folder names the filed system; an outer one does not count.
            ("/games/xbox360/xbox/Halo (USA).iso", "Xbox"),
            ("/games/misc/Fable III (USA, Europe).zip", "Xbox"),
            ("/games/xbox360/Fable III.zip", ""),
        ] {
            assert_eq!(
                other_system_from_folders(Path::new(path), filed),
                None,
                "{path}"
            );
        }
    }
}
