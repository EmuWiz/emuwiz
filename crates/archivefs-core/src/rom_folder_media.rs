//! Artwork, manuals and a `gamelist.xml` kept beside the games follow a rename.
//!
//! Skraper and ES-DE's older layout keep them in the game's own folder:
//! `covers/<name>.png`, `manuals/<name>.pdf`, `assets/screenshots/<name>.jpg`
//! and so on, found by the game's name, with a `gamelist.xml` pointing at
//! them by relative path. When a game is renamed in place, each such file is
//! renamed to the new name (never replacing one) and the `gamelist.xml` and
//! `metadata.pegasus.txt` entries that name the game or a renamed file are
//! re-pointed, keeping a backup.
//!
//! With a game in a folder of its own (`<system>/<Game>/`), the covers and
//! lists of the system folder above it are followed too, also when the
//! game's folder is renamed with it.
//!
//! Nothing is guessed. Media is left, with why, when another file beside the
//! game shares the old or new name, when two renamed games share it, or when
//! the new media name is taken.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::es_de_media_follow::{MediaPlan, identity};

/// Folder names that hold per-game files, directly beside the games or one
/// level down under `assets` or `media`.
const KINDS: [&str; 20] = [
    "3dboxes",
    "backcovers",
    "boxart",
    "boxfront",
    "boxback",
    "covers",
    "fanart",
    "images",
    "manuals",
    "marquees",
    "miximages",
    "physicalmedia",
    "screenshots",
    "snap",
    "thumbnails",
    "titles",
    "titlescreens",
    "videos",
    "wheel",
    "wheels",
];

fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_dir())
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    paths
}

pub(crate) fn media_folders(folder: &Path) -> Vec<PathBuf> {
    let named_kind = |path: &Path| {
        path.file_name().is_some_and(|name| {
            KINDS
                .iter()
                .any(|kind| name.to_string_lossy().eq_ignore_ascii_case(kind))
        })
    };
    [
        folder.to_path_buf(),
        folder.join("assets"),
        folder.join("media"),
    ]
    .iter()
    .filter(|base| is_dir(base))
    .flat_map(|base| entries(base))
    .filter(|path| named_kind(path) && is_dir(path))
    .collect()
}

fn stem(path: &Path) -> Option<OsString> {
    path.file_stem().map(OsString::from)
}

/// The name of the picture a kept alternative belongs to, and its marker:
/// "Game (alternative 2)" is ("Game", " (alternative 2)"). Any other name is
/// itself, with no marker.
pub(crate) fn without_alternative(name: &OsString) -> (OsString, String) {
    let unmarked = || (name.clone(), String::new());
    let Some(text) = name.to_str() else {
        return unmarked();
    };
    let Some(at) = text.rfind(" (alternative") else {
        return unmarked();
    };
    let number = &text[at + " (alternative".len()..];
    let ours = number == ")"
        || number
            .strip_prefix(' ')
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(|digits| digits.parse::<u32>().is_ok());
    if ours {
        (text[..at].into(), text[at..].to_string())
    } else {
        unmarked()
    }
}

/// The game lists kept beside the games.
pub const LISTS: [&str; 2] = ["gamelist.xml", "metadata.pegasus.txt"];

/// What was found about folders during one look: whether each holds a
/// system's lists or media. Listing a game folder of tens of thousands of
/// files for every game moved out of it made the look take minutes.
#[derive(Default)]
pub struct SystemMemo {
    system: std::collections::HashMap<PathBuf, bool>,
    media: std::collections::HashMap<PathBuf, Vec<PathBuf>>,
}

impl SystemMemo {
    fn is_system(&mut self, folder: &Path) -> bool {
        if let Some(known) = self.system.get(folder) {
            return *known;
        }
        let answer = LISTS
            .iter()
            .any(|list| std::fs::symlink_metadata(folder.join(list)).is_ok())
            || !self.media_of(folder).is_empty();
        self.system.insert(folder.to_path_buf(), answer);
        answer
    }

    /// [`media_folders`] of `folder`, looked at once per operation.
    fn media_of(&mut self, folder: &Path) -> Vec<PathBuf> {
        self.media
            .entry(folder.to_path_buf())
            .or_insert_with(|| media_folders(folder))
            .clone()
    }
}

/// The folders whose media and lists may name a game moved from `old` to
/// `new`: the game's own folder, and the system folder above a folder that
/// is only the game's (also when that folder is what was renamed). None for a
/// game that left its folder.
pub fn bases(old: &Path, new: &Path) -> Vec<PathBuf> {
    bases_in(&mut SystemMemo::default(), old, new)
}

