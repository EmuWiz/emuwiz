//! Empty folders in the game library: what is really empty, why the others
//! that look empty stay, and a removal the person can undo.
//!
//! Looking changes nothing. A removal takes only the folders the person chose
//! from that look, checks each again at the last moment and uses `rmdir`,
//! which the system itself refuses for a folder that holds anything. Undo
//! makes the folders again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// Why a folder without games in it stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum KeptBecause {
    LibraryRoot,
    OtherDrive,
    /// Where this computer connects a drive that is not there now.
    MountPoint,
    Link,
    HiddenFiles,
    SavesOrEmulator,
    Unreadable,
    /// A library folder that is not there now.
    NotThere,
}

impl KeptBecause {
    pub fn words(self) -> &'static str {
        match self {
            Self::LibraryRoot => "it is one of your library folders, or leads to one",
            Self::OtherDrive => "a drive or an archive is connected there",
            Self::MountPoint => "a drive belongs here and is not connected now",
            Self::Link => "it is a link to another folder",
            Self::HiddenFiles => "it is hidden or holds hidden files",
            Self::SavesOrEmulator => "it belongs to saves or an emulator",
            Self::Unreadable => "EmuWiz may not look inside it",
            Self::NotThere => "it is not there now; its drive may be disconnected",
        }
    }
}

/// A folder with nothing in it but other such folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmptyFolder {
    pub path: PathBuf,
    /// Directly in a library folder: perhaps a system's folder waiting for
    /// its first game, so it is not chosen beforehand.
    pub top_level: bool,
    device: u64,
    inode: u64,
    mode: u32,
    /// Where its drive is connected: Undo never makes it anywhere else.
    drive: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The folder inside before the one around it.
    pub empty: Vec<EmptyFolder>,
    pub kept: Vec<(PathBuf, KeptBecause)>,
    pub looked_at: usize,
    pub stopped: bool,
}

/// Folder names that hold saves, states or an emulator's own files.
const NOT_GAMES: [&str; 16] = [
    "save",
    "saves",
    "savedata",
    "savefiles",
    "savestates",
    "states",
    "sram",
    "memcard",
    "memcards",
    "memorycards",
    "bios",
    "system",
    "firmware",
    "nand",
    "config",
    "profile",
];

/// By its own name, or by that of a folder around it in the library.
fn is_saves_or_emulator(path: &Path, roots: &BTreeSet<PathBuf>, protected: &[PathBuf]) -> bool {
    let named = |folder: &Path| {
        let name: String = folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        NOT_GAMES.contains(&name.as_str())
    };
    path.ancestors()
        .take_while(|around| !roots.contains(*around))
        .any(named)
        || protected
            .iter()
            // The folder itself, one inside it, or one around it.
            .any(|other| path.starts_with(other) || other.starts_with(path))
}

struct Look<'a> {
    roots: BTreeSet<PathBuf>,
    protected: &'a [PathBuf],
    mounts: BTreeSet<PathBuf>,
    /// Where drives belong, connected or not.
    planned: BTreeSet<PathBuf>,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(usize),
    found: Found,
    /// Only whether a folder can go matters: the look ends at the first thing
    /// in it that stays.
    only_whole: bool,
    /// Folders looked at before, and whether they can go.
    known: BTreeMap<PathBuf, bool>,
}

/// Looks through the library folders `roots`. `protected`: the folders where
/// saves and emulators are kept. Links are never followed and other drives or
/// mounted archives never entered.
pub fn find(
    roots: &[PathBuf],
    protected: &[PathBuf],
    cancel: &AtomicBool,
    progress: &dyn Fn(usize),
) -> Found {
    let mounts = mount_points();
    let planned = planned_mounts(&mounts);
    search(roots, protected, mounts, planned, cancel, progress)
}

