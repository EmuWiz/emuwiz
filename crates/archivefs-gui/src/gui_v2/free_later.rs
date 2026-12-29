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
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
};
use std::time::{Duration, Instant};

struct Job {
    /// Tries to free the thing; `true` once it is gone.
    free: Box<dyn FnMut() -> bool + Send>,
    /// Large enough to give memory back to the system afterwards.
    large: bool,
}

/// How often something still in use elsewhere is looked at again.
const LOOK_AGAIN: Duration = Duration::from_millis(250);

/// How long after the last request free memory is given back: the work that
/// asked has let go of its last data by then.
const SETTLE: Duration = Duration::from_secs(5);
/// Free memory is given back at most this often.
const AT_MOST_EVERY: Duration = Duration::from_secs(60);
/// Giving memory back can hold up any thread that allocates, the window's
/// included, for tenths of a second. It waits until nobody has touched the
/// window for this long and no work is running.
const QUIET: Duration = Duration::from_secs(10);
/// How long it is put off when the moment is not quiet.
const PUT_OFF: Duration = Duration::from_secs(5);

/// What the window last reported about itself.
static LAST_INPUT: Mutex<Option<Instant>> = Mutex::new(None);
static WORKING: AtomicBool = AtomicBool::new(false);

/// The player used the mouse, the keyboard or a controller.
pub(super) fn note_input() {
    *LAST_INPUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// Whether work the player may be waiting for is running, told every frame.
pub(super) fn note_working(working: bool) {
    WORKING.store(working, Ordering::Relaxed);
}

/// Whether the player used the mouse, keyboard or controller within `within`.
pub(super) fn input_within(within: Duration) -> bool {
    let last = *LAST_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    last.is_some_and(|last| Instant::now().saturating_duration_since(last) < within)
}

fn quiet_now() -> bool {
    let last = *LAST_INPUT.lock().unwrap_or_else(|e| e.into_inner());
    is_quiet(last, WORKING.load(Ordering::Relaxed), Instant::now())
}

fn is_quiet(last_input: Option<Instant>, working: bool, now: Instant) -> bool {
    !working && last_input.is_none_or(|last| now.saturating_duration_since(last) >= QUIET)
}

enum Work {
    Free(Job),
    HandBack,
}

/// Asks the worker to give free memory back to the system soon.
pub(super) fn hand_back_soon() {
    #[cfg(test)]
    ASKED.with(|asked| asked.set(asked.get() + 1));
    send(Work::HandBack);
}

#[cfg(test)]
thread_local! {
    /// How often this thread asked, for the tests of those who should.
    pub(super) static ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
struct HandBack {
    settle: Duration,
    due: Option<Instant>,
    last: Option<Instant>,
}

impl Default for HandBack {
    fn default() -> Self {
        Self {
            settle: SETTLE,
            due: None,
            last: None,
        }
    }
}

impl HandBack {
    fn ask(&mut self, now: Instant) {
        let settled = now + self.settle;
        self.due = Some(
            self.last
                .map_or(settled, |last| settled.max(last + AT_MOST_EVERY)),
        );
    }

    /// Whether to do it now: put off until the window is quiet, and never
    /// while the program is closing.
    fn take(&mut self, now: Instant, quiet: bool, closing: bool) -> bool {
        if self.due.is_none_or(|due| now < due) {
            return false;
        }
        if !quiet && !closing {
            self.due = Some(now + PUT_OFF);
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
    let free = Box::new(move || {
        drop(value.take());
        true
    });
    send(Work::Free(Job { free, large: false }));
}

/// Frees what `shared` points to on the worker, once nothing else uses it.
/// The worker keeps its reference until it is the only one, so whoever lets
/// go last elsewhere never frees it.
pub(super) fn free_shared<T: Send + Sync + 'static>(shared: Arc<T>) {
    send(Work::Free(shared_job(shared, false)));
}

/// The same for a library list or an artwork index: once it is gone, free
/// memory is given back to the system.
pub(super) fn free_shared_large<T: Send + Sync + 'static>(shared: Arc<T>) {
    send(Work::Free(shared_job(shared, true)));
}

fn shared_job<T: Send + Sync + 'static>(shared: Arc<T>, large: bool) -> Job {
    let mut shared = Some(shared);
    let free = Box::new(move || match shared.take().map(Arc::try_unwrap) {
        Some(Err(in_use)) => {
            shared = Some(in_use);
            false
        }
        Some(Ok(value)) => {
            drop(value);
            true
        }
        None => true,
    });
    Job { free, large }
}

fn send(work: Work) {
    static WORKER: OnceLock<Option<Sender<Work>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("free-memory".into())
            .spawn(move || run(&receiver, HandBack::default(), quiet_now, hand_back_now))
            .ok()
            .map(|_| sender)
    });
    // Without a worker the job is dropped here, which frees it here.
    if let Some(worker) = worker {
        let _ = worker.send(work);
    }
}