/// [`bases`] for many moves: each folder is looked at once, through `memo`.
pub fn bases_in(memo: &mut SystemMemo, old: &Path, new: &Path) -> Vec<PathBuf> {
    let (Some(from), Some(to)) = (old.parent(), new.parent()) else {
        return Vec::new();
    };
    let system_above = from.parent().filter(|above| memo.is_system(above));
    if from == to {
        let mut bases = vec![from.to_path_buf()];
        if !memo.is_system(from) {
            bases.extend(system_above.map(Path::to_path_buf));
        }
        bases
    } else if from.parent() == to.parent() && !memo.is_system(from) && !memo.is_system(to) {
        system_above.map(Path::to_path_buf).into_iter().collect()
    } else {
        Vec::new()
    }
}

/// Game folders renamed with their game, for list entries naming the folder.
pub fn folder_moves(moves: &BTreeMap<PathBuf, PathBuf>) -> BTreeMap<PathBuf, PathBuf> {
    let mut memo = SystemMemo::default();
    moves
        .iter()
        .filter(|(old, new)| !bases_in(&mut memo, old, new).is_empty())
        .filter_map(|(old, new)| {
            let (from, to) = (old.parent()?, new.parent()?);
            (from != to).then(|| (from.to_path_buf(), to.to_path_buf()))
        })
        .collect()
}

/// The renames the media beside the games needs for `moves`. Read only.
/// Games that left their folder are not followed.
pub fn plan(moves: &BTreeMap<PathBuf, PathBuf>) -> MediaPlan {
    plan_watching(
        moves,
        &mut |_, _| {},
        &std::sync::atomic::AtomicBool::new(false),
        true,
    )
}