/// As [`find`], for the folders `candidates` only: each that is empty, or
/// holds only empty folders, with those. One that holds anything else is left
/// at the first thing found, and an empty folder inside it is not named
/// unless it is a candidate too. Candidates outside `library_roots` are
/// passed over. `progress` counts candidates.
pub fn find_within(
    candidates: &[PathBuf],
    library_roots: &[PathBuf],
    protected: &[PathBuf],
    cancel: &AtomicBool,
    progress: &dyn Fn(usize),
) -> Found {
    let mounts = mount_points();
    let planned = planned_mounts(&mounts);
    search_within(
        candidates,
        library_roots,
        protected,
        mounts,
        planned,
        cancel,
        progress,
    )
}

fn search_within(
    candidates: &[PathBuf],
    roots: &[PathBuf],
    protected: &[PathBuf],
    mounts: BTreeSet<PathBuf>,
    planned: BTreeSet<PathBuf>,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize),
) -> Found {
    let protected = resolved(protected);
    let quiet = |_: usize| {};
    let mut look = Look::new(roots, &protected, mounts, planned, cancel, &quiet);
    look.only_whole = true;
    // As given and as it really is: a record may name its folder either way.
    let mut places: Vec<(PathBuf, PathBuf)> = Vec::new();
    for root in roots {
        if let Some(real) = look.usable_root(root) {
            places.push((root.clone(), real.clone()));
            places.push((real.clone(), real));
        }
    }
    // The library folder nearest to a candidate first.
    places.sort_by_key(|(given, _)| std::cmp::Reverse(given.components().count()));
    let chosen: BTreeSet<(PathBuf, PathBuf)> = candidates
        .iter()
        .filter_map(|candidate| {
            let (given, real) = places
                .iter()
                .find(|(given, _)| candidate.starts_with(given))?;
            let inside = candidate.strip_prefix(given).ok()?;
            inside
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)))
                .then(|| (real.join(inside).components().collect(), real.clone()))
        })
        .collect();
    // The folder inside before the one around it, so none is looked at twice.
    for (done, (candidate, root)) in chosen.iter().rev().enumerate() {
        if look.cancel.load(Ordering::Relaxed) {
            look.found.stopped = true;
            break;
        }
        match look.way_to(root, candidate) {
            Ok(depth) => {
                let before = look.found.empty.len();
                if !look.folder(candidate, depth) {
                    // Parts of something that stays are not named.
                    for part in look.found.empty.split_off(before) {
                        look.known.remove(&part.path);
                    }
                }
            }
            Err(Some(why)) => look.keep(candidate, why),
            Err(None) => {}
        }
        progress(done + 1);
    }
    look.found
}

/// Each path as given and with its links followed.
fn resolved(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .flat_map(|path| [Some(path.clone()), std::fs::canonicalize(path).ok()])
        .flatten()
        .collect()
}

fn search(
    roots: &[PathBuf],
    protected: &[PathBuf],
    mounts: BTreeSet<PathBuf>,
    planned: BTreeSet<PathBuf>,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize),
) -> Found {
    let protected = resolved(protected);
    let mut look = Look::new(roots, &protected, mounts, planned, cancel, progress);
    let mut seen = BTreeSet::new();
    for root in roots {
        let Some(root) = look.usable_root(root) else {
            continue;
        };
        // A library folder inside another one is reached from that one.
        if roots
            .iter()
            .filter_map(|other| std::fs::canonicalize(other).ok())
            .any(|other| other != root && root.starts_with(&other))
            || !seen.insert(root.clone())
        {
            continue;
        }
        look.folder(&root, 0);
    }
    look.found
}

