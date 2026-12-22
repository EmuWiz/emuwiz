//! Frees large, replaced data off the window thread.
//!
//! A game list of a large library is many small allocations. Once the system
//! has moved them out to swap, freeing them reads them all back first, which
//! held the window for seconds after a reload. One worker for the whole
//! program does it instead. Nothing waits for that worker: when the program
//! ends, the system takes the memory back.

use std::sync::{
    Arc, OnceLock,
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
};
use std::time::Duration;

/// Tries to free one thing; `true` once it is gone.
type Job = Box<dyn FnMut() -> bool + Send>;

/// How often something still in use elsewhere is looked at again.
const LOOK_AGAIN: Duration = Duration::from_millis(250);

/// Frees `value` on the worker.
pub(super) fn free<T: Send + 'static>(value: T) {
    let mut value = Some(value);
    hand_over(Box::new(move || {
        drop(value.take());
        true
    }));
}

/// Frees what `shared` points to on the worker, once nothing else uses it.
/// The worker keeps its reference until it is the only one, so whoever lets
/// go last elsewhere never frees it.
pub(super) fn free_shared<T: Send + Sync + 'static>(shared: Arc<T>) {
    let mut shared = Some(shared);
    hand_over(Box::new(move || match shared.take().map(Arc::try_unwrap) {
        Some(Err(in_use)) => {
            shared = Some(in_use);
            false
        }
        Some(Ok(value)) => {
            drop(value);
            true
        }
        None => true,
    }));
}

fn hand_over(job: Job) {
    static WORKER: OnceLock<Option<Sender<Job>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("free-memory".into())
            .spawn(move || run(&receiver))
            .ok()
            .map(|_| sender)
    });
    // Without a worker the job is dropped here, which frees it here.
    if let Some(worker) = worker {
        let _ = worker.send(job);
    }
}

fn run(jobs: &Receiver<Job>) {
    let mut waiting: Vec<Job> = Vec::new();
    loop {
        let next = if waiting.is_empty() {
            jobs.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            jobs.recv_timeout(LOOK_AGAIN)
        };
        match next {
            Ok(job) => waiting.push(job),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        waiting.retain_mut(|job| !job());
    }
}

/// Reports the thread it is dropped on.
#[cfg(test)]
#[derive(Clone)]
pub(super) struct DropProbe(pub Sender<std::thread::ThreadId>);

#[cfg(test)]
impl Drop for DropProbe {
    fn drop(&mut self) {
        let _ = self.0.send(std::thread::current().id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn everything_handed_over_is_freed_on_one_other_thread() {
        let (sender, dropped) = mpsc::channel();
        for _ in 0..20 {
            free(DropProbe(sender.clone()));
            free_shared(Arc::new(DropProbe(sender.clone())));
        }
        let mut threads = std::collections::HashSet::new();
        for _ in 0..40 {
            threads.insert(dropped.recv_timeout(LONG).expect("freed"));
        }
        assert_eq!(threads.len(), 1, "one worker, not one per call");
        assert!(!threads.contains(&std::thread::current().id()));
    }

    #[test]
    fn something_still_in_use_is_freed_later_and_holds_nothing_else_up() {
        let (sender, dropped) = mpsc::channel();
        let used = Arc::new(DropProbe(sender));
        free_shared(used.clone());
        let (other, other_dropped) = mpsc::channel();
        free(DropProbe(other));
        other_dropped.recv_timeout(LONG).expect("not held up");
        assert!(dropped.try_recv().is_err(), "still in use");
        drop(used);
        let thread = dropped.recv_timeout(LONG).expect("freed");
        assert_ne!(thread, std::thread::current().id());
    }
}
