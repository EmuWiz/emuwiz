//! Looking at files without waiting for storage that does not answer.
//!
//! A look at a local disk is made directly. Any other look (a network share, a
//! FUSE mount, storage the mount table does not name) is made on a separate
//! thread and given up after a while; the mount it was on is then not asked
//! again by the same gate. Nothing is opened for reading, written or changed.
use crate::repair::duplicate_storage::{StorageClass, StorageMap};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

/// One look that takes longer is given up.
const WAIT: Duration = Duration::from_secs(3);
/// All looks at one mount together.
const BUDGET: Duration = Duration::from_secs(60);
/// A look this slow is logged.
const SLOW: Duration = Duration::from_millis(500);

/// The first two folders of `path` (a mount or drive name, never a file).
fn top_folders(path: &Path) -> String {
    path.components()
        .take(3)
        .collect::<PathBuf>()
        .display()
        .to_string()
}

/// Mounts with a look that has not come back, across gates: no further thread
/// is left waiting on one.
static STUCK: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn stuck(change: impl FnOnce(&mut HashSet<PathBuf>) -> bool) -> bool {
    let mut held = STUCK.lock().unwrap_or_else(|held| held.into_inner());
    change(held.get_or_insert_with(HashSet::new))
}

type Look = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    worker: Option<Sender<Look>>,
    spent: HashMap<PathBuf, Duration>,
    /// By folder: its mount, or none for a local disk. The mount table is long.
    folders: HashMap<PathBuf, Option<PathBuf>>,
}

pub struct PathGate {
    points: HashSet<PathBuf>,
    storage: StorageMap,
    wait: Duration,
    budget: Duration,
    state: Mutex<State>,
}

impl PathGate {
    /// For one library load: the mount table as it is now.
    pub fn new() -> Self {
        Self::with(StorageMap::load(), WAIT, BUDGET)
    }

    /// With this much time for all looks at one mount.
    pub fn with_budget(budget: Duration) -> Self {
        Self::with(StorageMap::load(), WAIT, budget)
    }

    pub fn with(storage: StorageMap, wait: Duration, budget: Duration) -> Self {
        Self {
            points: storage.mount_points().map(Path::to_path_buf).collect(),
            storage,
            wait,
            budget,
            state: Mutex::default(),
        }
    }

    /// The answer of `look`, or `None` when the storage under `path` did not
    /// answer in time. `None` says nothing about the file.
    pub fn ask<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let mut state = self.state.lock().unwrap_or_else(|held| held.into_inner());
        let Some(mount) = self.remote_mount(&mut state, path) else {
            drop(state);
            // A local disk is asked directly; a slow one is named (by its
            // top folders only, never a file name).
            let started = Instant::now();
            let answer = look();
            if started.elapsed() >= SLOW {
                log::debug!(
                    "path gate: a look on local storage under {} took {} ms",
                    top_folders(path),
                    started.elapsed().as_millis()
                );
            }
            return Some(answer);
        };
        let spent = state.spent.get(&mount).copied().unwrap_or_default();
        if spent >= self.budget || stuck(|mounts| mounts.contains(&mount)) {
            return None;
        }
        let worker = match &state.worker {
            Some(worker) => worker.clone(),
            None => {
                let (worker, looks) = channel::<Look>();
                std::thread::Builder::new()
                    .name("path-look".into())
                    .spawn(move || looks.into_iter().for_each(|look| look()))
                    .ok()?;
                state.worker = Some(worker.clone());
                worker
            }
        };
        let (answer, answers) = channel();
        let started = Instant::now();
        worker
            .send(Box::new(move || drop(answer.send(look()))))
            .ok()?;
        let found = answers.recv_timeout(self.wait.min(self.budget - spent));
        *state.spent.entry(mount.clone()).or_default() += started.elapsed();
        if found.is_err() || started.elapsed() >= SLOW {
            log::debug!(
                "path gate: a look on {} took {} ms{}",
                mount.display(),
                started.elapsed().as_millis(),
                if found.is_err() {
                    " and did not answer; mount set aside"
                } else {
                    ""
                }
            );
        }
        if found.is_err() {
            state.spent.insert(mount.clone(), self.budget);
            // The thread may never come back: the next look gets another. This
            // one clears its mark when its look does return.
            state.worker = None;
            stuck(|mounts| mounts.insert(mount.clone()));
            let _ = worker.send(Box::new(move || {
                stuck(|mounts| mounts.remove(&mount));
            }));
        }
        found.ok()
    }
}

impl PathGate {
    /// The mount `path` is on, unless that is a local disk. A path that is
    /// itself a mount is asked for by itself, not through its folder.
    fn remote_mount(&self, state: &mut State, path: &Path) -> Option<PathBuf> {
        let find = || {
            (self.storage.class_of(path) != StorageClass::Local).then(|| {
                let mount = self.storage.mount_point_of(path);
                mount.unwrap_or(Path::new("/")).to_path_buf()
            })
        };
        let Some(folder) = path.parent() else {
            return find();
        };
        if self.points.contains(path) {
            return find();
        }
        if let Some(known) = state.folders.get(folder) {
            return known.clone();
        }
        let found = find();
        state.folders.insert(folder.to_path_buf(), found.clone());
        found
    }
}

impl Default for PathGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(mounted: &str, wait_ms: u64) -> PathGate {
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
        );
        PathGate::with(
            StorageMap::from_mountinfo(&table),
            Duration::from_millis(wait_ms),
            Duration::from_secs(5),
        )
    }

    #[test]
    fn storage_that_does_not_answer_is_given_up_once_and_others_go_on() {
        let gate = gate("/net-hang-test", 100);
        let here = std::thread::current().id();
        let local = gate.ask(Path::new("/disk/a"), || std::thread::current().id());
        assert_eq!(local, Some(here), "a local disk is looked at directly");
        let (release, held) = channel::<()>();
        let file = Path::new("/net-hang-test/a");
        assert_eq!(gate.ask(file, || 1), Some(1));
        let started = Instant::now();
        assert_eq!(gate.ask(file, move || held.recv().is_ok()), None);
        // Nothing more is asked of it, by this gate or another.
        for _ in 0..50 {
            assert_eq!(gate.ask(file, || 1), None);
        }
        let other = super::tests::gate("/net-hang-test", 100);
        assert_eq!(other.ask(file, || 1), None);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(gate.ask(Path::new("/disk/b"), || 2), Some(2));
        // Once the look returns, a later load asks again.
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while stuck(|mounts| mounts.contains(Path::new("/net-hang-test"))) {
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert_eq!(other.ask(file, || 3), Some(3));
    }

    #[test]
    fn slow_storage_uses_up_its_time() {
        let mut gate = gate("/net-slow-test", 1000);
        gate.budget = Duration::from_millis(60);
        let file = Path::new("/net-slow-test/a");
        let slow = || std::thread::sleep(Duration::from_millis(25));
        let answered = (0..20).filter(|_| gate.ask(file, slow).is_some()).count();
        assert!((1..=3).contains(&answered), "{answered}");
    }
}
