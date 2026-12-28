//! What a laserdisc game needs beside its verified ROM set: a framefile and the
//! video files it names. A verified set says its ROM contents match the list;
//! it never says the game can start. This is the one place that fact comes
//! from, read only and without reading any video (names and presence only).
//!
//! Layout read (the layout of the collection this was written for, and the
//! one Hypseus-style front ends use): `<root>/roms/<game>.zip`, the game's
//! files in `<root>/<game>.daphne/`, the framefile `<game>.txt` there (or
//! `<root>/<game>.txt`). A framefile has an optional first line naming the
//! video folder (relative to the framefile, `\` or `/`) and lines
//! `<frame> <video file>`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The framefile of a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Framefile {
    Present(PathBuf),
    Missing,
}

/// What was found for one laserdisc game. Names and presence only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaphnePlayability {
    pub game: String,
    pub framefile: Framefile,
    /// Video files the framefile names (or the game folder holds when there
    /// is no framefile), each with whether it was found.
    pub videos: Vec<(String, bool)>,
}

impl DaphnePlayability {
    pub fn videos_missing(&self) -> Vec<&str> {
        self.videos
            .iter()
            .filter(|(_, found)| !found)
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Whether the files a start needs are all there. Never "it plays": only
    /// the owner's launch confirms that.
    pub fn files_present(&self) -> bool {
        matches!(self.framefile, Framefile::Present(_))
            && !self.videos.is_empty()
            && self.videos_missing().is_empty()
    }

    /// The media only, with no claim about the ROMs: for Game Details and the
    /// launch card, which show the ROM verification separately. Never "plays".
    pub fn files_line(&self) -> String {
        let framefile = match self.framefile {
            Framefile::Present(_) => "framefile present",
            Framefile::Missing => "framefile missing",
        };
        let missing = self.videos_missing();
        let video = if self.videos.is_empty() {
            "no video file found".to_string()
        } else if missing.is_empty() {
            format!("{} video file(s) present", self.videos.len())
        } else {
            format!("video file(s) missing: {}", missing.join(", "))
        };
        if self.files_present() {
            format!("Required media found ({framefile}, {video}). Not yet confirmed to play.")
        } else {
            format!("May not start: {framefile}; {video}.")
        }
    }

    /// One plain line, shown beside a verified result.
    pub fn line(&self) -> String {
        let framefile = match self.framefile {
            Framefile::Present(_) => "framefile present",
            Framefile::Missing => "framefile missing",
        };
        let missing = self.videos_missing();
        let video = if self.videos.is_empty() {
            "no video file found".to_string()
        } else if missing.is_empty() {
            format!("{} video file(s) present", self.videos.len())
        } else {
            format!("video file(s) missing: {}", missing.join(", "))
        };
        if self.files_present() {
            format!("ROM contents verified; {framefile}, {video}. Not yet confirmed to play.")
        } else {
            format!("ROM contents verified, but it may not start: {framefile}; {video}.")
        }
    }
}

/// The folder holding the game's laserdisc files, for a ROM zip at
/// `<root>/roms/<game>.zip` (or `<root>/<game>.zip`).
fn game_folder(archive: &Path) -> Option<(String, PathBuf, PathBuf)> {
    let game = archive.file_stem()?.to_string_lossy().into_owned();
    let dir = archive.parent()?;
    let root = if dir.file_name().is_some_and(|n| n == "roms") {
        dir.parent()?.to_path_buf()
    } else {
        dir.to_path_buf()
    };
    let folder = root.join(format!("{game}.daphne"));
    Some((game, root, folder))
}

/// Video names a framefile lists, and the folder line if it has one.
fn parse_framefile(text: &str) -> (Option<String>, BTreeSet<String>) {
    let mut dir = None;
    let mut names = BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        match second {
            Some(file)
                if first
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_digit())
                    && !first.trim_start_matches('-').is_empty() =>
            {
                names.insert(file.to_string());
            }
            None if i == 0 || dir.is_none() && names.is_empty() => {
                dir = Some(first.to_string());
            }
            _ => {}
        }
    }
    (dir, names)
}

/// The line for a Daphne game that has no laserdisc folder and no framefile
/// at all.
pub fn nothing_found_line() -> String {
    "ROM contents verified, but it may not start: no framefile and no video files found for it."
        .into()
}

