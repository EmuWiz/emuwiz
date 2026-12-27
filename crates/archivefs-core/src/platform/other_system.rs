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
pub fn other_system_from_folders(path: &Path, filed: &str) -> Option<(&'static str, String)> {
    if filed.is_empty() {
        return None;
    }
    let filed = crate::canonical_platform_for_alias(filed).unwrap_or(filed);
    let (folder, named) = nearest_folder_system(path)?;
    if same_system(filed, named) {
        return None;
    }
    Some((named, folder))
}

/// The nearest folder above `path` that names a system, and that system. A
/// folder names a system when its whole name does, or when a run of the
/// words in it does ("microsoft_xbox360_f_part1" names Xbox 360). Runs of
/// fewer than four letters are not trusted: "gb" or "pc" in a folder name is
/// too often something else.
fn nearest_folder_system(path: &Path) -> Option<(String, &'static str)> {
    let folders = path.parent()?.components().rev();
    for component in folders {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let name = name.to_string_lossy();
        if let Some(platform) = folder_names_system(&name) {
            return Some((name.into_owned(), platform));
        }
    }
    None
}

fn folder_names_system(name: &str) -> Option<&'static str> {
    if let Some(platform) = super::detect::platform_for_folder_name(name) {
        return Some(platform.id);
    }
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    // Longest runs first, so "microsoft xbox 360" wins over "xbox".
    for length in (1..=words.len().min(3)).rev() {
        for run in words.windows(length) {
            let joined: String = run.concat();
            if joined.len() < 4 {
                continue;
            }
            if let Some(platform) = super::detect::platform_for_folder_name(&joined) {
                return Some(platform.id);
            }
        }
    }
    None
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