fn run(
    work: &Receiver<Work>,
    mut hand_back: HandBack,
    quiet: impl Fn() -> bool,
    hand_back_now: impl Fn(),
) {
    let mut waiting: Vec<Job> = Vec::new();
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
        let mut large_gone = false;
        waiting.retain_mut(|job| {
            let gone = (job.free)();
            large_gone |= gone && job.large;
            !gone
        });
        if large_gone {
            hand_back.ask(Instant::now());
        }
        if hand_back.take(Instant::now(), quiet(), crate::shutdown::is_closing()) {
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
        assert!(!hand_back.take(start, true, false), "nobody asked");

        hand_back.ask(start);
        hand_back.ask(start + SETTLE / 2);
        assert!(
            !hand_back.take(start + SETTLE, true, false),
            "asked again since"
        );
        let first = start + SETTLE * 2;
        assert!(hand_back.take(first, true, false));
        assert!(
            !hand_back.take(first + AT_MOST_EVERY * 2, true, false),
            "once"
        );

        hand_back.ask(first);
        assert!(!hand_back.take(first + AT_MOST_EVERY - SETTLE, true, false));
        assert!(hand_back.take(first + AT_MOST_EVERY, true, false));
    }

    #[test]
    fn nothing_is_given_back_while_closing() {
        let start = Instant::now();
        let mut hand_back = HandBack::default();
        hand_back.ask(start);
        assert!(!hand_back.take(start + SETTLE, true, true));
        assert!(
            hand_back.due.is_none(),
            "and the worker does not wait for it"
        );
    }

    #[test]
    fn giving_back_is_put_off_until_the_window_is_quiet() {
        let start = Instant::now();
        let mut hand_back = HandBack::default();
        hand_back.ask(start);
        let due = start + SETTLE;
        assert!(!hand_back.take(due, false, false), "someone is working");
        assert!(!hand_back.take(due, true, false), "looked at again later");
        assert!(hand_back.take(due + PUT_OFF, true, false));
    }

    #[test]
    fn quiet_means_no_recent_input_and_no_work() {
        let start = Instant::now();
        assert!(is_quiet(None, false, start));
        assert!(!is_quiet(None, true, start), "work is running");
        assert!(!is_quiet(Some(start), false, start + QUIET / 2));
        assert!(is_quiet(Some(start), false, start + QUIET));
        assert!(!is_quiet(Some(start), true, start + QUIET));
    }

    /// Runs a worker of its own with a stand-in for giving memory back, which
    /// reports the thread it was called on.
    fn worker(settle: Duration) -> (Sender<Work>, Receiver<std::thread::ThreadId>) {
        let (sender, work) = mpsc::channel();
        let (given_back, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let hand_back = HandBack {
                settle,
                ..Default::default()
            };
            run(
                &work,
                hand_back,
                || true,
                move || {
                    let _ = given_back.send(std::thread::current().id());
                },
            );
        });
        (sender, seen)
    }

    #[test]
    fn memory_is_given_back_on_the_worker_after_something_large_is_freed() {
        let (work, seen) = worker(Duration::ZERO);
        let library = Arc::new(vec![0u8; 16]);
        work.send(Work::Free(shared_job(library.clone(), true)))
            .unwrap();
        assert!(
            seen.recv_timeout(LOOK_AGAIN * 2).is_err(),
            "not while the list is still in use"
        );
        drop(library);
        let thread = seen.recv_timeout(LONG).expect("given back");
        assert_ne!(thread, std::thread::current().id());
    }

    #[test]
    fn a_small_freed_item_gives_nothing_back() {
        let (work, seen) = worker(Duration::ZERO);
        let (dropped, gone) = mpsc::channel();
        work.send(Work::Free(shared_job(Arc::new(DropProbe(dropped)), false)))
            .unwrap();
        gone.recv_timeout(LONG).expect("freed");
        assert!(seen.recv_timeout(LOOK_AGAIN).is_err());
    }
}
