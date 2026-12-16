//! ES-DE's downloaded artwork follows a game EmuWiz renamed or moved.
//!
//! ES-DE keeps scraped media as
//! `<media>/<system>/<type>/<path of the game in its system folder, without
//! the extension>.<ext>` (covers, screenshots, videos, marquees, manuals and
//! the rest), found by name. When a game is renamed or moved within its
//! system's ROM folder, each such file is renamed to the new name, with a
//! no-replace rename: nothing is ever overwritten, copied or deleted.
//!
//! Nothing is guessed. A file is left where it is, and the reason reported,
//! when its new name is taken, when another game file in the ROM folder
//! shares the old name (the art may be that game's), when two moved games
//! share it, when the gamelist names the file (an explicit tag, which would
//! then point at nothing), when it is not a regular file, or when the game
//! left its system's ROM folder. Nothing is renamed while ES-DE may be open.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};
use crate::emulator_environment::es_de_metadata::{
    MAX_SYSTEM_DIRECTORIES, configured_media_directory, read_bounded_gamelist,
};
use crate::es_de_gamelist_relink::es_de_root;
use crate::retroarch_playlist_relink::RelinkReport;

/// Where ES-DE keeps downloaded media: its `MediaDirectory` setting, else
/// `<ES-DE>/downloaded_media`.
pub fn media_root(home: &Path) -> PathBuf {
    let es_de = es_de_root(home);
    configured_media_directory(&es_de).unwrap_or_else(|| es_de.join("downloaded_media"))
}

/// The renames artwork would need for `moves`, and the files left alone
/// with why. Read only.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MediaPlan {
    pub renames: Vec<(PathBuf, PathBuf)>,
    /// Each rename's file identity (device, inode, size), in order.
    pub identities: Vec<(u64, u64, u64)>,
    pub refused: Vec<(PathBuf, String)>,
}

/// A file's identity: device, inode and size. A rename keeps all three.
pub fn identity(path: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.file_type()
        .is_file()
        .then(|| (meta.dev(), meta.ino(), meta.size()))
}

/// The Undo of recorded renames: each (from, to, identity) is moved back
/// from `to` to `from` only when the file at `to` is still the very file
/// that was renamed and `from` is free. Nothing is planned from names: an
/// unrelated file at either name is never touched. A file already back is
/// passed over; one changed or replaced since is left, with why.
pub fn undo_plan(recorded: &[(PathBuf, PathBuf, (u64, u64, u64))]) -> MediaPlan {
    let mut plan = MediaPlan::default();
    for (from, to, id) in recorded {
        let at_to = identity(to);
        if at_to.is_none() && identity(from) == Some(*id) {
            continue; // already back
        }
        let why = if at_to.is_none() {
            Some(format!(
                "{} is no longer there, so nothing was moved back",
                to.display()
            ))
        } else if at_to != Some(*id) {
            Some(format!(
                "{} was changed or replaced since it was renamed, so it was left as it is",
                to.display()
            ))
        } else if std::fs::symlink_metadata(from).is_ok() {
            Some(format!(
                "{} is taken by another file, which was kept, so this file was left as it is",
                from.display()
            ))
        } else {
            None
        };
        match why {
            Some(why) => plan.refused.push((to.clone(), why)),
            None => {
                plan.renames.push((to.clone(), from.clone()));
                plan.identities.push(*id);
            }
        }
    }
    plan
}

/// A game's place in its system folder: (system, path inside it).
fn in_system(path: &Path, roots: &[PathBuf]) -> Option<(PathBuf, String, PathBuf)> {
    roots.iter().find_map(|root| {
        let rest = path.strip_prefix(root).ok()?;
        let mut parts = rest.components();
        let system = parts.next()?.as_os_str().to_str()?.to_string();
        let inside = parts.as_path().to_path_buf();
        (!inside.as_os_str().is_empty()).then(|| (root.clone(), system, inside))
    })
}

fn stem(path: &Path) -> Option<OsString> {
    path.file_stem().map(OsString::from)
}

