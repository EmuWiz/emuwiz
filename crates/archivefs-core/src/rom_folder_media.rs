//! Artwork, manuals and a `gamelist.xml` kept beside the games follow a rename.
//!
//! Skraper and ES-DE's older layout keep them in the game's own folder:
//! `covers/<name>.png`, `manuals/<name>.pdf`, `assets/screenshots/<name>.jpg`
//! and so on, found by the game's name, with a `gamelist.xml` pointing at
//! them by relative path. When a game is renamed in place, each such file is
//! renamed to the new name (never replacing one) and the gamelist entries
//! that name the game or a renamed file are re-pointed, keeping a backup.
//!
//! Nothing is guessed. Media is left, with why, when another file beside the
//! game shares the old or new name, when two renamed games share it, or when
//! the new media name is taken.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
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

fn media_folders(folder: &Path) -> Vec<PathBuf> {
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

/// The renames the media beside the games needs for `moves`. Read only.
/// Games that left their folder are not followed.
pub fn plan(moves: &BTreeMap<PathBuf, PathBuf>) -> MediaPlan {
    let mut plan = MediaPlan::default();
    // folder -> old name -> every new name its moved files took.
    let mut folders: BTreeMap<&Path, BTreeMap<OsString, BTreeSet<OsString>>> = BTreeMap::new();
    for (old, new) in moves {
        let (Some(folder), Some(from), Some(to)) = (old.parent(), stem(old), stem(new)) else {
            continue;
        };
        if new.parent() == Some(folder) && from != to {
            folders
                .entry(folder)
                .or_default()
                .entry(from)
                .or_default()
                .insert(to);
        }
    }
    let mut taken = BTreeSet::new();
    for (folder, names) in folders {
        let media = media_folders(folder);
        if media.is_empty() {
            continue;
        }
        // Files (never folders) beside the games, by name, read once.
        let mut beside: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
        for path in entries(folder) {
            if let Some(name) = stem(&path)
                && !is_dir(&path)
            {
                beside.entry(name).or_default().push(path);
            }
        }
        // A file under `name` that no move accounts for.
        let stranger = |name: &OsString| {
            beside.get(name).and_then(|paths| {
                paths.iter().find(|path| {
                    !moves.contains_key(*path) && !moves.values().any(|new| new == *path)
                })
            })
        };
        let mut files_named: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
        for directory in &media {
            for path in entries(directory) {
                if let Some(name) = stem(&path)
                    && names.contains_key(&name)
                {
                    files_named.entry(name).or_default().push(path);
                }
            }
        }
        for (old_name, files) in files_named {
            let new_names = &names[&old_name];
            let new_name = new_names.first().cloned().unwrap_or_default();
            let why = if new_names.len() > 1 {
                Some("two renamed games share this name".to_string())
            } else {
                stranger(&old_name)
                    .or_else(|| stranger(&new_name))
                    .map(|other| format!("{} shares the name", other.display()))
            };
            for file in files {
                let mut name = new_name.clone();
                if let Some(extension) = file.extension() {
                    name.push(".");
                    name.push(extension);
                }
                let to = file.with_file_name(name);
                let why = why.clone().or_else(|| {
                    (std::fs::symlink_metadata(&to).is_ok() || taken.contains(&to))
                        .then(|| format!("{} already exists and was kept", to.display()))
                });
                match (why, identity(&file)) {
                    (None, Some(id)) => {
                        taken.insert(to.clone());
                        plan.identities.push(id);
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

#[cfg(test)]
#[path = "rom_folder_media_tests.rs"]
mod tests;
