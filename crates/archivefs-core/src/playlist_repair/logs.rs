//! The play-time logs (`playlists/logs/<core>/<game file name>.lrtl`) follow
//! a repaired game: a log is named after the file name of the entry's path,
//! so when a repair points the entry at a file of another name, the log is
//! renamed with it and the play time and last-played date stay with the game.
//!
//! Nothing is ever replaced: a log that already exists under the new name is
//! kept and reported. A name is moved only when it is certain whose log it is:
//! the stem is moved by exactly one list, and exactly one core folder holds it.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const EXTENSION: &str = "lrtl";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMove {
    pub from: PathBuf,
    pub to: PathBuf,
    /// The playlist whose repair it follows: it goes back with that list.
    #[serde(default)]
    pub list: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogPlan {
    pub moves: Vec<LogMove>,
    /// (log, why) of the logs left where they are.
    pub left: Vec<(PathBuf, String)>,
}

fn stem(path: &Path) -> Option<String> {
    let file = path.to_string_lossy();
    let file = file.split('#').next().unwrap_or_default();
    Path::new(file)
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
}

/// The logs folder of the RetroArch `list` belongs to, when there is one. Two
/// installs (native and Flatpak) each keep their own.
#[must_use]
pub fn beside(list: &Path) -> Option<PathBuf> {
    let dir = list.parent()?;
    let lists = if dir.file_name().is_some_and(|name| name == "builtin") {
        dir.parent()?
    } else {
        dir
    };
    // History and favourites can also lie one folder above the playlists.
    [lists.join("logs"), lists.join("playlists/logs")]
        .into_iter()
        .find(|logs| logs.is_dir())
}

/// The logs to rename for the moves of the lists written that keep theirs in
/// `logs_root`: each written list with its old-to-new game paths.
#[must_use]
pub fn plan(logs_root: &Path, per_list: &[(&Path, &BTreeMap<PathBuf, PathBuf>)]) -> LogPlan {
    let mut out = LogPlan::default();
    // old stem -> (new stem, how many lists move that stem, the first of them)
    let mut wanted: BTreeMap<String, (String, usize, &Path)> = BTreeMap::new();
    for (list, moves) in per_list {
        let mut in_this_list: BTreeMap<String, String> = BTreeMap::new();
        for (old, new) in *moves {
            if let (Some(old), Some(new)) = (stem(old), stem(new))
                && old != new
            {
                in_this_list.insert(old, new);
            }
        }
        for (old, new) in in_this_list {
            let entry = wanted.entry(old).or_insert((new.clone(), 0, *list));
            entry.1 += 1;
            if entry.0 != new {
                entry.1 += 1; // two different new names: not certain
            }
        }
    }
    let cores: Vec<PathBuf> = std::fs::read_dir(logs_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();
    let mut targets: BTreeMap<PathBuf, (PathBuf, &Path)> = BTreeMap::new();
    // Names two or more logs asked for: none of them gets it, and a later
    // log asking for one of them is left too, never planned as if alone.
    let mut clashed: BTreeSet<PathBuf> = BTreeSet::new();
    for (old, (new, lists, list)) in wanted {
        let holders: Vec<PathBuf> = cores
            .iter()
            .map(|core| core.join(format!("{old}.{EXTENSION}")))
            .filter(|log| std::fs::symlink_metadata(log).is_ok_and(|m| m.file_type().is_file()))
            .collect();
        let [from] = holders.as_slice() else {
            continue; // no log for it, or not certain which core's
        };
        if lists != 1 {
            out.left.push((
                from.clone(),
                "more than one list moves a game of this name, so whose play time it is is not certain".into(),
            ));
            continue;
        }
        let to = from.with_file_name(format!("{new}.{EXTENSION}"));
        if std::fs::symlink_metadata(&to).is_ok() {
            out.left.push((
                from.clone(),
                format!("a play-time log named {new} is already there; both are kept"),
            ));
            continue;
        }
        if clashed.contains(&to) {
            out.left.push((
                from.clone(),
                "two logs would take the same name; both are kept".into(),
            ));
            continue;
        }
        if let Some((other, _)) = targets.insert(to.clone(), (from.clone(), list)) {
            out.left.push((
                other,
                "two logs would take the same name; both are kept".into(),
            ));
            out.left.push((
                from.clone(),
                "two logs would take the same name; both are kept".into(),
            ));
            targets.remove(&to);
            clashed.insert(to);
            continue;
        }
    }
    out.moves = targets
        .into_iter()
        .map(|(to, (from, list))| LogMove {
            from,
            to,
            list: Some(list.to_path_buf()),
        })
        .collect();
    out
}

/// Renames `from` to `to` unless `to` exists (Linux `renameat2` with
/// `RENAME_NOREPLACE`): nothing is ever replaced.
pub fn rename_no_replace(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let cstr = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())
    };
    let (from_c, to_c) = (cstr(from)?, cstr(to)?);
    // SAFETY: both are valid NUL-terminated strings for the call's duration.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}
