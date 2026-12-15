//! Before a rename starts: can this user write everything the rename and its
//! follow-ups will touch? Read only. Nothing is changed, created or fixed.
//!
//! A game drive that another program (a Docker app running as root, say)
//! filled with artwork leaves `covers/`, `screenshots/`, `manuals/` or
//! `gamelist.xml` owned by another account. The games themselves still
//! rename, but the artwork and game list cannot follow. This module finds
//! that up front so the person is told in plain words, with the exact fix.
//!
//! EmuWiz cannot repair another account's ownership without elevated rights,
//! so the fix is a precise command for the person to run, never a recursive
//! change.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What the unwritable thing is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    /// The folder the game files themselves are renamed in.
    Games,
    /// Covers, screenshots, manuals and other artwork beside the games.
    Artwork,
    /// `gamelist.xml` or `metadata.pegasus.txt` beside the games.
    GameList,
    /// ES-DE's own downloaded artwork.
    EsDeArtwork,
}

impl Part {
    fn words(self) -> &'static str {
        match self {
            Self::Games => "the game files",
            Self::Artwork => "covers, screenshots and manuals",
            Self::GameList => "the game list",
            Self::EsDeArtwork => "ES-DE artwork",
        }
    }
}

/// One folder or file the current user may not change.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Problem {
    pub part: Part,
    pub path: PathBuf,
    pub is_dir: bool,
    /// Account that owns it ("root"), or its number when it has no name.
    pub owner: String,
    /// The games folder (usually the system) it belongs to.
    pub system: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreflightReport {
    pub problems: Vec<Problem>,
    /// The account EmuWiz runs as, for the fix command.
    pub user: String,
}

impl PreflightReport {
    pub fn is_clear(&self) -> bool {
        self.problems.is_empty()
    }

    /// The game files themselves cannot be renamed somewhere.
    pub fn blocks_games(&self) -> bool {
        self.problems.iter().any(|p| p.part == Part::Games)
    }

    /// Systems (games folders) with a problem, sorted.
    pub fn systems(&self) -> Vec<String> {
        self.problems
            .iter()
            .map(|p| p.system.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn owners(&self) -> Vec<String> {
        self.problems
            .iter()
            .map(|p| p.owner.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Plain-language account of what is wrong and what will happen.
    pub fn explanation(&self) -> String {
        if self.is_clear() {
            return String::new();
        }
        let owners = self
            .owners()
            .iter()
            .map(|o| format!("'{o}'"))
            .collect::<Vec<_>>()
            .join(" and ");
        let mut parts: Vec<&str> = self.problems.iter().map(|p| p.part.words()).collect();
        parts.sort();
        parts.dedup();
        let systems = self.systems();
        let shown: Vec<&str> = systems.iter().take(6).map(String::as_str).collect();
        let more = systems.len().saturating_sub(shown.len());
        let mut text = format!(
            "Some folders and files belong to another user (the {owners} account), so EmuWiz cannot change {} in: {}{}. ",
            parts.join(", "),
            shown.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        );
        if self.blocks_games() {
            text.push_str(
                "Games in those folders cannot be renamed until this is fixed. Nothing has been changed.",
            );
        } else {
            text.push_str(
                "The games can still be renamed. Their artwork and game lists will stay as they are and be kept as pending, to finish once this is fixed. Nothing has been changed.",
            );
        }
        text
    }

    /// One command that gives the listed folders and files to the current
    /// user. Exact paths only, never recursive.
    pub fn fix_command(&self) -> Option<String> {
        if self.is_clear() || self.user.is_empty() {
            return None;
        }
        let paths: BTreeSet<&Path> = self.problems.iter().map(|p| p.path.as_path()).collect();
        let quoted: Vec<String> = paths.iter().map(|p| shell_quote(p)).collect();
        Some(format!(
            "sudo chown {} -- {}",
            shell_quote(Path::new(&self.user)),
            quoted.join(" ")
        ))
    }
}

fn shell_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn may(path: &Path, mode: libc::c_int) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a valid NUL-terminated string for the duration of
    // the call, and access(2) does not retain the pointer.
    unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
}

fn account_name(uid: u32) -> String {
    let mut buffer = vec![0_u8; 4096];
    // SAFETY: zeroed passwd is a valid out-parameter; buffer outlives the call.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: all pointers are valid for the call; getpwuid_r is thread safe.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    if status == 0 && !found.is_null() {
        // SAFETY: on success pw_name points at a NUL-terminated string in `buffer`.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.pw_name) };
        return name.to_string_lossy().into_owned();
    }
    uid.to_string()
}

/// The current user's account name.
pub fn current_user() -> String {
    // SAFETY: geteuid has no preconditions and cannot fail.
    account_name(unsafe { libc::geteuid() })
}

/// The nearest folder at or above `path` that exists.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|p| std::fs::symlink_metadata(p).is_ok())
}

struct Checker {
    report: PreflightReport,
    seen: BTreeSet<PathBuf>,
}

impl Checker {
    /// A folder that must allow creating, renaming and removing entries.
    fn folder(&mut self, part: Part, dir: &Path, system: &str) {
        let Some(dir) = existing(dir) else { return };
        if !self.seen.insert(dir.to_path_buf()) {
            return;
        }
        if may(dir, libc::W_OK | libc::X_OK) {
            return;
        }
        self.push(part, dir, true, system);
    }

    /// A file that is edited in place (with a backup beside it).
    fn file(&mut self, part: Part, file: &Path, system: &str) {
        if let Some(dir) = file.parent() {
            self.folder(part, dir, system);
        }
        if self.seen.insert(file.to_path_buf()) && !may(file, libc::W_OK) {
            self.push(part, file, false, system);
        }
    }

