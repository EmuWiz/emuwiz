//! Notices games that arrive in the game folders while EmuWiz is open.
//!
//! Only notices: [`FolderWatch::take_ready`] gives the paths that have been
//! still for a while, and [`crate::list_arrivals_at`] lists what is there.
//! Nothing is moved, installed or changed, and no file is read.
//!
//! The folders watched are each game folder, its system folders (links to
//! them included) and what is directly below, within limits; a system folder
//! that holds very many folders is watched itself, so a new game in it is
//! still noticed. Network storage and archive mounts are not watched: they
//! do not report changes, and asking them could hang.

mod start_look;

pub use start_look::WatchMemory;

use crate::Arrived;
use crate::bounded_paths::PathGate;
use crate::scan_links::LinkResolver;
use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind, RenameMode};
use notify::{RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use start_look::StartLook;

/// A path has arrived when nothing happened to it for this long.
const QUIET: Duration = Duration::from_secs(20);
/// A file nobody was seen to close counts as closed after this long without
/// a change (its writer ended, or the close was not reported).
const NEVER_CLOSED: Duration = Duration::from_secs(600);
/// How many folders below one system folder are watched, and how deep.
const FOLDERS_PER_SYSTEM: usize = 200;
const DEPTH_BELOW_SYSTEM: usize = 2;
/// How many paths are remembered at once; past it their folder is.
const REMEMBERED: usize = 2_000;
const LOOK_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug)]
struct Seen {
    last: Instant,
    /// Written to and not closed since.
    open: bool,
    folder: bool,
}

/// What happened lately, by path.
#[derive(Debug, Default)]
struct Settling {
    seen: BTreeMap<PathBuf, Seen>,
    /// The folders that changed while EmuWiz was closed, to be checked once
    /// after startup so completed downloads that arrived then are found.
    startup: Option<StartLook>,
    /// That check while it is being listed, and what came of it.
    listing: Option<StartLook>,
    listed: Option<(StartLook, Arrived)>,
    /// Folders made since the last look, to be watched too.
    new_folders: Vec<PathBuf>,
    /// The system lost some events.
    missed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Written,
    /// Closed after writing, or moved here whole.
    Whole,
    NewFolder,
    Gone,
}

/// A name that may be, or belong to, a game. The scan decides; this only
/// keeps pictures, notes and unfinished downloads from causing a look.
fn matters(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    !name.starts_with('.')
        && !crate::is_temporary_or_incomplete_path(path)
        && (name.eq_ignore_ascii_case("param.sfo")
            || path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    crate::media_registry::is_watch_relevant_extension(
                        &extension.to_ascii_lowercase(),
                    )
                }))
}

impl Settling {
    fn note(&mut self, path: &Path, what: What, now: Instant) {
        // Whatever happens in a folder that just arrived keeps it waiting.
        for (_, seen) in self
            .seen
            .iter_mut()
            .filter(|(folder, seen)| seen.folder && path != *folder && path.starts_with(folder))
        {
            seen.last = now;
        }
        let folder = what == What::NewFolder;
        if folder {
            let hidden = path
                .file_name()
                .is_none_or(|name| name.to_string_lossy().starts_with('.'));
            if hidden {
                return;
            }
            self.new_folders.push(path.to_path_buf());
        } else if !matters(path) && !(what == What::Gone && path.extension().is_none()) {
            return;
        }
        // Very many at once (a whole collection copied): the folder stands
        // for its files.
        let path = match path.parent() {
            Some(parent) if self.seen.len() >= REMEMBERED && !self.seen.contains_key(path) => {
                parent
            }
            _ => path,
        };
        self.seen.insert(
            path.to_path_buf(),
            Seen {
                last: now,
                open: what == What::Written,
                folder,
            },
        );
    }

