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

/// Why the current user cannot change it. Only a folder or file that
/// belongs to another account is fixed by giving it to the current user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cause {
    /// Owned by another account.
    OtherOwner,
    /// On a drive mounted read-only.
    ReadOnlyDrive,
    /// Owned by the current user but its permissions forbid writing.
    LockedMode,
    /// A shortcut (symlink): changing it would change somewhere else.
    Shortcut,
}

/// One folder or file the current user may not change.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Problem {
    pub part: Part,
    pub path: PathBuf,
    pub is_dir: bool,
    pub cause: Cause,
    /// Account that owns it ("root"), or its number when it has no name.
    pub owner: String,
    /// The games folder (usually the system) it belongs to.
    pub system: String,
    /// Inside the folders the rename works in (never a distant ancestor).
    pub in_scope: bool,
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

    /// Plain-language account of what is wrong and what will happen.
    pub fn explanation(&self) -> String {
        if self.is_clear() {
            return String::new();
        }
        let systems = self.systems();
        let shown: Vec<&str> = systems.iter().take(6).map(String::as_str).collect();
        let more = systems.len().saturating_sub(shown.len());
        let where_ = format!(
            "{}{}",
            shown.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        );
        let mut text = String::new();
        let has = |cause: Cause| self.problems.iter().any(|p| p.cause == cause);
        if has(Cause::OtherOwner) {
            let owners: BTreeSet<String> = self
                .problems
                .iter()
                .filter(|p| p.cause == Cause::OtherOwner)
                .map(|p| format!("'{}'", p.owner))
                .collect();
            text.push_str(&format!(
                "Some folders and files belong to another user (the {} account), so EmuWiz cannot change them. ",
                owners.into_iter().collect::<Vec<_>>().join(" and ")
            ));
        }
        if has(Cause::ReadOnlyDrive) {
            text.push_str("Some folders are on a drive that is mounted read-only, so nothing there can be changed until it is mounted for writing. ");
        }
        if has(Cause::LockedMode) {
            text.push_str("Some folders are yours but set to read-only, so they need their permissions changed, not their owner. ");
        }
        if has(Cause::Shortcut) {
            text.push_str("Some folders are shortcuts (symbolic links); EmuWiz will not change what they point to. ");
        }
        let mut parts: Vec<&str> = self.problems.iter().map(|p| p.part.words()).collect();
        parts.sort();
        parts.dedup();
        text.push_str(&format!("Affected: {} in {where_}. ", parts.join(", ")));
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

    /// One command that gives the folders and files owned by another account
    /// to the current user. Exact paths only, never recursive. `None` unless
    /// every problem is of that kind, inside the rename's own folders, and
    /// every path can be written without guessing at its bytes.
    pub fn fix_command(&self) -> Option<String> {
        if self.is_clear() || self.user.is_empty() {
            return None;
        }
        if self
            .problems
            .iter()
            .any(|p| p.cause != Cause::OtherOwner || !p.in_scope)
        {
            return None;
        }
        let paths: BTreeSet<&Path> = self.problems.iter().map(|p| p.path.as_path()).collect();
        let quoted: Option<Vec<String>> = paths.iter().map(|p| shell_quote(p)).collect();
        Some(format!(
            "sudo chown {} -- {}",
            shell_quote(Path::new(&self.user))?,
            quoted?.join(" ")
        ))
    }
}

/// `None` for a path that is not valid UTF-8: no command is better than one
/// that names a different file.
fn shell_quote(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    Some(format!("'{}'", text.replace('\'', "'\\''")))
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
    /// Folders the rename works in; a problem outside them gets no command.
    scope: Vec<PathBuf>,
    euid: u32,
}

fn read_only_drive(path: &Path) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: zeroed statvfs is a valid out-parameter; `c_path` is valid and
    // statvfs(2) does not retain the pointer.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are valid for the call.
    let result = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    result == 0 && (stat.f_flag & libc::ST_RDONLY) != 0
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
        let meta = std::fs::symlink_metadata(path).ok();
        let uid = meta.as_ref().map_or(0, MetadataExt::uid);
        let cause = if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
            Cause::Shortcut
        } else if read_only_drive(path) {
            Cause::ReadOnlyDrive
        } else if uid == self.euid {
            Cause::LockedMode
        } else {
            Cause::OtherOwner
        };
        let in_scope = self.scope.iter().any(|root| path.starts_with(root));
        self.report.problems.push(Problem {
            part,
            path: path.to_path_buf(),
            is_dir,
            cause,
            owner: account_name(uid),
            system: system.to_string(),
            in_scope,
        });
    }
}