/// Every place this computer is set up to connect a drive at (fstab, systemd,
/// autofs). With the drive away such a folder looks empty, and removing it
/// would break the next connection.
fn planned_mounts(mounts: &BTreeSet<PathBuf>) -> BTreeSet<PathBuf> {
    let text = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let files_in = |folder: &Path, endings: &[&str]| -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|ending| endings.iter().any(|wanted| ending == *wanted))
            })
            .collect()
    };
    let mut places = fstab_places(&text(Path::new("/etc/fstab")));

    // Not /usr/lib: the units there are the system's own (such as /tmp), and
    // most are not in use.
    let mut units: Vec<PathBuf> = [
        "/etc/systemd/system",
        "/etc/systemd/user",
        "/run/systemd/system",
        "/run/systemd/transient",
        "/run/systemd/generator",
        "/run/systemd/generator.early",
        "/run/systemd/generator.late",
        "/usr/local/lib/systemd/system",
    ]
    .map(PathBuf::from)
    .to_vec();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        units.push(home.join(".config/systemd/user"));
    }
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        units.extend(["user", "transient", "generator"].map(|n| runtime.join("systemd").join(n)));
    }
    for unit in units
        .iter()
        .flat_map(|folder| files_in(folder, &["mount", "automount"]))
    {
        places.extend(unit_places(&text(&unit), home.as_deref()));
    }

    let mut masters = vec![
        PathBuf::from("/etc/auto.master"),
        PathBuf::from("/etc/autofs/auto.master"),
    ];
    masters.extend(files_in(Path::new("/etc/auto.master.d"), &["autofs"]));
    for master in masters {
        places.extend(autofs_places(&text(&master), &text));
    }

    // Links on the way are followed only for a place where nothing is
    // connected: a network drive that does not answer is never asked.
    let resolved: Vec<PathBuf> = places
        .iter()
        .filter(|place| !mounts.contains(*place))
        .filter_map(|place| std::fs::canonicalize(place).ok())
        .collect();
    places.extend(resolved);
    places
}

fn fstab_places(text: &str) -> BTreeSet<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_whitespace().nth(1))
        .filter(|place| place.starts_with('/'))
        .map(|place| {
            PathBuf::from(std::ffi::OsString::from_vec(
                crate::catalogue_health::unescape_mount_field(place),
            ))
        })
        .collect()
}

/// The `Where=` of a systemd mount or automount unit.
fn unit_places(text: &str, home: Option<&Path>) -> BTreeSet<PathBuf> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("Where="))
        .map(|place| match home {
            Some(home) => place.trim().replace("%h", &home.to_string_lossy()),
            None => place.trim().to_string(),
        })
        .filter(|place| place.starts_with('/'))
        // Without a last slash, as every other path here.
        .map(|place| PathBuf::from(place).components().collect())
        .collect()
}

/// The places of an autofs master map; for a direct map (`/-`) those the map
/// itself names.
fn autofs_places(master: &str, read: &dyn Fn(&Path) -> String) -> BTreeSet<PathBuf> {
    let first = |line: &str| -> Option<PathBuf> {
        let word = line.split_whitespace().next()?;
        word.starts_with('/')
            .then(|| Path::new(word).components().collect())
    };
    let mut places = BTreeSet::new();
    for line in master.lines() {
        let Some(place) = first(line) else {
            continue;
        };
        if place != Path::new("/-") {
            places.insert(place);
        } else if let Some(map) = line.split_whitespace().nth(1) {
            let map = Path::new("/etc").join(map.strip_prefix("file:").unwrap_or(map));
            places.extend(read(&map).lines().filter_map(first));
        }
    }
    places
}

/// Places this computer is set up to connect a drive at (fstab, systemd,
/// autofs) where nothing is connected now: an empty folder there, or a
/// folder that seems gone below it, says nothing about the drive's games.
pub(crate) fn drive_places_not_connected() -> BTreeSet<PathBuf> {
    let mounts = mount_points();
    planned_mounts(&mounts)
        .into_iter()
        .filter(|place| !mounts.contains(place))
        .collect()
}

fn mount_points() -> BTreeSet<PathBuf> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split(' ').nth(4))
        .map(|point| {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_vec(
                crate::catalogue_health::unescape_mount_field(point),
            ))
        })
        .collect()
}

const DEEPEST: usize = 64;

impl<'a> Look<'a> {
    fn new(
        roots: &[PathBuf],
        protected: &'a [PathBuf],
        mounts: BTreeSet<PathBuf>,
        planned: BTreeSet<PathBuf>,
        cancel: &'a AtomicBool,
        progress: &'a dyn Fn(usize),
    ) -> Self {
        Self {
            roots: resolved(roots).into_iter().collect(),
            protected,
            mounts,
            planned,
            cancel,
            progress,
            found: Found::default(),
            only_whole: false,
            known: BTreeMap::new(),
        }
    }

