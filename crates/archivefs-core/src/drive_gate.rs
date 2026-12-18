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
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

static BUSY: Mutex<Option<HashSet<u64>>> = Mutex::new(None);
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
            let mut busy = BUSY.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(set) = busy.as_mut() {
                set.remove(&device);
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
    let mut busy = BUSY.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let set = busy.get_or_insert_with(HashSet::new);
        if set.insert(device) {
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
