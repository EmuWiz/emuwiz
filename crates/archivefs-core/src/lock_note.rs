//! Says which lock a thread is waiting for, and for how long.
//!
//! A window frame that stands in a futex for many seconds (owner's r7 live
//! report) cannot be told from the wait channel which lock it is. A lock taken
//! through [`lock`] is named while it is waited for, and a wait of a quarter of
//! a second or more is logged with the thread that waited and where it asked.

use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// A wait this long is logged.
const LOG_FROM: Duration = Duration::from_millis(250);

static WAITING: Mutex<Vec<(&'static str, String, Instant)>> = Mutex::new(Vec::new());

fn note() -> MutexGuard<'static, Vec<(&'static str, String, Instant)>> {
    WAITING.lock().unwrap_or_else(|held| held.into_inner())
}

/// `mutex`, locked; a wait for it is named for [`waiting_now`] and logged when long.
#[track_caller]
pub fn lock<'a, T>(mutex: &'a Mutex<T>, name: &'static str) -> MutexGuard<'a, T> {
    match mutex.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(TryLockError::WouldBlock) => {
            let place = std::panic::Location::caller();
            let thread = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_owned();
            let began = Instant::now();
            note().push((name, thread.clone(), began));
            let guard = mutex.lock().unwrap_or_else(|held| held.into_inner());
            {
                let mut waits = note();
                if let Some(at) = waits
                    .iter()
                    .position(|(n, t, since)| *n == name && *t == thread && *since == began)
                {
                    waits.remove(at);
                }
            }
            if began.elapsed() >= LOG_FROM {
                log::info!(
                    "waited {:.1} s for the lock of {name} (thread {thread}, asked at {}:{})",
                    began.elapsed().as_secs_f32(),
                    place.file(),
                    place.line()
                );
            }
            guard
        }
    }
}

/// The locks being waited for now, as words for a stall line (empty when none).
pub fn waiting_now() -> String {
    let waits = note();
    waits
        .iter()
        .map(|(name, thread, since)| {
            format!(
                " Thread {thread} is waiting for the lock of {name} for {:.1} s.",
                since.elapsed().as_secs_f32()
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_for_a_held_lock_is_named_while_it_lasts_and_not_after() {
        let held = std::sync::Arc::new(Mutex::new(0_u8));
        let guard = held.lock().unwrap();
        let other = std::sync::Arc::clone(&held);
        let waiter = std::thread::Builder::new()
            .name("note-test-waiter".into())
            .spawn(move || *lock(&other, "note test lock"))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !waiting_now().contains("note test lock") {
            assert!(Instant::now() < deadline, "the wait was never named");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(waiting_now().contains("note-test-waiter"));
        drop(guard);
        waiter.join().unwrap();
        assert!(!waiting_now().contains("note test lock"));
    }
}
