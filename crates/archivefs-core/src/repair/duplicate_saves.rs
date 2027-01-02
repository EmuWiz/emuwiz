//! Which copies of a duplicate group the player's saves hang on.
//!
//! Saves kept by a game's own code (PlayStation cards, PSP, GameCube and
//! others) are found by whichever identical copy stays. What can be lost with
//! one copy is a save found by that copy's file name or place: RetroArch's
//! (its own search answers, by name and by folder), a save lying beside the
//! game, and a file named after the game in any save folder of the inventory
//! ([`crate::save_state_orchestration`]).
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::dat::rom_organisation::game_rename::{
    RetroArchSaveLocations, files_by_name, find_retroarch_saves_for_move,
};
use crate::transform::plan::kept_by_folder_name;

/// Where saves are looked for, read once for a whole check.
#[derive(Debug, Clone, Default)]
pub struct SavePlaces {
    pub retroarch: RetroArchSaveLocations,
    /// Names of the save files of every other emulator EmuWiz inventories.
    pub other_names: BTreeSet<String>,
    /// Emulators set up here whose saves nobody could look through: not in
    /// the inventory, or their save folder could not be read.
    pub unchecked: BTreeSet<String>,
}

/// Emulators that can name saves after the game's file and are not in the
/// inventory, with where their settings are under the home folder.
const NOT_IN_THE_INVENTORY: &[(&str, &[&str])] = &[
    ("Mednafen", &[".mednafen"]),
    (
        "DeSmuME",
        &[".config/desmume", ".var/app/org.desmume.DeSmuME"],
    ),
    ("ares", &[".local/share/ares", ".var/app/dev.ares.ares"]),
    ("Mesen", &[".config/mesen", ".config/Mesen"]),
    (
        "bsnes",
        &[
            ".config/bsnes",
            ".local/share/bsnes",
            ".var/app/dev.bsnes.bsnes",
        ],
    ),
    ("Nestopia", &[".local/share/nestopia", ".nestopia"]),
    ("FCEUX", &[".fceux", ".var/app/com.fceux.FCEUX"]),
    (
        "Mupen64Plus",
        &[
            ".local/share/mupen64plus",
            ".var/app/com.github.Rosalie241.RMG",
        ],
    ),
    ("simple64", &[".var/app/io.github.simple64.simple64"]),
    (
        "DOSBox",
        &[
            ".dosbox",
            ".config/dosbox",
            ".var/app/com.dosbox_x.DOSBox-X",
        ],
    ),
];

/// Emulators whose settings say where they keep saves: the settings file, and
/// the folder settings in it. An empty one means beside the game, and there
/// every copy is looked at anyway ([`beside`]).
const SETTINGS_SAY: &[(&str, &str, &[&str])] = &[
    ("mGBA", ".config/mgba/config.ini", MGBA),
    ("mGBA", ".var/app/io.mgba.mGBA/config/mgba/config.ini", MGBA),
    ("melonDS", ".config/melonDS/melonDS.toml", MELON),
    ("melonDS", ".config/melonDS/melonDS.ini", MELON),
    (
        "melonDS",
        ".var/app/net.kuribo64.melonDS/config/melonDS/melonDS.toml",
        MELON,
    ),
    (
        "melonDS",
        ".var/app/net.kuribo64.melonDS/config/melonDS/melonDS.ini",
        MELON,
    ),
];
const MGBA: &[&str] = &["savegamePath", "savestatePath"];
const MELON: &[&str] = &["SaveFilePath", "SavestatePath"];
const MESEN: &str = ".config/Mesen2";

/// The save file names these emulators keep under `home`, and those whose
/// settings or folders could not be read.
fn kept_as_settings_say(home: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut names, mut unchecked) = (BTreeSet::new(), BTreeSet::new());
    for (emulator, settings, keys) in SETTINGS_SAY {
        match folders_set(&home.join(settings), keys)
            .and_then(|folders| folders.iter().map(|one| names_in(one)).collect())
        {
            Some::<Vec<_>>(found) => names.extend(found.into_iter().flatten()),
            None => {
                unchecked.insert((*emulator).to_owned());
            }
        }
    }
    let mesen = home.join(MESEN);
    if std::fs::symlink_metadata(&mesen).is_ok() {
        match mesen_folders(&mesen)
            .and_then(|folders| folders.iter().map(|one| names_in(one)).collect())
        {
            Some::<Vec<_>>(found) => names.extend(found.into_iter().flatten()),
            None => {
                unchecked.insert("Mesen".to_owned());
            }
        }
    }
    (names, unchecked)
}