/// [`plan`] that tells `progress(done, of)` as it goes (moves looked at, then
/// folders listed) and stops early, with what it has so far, once `cancel` is
/// set: the caller that set it ignores the result. Each folder's facts are
/// looked at once for the whole operation. `with_identities` false skips the
/// per-file look that proves each file again at Apply (a permission check
/// only needs which files would be renamed: on a cold drive that look was
/// one stat per picture); then `identities` stays empty and a file that is
/// not a regular file is not told apart.
pub fn plan_watching(
    moves: &BTreeMap<PathBuf, PathBuf>,
    progress: &mut dyn FnMut(usize, usize),
    cancel: &std::sync::atomic::AtomicBool,
    with_identities: bool,
) -> MediaPlan {
    use std::sync::atomic::Ordering::Relaxed;
    let mut plan = MediaPlan::default();
    let mut memo = SystemMemo::default();
    // Every path a move leads to, so "is this file a move's target" is one
    // lookup, not a pass over all the moves for each file.
    let targets: BTreeSet<&PathBuf> = moves.values().collect();
    // folder with media -> old name -> every new name its moved files took.
    let mut folders: BTreeMap<PathBuf, BTreeMap<OsString, BTreeSet<OsString>>> = BTreeMap::new();
    // Folders above a game's own folder: other games sit in subfolders.
    let mut above = BTreeSet::new();
    // Old name -> the extensions of the renamed files that had it.
    let mut old_kinds: BTreeMap<OsString, BTreeSet<OsString>> = BTreeMap::new();
    let of = moves.len();
    for (done, (old, new)) in moves.iter().enumerate() {
        if done % 256 == 0 {
            if cancel.load(Relaxed) {
                return plan;
            }
            progress(done, of);
        }
        let (Some(from), Some(to)) = (stem(old), stem(new)) else {
            continue;
        };
        if from == to {
            continue;
        }
        old_kinds
            .entry(from.clone())
            .or_default()
            .extend(old.extension().map(OsString::from));
        for base in bases_in(&mut memo, old, new) {
            if Some(base.as_path()) != old.parent() {
                above.insert(base.clone());
            }
            folders
                .entry(base)
                .or_default()
                .entry(from.clone())
                .or_default()
                .insert(to.clone());
        }
    }
    let mut taken = BTreeSet::new();
    let folders_of = folders.len();
    for (at, (folder, names)) in folders.into_iter().enumerate() {
        if cancel.load(Relaxed) {
            return plan;
        }
        progress(at, folders_of);
        let media = memo.media_of(&folder);
        if media.is_empty() {
            continue;
        }
        // The subfolders that can hold another game of the same name: all of
        // them above game folders, else only one named like a renamed game.
        // Never across a mount.
        let device = |path: &Path| std::fs::symlink_metadata(path).map(|meta| meta.dev()).ok();
        let game_folders: Vec<PathBuf> = if above.contains(&folder) {
            entries(&folder)
                .into_iter()
                .filter(|path| !media.contains(path))
                .filter(|path| {
                    !path.file_name().is_some_and(|name| {
                        name.eq_ignore_ascii_case("assets") || name.eq_ignore_ascii_case("media")
                    })
                })
                .collect()
        } else {
            names.keys().map(|name| folder.join(name)).collect()
        };
        // Files (never folders) beside the games, by name, read once.
        let mut beside: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
        let inside = game_folders
            .iter()
            .filter(|path| is_dir(path) && device(path) == device(&folder))
            .flat_map(|path| entries(path));
        // Only a file named like a renamed game, before or after, is ever asked
        // about below: every other entry of a folder of tens of thousands of
        // games is not looked at again (one look at each took a minute and a
        // half on a slow drive).
        let wanted: BTreeSet<&OsString> = names.keys().chain(names.values().flatten()).collect();
        for path in entries(&folder).into_iter().chain(inside) {
            if let Some(name) = stem(&path)
                && (wanted.contains(&name) || wanted.contains(&without_alternative(&name).0))
                && !is_dir(&path)
            {
                beside.entry(name).or_default().push(path);
            }
        }
        // A file under `name` that no move accounts for.
        let stranger = |name: &OsString| {
            beside.get(name).and_then(|paths| {
                paths
                    .iter()
                    .find(|path| !moves.contains_key(*path) && !targets.contains(*path))
            })
        };
        let mut files_named: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
        // Every name seen in the media folders, from the listing already
        // made: whether a new name is taken needs no look at the file.
        let mut listed: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for directory in &media {
            for path in entries(directory) {
                listed.insert(path.clone());
                let Some(name) = stem(&path) else {
                    continue;
                };
                // A kept alternative follows its game, unless a game file has
                // that very name.
                let owner = without_alternative(&name).0;
                if names.contains_key(&name) {
                    files_named.entry(name).or_default().push(path);
                } else if names.contains_key(&owner) && !beside.contains_key(&name) {
                    files_named.entry(owner).or_default().push(path);
                }
            }
        }
        for (old_name, files) in files_named {
            let new_names = &names[&old_name];
            let new_name = new_names.first().cloned().unwrap_or_default();
            // Another game file of the same kind still has exactly the old
            // name (a second copy, or a link beside a game's own folder):
            // the media is named for that file and stays with it. Not this
            // rename's to move, so not reported as left (hundreds of pictures
            // and manuals of games that were never renamed were listed).
            let twin = stranger(&old_name).is_some_and(|other| {
                other.extension().is_some_and(|kind| {
                    old_kinds
                        .get(&old_name)
                        .is_some_and(|kinds| kinds.contains(kind))
                })
            });
            if twin && new_names.len() == 1 && stranger(&new_name).is_none() {
                plan.not_ours += files.len();
                continue;
            }
            let why = if new_names.len() > 1 {
                Some("two renamed games share this name".to_string())
            } else {
                stranger(&old_name)
                    .or_else(|| stranger(&new_name))
                    .map(|other| format!("{} shares the name", other.display()))
            };
            for file in files {
                let mut name = new_name.clone();
                if let Some(own) = stem(&file)
                    && own != old_name
                {
                    name.push(without_alternative(&own).1);
                }
                if let Some(extension) = file.extension() {
                    name.push(".");
                    name.push(extension);
                }
                let to = file.with_file_name(name);
                let why = why.clone().or_else(|| {
                    // On a drive where capitals make another name, a name
                    // not in the listing is free; where they do not, only a
                    // look at the name itself can tell.
                    let exists = listed.contains(&to)
                        || to.parent().is_none_or(|folder| {
                            crate::dat::rename_apply::preflight::folder_ignores_case(folder)
                        }) && std::fs::symlink_metadata(&to).is_ok();
                    (exists || taken.contains(&to))
                        .then(|| format!("{} already exists and was kept", to.display()))
                });
                let proof = if with_identities {
                    identity(&file)
                } else {
                    Some((0, 0, 0))
                };
                match (why, proof) {
                    (None, Some(id)) => {
                        taken.insert(to.clone());
                        if with_identities {
                            plan.identities.push(id);
                        }
                        plan.renames.push((file, to));
                    }
                    (why, _) => plan.refused.push((
                        file,
                        why.unwrap_or_else(|| "not a regular file".to_string()),
                    )),
                }
            }
        }
    }
    plan
}