    fn event(&mut self, event: &notify::Event, now: Instant) {
        if event.need_rescan() {
            self.missed = true;
        }
        let what = match event.kind {
            EventKind::Create(_) => What::Written,
            EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any) => What::Written,
            EventKind::Modify(ModifyKind::Name(RenameMode::To)) => What::Whole,
            EventKind::Modify(ModifyKind::Name(RenameMode::From)) => What::Gone,
            EventKind::Access(AccessKind::Close(AccessMode::Write)) => What::Whole,
            EventKind::Remove(_) => What::Gone,
            _ => return,
        };
        for path in &event.paths {
            let made = matches!(event.kind, EventKind::Create(_)) || what == What::Whole;
            if made && std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
                self.note(path, What::NewFolder, now);
            } else {
                self.note(path, what, now);
            }
        }
    }

    fn settled(seen: &Seen, now: Instant) -> bool {
        let still = now.saturating_duration_since(seen.last);
        still >= if seen.open { NEVER_CLOSED } else { QUIET }
    }

    /// Whether something is ready to be looked at.
    fn is_ready(&self, now: Instant) -> bool {
        self.start_is_ready(now) || self.seen.values().any(|seen| Self::settled(seen, now))
    }

    fn start_is_ready(&self, now: Instant) -> bool {
        self.startup
            .as_ref()
            .is_some_and(|look| now >= look.not_before)
    }

    /// The paths that have been still long enough, and those still changing.
    fn take_ready(&mut self, now: Instant) -> (Vec<PathBuf>, Vec<PathBuf>) {
        // By itself, since it leaves folders out that others may be in.
        if self.start_is_ready(now) {
            self.listing = self.startup.take();
            let paths = self.listing.iter().flat_map(|look| look.paths.clone());
            return (paths.collect(), self.seen.keys().cloned().collect());
        }
        let mut ready = Vec::new();
        self.seen.retain(|path, seen| {
            let settled = Self::settled(seen, now);
            if settled {
                ready.push(path.clone());
            }
            !settled
        });
        (ready, self.seen.keys().cloned().collect())
    }
}

/// What is being watched, for the page that has the switch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchReport {
    /// The folders are all being watched; before that, still starting.
    pub started: bool,
    pub game_folders: usize,
    /// Folders on network storage or an archive mount: never watched.
    pub not_local: Vec<PathBuf>,
    /// Game folders or system folders that could not be watched, and why.
    pub failed: Vec<(PathBuf, String)>,
    /// The system reports no more folders than this; the rest go unwatched.
    pub limit_reached: bool,
    /// Some changes went by unseen.
    pub missed: bool,
}

/// Watches the enabled game folders until it is dropped.
pub struct FolderWatch {
    settling: Arc<Mutex<Settling>>,
    report: Arc<Mutex<WatchReport>>,
    stop: Arc<AtomicBool>,
}

fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FolderWatch {
    /// Starts on a thread of its own, where `sources` is asked for the game
    /// folders; `wake` is called when there may be
    /// something to take or to say.
    pub fn start(
        sources: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::start_remembering(sources, None, wake)
    }

    /// [`Self::start`]; the look for what arrived while EmuWiz was closed
    /// asks only the folders that changed since the look `memory` holds.
    pub fn start_remembering(
        sources: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
        memory: Option<WatchMemory>,
        wake: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let watch = Self {
            settling: Arc::default(),
            report: Arc::default(),
            stop: Arc::default(),
        };
        let (settling, report, stop) = (
            Arc::clone(&watch.settling),
            Arc::clone(&watch.report),
            Arc::clone(&watch.stop),
        );
        std::thread::Builder::new()
            .name("folder-watch".into())
            .spawn(move || {
                crate::dat::auto_identify::lower_this_thread_priority();
                run(
                    &sources(),
                    memory.as_ref(),
                    &settling,
                    &report,
                    &stop,
                    &wake,
                );
            })?;
        Ok(watch)
    }

    /// The paths that arrived and have been still for a while, and the ones
    /// still changing. Empty when there are none.
    pub fn take_ready(&self) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
        let now = Instant::now();
        let mut settling = locked(&self.settling);
        settling.is_ready(now).then(|| settling.take_ready(now))
    }

    /// While what arrived before the start is being listed: the folders in
    /// the same systems that did not change and need no look.
    pub fn unchanged_at_start(&self) -> Option<Vec<PathBuf>> {
        let settling = locked(&self.settling);
        settling.listing.as_ref().map(|look| look.skip.clone())
    }

    /// The paths taken were listed, and this came of it.
    pub fn listed(&self, arrived: &Arrived) {
        let mut settling = locked(&self.settling);
        if let Some(look) = settling.listing.take() {
            settling.listed = Some((look, arrived.clone()));
        }
    }

    /// `paths`, taken, could not be listed now: they are ready again later.
    pub fn not_listed(&self, paths: &[PathBuf]) {
        let start = {
            let mut settling = locked(&self.settling);
            let start = settling.listing.take();
            let had = start.is_some();
            settling.startup = start.map(StartLook::later);
            had
        };
        if !start {
            self.look_again(paths);
        }
    }

    /// Paths that were not ready after all: looked at again in a minute.
    pub fn look_again(&self, paths: &[PathBuf]) {
        let now = Instant::now() + 2 * QUIET;
        let mut settling = locked(&self.settling);
        for path in paths {
            settling.seen.entry(path.clone()).or_insert(Seen {
                last: now,
                open: false,
                folder: false,
            });
        }
    }

    pub fn report(&self) -> WatchReport {
        locked(&self.report).clone()
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Size and change time of a file that was not whole.
fn size_and_time(file: &Path) -> Option<(u64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(file).ok()?;
    let nanoseconds = metadata.mtime().saturating_mul(1_000_000_000);
    Some((
        metadata.len(),
        nanoseconds.saturating_add(metadata.mtime_nsec()),
    ))
}

struct Watching<'a> {
    watcher: notify::RecommendedWatcher,
    watched: BTreeSet<PathBuf>,
    report: &'a Mutex<WatchReport>,
}

impl Watching<'_> {
    /// Watches one folder itself. False when no more can be watched.
    fn add(&mut self, folder: &Path, say: bool) -> bool {
        if !self.watched.insert(folder.to_path_buf()) {
            return true;
        }
        let Err(error) = self.watcher.watch(folder, RecursiveMode::NonRecursive) else {
            return true;
        };
        self.watched.remove(folder);
        if matches!(error.kind, notify::ErrorKind::MaxFilesWatch) {
            locked(self.report).limit_reached = true;
            return false;
        }
        if say {
            locked(self.report)
                .failed
                .push((folder.to_path_buf(), error.to_string()));
        }
        true
    }

    /// Watches the folders below `folder`, nearest first.
    fn below(&mut self, folder: &Path, stop: &AtomicBool) -> bool {
        let mut left = FOLDERS_PER_SYSTEM;
        let mut next = VecDeque::from([(folder.to_path_buf(), 0)]);
        while let Some((folder, depth)) = next.pop_front() {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                // A link further down is not followed by a scan either.
                let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                if !is_folder || entry.file_name().to_string_lossy().starts_with('.') {
                    continue;
                }
                if left == 0 || stop.load(Ordering::Relaxed) {
                    return true;
                }
                left -= 1;
                if !self.add(&entry.path(), false) {
                    return false;
                }
                if depth + 1 < DEPTH_BELOW_SYSTEM {
                    next.push_back((entry.path(), depth + 1));
                }
            }
        }
        true
    }
}