/// A settings file as text; `Some(None)` when there is none.
fn settings_text(path: &Path) -> Option<Option<String>> {
    match std::fs::metadata(path) {
        Ok(facts) if facts.is_file() && facts.len() <= 4 * 1024 * 1024 => {
            std::fs::read_to_string(path).ok().map(Some)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        _ => None,
    }
}

/// The folders `keys` are set to. `None` when that cannot be told for sure.
fn folders_set(settings: &Path, keys: &[&str]) -> Option<Vec<PathBuf>> {
    let Some(text) = settings_text(settings)? else {
        return Some(Vec::new());
    };
    let mut folders = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !keys.contains(&key.trim()) {
            continue;
        }
        let value = value.trim();
        let value = ['"', '\'']
            .iter()
            .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
            .unwrap_or(value);
        if !value.is_empty() {
            folders.push(plain_folder(value)?);
        }
    }
    Some(folders)
}

fn plain_folder(value: &str) -> Option<PathBuf> {
    (value.starts_with('/') && !value.contains('\\')).then(|| PathBuf::from(value))
}

/// Mesen's own folders, and the ones it is set to use instead.
fn mesen_folders(home: &Path) -> Option<Vec<PathBuf>> {
    let mut folders: Vec<PathBuf> = ["Saves", "SaveStates"]
        .iter()
        .map(|name| home.join(name))
        .filter(|folder| std::fs::symlink_metadata(folder).is_ok())
        .collect();
    let Some(text) = settings_text(&home.join("settings.json"))? else {
        return Some(folders);
    };
    let text = text.trim_start_matches('\u{feff}');
    let settings: serde_json::Value = serde_json::from_str(text).ok()?;
    let set = settings.get("Preferences")?;
    for (on, folder) in [
        ("OverrideSaveDataFolder", "SaveDataFolder"),
        ("OverrideSaveStateFolder", "SaveStateFolder"),
    ] {
        if set.get(on)?.as_bool()? {
            folders.push(plain_folder(set.get(folder)?.as_str()?)?);
        }
    }
    Some(folders)
}

/// The names in a folder that must be there.
fn names_in(folder: &Path) -> Option<Vec<String>> {
    std::fs::read_dir(folder)
        .ok()?
        .map(|entry| Some(entry.ok()?.file_name().to_string_lossy().into_owned()))
        .collect()
}

impl SavePlaces {
    /// Reads settings and lists save folders; changes nothing. Takes seconds.
    pub fn discover() -> Self {
        let found = crate::save_state_orchestration::inventory_configured_save_locations();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut unchecked: BTreeSet<String> = found
            .unavailable
            .iter()
            .map(|away| away.emulator.as_str().to_owned())
            .collect();
        unchecked.extend(
            NOT_IN_THE_INVENTORY
                .iter()
                .filter(|(_, folders)| {
                    home.as_ref().is_none_or(|home| {
                        folders
                            .iter()
                            .any(|folder| std::fs::symlink_metadata(home.join(folder)).is_ok())
                    })
                })
                .map(|(name, _)| (*name).to_owned()),
        );
        let (by_settings, unread) = home
            .as_deref()
            .map(kept_as_settings_say)
            .unwrap_or_default();
        unchecked.extend(unread);
        Self {
            unchecked,
            retroarch: RetroArchSaveLocations::discover(),
            other_names: found
                .inventory
                .records
                .iter()
                .filter(|record| {
                    record.emulator != crate::persistent_state_inventory::StateEmulator::RetroArch
                })
                .filter_map(|record| Some(record.path.file_name()?.to_str()?.to_owned()))
                .chain(by_settings)
                .collect(),
        }
    }

    /// Save files named after a game file `stem`: `Game.sav`, `Game_1.mcd`.
    fn named_after<'a>(&'a self, stem: &'a str) -> impl Iterator<Item = &'a String> {
        self.other_names
            .range(stem.to_owned()..)
            .take_while(move |name| name.starts_with(stem))
            .filter(move |name| {
                let rest = &name[stem.len()..];
                rest.is_empty() || rest.starts_with(['.', '_'])
            })
    }
}

/// Whether the copies go by one file name: then a save kept by name is found
/// whichever stays.
pub fn copies_share_a_name(copies: &[PathBuf]) -> bool {
    copies
        .windows(2)
        .all(|pair| pair[0].file_stem() == pair[1].file_stem())
}