/// The text spans of every element directly inside a `<game>` or `<folder>`
/// of the root. `None` when the text is not well-formed XML.
fn field_spans(xml: &str) -> Option<Vec<(usize, usize)>> {
    use quick_xml::events::Event;
    // The reader skips a byte-order mark without counting it in its position.
    if let Some(rest) = xml.strip_prefix('\u{feff}') {
        let skipped = xml.len() - rest.len();
        return field_spans(rest).map(|spans| {
            spans
                .into_iter()
                .map(|(start, end)| (start + skipped, end + skipped))
                .collect()
        });
    }
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut open: Option<(usize, bool)> = None;
    let mut spans = Vec::new();
    loop {
        let before = usize::try_from(reader.buffer_position()).ok()?;
        match reader.read_event().ok()? {
            Event::Start(start) => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
                if open.is_none()
                    && stack.len() == 2
                    && matches!(stack[1].as_slice(), b"game" | b"folder")
                {
                    open = Some((usize::try_from(reader.buffer_position()).ok()?, true));
                }
                stack.push(start.name().as_ref().to_vec());
            }
            Event::End(_) => {
                stack.pop()?;
                if stack.len() == 2
                    && let Some((start, true)) = open.take()
                {
                    spans.push((start, before));
                }
            }
            Event::Text(_) | Event::GeneralRef(_) => {}
            Event::Eof => break,
            _ => {
                if let Some((_, plain)) = &mut open {
                    *plain = false;
                }
            }
        }
    }
    stack.is_empty().then_some(spans)
}

/// The gamelist text with every field naming a renamed file in `folder`
/// re-pointed, and how many were. `Ok(None)` when none does.
pub fn gamelist_text(
    xml: &str,
    folder: &Path,
    renames: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize)>, String> {
    let spans = field_spans(xml).ok_or("not well-formed XML, so it was not changed")?;
    let mut out = String::with_capacity(xml.len());
    let (mut last, mut changed) = (0, 0);
    for (start, end) in spans {
        let Some(value) = crate::es_de_gamelist_relink::decode(&xml[start..end]) else {
            continue;
        };
        let (prefix, rest) = match value.strip_prefix("./") {
            Some(rest) => ("./", rest),
            None => ("", value.as_str()),
        };
        if rest.is_empty() {
            continue;
        }
        let Some(new) = renames.get(&folder.join(rest)) else {
            continue;
        };
        let written = if Path::new(rest).is_absolute() {
            new.to_string_lossy().into_owned()
        } else {
            let Ok(relative) = new.strip_prefix(folder) else {
                continue;
            };
            format!("{prefix}{}", relative.to_string_lossy())
        };
        out.push_str(&xml[last..start]);
        out.push_str(&crate::es_de_gamelist_relink::encode(&written));
        last = end;
        changed += 1;
    }
    if changed == 0 {
        return Ok(None);
    }
    out.push_str(&xml[last..]);
    if field_spans(&out).is_none() {
        return Err("the updated text would not be well-formed XML, so it was not changed".into());
    }
    Ok(Some((out, changed)))
}

/// [`gamelist_text`] for a `metadata.pegasus.txt`: the values of `file`,
/// `files` and `assets.*` lines (and their indented continuations) that name
/// a renamed file. Every other byte stays as it was.
pub fn pegasus_text(
    text: &str,
    folder: &Path,
    renames: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize)>, String> {
    let mut out = String::with_capacity(text.len());
    let (mut names_files, mut changed) = (false, 0);
    for line in text.split_inclusive('\n') {
        let continued = line.starts_with([' ', '\t']);
        let value = if continued {
            names_files.then_some(line)
        } else {
            names_files = false;
            line.split_once(':').and_then(|(key, value)| {
                let key = key
                    .trim_start_matches('\u{feff}')
                    .trim()
                    .to_ascii_lowercase();
                names_files = matches!(key.as_str(), "file" | "files")
                    || key.starts_with("assets.")
                    || key.starts_with("asset.");
                names_files.then_some(value)
            })
        };
        let written = value.map(str::trim).and_then(|value| {
            let (prefix, rest) = match value.strip_prefix("./") {
                Some(rest) => ("./", rest),
                None => ("", value),
            };
            if rest.is_empty() {
                return None;
            }
            let new = renames.get(&folder.join(rest))?;
            let new = if Path::new(rest).is_absolute() {
                new.to_string_lossy().into_owned()
            } else {
                format!("{prefix}{}", new.strip_prefix(folder).ok()?.to_str()?)
            };
            Some((value, new))
        });
        match written {
            Some((value, new)) if !new.contains(['\n', '\r']) => {
                let at = line.rfind(value).unwrap_or(0);
                out.push_str(&line[..at]);
                out.push_str(&new);
                out.push_str(&line[at + value.len()..]);
                changed += 1;
            }
            _ => out.push_str(line),
        }
    }
    Ok((changed > 0).then_some((out, changed)))
}

#[cfg(test)]
#[path = "rom_folder_media_tests.rs"]
mod tests;
