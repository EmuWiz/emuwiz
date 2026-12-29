//! At most one heavy background read per physical drive at a time.
//!
//! Decoding a disc image or hashing a large file keeps a drive busy for
//! minutes. Several such reads at once on one drive (a shared USB drive that
//! Plex and others also read, say) only make each of them, and everything else
//! on that drive, slower. A heavy reader takes a [`DriveGuard`] first and
//! waits its turn, checking its cancel flag while it waits, so stopping the
//! work never has to wait for another reader's whole file.
//!
//! A thread that already holds a guard may take another without waiting, so
//! nested reads on one thread can never deadlock.

use std::cell::Cell;
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The drives being read now: by device, the file read and since when.
static BUSY: Mutex<Option<HashMap<u64, (PathBuf, Instant)>>> = Mutex::new(None);

/// A read held longer than this no longer counts as "busy": a drive that
/// never answers must go back to being called not answering.
const BUSY_AT_MOST: Duration = Duration::from_secs(300);

/// Whether a heavy read of ours is going on right now under `folder`. A
/// comparison of names only: nothing is asked of the drive.
pub fn reading_under(folder: &Path) -> bool {
    let busy = crate::lock_note::lock(&BUSY, "the drives being read");
    busy.as_ref().is_some_and(|reads| {
        reads
            .values()
            .any(|(path, since)| path.starts_with(folder) && since.elapsed() < BUSY_AT_MOST)
    })
}
static FREED: Condvar = Condvar::new();

thread_local! {
    static HELD_BY_THIS_THREAD: Cell<u32> = const { Cell::new(0) };
}

/// Held while one heavy read of a drive runs; dropping it lets the next in.
pub struct DriveGuard {
    device: Option<u64>,
}

impl Drop for DriveGuard {
    fn drop(&mut self) {
        HELD_BY_THIS_THREAD.with(|held| held.set(held.get().saturating_sub(1)));
        if let Some(device) = self.device {
            let mut busy = crate::lock_note::lock(&BUSY, "the drives being read");
            if let Some(reads) = busy.as_mut() {
                reads.remove(&device);
            }
            FREED.notify_all();
        }
    }
}

/// Wait for the drive `path` is on, or `None` if `cancel` was set first.
/// A path that cannot be examined is not gated (the read will fail on its own).
pub fn acquire(path: &Path, cancel: &AtomicBool) -> Option<DriveGuard> {
    let nested = HELD_BY_THIS_THREAD.with(|held| held.get() > 0);
    let device = std::fs::metadata(path).ok().map(|m| m.dev());
    let (Some(device), false) = (device, nested) else {
        HELD_BY_THIS_THREAD.with(|held| held.set(held.get() + 1));
        return Some(DriveGuard { device: None });
    };
    let mut busy = crate::lock_note::lock(&BUSY, "the drives being read");
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let reads = busy.get_or_insert_with(HashMap::new);
        if let std::collections::hash_map::Entry::Vacant(free) = reads.entry(device) {
            free.insert((path.to_path_buf(), Instant::now()));
            HELD_BY_THIS_THREAD.with(|held| held.set(held.get() + 1));
            return Some(DriveGuard {
                device: Some(device),
            });
        }
        busy = FREED
            .wait_timeout(busy, Duration::from_millis(50))
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn file() -> tempfile::NamedTempFile {
        tempfile::NamedTempFile::new().unwrap()
    }

    #[test]
    fn a_read_of_ours_is_known_by_name_while_it_runs_and_not_after() {
        let own = tempfile::tempdir().unwrap();
        let folder = own.path().to_path_buf();
        let f = tempfile::NamedTempFile::new_in(&folder).unwrap();
        let never = AtomicBool::new(false);
        assert!(!reading_under(Path::new("/nowhere-at-all")));
        let guard = acquire(f.path(), &never).unwrap();
        assert!(reading_under(&folder));
        assert!(!reading_under(Path::new("/nowhere-at-all")));
        drop(guard);
        assert!(!reading_under(&folder));
    }

    #[test]
    fn a_second_reader_of_one_drive_waits_for_the_first() {
        let f = file();
        let never = AtomicBool::new(false);
        let first = acquire(f.path(), &never).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let path = f.path().to_path_buf();
        let flag = stop.clone();
        let waiter = std::thread::spawn(move || acquire(&path, &flag).is_some());
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !waiter.is_finished(),
            "it must wait while the drive is busy"
        );
        drop(first);
        assert!(waiter.join().unwrap(), "it reads once the drive is free");
    }

    #[test]
    fn a_waiting_reader_is_released_by_cancelling_within_a_bound() {
        let f = file();
        let never = AtomicBool::new(false);
        let _held = acquire(f.path(), &never).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let path = f.path().to_path_buf();
        let flag = stop.clone();
        let waiter = std::thread::spawn(move || acquire(&path, &flag).is_none());
        std::thread::sleep(Duration::from_millis(100));
        let started = std::time::Instant::now();
        stop.store(true, Ordering::Relaxed);
        assert!(waiter.join().unwrap(), "cancelled, so it gets no guard");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn a_thread_holding_a_guard_can_nest_without_deadlock() {
        let f = file();
        let never = AtomicBool::new(false);
        let _outer = acquire(f.path(), &never).unwrap();
        assert!(acquire(f.path(), &never).is_some());
    }
}