    /// Where the library folder really is; `None`, and why, when it cannot be
    /// looked through now.
    fn usable_root(&mut self, root: &Path) -> Option<PathBuf> {
        let real = match std::fs::canonicalize(root) {
            Ok(real) => real,
            Err(error) => {
                self.keep(
                    root,
                    if error.kind() == std::io::ErrorKind::NotFound {
                        KeptBecause::NotThere
                    } else {
                        KeptBecause::Unreadable
                    },
                );
                return None;
            }
        };
        // The drive this library folder is on is away: what is there now is
        // only the place it is connected at.
        if self
            .planned
            .iter()
            .any(|place| real.starts_with(place) && !self.mounts.contains(place))
        {
            self.keep(&real, KeptBecause::MountPoint);
            return None;
        }
        Some(real)
    }

    /// Goes from the library folder down to `folder` with the checks of a
    /// whole look, and says how deep it is; else why it is not looked at
    /// (`None` for something that is no folder).
    fn way_to(&self, root: &Path, folder: &Path) -> Result<usize, Option<KeptBecause>> {
        use std::os::unix::fs::MetadataExt;
        let unread = |error: std::io::Error| {
            Some(if error.kind() == std::io::ErrorKind::NotFound {
                KeptBecause::NotThere
            } else {
                KeptBecause::Unreadable
            })
        };
        let mut around = std::fs::symlink_metadata(root).map_err(unread)?;
        let mut at = root.to_path_buf();
        let mut depth = 0;
        for part in folder.strip_prefix(root).map_err(|_| None)?.components() {
            at.push(part);
            depth += 1;
            let here = std::fs::symlink_metadata(&at).map_err(unread)?;
            if here.is_symlink() {
                return Err(Some(KeptBecause::Link));
            }
            if !here.is_dir() {
                return Err(None);
            }
            if part.as_os_str().to_string_lossy().starts_with('.') {
                return Err(Some(KeptBecause::HiddenFiles));
            }
            if self.mounts.contains(&at) || here.dev() != around.dev() {
                return Err(Some(KeptBecause::OtherDrive));
            }
            if self.planned.contains(&at) {
                return Err(Some(KeptBecause::MountPoint));
            }
            around = here;
        }
        Ok(depth)
    }

    /// Whether the folder can go; notes it, or why it stays.
    fn folder(&mut self, folder: &Path, depth: usize) -> bool {
        if let Some(known) = self.known.get(folder) {
            return *known;
        }
        let goes = self.look_into(folder, depth);
        if self.only_whole && !self.found.stopped {
            self.known.insert(folder.to_path_buf(), goes);
        }
        goes
    }

