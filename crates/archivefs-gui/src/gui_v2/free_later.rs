//! Frees large, replaced data off the window thread.
//!
//! A game list of a large library is many small allocations. Once the system
//! has moved them out to swap, freeing them reads them all back first, which
//! held the window for seconds after a reload. One worker for the whole
//! program does it instead. Nothing waits for that worker: when the program
//! ends, the system takes the memory back.
//!
//! The same worker then gives freed memory back to the system. glibc keeps
//! what many small allocations leave behind: after an identification pass over
//! a large library that was more than twice what the program still used.

use std::sync::{
    Arc, OnceLock,
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
};
use std::time::{Duration, Instant};

/// Tries to free one thing; `true` once it is gone.
type Job = Box<dyn FnMut() -> bool + Send>;

/// How often something still in use elsewhere is looked at again.
const LOOK_AGAIN: Duration = Duration::from_millis(250);

/// How long after the last request free memory is given back: the work that
/// asked has let go of its last data by then.
const SETTLE: Duration = Duration::from_secs(5);
/// Free memory is given back at most this often.
const AT_MOST_EVERY: Duration = Duration::from_secs(60);

enum Work {
    Free(Job),
    HandBack,
}

/// Asks the worker to give free memory back to the system soon.
pub(super) fn hand_back_soon() {
    send(Work::HandBack);
}

/// Gives the memory the allocator holds unused back to the system. It locks
/// each of the allocator's areas in turn, so only the worker calls it.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn hand_back_now() {
    // SAFETY: takes no pointer and may be called from any thread.
    unsafe { libc::malloc_trim(0) };
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn hand_back_now() {}

/// When free memory is given back next.
#[derive(Default)]
struct HandBack {
    due: Option<Instant>,
    last: Option<Instant>,
}

impl HandBack {
    fn ask(&mut self, now: Instant) {
        let settled = now + SETTLE;
        self.due = Some(
            self.last
                .map_or(settled, |last| settled.max(last + AT_MOST_EVERY)),
        );
    }

    /// Whether to do it now. Never while the program is closing.
    fn take(&mut self, now: Instant, closing: bool) -> bool {
        if self.due.is_none_or(|due| now < due) {
            return false;
        }
        self.due = None;
        if closing {
            return false;
        }
        self.last = Some(now);
        true
    }
}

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
    send(Work::Free(job));
}

fn send(work: Work) {
    static WORKER: OnceLock<Option<Sender<Work>>> = OnceLock::new();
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
        let _ = worker.send(work);
    }
}

fn run(work: &Receiver<Work>) {
    let mut waiting: Vec<Job> = Vec::new();
    let mut hand_back = HandBack::default();
    loop {
        let look_again = (!waiting.is_empty()).then_some(LOOK_AGAIN);
        let due = hand_back
            .due
            .map(|due| due.saturating_duration_since(Instant::now()));
        let next = match look_again.into_iter().chain(due).min() {
            Some(wait) => work.recv_timeout(wait),
            None => work.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match next {
            Ok(Work::Free(job)) => waiting.push(job),
            Ok(Work::HandBack) => hand_back.ask(Instant::now()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let before = waiting.len();
        waiting.retain_mut(|job| !job());
        if waiting.len() < before {
            hand_back.ask(Instant::now());
        }
        if hand_back.take(Instant::now(), crate::shutdown::is_closing()) {
            hand_back_now();
        }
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

    #[test]
    fn free_memory_is_given_back_once_things_settle_and_at_most_once_a_minute() {
        let start = Instant::now();
        let mut hand_back = HandBack::default();
        assert!(!hand_back.take(start, false), "nobody asked");

        hand_back.ask(start);
        hand_back.ask(start + SETTLE / 2);
        assert!(!hand_back.take(start + SETTLE, false), "asked again since");
        let first = start + SETTLE * 2;
        assert!(hand_back.take(first, false));
        assert!(!hand_back.take(first + AT_MOST_EVERY * 2, false), "once");

        hand_back.ask(first);
        assert!(!hand_back.take(first + AT_MOST_EVERY - SETTLE, false));
        assert!(hand_back.take(first + AT_MOST_EVERY, false));
    }

    #[test]
    fn nothing_is_given_back_while_closing() {
        let start = Instant::now();
        let mut hand_back = HandBack::default();
        hand_back.ask(start);
        assert!(!hand_back.take(start + SETTLE, true));
        assert!(
            hand_back.due.is_none(),
            "and the worker does not wait for it"
        );
    }
}