/// Every type folder (`covers`, `videos`, ...) under `<media>/<system>`.
fn type_folders(media_root: &Path, system: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(media_root.join(system)) else {
        return Vec::new();
    };
    let mut folders: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders.truncate(MAX_SYSTEM_DIRECTORIES);
    folders
}

/// Entries of `dir` whose name without its extension is exactly `stem`.
fn named(dir: &Path, stem_name: &OsString) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| stem(path).as_ref() == Some(stem_name))
        .collect();
    found.sort();
    found
}

/// The artwork for a game at `game` (a path inside a system folder of one of
/// `roots`): every file under `<media>/<system>/<type>/` with its name.
pub fn artwork_of(media_root: &Path, roots: &[PathBuf], game: &Path) -> Vec<PathBuf> {
    let Some((_, system, inside)) = in_system(game, roots) else {
        return Vec::new();
    };
    let Some(stem_name) = stem(&inside) else {
        return Vec::new();
    };
    let parent = inside.parent().unwrap_or(Path::new(""));
    type_folders(media_root, &system)
        .iter()
        .flat_map(|folder| named(&folder.join(parent), &stem_name))
        .collect()
}

/// Plans the artwork renames for `moves`. `gamelists` is ES-DE's gamelists
/// folder (a file it names is left alone).
pub fn plan(
    media_root: &Path,
    gamelists: &Path,
    roots: &[PathBuf],
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> MediaPlan {
    let mut plan = MediaPlan::default();
    let systems =
        crate::es_de_gamelist_relink::es_de_systems(gamelists.parent().unwrap_or(gamelists), roots);
    // Old (system, path without extension) of each move, to find two moved
    // games that share artwork.
    let mut shared: BTreeMap<(String, PathBuf), usize> = BTreeMap::new();
    for old in moves.keys() {
        if let Some((_, system, inside)) = in_system(old, roots) {
            *shared
                .entry((system, inside.with_extension("")))
                .or_default() += 1;
        }
    }
    let mut gamelist_text: BTreeMap<String, String> = BTreeMap::new();
    let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
    for (old, new) in moves {
        let files = artwork_of(media_root, roots, old);
        if files.is_empty() {
            continue;
        }
        let refuse = |plan: &mut MediaPlan, why: String| {
            for file in &files {
                plan.refused.push((file.clone(), why.clone()));
            }
        };
        let Some((root, system, old_inside)) = in_system(old, roots) else {
            continue;
        };
        // The system the game is in now: the same one, or (moved to another
        // system's folder) that system, when ES-DE has a gamelist folder
        // for it.
        let (new_system, new_inside) = match new.strip_prefix(root.join(&system)) {
            Ok(inside) => (system.clone(), inside.to_path_buf()),
            // Moved to another system ES-DE reads (from its configuration
            // or EmuWiz's reviewed table): the artwork goes to that system's
            // media folders, created if needed.
            Err(_) => match crate::es_de_gamelist_relink::cross_system(&systems, old, new) {
                Ok(Some((_, to, inside))) => (to.name.clone(), inside),
                Ok(None) => {
                    refuse(
                        &mut plan,
                        "the game left ES-DE's ROM folder, so its artwork keeps the old name"
                            .to_string(),
                    );
                    continue;
                }
                Err(why) => {
                    refuse(
                        &mut plan,
                        format!("{why}, so the artwork was left in {system}"),
                    );
                    continue;
                }
            },
        };
        let new_inside = new_inside.as_path();
        let (Some(old_stem), Some(new_stem)) = (stem(&old_inside), stem(new_inside)) else {
            continue;
        };
        let old_key = old_inside.with_file_name(&old_stem);
        let new_key = new_inside.with_file_name(&new_stem);
        if old_key == new_key && new_system == system {
            continue;
        }
        if shared
            .get(&(system.clone(), old_inside.with_extension("")))
            .is_some_and(|count| *count > 1)
        {
            refuse(
                &mut plan,
                "two moved games share this artwork's name, so it was left as it was".into(),
            );
            continue;
        }
        // Another game file left in the ROM folder with the same name may
        // own this artwork.
        let rom_folder = old.parent().unwrap_or(Path::new(""));
        if let Some(other) = named(rom_folder, &old_stem)
            .into_iter()
            .find(|path| path != old && path != new)
        {
            refuse(
                &mut plan,
                format!(
                    "{} has the same name and may own this artwork, so it was left as it was",
                    other.display()
                ),
            );
            continue;
        }
        // Another game in the folder the game is in now with the same new
        // name would share the renamed artwork.
        if let Some(other) = new.parent().and_then(|folder| {
            named(folder, &new_stem)
                .into_iter()
                .find(|path| path != new && path != old)
        }) {
            refuse(
                &mut plan,
                format!(
                    "{} already has the new name and would share this artwork, so it was left as it was",
                    other.display()
                ),
            );
            continue;
        }
        // The gamelist as written and with its character references read
        // (`&amp;` is `&`), so a tag naming a file is always seen.
        let gamelist = gamelist_text.entry(system.clone()).or_insert_with(|| {
            let raw = read_bounded_gamelist(&gamelists.join(&system).join("gamelist.xml"))
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default();
            let decoded = crate::es_de_gamelist_relink::decode(&raw).unwrap_or_default();
            format!("{raw}\n{decoded}")
        });
        for file in files {
            let Some(type_folder) = file
                .ancestors()
                .find(|a| a.parent() == Some(&media_root.join(&system)))
            else {
                continue;
            };
            // The same type folder, in the system the game is in now.
            let type_folder = media_root
                .join(&new_system)
                .join(type_folder.file_name().unwrap_or_default());
            let mut name = new_stem.clone();
            if let Some(extension) = file.extension() {
                name.push(".");
                name.push(extension);
            }
            let to = type_folder
                .join(new_inside.parent().unwrap_or(Path::new("")))
                .join(name);
            let file_name = file.file_name().unwrap_or_default().to_string_lossy();
            let why = if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.file_type().is_file()) {
                Some("not a regular file, so it was left as it was".to_string())
            } else if !file_name.is_empty() && gamelist.contains(&*file_name) {
                Some("the ES-DE gamelist names this file, so it was left as it was".to_string())
            } else if std::fs::symlink_metadata(&to).is_ok() || taken.contains(&to) {
                Some(format!(
                    "{} already exists and was kept, so this file was left as it was",
                    to.display()
                ))
            } else {
                None
            };
            match why {
                Some(why) => plan.refused.push((file, why)),
                None => {
                    taken.insert(to.clone());
                    plan.identities.push(identity(&file).unwrap_or_default());
                    plan.renames.push((file, to));
                }
            }
        }
    }
    plan
}

