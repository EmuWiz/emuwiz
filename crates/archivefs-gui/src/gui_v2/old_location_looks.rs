//! Whether an old-location row's file is confirmed absent, remembered between
//! library reads for this process only (nothing is saved).
//!
//! Each read looks at every folder holding such rows once. A folder that
//! still has the same device, inode, modification and change times, and whose
//! last change was at least [`SETTLED`] before the answers were taken, cannot
//! have gained or lost an entry since: its files' answers are used again.
//! Any other folder (changed, mounted over, away, or not answering) has its
//! files looked at one by one, as before. Only definite answers are kept
//! (present, or not found); an error is never remembered and never counts as
//! absent. Replacing a file by another of the same name needs no new look:
//! the question is only whether a file of that name is there, and a rename
//! over it changes the folder anyway.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use archivefs_core::bounded_paths::PathGate;

/// Longer than the coarsest folder time stamp kept (FAT and exFAT: 2 s), so a
/// change after the answers were taken always shows as a new time.
const SETTLED: Duration = Duration::from_secs(3);

/// A folder as found: device, inode, modification and change times (ns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    modified_ns: i128,
    changed_ns: i128,
}

struct FolderAnswers {
    stamp: Stamp,
    /// When the stamp was taken, so whether it had settled.
    settled: bool,
    /// File name → confirmed absent.
    absent: HashMap<OsString, bool>,
}

static REMEMBERED: Mutex<Option<HashMap<PathBuf, FolderAnswers>>> = Mutex::new(None);

thread_local! {
    /// Files looked at one by one on this thread (tests count them).
    static FILE_LOOKS: Cell<usize> = const { Cell::new(0) };
}

/// One library read's looks.
pub(super) struct OldLocationLooks<'g> {
    gate: &'g PathGate,
    settle: Duration,
    /// This read's look at each folder (`None`: not answered, look at files).
    folders: RefCell<HashMap<PathBuf, Option<Stamp>>>,
}

impl<'g> OldLocationLooks<'g> {
    pub(super) fn new(gate: &'g PathGate) -> Self {
        Self::settling(gate, SETTLED)
    }

    fn settling(gate: &'g PathGate, settle: Duration) -> Self {
        Self {
            gate,
            settle,
            folders: RefCell::new(HashMap::new()),
        }
    }

    /// Whether `path` is confirmed absent; unknown is never absent.
    pub(super) fn is_absent(&self, path: &Path) -> bool {
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return self.look_at_file(path).unwrap_or(false);
        };
        let stamp = *self
            .folders
            .borrow_mut()
            .entry(folder.to_path_buf())
            .or_insert_with(|| self.look_at_folder(folder));
        let Some(stamp) = stamp else {
            return self.look_at_file(path).unwrap_or(false);
        };
        {
            let remembered = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(answers) = remembered.as_ref().and_then(|all| all.get(folder))
                && answers.settled
                && answers.stamp == stamp
                && let Some(absent) = answers.absent.get(name)
            {
                return *absent;
            }
        }
        let answer = self.look_at_file(path);
        let mut remembered = REMEMBERED.lock().unwrap_or_else(|e| e.into_inner());
        let all = remembered.get_or_insert_with(HashMap::new);
        let settled = self.settled(stamp);
        let answers = all
            .entry(folder.to_path_buf())
            .or_insert_with(|| FolderAnswers {
                stamp,
                settled,
                absent: HashMap::new(),
            });
        if answers.stamp != stamp {
            *answers = FolderAnswers {
                stamp,
                settled,
                absent: HashMap::new(),
            };
        }
        match answer {
            Some(absent) => {
                answers.absent.insert(name.to_os_string(), absent);
                absent
            }
            None => {
                answers.absent.remove(name);
                false
            }
        }
    }

    /// Present → `Some(false)`, not found → `Some(true)`, anything else
    /// (permission, I/O, no answer) → `None`.
    fn look_at_file(&self, path: &Path) -> Option<bool> {
        FILE_LOOKS.with(|n| n.set(n.get() + 1));
        let file = path.to_path_buf();
        match self
            .gate
            .ask(path, move || std::fs::symlink_metadata(file))?
        {
            Ok(_) => Some(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(true),
            Err(_) => None,
        }
    }

    fn look_at_folder(&self, folder: &Path) -> Option<Stamp> {
        let dir = folder.to_path_buf();
        let meta = self
            .gate
            .ask(folder, move || std::fs::metadata(dir))?
            .ok()?;
        meta.is_dir().then(|| Stamp {
            device: meta.dev(),
            inode: meta.ino(),
            modified_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
            changed_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        })
    }

    /// Both times at least `settle` before now (a time in the future, as a
    /// network drive's clock may give, never settles).
    fn settled(&self, stamp: Stamp) -> bool {
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return false;
        };
        let now = now.as_nanos() as i128;
        let settle = self.settle.as_nanos() as i128;
        stamp.modified_ns + settle <= now && stamp.changed_ns + settle <= now
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn looks() -> usize {
        FILE_LOOKS.with(Cell::get)
    }

    /// One library read over these paths: the absent ones, and the file looks.
    fn read(paths: &[PathBuf]) -> (Vec<bool>, usize) {
        let gate = PathGate::new();
        let reader = OldLocationLooks::settling(&gate, Duration::ZERO);
        let before = looks();
        let answers = paths.iter().map(|path| reader.is_absent(path)).collect();
        (answers, looks() - before)
    }

    #[test]
    fn a_second_read_looks_at_no_file_in_an_unchanged_folder_and_again_where_one_changed() {
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().join("games");
        let other = dir.path().join("other");
        fs::create_dir_all(&games).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(games.join("kept.zip"), b"a").unwrap();
        fs::write(other.join("there.zip"), b"b").unwrap();
        let paths = vec![
            games.join("kept.zip"),
            games.join("gone.zip"),
            other.join("there.zip"),
        ];
        let (first, looked) = read(&paths);
        assert_eq!(first, vec![false, true, false]);
        assert_eq!(looked, 3);
        // Nothing changed: r4 looked at every file again.
        let (second, looked) = read(&paths);
        assert_eq!(second, first);
        assert_eq!(looked, 0, "no file looked at again in unchanged folders");
        // A file removed: its folder is looked at again, file by file; the
        // other folder is not.
        std::thread::sleep(Duration::from_millis(20));
        fs::remove_file(games.join("kept.zip")).unwrap();
        let (third, looked) = read(&paths);
        assert_eq!(third, vec![true, true, false]);
        assert_eq!(looked, 2, "only the changed folder's files");
    }

    #[test]
    fn a_folder_that_is_away_or_not_settled_never_reuses_answers() {
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().join("games");
        fs::create_dir_all(&games).unwrap();
        let path = games.join("gone.zip");
        // Not settled (just changed, the real margin): looked at each time.
        let gate = PathGate::new();
        for _ in 0..2 {
            let reader = OldLocationLooks::new(&gate);
            let before = looks();
            assert!(reader.is_absent(&path));
            assert_eq!(looks() - before, 1);
        }
        // The folder itself away: each file is looked at, nothing reused.
        let away = dir.path().join("away").join("gone.zip");
        let (answers, looked) = read(std::slice::from_ref(&away));
        assert_eq!((answers, looked), (vec![true], 1));
        let (_, looked) = read(std::slice::from_ref(&away));
        assert_eq!(looked, 1);
    }
}