/// The emulators whose saves could hang on one of these copies' names without
/// EmuWiz being able to tell; `None` when there is no such doubt.
pub fn unchecked_for(copies: &[PathBuf], places: &SavePlaces) -> Option<String> {
    (!copies_share_a_name(copies) && !places.unchecked.is_empty()).then(|| {
        places
            .unchecked
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// A battery save, memory card or state by its ending.
fn is_save_ending(ending: &str) -> bool {
    let ending = ending.to_ascii_lowercase();
    let numbered = |lead: &str| {
        ending
            .strip_prefix(lead)
            .is_some_and(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()))
    };
    matches!(
        ending.as_str(),
        "sav" | "srm" | "dsv" | "eep" | "fla" | "mpk" | "rtc" | "mcr" | "mcd" | "sra" | "oops"
    ) || ending.starts_with("state")
        || ["ss", "sa", "ml", "ds", "st", "sgm"]
            .iter()
            .any(|lead| numbered(lead))
        || (ending.len() == 3 && ending.starts_with("00") && numbered(""))
}

/// The saves lying beside `copy` that are named after it.
fn beside(
    copy: &Path,
    listed: &mut HashMap<PathBuf, Result<Vec<String>, String>>,
) -> Result<Vec<PathBuf>, String> {
    let (Some(folder), Some(stem)) = (copy.parent(), copy.file_stem().and_then(|s| s.to_str()))
    else {
        return Ok(Vec::new());
    };
    let names = listed
        .entry(folder.to_path_buf())
        .or_insert_with(|| {
            let read = || -> std::io::Result<Vec<String>> {
                std::fs::read_dir(folder)?
                    .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                    .collect()
            };
            read()
                .map(|mut names| {
                    names.sort();
                    names
                })
                .map_err(|error| format!("{} could not be read ({error})", folder.display()))
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let from = names.partition_point(|name| name.as_str() < stem);
    Ok(names[from..]
        .iter()
        .take_while(|name| name.starts_with(stem))
        .filter(|name| {
            name[stem.len()..]
                .strip_prefix('.')
                .is_some_and(is_save_ending)
        })
        .map(|name| folder.join(name))
        .collect())
}

/// Per group and copy: how many saves and save states only that copy finds.
/// `Err` for a group whose saves cannot be told, with why. Folders are listed
/// once for all groups.
pub fn saves_only_one_copy_finds(
    groups: &[Vec<PathBuf>],
    places: &SavePlaces,
) -> Vec<Result<Vec<usize>, String>> {
    let mut listed = HashMap::new();
    crate::dat::rom_organisation::run_cache::scoped(|| {
        groups
            .iter()
            .map(|copies| of_group(copies, places, &mut listed))
            .collect()
    })
}

fn of_group(
    copies: &[PathBuf],
    places: &SavePlaces,
    listed: &mut HashMap<PathBuf, Result<Vec<String>, String>>,
) -> Result<Vec<usize>, String> {
    let found = copies
        .iter()
        .map(|copy| {
            let mut found = find_retroarch_saves_for_move(copy, &places.retroarch)?;
            // Cheats and play time are found by a copy's name alone, too.
            found.extend(files_by_name(copy, &places.retroarch));
            Ok::<_, String>(found)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let near = copies
        .iter()
        .map(|copy| beside(copy, listed))
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for (at, copy) in copies.iter().enumerate() {
        let mut own: BTreeSet<PathBuf> = found[at]
            .iter()
            .filter(|save| {
                copies.iter().zip(&found).all(|(other, others)| {
                    other == copy
                        || !others.contains(save)
                        || sorted_by_folder_of(copy, other, save, &places.retroarch)
                })
            })
            .cloned()
            .collect();
        // Beside a copy means beside that copy, unless another one lies in
        // the same folder under the same name (Game.sfc and Game.smc).
        own.extend(
            near[at]
                .iter()
                .filter(|save| {
                    near.iter()
                        .enumerate()
                        .all(|(other, saves)| other == at || !saves.contains(save))
                })
                .cloned(),
        );
        // A copy is never its own save, nor another copy's.
        own.retain(|save| !copies.contains(save));
        let elsewhere = match copy.file_stem().and_then(|stem| stem.to_str()) {
            Some(stem)
                if copies
                    .iter()
                    .all(|other| other == copy || other.file_stem() != copy.file_stem()) =>
            {
                places.named_after(stem).count()
            }
            _ => 0,
        };
        out.push(own.len() + elsewhere);
    }
    Ok(out)
}

/// Whether RetroArch keeps `save` in a folder named after `copy`'s folder,
/// where a game in `other`'s folder would not look.
fn sorted_by_folder_of(
    copy: &Path,
    other: &Path,
    save: &Path,
    locations: &RetroArchSaveLocations,
) -> bool {
    let (Some(folder), Some(others)) = (copy.parent(), other.parent()) else {
        return false;
    };
    locations.directories.iter().any(|root| {
        save.strip_prefix(root).is_ok_and(|within| {
            kept_by_folder_name(within, folder, others)
                && within
                    .ancestors()
                    .skip(1)
                    .take(2)
                    .any(|a| a.file_name().is_some() && a.file_name() == folder.file_name())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emulators_are_looked_through_where_their_settings_say_saves_are() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let put = |name: &str, text: &str| {
            let path = home.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let nothing = (BTreeSet::new(), BTreeSet::new());
        assert_eq!(kept_as_settings_say(home), nothing, "none is set up");
        // Beside the game, which every copy is asked for anyway.
        put(".config/mgba/config.ini", "[ports.qt]\nsavegamePath=\n");
        put(
            ".config/melonDS/melonDS.toml",
            "[Instance0]\nSaveFilePath = \"\"\n",
        );
        let mesen = |on: bool, folder: &str| {
            serde_json::json!({"Preferences": {
                "OverrideSaveDataFolder": on, "SaveDataFolder": folder,
                "OverrideSaveStateFolder": false, "SaveStateFolder": "",
            }})
            .to_string()
        };
        put(".config/Mesen2/settings.json", &mesen(false, ""));
        assert_eq!(kept_as_settings_say(home), nothing);
        // Folders of their own.
        put("saves/a.sav", "x");
        let saves = home.join("saves").display().to_string();
        put(
            ".config/mgba/config.ini",
            &format!("[ports.qt]\nsavegamePath={saves}\n"),
        );
        put(".config/Mesen2/Saves/b.sav", "x");
        put("far/c.sav", "x");
        let far = home.join("far").display().to_string();
        put(".config/Mesen2/settings.json", &mesen(true, &far));
        let (names, unchecked) = kept_as_settings_say(home);
        assert_eq!(names, ["a.sav", "b.sav", "c.sav"].map(str::to_owned).into());
        assert!(unchecked.is_empty());
        // A folder that is not there, or settings nobody understands.
        put(
            ".config/melonDS/melonDS.toml",
            "SaveFilePath = \"/nowhere/at/all\"\n",
        );
        put(".config/Mesen2/settings.json", "{}");
        let (_, unchecked) = kept_as_settings_say(home);
        assert_eq!(unchecked, ["Mesen", "melonDS"].map(str::to_owned).into());
    }

    #[test]
    fn cheats_found_by_one_copys_name_keep_that_copy() {
        use crate::dat::rom_organisation::game_rename::FilesByName;
        let temp = tempfile::tempdir().unwrap();
        let cheats = temp.path().join("cheats/Core");
        for folder in ["a", "b", "c", "cheats/Core"] {
            std::fs::create_dir_all(temp.path().join(folder)).unwrap();
        }
        let game = |name: &str| {
            let path = temp.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            path
        };
        let (a, b, renamed) = (
            game("a/Game.sfc"),
            game("b/Game.sfc"),
            game("c/Other Name.sfc"),
        );
        std::fs::write(cheats.join("Game.cht"), b"cheats = 0").unwrap();
        let places = SavePlaces {
            retroarch: RetroArchSaveLocations {
                by_name: vec![FilesByName {
                    folder: cheats,
                    ending: "cht",
                    plays: vec!["sfc".into()],
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        let groups = [vec![a.clone(), b], vec![a, renamed]];
        let found = saves_only_one_copy_finds(&groups, &places);
        assert_eq!(found[0], Ok(vec![0, 0]), "either copy finds them");
        assert_eq!(found[1], Ok(vec![1, 0]), "only the copy of that name");
    }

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
        let places = SavePlaces {
            retroarch: RetroArchSaveLocations {
                directories: vec![saves.clone()],
                ..Default::default()
            },
            other_names: ["Game_1.mcd", "Game Two.sav"].map(str::to_owned).into(),
            unchecked: ["mGBA".to_owned()].into(),
        };
        let count = |copies: &[&PathBuf]| {
            let group: Vec<PathBuf> = copies.iter().map(|p| (*p).clone()).collect();
            saves_only_one_copy_finds(&[group], &places)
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
        // Another file name: only the copy of that name finds the save, nor
        // does the other find DuckStation's card named after the file.
        let renamed = file("c/Game (copy).sfc");
        assert_eq!(count(&[&b, &renamed]), [2, 0]);
        assert_eq!(
            unchecked_for(&[b.clone(), renamed.clone()], &places).as_deref(),
            Some("mGBA")
        );
        assert_eq!(unchecked_for(&[a.clone(), b.clone()], &places), None);
        // Another emulator's save beside a copy.
        let portable = file("d/Game.gba");
        file("d/Game.sav");
        file("d/Game Two.sav");
        assert_eq!(count(&[&b, &portable]), [0, 1]);
        // Sorted by the game's folder: it belongs to the copy in that folder.
        std::fs::remove_file(saves.join("Game.srm")).unwrap();
        std::fs::remove_file(temp.path().join("a/Game.srm")).unwrap();
        file("saves/b/Game.srm");
        assert_eq!(count(&[&a, &b]), [0, 1]);
    }
}
