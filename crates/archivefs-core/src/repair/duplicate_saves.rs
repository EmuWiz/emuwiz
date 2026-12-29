//! Which copies of a duplicate group the player's RetroArch saves hang on.
//!
//! RetroArch finds a save by the game's file name, and beside the game or in a
//! folder named after the game's folder when it is set up that way. Two copies
//! with one name in two folders may share their saves, or not: a save only one
//! copy would find is a reason to keep that copy where it is.
use std::path::{Path, PathBuf};

use crate::dat::rom_organisation::game_rename::{
    RetroArchSaveLocations, find_retroarch_saves_for_move,
};
use crate::transform::plan::kept_by_folder_name;

/// Per group and copy: how many saves and save states only that copy finds.
/// `Err` for a group whose saves cannot be told, with why. Folders are listed
/// once for all groups.
pub fn saves_only_one_copy_finds(
    groups: &[Vec<PathBuf>],
    locations: &RetroArchSaveLocations,
) -> Vec<Result<Vec<usize>, String>> {
    crate::dat::rom_organisation::run_cache::scoped(|| {
        groups
            .iter()
            .map(|copies| of_group(copies, locations))
            .collect()
    })
}

fn of_group(copies: &[PathBuf], locations: &RetroArchSaveLocations) -> Result<Vec<usize>, String> {
    let found = copies
        .iter()
        .map(|copy| find_retroarch_saves_for_move(copy, locations))
        .collect::<Result<Vec<_>, _>>()?;
    let folder = |copy: &Path| copy.parent().unwrap_or(Path::new("")).to_path_buf();
    Ok(copies
        .iter()
        .zip(&found)
        .map(|(copy, saves)| {
            saves
                .iter()
                // A copy is never its own save, nor another copy's.
                .filter(|save| !copies.contains(save))
                .filter(|save| {
                    copies.iter().zip(&found).all(|(other, others)| {
                        other == copy
                            || !others.contains(save)
                            || locations.directories.iter().any(|root| {
                                save.strip_prefix(root).is_ok_and(|within| {
                                    let named = |c: &Path| {
                                        within.ancestors().skip(1).take(2).any(|a| {
                                            a.file_name().is_some()
                                                && a.file_name() == folder(c).file_name()
                                        })
                                    };
                                    kept_by_folder_name(within, &folder(copy), &folder(other))
                                        && named(copy)
                                })
                            })
                    })
                })
                .count()
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_counts_for_the_only_copy_that_finds_it() {
        let temp = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = temp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let saves = temp.path().join("saves");
        std::fs::create_dir_all(&saves).unwrap();
        let locations = RetroArchSaveLocations {
            directories: vec![saves.clone()],
            ..Default::default()
        };
        let count = |copies: &[&PathBuf]| {
            let group: Vec<PathBuf> = copies.iter().map(|p| (*p).clone()).collect();
            saves_only_one_copy_finds(&[group], &locations)
                .remove(0)
                .unwrap()
        };
        let (a, b) = (file("a/Game.sfc"), file("b/Game.sfc"));
        assert_eq!(count(&[&a, &b]), [0, 0]);
        // In RetroArch's own folder both copies find it: nothing hangs on one.
        file("saves/Game.srm");
        assert_eq!(count(&[&a, &b]), [0, 0]);
        // Beside one copy only.
        file("a/Game.srm");
        assert_eq!(count(&[&a, &b]), [1, 0]);
        // Another file name: only the copy of that name finds the save.
        let renamed = file("c/Game (copy).sfc");
        assert_eq!(count(&[&b, &renamed]), [1, 0]);
        // Sorted by the game's folder: it belongs to the copy in that folder.
        std::fs::remove_file(saves.join("Game.srm")).unwrap();
        std::fs::remove_file(temp.path().join("a/Game.srm")).unwrap();
        file("saves/b/Game.srm");
        assert_eq!(count(&[&a, &b]), [0, 1]);
    }
}