    fn look_into(&mut self, folder: &Path, depth: usize) -> bool {
        use std::os::unix::fs::MetadataExt;
        if self.cancel.load(Ordering::Relaxed) {
            self.found.stopped = true;
            return false;
        }
        self.found.looked_at += 1;
        (self.progress)(self.found.looked_at);
        let Ok(before) = std::fs::symlink_metadata(folder) else {
            return false;
        };
        let entries: Result<Vec<_>, _> = match std::fs::read_dir(folder) {
            Ok(entries) => entries.collect(),
            Err(error) => Err(error),
        };
        let Ok(entries) = entries else {
            self.keep(folder, KeptBecause::Unreadable);
            return false;
        };
        let (mut files, mut hidden, mut all_go) = (false, false, true);
        // A file in it answers before any folder is entered.
        if self.only_whole
            && entries.iter().any(|entry| {
                !entry.file_name().to_string_lossy().starts_with('.')
                    && entry.file_type().is_ok_and(|kind| kind.is_file())
            })
        {
            return false;
        }
        for entry in entries {
            if self.only_whole && !all_go {
                return false;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                all_go = false;
                continue;
            };
            if kind.is_symlink() {
                all_go = false;
                if path.is_dir() {
                    self.keep(&path, KeptBecause::Link);
                }
                files = true;
            } else if kind.is_dir() {
                if entry.file_name().to_string_lossy().starts_with('.') {
                    self.keep(&path, KeptBecause::HiddenFiles);
                    all_go = false;
                    continue;
                }
                let other_drive = self.mounts.contains(&path)
                    || std::fs::symlink_metadata(&path)
                        .is_ok_and(|inside| inside.dev() != before.dev());
                if other_drive {
                    self.keep(&path, KeptBecause::OtherDrive);
                    all_go = false;
                } else if self.planned.contains(&path) {
                    // Not entered either: anything in it is hidden while the
                    // drive is connected.
                    self.keep(&path, KeptBecause::MountPoint);
                    all_go = false;
                } else if depth >= DEEPEST || !self.folder(&path, depth + 1) {
                    all_go = false;
                }
            } else if entry.file_name().to_string_lossy().starts_with('.') {
                hidden = true;
            } else {
                files = true;
            }
        }
        if self.found.stopped || files || !all_go {
            return false;
        }
        let why = if hidden {
            Some(KeptBecause::HiddenFiles)
        } else if self.roots.iter().any(|root| root.starts_with(folder)) {
            Some(KeptBecause::LibraryRoot)
        } else if self.planned.iter().any(|place| place.starts_with(folder)) {
            Some(KeptBecause::MountPoint)
        } else if is_saves_or_emulator(folder, &self.roots, self.protected) {
            Some(KeptBecause::SavesOrEmulator)
        } else {
            None
        };
        if let Some(why) = why {
            self.keep(folder, why);
            return false;
        }
        self.found.empty.push(EmptyFolder {
            path: folder.to_path_buf(),
            top_level: folder
                .parent()
                .is_some_and(|parent| self.roots.contains(parent)),
            device: before.dev(),
            inode: before.ino(),
            mode: before.mode() & 0o7777,
            drive: folder
                .ancestors()
                .find(|around| self.mounts.contains(*around))
                .unwrap_or(Path::new("/"))
                .to_path_buf(),
        });
        true
    }

    fn keep(&mut self, folder: &Path, why: KeptBecause) {
        self.found.kept.push((folder.to_path_buf(), why));
    }
}

/// One removal, as recorded for its Undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    pub id: String,
    pub at_unix: i64,
    /// The folder inside before the one around it.
    pub folders: Vec<EmptyFolder>,
    pub undone: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub done: Vec<PathBuf>,
    /// Left as they were, each with why.
    pub left: Vec<(PathBuf, String)>,
}

fn records(journal_dir: &Path) -> PathBuf {
    let mut name = journal_dir.file_name().unwrap_or_default().to_os_string();
    name.push("-empty-folders");
    journal_dir.with_file_name(name)
}

fn save(journal_dir: &Path, removal: &Removal) -> Result<(), String> {
    let folder = records(journal_dir);
    let text = serde_json::to_string_pretty(removal).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&folder.join(format!("{}.json", removal.id)), &text)
        .map_err(|error| error.to_string())
}

/// Every removal on record, the newest first.
pub fn removals(journal_dir: &Path) -> Vec<Removal> {
    let mut found: Vec<Removal> = std::fs::read_dir(records(journal_dir))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "json"))
        .filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok())
        .collect();
    found.sort_by(|a, b| (b.at_unix, &b.id).cmp(&(a.at_unix, &a.id)));
    found
}

/// Another change to the library that is going on now would find a folder it
/// just made (or is about to use) gone.
fn nothing_else_runs(journal_dir: &Path) -> Result<(), String> {
    crate::dat::rename_apply::writer_gate::check()?;
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    if journals.iter().any(|journal| {
        crate::dat::rename_apply::journal::is_transaction_live(journal_dir, &journal.transaction_id)
    }) {
        return Err("EmuWiz is renaming or moving games now. Nothing was changed. Try again when that is done.".into());
    }
    Ok(())
}