/// The media line for a Daphne game with no laserdisc folder and no framefile.
pub fn nothing_found_line_for_media() -> String {
    "May not start: no framefile and no video files found for it.".into()
}

/// Read what a game's laserdisc files look like. `None` when the archive is
/// not laid out like a laserdisc game at all (no game folder, no framefile).
pub fn check(archive: &Path) -> Option<DaphnePlayability> {
    let (game, root, folder) = game_folder(archive)?;
    let candidates = [
        folder.join(format!("{game}.txt")),
        root.join(format!("{game}.txt")),
    ];
    let framefile_path = candidates.into_iter().find(|p| p.is_file());
    let mut videos: Vec<(String, bool)> = Vec::new();
    if let Some(path) = &framefile_path {
        // A framefile is small text; a huge file is not one.
        let text = match std::fs::metadata(path) {
            Ok(m) if m.len() <= 4 * 1024 * 1024 => std::fs::read(path)
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default(),
            _ => String::new(),
        };
        let (dir, names) = parse_framefile(&text);
        let beside = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let named_dir = dir.map(|d| beside.join(d.replace('\\', "/")));
        for name in names {
            let found = named_dir.as_ref().is_some_and(|d| d.join(&name).is_file())
                || beside.join(&name).is_file()
                || folder.join(&name).is_file();
            videos.push((name, found));
        }
    } else if folder.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&folder) {
            let mut found: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.to_ascii_lowercase().ends_with(".m2v"))
                .collect();
            found.sort();
            videos = found.into_iter().map(|n| (n, true)).collect();
        }
    } else {
        return None;
    }
    Some(DaphnePlayability {
        game,
        framefile: match framefile_path {
            Some(p) => Framefile::Present(p),
            None => Framefile::Missing,
        },
        videos,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_framefile_and_its_video_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("roms/lair.zip"), "x");
        write(
            &root.join("lair.daphne/lair.txt"),
            "..\\vldp\\lair\\\n151 lair.m2v\n",
        );
        write(&root.join("lair.daphne/lair.m2v"), "v");
        let found = check(&root.join("roms/lair.zip")).unwrap();
        assert!(found.files_present(), "{found:?}");
        assert!(found.line().contains("Not yet confirmed to play"));
    }

    #[test]
    fn the_media_line_never_says_the_game_plays() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("roms/lair.zip"), "x");
        write(&root.join("lair.daphne/lair.txt"), "151 lair.m2v\n");
        let missing = check(&root.join("roms/lair.zip")).unwrap();
        assert!(missing.files_line().starts_with("May not start"));
        write(&root.join("lair.daphne/lair.m2v"), "v");
        let present = check(&root.join("roms/lair.zip")).unwrap();
        assert!(present.files_line().contains("Not yet confirmed to play"));
        assert!(!present.files_line().to_lowercase().contains("is playable"));
    }

    #[test]
    fn a_negative_frame_number_still_names_its_video() {
        let (_, names) = parse_framefile("-9 ace.m2v\n");
        assert!(names.contains("ace.m2v"));
    }

    #[test]
    fn a_named_video_that_is_not_there_is_reported_and_is_not_playable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("roms/astron.zip"), "x");
        write(&root.join("astron.daphne/astron.txt"), "10 abelt.m2v\n");
        let found = check(&root.join("roms/astron.zip")).unwrap();
        assert_eq!(found.videos, vec![("abelt.m2v".to_string(), false)]);
        assert!(!found.files_present());
        assert!(found.line().contains("video file(s) missing: abelt.m2v"));
    }

    #[test]
    fn a_game_with_no_laserdisc_files_has_nothing_to_say() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("roms/badlands.zip"), "x");
        assert_eq!(check(&dir.path().join("roms/badlands.zip")), None);
    }

    #[test]
    fn a_folder_without_a_framefile_says_the_framefile_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(&root.join("roms/tq.zip"), "x");
        write(&root.join("tq.daphne/tq.m2v"), "v");
        let found = check(&root.join("roms/tq.zip")).unwrap();
        assert_eq!(found.framefile, Framefile::Missing);
        assert!(!found.files_present());
        assert!(found.line().contains("framefile missing"));
    }
}