/// Makes the planned renames, each without ever replacing a file. Returns
/// what was renamed (`rewritten`, from and to) and what was not.
pub fn apply(plan: &MediaPlan) -> RelinkReport {
    let mut report = RelinkReport {
        skipped: plan.refused.clone(),
        ..RelinkReport::default()
    };
    for (at, (from, to)) in plan.renames.iter().enumerate() {
        if let Some(parent) = to.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            report
                .skipped
                .push((from.clone(), format!("not renamed: {error}")));
            continue;
        }
        match rename_noreplace(from, to) {
            Ok(()) => {
                report.items += 1;
                report.rewritten.push((from.clone(), to.clone()));
                report
                    .identities
                    .push(plan.identities.get(at).copied().unwrap_or_default());
            }
            Err(NoClobberError::DestinationExists) => report.skipped.push((
                from.clone(),
                format!(
                    "{} appeared meanwhile and was kept, so this file was left as it was",
                    to.display()
                ),
            )),
            Err(error) => report
                .skipped
                .push((from.clone(), format!("not renamed: {error}"))),
        }
    }
    report
}

/// One line for an outcome message, or `None` when no artwork was involved.
pub fn summary_line(report: &RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "ES-DE may be open, so its artwork was not renamed: it keeps the previous name. It will be finished the next time EmuWiz starts with ES-DE closed.".into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} ES-DE artwork file{} renamed to follow the game.",
            report.items,
            if report.items == 1 { "" } else { "s" }
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} ES-DE artwork file{} left with the previous name: {}.",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            report
                .skipped
                .iter()
                .map(|(file, why)| format!("{} ({why})", file.display()))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
#[path = "es_de_media_follow_tests.rs"]
mod tests;