/// The games folder (usually the system) a media file or list belongs to:
/// the folder of a renamed game, or the folder above it, that holds `path`.
/// Falls back to the file's own folder name.
fn system_for(path: &Path, moves: &BTreeMap<PathBuf, PathBuf>) -> String {
    let folders: Vec<&Path> = moves.keys().filter_map(|old| old.parent()).collect();
    let above = folders.iter().filter_map(|folder| folder.parent());
    // The game's own folder first, then the folder above it.
    for home in folders.iter().copied().chain(above) {
        if path.starts_with(home) {
            return system_of(home);
        }
    }
    path.parent().map(system_of).unwrap_or_default()
}

fn system_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The folders a rename works in: each game's folder and the system folder
/// above it (where `covers/` and `gamelist.xml` live), never the drive root.
fn scope_of(moves: &BTreeMap<PathBuf, PathBuf>) -> Vec<PathBuf> {
    let mut scope = BTreeSet::new();
    for old in moves.keys() {
        for dir in old
            .parent()
            .into_iter()
            .chain(old.parent().and_then(Path::parent))
        {
            if dir.components().count() > 2 {
                scope.insert(dir.to_path_buf());
            }
        }
    }
    scope.into_iter().collect()
}

/// Checks everything a rename of `moves` (old path to new path) and its
/// follow-ups will write. `home` adds ES-DE's own artwork; `None` in tests.
/// Read only: nothing is created, changed or fixed.
pub fn check(moves: &BTreeMap<PathBuf, PathBuf>, home: Option<&Path>) -> PreflightReport {
    check_watching(
        moves,
        home,
        &mut |_, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
}

/// [`check`] that tells `progress(done, of)` while it looks for the artwork
/// and manuals beside the games (the long part on a big library) and stops
/// early once `cancel` is set; the report is then not to be used.
pub fn check_watching(
    moves: &BTreeMap<PathBuf, PathBuf>,
    home: Option<&Path>,
    progress: &mut dyn FnMut(usize, usize),
    cancel: &std::sync::atomic::AtomicBool,
) -> PreflightReport {
    let mut c = Checker {
        report: PreflightReport {
            user: current_user(),
            ..PreflightReport::default()
        },
        seen: BTreeSet::new(),
        scope: scope_of(moves),
        // SAFETY: geteuid has no preconditions and cannot fail.
        euid: unsafe { libc::geteuid() },
    };
    let began = std::time::Instant::now();
    let step = |what: &str, since: &mut std::time::Instant| {
        log::info!(
            "rename permission check: {what} in {:.1} s",
            since.elapsed().as_secs_f32()
        );
        *since = std::time::Instant::now();
    };
    let mut since = began;
    for (old, new) in moves {
        let system = old.parent().map(system_of).unwrap_or_default();
        for dir in [old.parent(), new.parent()].into_iter().flatten() {
            c.folder(Part::Games, dir, &system);
        }
    }
    step("the games' folders", &mut since);
    // Artwork and manuals beside the games.
    let media = super::playlist_follow::media_beside_watching(moves, progress, cancel);
    step("artwork and manuals found beside the games", &mut since);
    for (from, to) in media {
        let system = system_for(&from, moves);
        for dir in [from.parent(), to.parent()].into_iter().flatten() {
            c.folder(Part::Artwork, dir, &system);
        }
    }
    step("artwork folders", &mut since);
    for list in super::playlist_follow::lists_beside(moves) {
        let system = system_for(&list, moves);
        c.file(Part::GameList, &list, &system);
    }
    step("game lists", &mut since);
    // ES-DE's folders are asked through the storage gate first: on a drive
    // that does not answer they are not checked now (the follow leaves its
    // lists and artwork marked for later), instead of the check waiting on
    // that drive for ever.
    if let Some(home) = home
        && !super::playlist_follow::home_lists_not_answering(home)
    {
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
    step("ES-DE artwork", &mut since);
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

    /// ES-DE's ROM folder on a drive that does not answer: the check returns
    /// at once instead of waiting on it (it used to wait for ever, so Apply
    /// could not be confirmed).
    #[test]
    fn es_de_on_a_silent_drive_does_not_hold_the_check() {
        use crate::repair::duplicate_storage::StorageMap;
        let mounted = "/preflight-es-de-silent-test";
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(home.join("ES-DE/settings")).unwrap();
        std::fs::write(
            home.join("ES-DE/settings/es_settings.xml"),
            format!("<string name=\"ROMDirectory\" value=\"{mounted}/ROMs\" />\n"),
        )
        .unwrap();
        let gate = std::sync::Arc::new(crate::bounded_paths::PathGate::with(
            StorageMap::from_mountinfo(&format!(
                "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
            )),
            std::time::Duration::from_millis(150),
            std::time::Duration::from_secs(30),
        ));
        let (release, held) = std::sync::mpsc::channel::<()>();
        let roms = Path::new(mounted).join("ROMs");
        assert_eq!(gate.ask(&roms, move || held.recv().is_ok()), None);
        let games = dir.path().join("games");
        std::fs::create_dir_all(&games).unwrap();
        let started = std::time::Instant::now();
        let report =
            crate::bounded_paths::with_gate(&gate, || check(&game_in(&games), Some(&home)));
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(report.is_clear());
        release.send(()).unwrap();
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
            text.contains("permissions") && text.contains("pending"),
            "{text}"
        );
        // Owned by the current user, so a chown would be the wrong advice.
        assert_eq!(report.problems[0].cause, Cause::LockedMode);
        assert_eq!(report.fix_command(), None);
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
        assert_eq!(
            shell_quote(Path::new("/a/b'c")).as_deref(),
            Some("'/a/b'\\''c'")
        );
        let odd = Path::new(std::ffi::OsStr::from_bytes(b"/a/\xff"));
        assert_eq!(
            shell_quote(odd),
            None,
            "no command for a path it cannot spell"
        );
    }

    fn problem(path: &str, cause: Cause, in_scope: bool) -> Problem {
        Problem {
            part: Part::Artwork,
            path: PathBuf::from(path),
            is_dir: true,
            cause,
            owner: "root".into(),
            system: "acorn".into(),
            in_scope,
        }
    }

    fn report(problems: Vec<Problem>) -> PreflightReport {
        PreflightReport {
            problems,
            user: "me".into(),
        }
    }

    #[test]
    fn the_command_is_only_for_other_owners_inside_the_rename_folders() {
        let ok = report(vec![problem(
            "/games/acorn/covers",
            Cause::OtherOwner,
            true,
        )]);
        assert_eq!(
            ok.fix_command().as_deref(),
            Some("sudo chown 'me' -- '/games/acorn/covers'")
        );
        // A distant ancestor (a new destination folder under /mnt) gets none.
        assert_eq!(
            report(vec![problem("/mnt", Cause::OtherOwner, false)]).fix_command(),
            None
        );
        // Read-only drive, own locked folder and shortcut: chown would be wrong.
        for cause in [Cause::ReadOnlyDrive, Cause::LockedMode, Cause::Shortcut] {
            let r = report(vec![problem("/games/acorn/covers", cause, true)]);
            assert_eq!(r.fix_command(), None, "{cause:?}");
        }
        // One bad path withholds the whole command.
        let mixed = report(vec![
            problem("/games/acorn/covers", Cause::OtherOwner, true),
            problem("/games/acorn/manuals", Cause::ReadOnlyDrive, true),
        ]);
        assert_eq!(mixed.fix_command(), None);
    }

    #[test]
    fn the_words_match_the_cause() {
        let ro = report(vec![problem("/g/a/covers", Cause::ReadOnlyDrive, true)]).explanation();
        assert!(
            ro.contains("read-only") && !ro.contains("another user"),
            "{ro}"
        );
        let own = report(vec![problem("/g/a/covers", Cause::LockedMode, true)]).explanation();
        assert!(
            own.contains("permissions") && !own.contains("another user"),
            "{own}"
        );
        let other = report(vec![problem("/g/a/covers", Cause::OtherOwner, true)]).explanation();
        assert!(
            other.contains("another user") && other.contains("'root'"),
            "{other}"
        );
    }

    #[test]
    fn a_folder_that_is_not_yours_to_change_but_is_yours_is_called_locked_not_foreign() {
        if running_as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let moves = game_in(dir.path());
        let covers = dir.path().join("acorn").join("covers");
        std::fs::set_permissions(&covers, std::fs::Permissions::from_mode(0o555)).unwrap();
        let report = check(&moves, None);
        std::fs::set_permissions(&covers, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(report.problems[0].cause, Cause::LockedMode);
        assert_eq!(report.fix_command(), None);
    }

    #[test]
    fn a_new_destination_under_an_unwritable_far_ancestor_gets_no_command() {
        if running_as_root() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().join("lib").join("acorn");
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(games.join("Old.ssd"), b"x").unwrap();
        let moves = BTreeMap::from([(
            games.join("Old.ssd"),
            dir.path().join("elsewhere").join("New.ssd"),
        )]);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let report = check(&moves, None);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(report.problems.iter().any(|p| !p.in_scope));
        assert_eq!(report.fix_command(), None);
    }

    #[test]
    fn a_shortcut_is_flagged_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut c = Checker {
            report: PreflightReport::default(),
            seen: BTreeSet::new(),
            scope: vec![dir.path().to_path_buf()],
            euid: 0,
        };
        c.push(Part::Artwork, &link, true, "x");
        assert_eq!(c.report.problems[0].cause, Cause::Shortcut);
    }
}