/// A name for one removal. A caller with a record of its own writes it there
/// before [`remove`], so that a removal cut short can still be undone.
pub fn new_removal_id() -> String {
    crate::dat::rename_apply::journal::new_transaction_id(now())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Removes the folders of `chosen`, each checked again just before. The
/// record for Undo, named `id`, is written first.
pub fn remove(
    journal_dir: &Path,
    id: &str,
    chosen: &[EmptyFolder],
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    nothing_else_runs(journal_dir)?;
    let mut folders = chosen.to_vec();
    // The deepest first, whatever order they were chosen in.
    folders.sort_by_key(|folder| std::cmp::Reverse(folder.path.components().count()));
    let mut removal = Removal {
        id: id.to_string(),
        at_unix: i64::try_from(now()).unwrap_or(i64::MAX),
        folders,
        undone: false,
    };
    save(journal_dir, &removal).map_err(|why| {
        format!("EmuWiz could not write down what it would remove ({why}), so nothing was changed.")
    })?;
    let mut mounts = mount_points();
    mounts.extend(planned_mounts(&mounts));
    let mut outcome = Outcome::default();
    for folder in &removal.folders {
        if cancel.load(Ordering::Relaxed) {
            outcome.left.push((folder.path.clone(), "stopped".into()));
            continue;
        }
        match remove_one(folder, &mounts) {
            Ok(()) => outcome.done.push(folder.path.clone()),
            Err(why) => outcome.left.push((folder.path.clone(), why)),
        }
    }
    removal
        .folders
        .retain(|folder| outcome.done.contains(&folder.path));
    removal.undone = removal.folders.is_empty();
    // Not written: the record still names every folder, and Undo leaves those
    // that are there alone.
    let _ = save(journal_dir, &removal);
    Ok(outcome)
}

fn remove_one(folder: &EmptyFolder, mounts: &BTreeSet<PathBuf>) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let now =
        std::fs::symlink_metadata(&folder.path).map_err(|_| "it is no longer there".to_string())?;
    if !now.is_dir()
        || (now.dev(), now.ino()) != (folder.device, folder.inode)
        || mounts.contains(&folder.path)
    {
        return Err("it is no longer the folder that was checked".into());
    }
    std::fs::remove_dir(&folder.path).map_err(|error| match error.kind() {
        std::io::ErrorKind::DirectoryNotEmpty => "something is in it now".into(),
        _ => error.to_string(),
    })
}

/// Makes the folders of removal `id` again. One that is there already is left
/// as it is; nothing is ever replaced. While a drive they were on is not
/// connected none is made: it would land on another drive.
pub fn undo(journal_dir: &Path, id: &str) -> Result<Outcome, String> {
    use std::os::unix::fs::PermissionsExt;
    let mut removal = removals(journal_dir)
        .into_iter()
        .find(|removal| removal.id == id && !removal.undone)
        .ok_or("That removal is no longer on record, or was already undone.")?;
    nothing_else_runs(journal_dir)?;
    let mounts = mount_points();
    if let Some(away) = removal
        .folders
        .iter()
        .map(|folder| &folder.drive)
        .find(|drive| *drive != Path::new("/") && !mounts.contains(*drive))
    {
        return Err(format!(
            "The drive of these folders is not connected ({}). Nothing was changed. Connect it and press Undo again.",
            away.display()
        ));
    }
    let mut outcome = Outcome::default();
    let mut modes = BTreeMap::new();
    // The folder around first.
    for folder in removal.folders.iter().rev() {
        match std::fs::create_dir(&folder.path) {
            Ok(()) => {
                modes.insert(&folder.path, folder.mode);
                outcome.done.push(folder.path.clone());
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists && folder.path.is_dir() =>
            {
                outcome.done.push(folder.path.clone());
            }
            Err(error) => outcome.left.push((folder.path.clone(), error.to_string())),
        }
    }
    // Rights last: a folder that may not be written to still gets its own.
    for (path, mode) in modes.into_iter().rev() {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    if outcome.left.is_empty() {
        removal.undone = true;
        save(journal_dir, &removal)?;
    }
    Ok(outcome)
}

#[cfg(test)]
#[path = "empty_folders_tests.rs"]
mod tests;