fn run(
    sources: &[PathBuf],
    memory: Option<&WatchMemory>,
    settling: &Arc<Mutex<Settling>>,
    report: &Mutex<WatchReport>,
    stop: &AtomicBool,
    wake: &dyn Fn(),
) {
    let noting = Arc::clone(settling);
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event {
            locked(&noting).event(&event, Instant::now());
        }
    });
    let watcher = match watcher {
        Ok(watcher) => watcher,
        Err(error) => {
            let mut report = locked(report);
            report.failed = sources
                .iter()
                .map(|source| (source.clone(), error.to_string()))
                .collect();
            report.started = true;
            drop(report);
            wake();
            return;
        }
    };
    let mut watching = Watching {
        watcher,
        watched: BTreeSet::new(),
        report,
    };
    let resolver = LinkResolver::live(None);
    let mut systems = Vec::new();
    let mut startup: Vec<start_look::Source> = Vec::new();
    // Every game folder and system folder first, then what is below them.
    for source in sources {
        if resolver.is_remote(source) {
            locked(report).not_local.push(source.clone());
            continue;
        }
        let Ok(entries) = std::fs::read_dir(source) else {
            locked(report)
                .failed
                .push((source.clone(), "it cannot be read now".into()));
            continue;
        };
        locked(report).game_folders += 1;
        let first = systems.len();
        let mut files = Vec::new();
        if !watching.add(source, true) {
            break;
        }
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                if !crate::scan_links::is_system_folder_link(&path, source) {
                    continue;
                }
                // Where it leads is read from the link alone, so a mount
                // that does not answer is never asked.
                let leads_to = std::fs::read_link(&path).map(|to| source.join(to));
                if leads_to.is_ok_and(|to| resolver.is_remote(&to)) {
                    locked(report).not_local.push(path);
                    continue;
                }
                systems.push(path);
            } else if kind.is_file() {
                if matters(&path) {
                    files.push(path);
                }
            } else if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
                if resolver.is_remote(&path) {
                    locked(report).not_local.push(path);
                    continue;
                }
                systems.push(path);
            }
        }
        startup.push(start_look::Source {
            path: source.clone(),
            systems: systems[first..].to_vec(),
            files,
        });
    }
    let mut room = systems.iter().all(|system| watching.add(system, true));
    for system in &systems {
        room = room && !stop.load(Ordering::Relaxed) && watching.below(system, stop);
    }
    let look = start_look::find(startup, memory, &PathGate::new(), stop);
    if !stop.load(Ordering::Relaxed) {
        let mut settling = locked(settling);
        if look.paths.is_empty() {
            settling.listed = Some((look, Arrived::default()));
        } else {
            settling.startup = Some(look);
        }
    }
    locked(report).started = true;
    wake();
    let mut told = false;
    loop {
        let listed = locked(settling).listed.take();
        if let (Some((look, arrived)), Some(memory)) = (listed, memory) {
            look.remember(memory, &arrived);
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let (made, missed, ready) = {
            let mut settling = locked(settling);
            (
                std::mem::take(&mut settling.new_folders),
                std::mem::take(&mut settling.missed),
                settling.is_ready(Instant::now()),
            )
        };
        for folder in made {
            // A folder of the same name may have been deleted and made again.
            watching.watched.remove(&folder);
            let link = std::fs::symlink_metadata(&folder).is_ok_and(|entry| entry.is_symlink());
            if room && !link {
                room = watching.add(&folder, false) && watching.below(&folder, stop);
            }
        }
        if missed {
            locked(report).missed = true;
        }
        if missed || (ready && !told) {
            wake();
        }
        told = ready;
        std::thread::sleep(LOOK_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn a_download_is_ready_only_when_closed_and_still() {
        let start = Instant::now();
        let mut settling = Settling::default();
        let game = Path::new("/games/ps3/Made Up.pkg");
        settling.note(game, What::Written, start);
        settling.note(game, What::Written, after(start, 60));
        assert!(!settling.is_ready(after(start, 200)), "never closed");
        settling.note(game, What::Whole, after(start, 200));
        assert!(!settling.is_ready(after(start, 210)), "closed just now");
        assert_eq!(
            settling.take_ready(after(start, 221)),
            (vec![game.to_path_buf()], vec![])
        );
        assert!(!settling.is_ready(after(start, 9999)), "taken once");
    }

    #[test]
    fn unfinished_names_and_pictures_cause_no_look_but_the_final_name_does() {
        let start = Instant::now();
        let mut settling = Settling::default();
        for name in ["Made Up.iso.part", ".Made Up.iso.x1", "cover.png", "a.txt"] {
            settling.note(&Path::new("/games/psp").join(name), What::Whole, start);
        }
        assert!(settling.seen.is_empty(), "{settling:?}");
        settling.note(Path::new("/games/psp/Made Up.iso"), What::Whole, start);
        assert_eq!(settling.seen.len(), 1);
    }

    #[test]
    fn a_folder_that_is_still_being_filled_waits_for_its_last_file() {
        let start = Instant::now();
        let mut settling = Settling::default();
        let folder = Path::new("/games/ps3/app/PCSE00001");
        settling.note(folder, What::NewFolder, start);
        // Not a game file by its name, but it shows the copy is going on.
        settling.note(&folder.join("data.xyz"), What::Written, after(start, 19));
        assert!(!settling.is_ready(after(start, 25)));
        assert_eq!(
            settling.take_ready(after(start, 40)).0,
            vec![folder.to_path_buf()]
        );
        assert_eq!(settling.new_folders, vec![folder.to_path_buf()]);
    }

    /// The real thing: a file written in steps below a linked system folder.
    #[test]
    fn a_file_written_below_a_linked_system_folder_is_noticed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (games, drive) = (root.join("games"), root.join("drive"));
        std::fs::create_dir_all(drive.join("packages")).unwrap();
        std::fs::create_dir(&games).unwrap();
        std::os::unix::fs::symlink(&drive, games.join("ps3")).unwrap();
        let watch = FolderWatch::start(
            {
                let games = games.clone();
                move || vec![games]
            },
            || {},
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while !watch.report().started && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let report = watch.report();
        assert!(report.started && report.failed.is_empty(), "{report:?}");
        std::fs::write(drive.join("packages/Made Up.pkg"), b"made up").unwrap();
        // The library's path for it, not the drive's.
        let row = games.join("ps3/packages/Made Up.pkg");
        while Instant::now() < until {
            if locked(&watch.settling)
                .seen
                .get(&row)
                .is_some_and(|seen| !seen.open)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("not noticed: {:?}", locked(&watch.settling));
    }

    #[test]
    fn startup_queues_local_system_folders_and_top_level_games_once() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (games, drive) = (root.join("games"), root.join("drive"));
        std::fs::create_dir_all(games.join("snes")).unwrap();
        std::fs::create_dir_all(games.join(".hidden")).unwrap();
        std::fs::create_dir_all(&drive).unwrap();
        std::os::unix::fs::symlink(&drive, games.join("ps3")).unwrap();
        std::fs::write(games.join("TopLevel.zip"), b"zip").unwrap();
        std::fs::write(games.join("Partial.zip.part"), b"partial").unwrap();
        std::fs::write(games.join(".Hidden.zip"), b"hidden").unwrap();
        std::fs::write(games.join("readme.txt"), b"note").unwrap();

        let watch = FolderWatch::start(
            {
                let games = games.clone();
                move || vec![games]
            },
            || {},
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(30);
        while !watch.report().started && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(watch.report().started);

        let (ready, busy) = watch.take_ready().expect("startup targets ready once");
        assert!(busy.is_empty(), "{busy:?}");
        let ready_set: BTreeSet<_> = ready.into_iter().collect();
        assert_eq!(
            ready_set,
            BTreeSet::from([
                games.join("snes"),
                games.join("ps3"),
                games.join("TopLevel.zip"),
            ])
        );
        assert!(watch.take_ready().is_none(), "startup targets drained once");
    }
}