    fn push(&mut self, part: Part, path: &Path, is_dir: bool, system: &str) {
        let owner = std::fs::symlink_metadata(path)
            .map(|m| account_name(m.uid()))
            .unwrap_or_default();
        self.report.problems.push(Problem {
            part,
            path: path.to_path_buf(),
            is_dir,
            owner,
            system: system.to_string(),
        });
    }
}

fn system_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Checks everything a rename of `moves` (old path to new path) and its
/// follow-ups will write. `home` adds ES-DE's own artwork; `None` in tests.
/// Read only: nothing is created, changed or fixed.
pub fn check(moves: &BTreeMap<PathBuf, PathBuf>, home: Option<&Path>) -> PreflightReport {
    let mut c = Checker {
        report: PreflightReport {
            user: current_user(),
            ..PreflightReport::default()
        },
        seen: BTreeSet::new(),
    };
    for (old, new) in moves {
        let system = old.parent().map(system_of).unwrap_or_default();
        for dir in [old.parent(), new.parent()].into_iter().flatten() {
            c.folder(Part::Games, dir, &system);
        }
    }
    // Artwork and manuals beside the games.
    for (from, to) in super::playlist_follow::media_beside(moves) {
        let system = from.parent().map(system_of).unwrap_or_default();
        for dir in [from.parent(), to.parent()].into_iter().flatten() {
            c.folder(Part::Artwork, dir, &system);
        }
    }
    for list in super::playlist_follow::lists_beside(moves) {
        let system = list.parent().map(system_of).unwrap_or_default();
        c.file(Part::GameList, &list, &system);
    }
    if let Some(home) = home {
        use crate::es_de_gamelist_relink as es_de;
        let root = es_de::es_de_root(home);
        let plan = crate::es_de_media_follow::plan(
            &crate::es_de_media_follow::media_root(home),
            &root.join("gamelists"),
            &es_de::rom_roots(home),
            moves,
        );
        for (from, to) in plan.renames {
            let system = from
                .parent()
                .and_then(Path::parent)
                .map(system_of)
                .unwrap_or_default();
            for dir in [from.parent(), to.parent()].into_iter().flatten() {
                c.folder(Part::EsDeArtwork, dir, &system);
            }
        }
    }
    c.report.problems.sort();
    c.report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn running_as_root() -> bool {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    fn game_in(root: &Path) -> BTreeMap<PathBuf, PathBuf> {
        let dir = root.join("acorn");
        std::fs::create_dir_all(dir.join("covers")).unwrap();
        std::fs::write(dir.join("Old.ssd"), b"x").unwrap();
        std::fs::write(dir.join("covers").join("Old.png"), b"x").unwrap();
        std::fs::write(dir.join("gamelist.xml"), b"<gameList/>").unwrap();
        BTreeMap::from([(dir.join("Old.ssd"), dir.join("New.ssd"))])
    }

    fn tree(root: &Path) -> Vec<(PathBuf, u32)> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(p) = stack.pop() {
            let m = std::fs::symlink_metadata(&p).unwrap();
            out.push((p.clone(), m.permissions().mode()));
            if m.is_dir() {
                stack.extend(std::fs::read_dir(&p).unwrap().flatten().map(|e| e.path()));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn everything_writable_is_clear() {
        let dir = tempfile::tempdir().unwrap();
        let moves = game_in(dir.path());
        assert!(check(&moves, None).is_clear());
    }

    #[test]
    fn an_unwritable_covers_folder_is_found_explained_and_nothing_is_written() {
        if running_as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let moves = game_in(dir.path());
        let covers = dir.path().join("acorn").join("covers");
        // Stands in for a folder another account (root) created.
        std::fs::set_permissions(&covers, std::fs::Permissions::from_mode(0o555)).unwrap();
        let before = tree(dir.path());
        let report = check(&moves, None);
        let after = tree(dir.path());
        std::fs::set_permissions(&covers, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(before, after, "the check changes nothing");
        assert!(!report.blocks_games(), "the games themselves can rename");
        assert_eq!(report.problems.len(), 1);
        assert_eq!(report.problems[0].part, Part::Artwork);
        assert_eq!(report.problems[0].path, covers);
        assert_eq!(report.systems(), vec!["acorn".to_string()]);
        let text = report.explanation();
        assert!(
            text.contains("another user") && text.contains("pending"),
            "{text}"
        );
        let command = report.fix_command().unwrap();
        assert!(command.starts_with("sudo chown "), "{command}");
        assert!(command.contains(&covers.display().to_string()));
        assert!(!command.contains(" -R"), "never recursive: {command}");
    }

    #[test]
    fn an_unwritable_games_folder_blocks_the_games() {
        if running_as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let moves = game_in(dir.path());
        let games = dir.path().join("acorn");
        std::fs::set_permissions(&games, std::fs::Permissions::from_mode(0o555)).unwrap();
        let report = check(&moves, None);
        std::fs::set_permissions(&games, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(report.blocks_games());
        assert!(report.explanation().contains("cannot be renamed"));
    }

    #[test]
    fn an_unwritable_game_list_is_found() {
        if running_as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let moves = game_in(dir.path());
        let list = dir.path().join("acorn").join("gamelist.xml");
        std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o444)).unwrap();
        let report = check(&moves, None);
        assert_eq!(report.problems.len(), 1);
        assert_eq!(report.problems[0].part, Part::GameList);
        assert!(!report.problems[0].is_dir);
    }

    #[test]
    fn quotes_in_paths_cannot_break_out_of_the_command() {
        assert_eq!(shell_quote(Path::new("/a/b'c")), "'/a/b'\\''c'");
    }
}
