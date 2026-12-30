//! Says what the window was doing when it stopped drawing.
//!
//! Owner 2026-12-18: EmuWiz froze and nothing recorded why. A small thread
//! watches each frame; one that takes more than a few seconds writes a line to
//! stderr (the session log) with how much the drawing thread read and worked,
//! the page, and what the person last did. No file names are written. A second
//! line says how long the frame took once it ends. It never touches the
//! drawing thread: no signals, no locks held across work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

thread_local! {
    /// Time spent in each named section of the frame being drawn.
    static SECTIONS: std::cell::RefCell<Vec<(&'static str, Duration)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `work` and adds its time to the section `name` of this frame. A slow
/// frame's line names the slowest sections (owner r7 report: the drawing
/// thread at full CPU with no way to see where).
pub(super) fn timed<T>(name: &'static str, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let answer = work();
    let took = started.elapsed();
    SECTIONS.with(|sections| {
        let mut sections = sections.borrow_mut();
        match sections.iter_mut().find(|(known, _)| *known == name) {
            Some((_, total)) => *total += took,
            None => sections.push((name, took)),
        }
    });
    answer
}

thread_local! {
    static LAST_CHECKPOINT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Adds the time since the last checkpoint (or the start of the frame) to the
/// section `name`: for the long straight-line stretches of the shell, where a
/// closure around each part would be heavy. Call it AFTER the part it names.
pub(super) fn checkpoint(name: &'static str) {
    let now = Instant::now();
    let before = LAST_CHECKPOINT.with(|last| last.replace(Some(now)));
    if let Some(before) = before {
        let took = now.duration_since(before);
        SECTIONS.with(|sections| {
            let mut sections = sections.borrow_mut();
            match sections.iter_mut().find(|(known, _)| *known == name) {
                Some((_, total)) => *total += took,
                None => sections.push((name, took)),
            }
        });
    }
}

/// The slowest sections of the frame just drawn, as words, and the list made
/// empty for the next frame.
fn take_slowest_sections() -> String {
    let mut all = SECTIONS.with(|sections| std::mem::take(&mut *sections.borrow_mut()));
    all.sort_by_key(|(_, took)| std::cmp::Reverse(*took));
    let words: Vec<String> = all
        .iter()
        .take(5)
        .filter(|(_, took)| *took >= Duration::from_millis(50))
        .map(|(name, took)| format!("{name} {:.1} s", took.as_secs_f32()))
        .collect();
    if words.is_empty() {
        String::new()
    } else {
        format!(" Slowest parts: {}.", words.join(", "))
    }
}

/// What the window thread waits for just now, when it has to wait for a lock
/// another thread holds: the name and since when. Read by the frame watch so
/// a slow frame says which one.
static WAITING_FOR: Mutex<Option<(&'static str, Instant)>> = Mutex::new(None);

/// Locks `mutex` on the window thread; if another thread holds it, the wait is
/// named for the frame watch until the lock is taken.
pub(super) fn lock_named<'a, T>(
    mutex: &'a Mutex<T>,
    name: &'static str,
) -> std::sync::LockResult<std::sync::MutexGuard<'a, T>> {
    match mutex.try_lock() {
        Ok(guard) => Ok(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Err(poisoned),
        Err(std::sync::TryLockError::WouldBlock) => {
            *lock(&WAITING_FOR) = Some((name, Instant::now()));
            let guard = mutex.lock();
            *lock(&WAITING_FOR) = None;
            guard
        }
    }
}

fn waiting_for_now() -> String {
    let named = lock(&WAITING_FOR).map_or(String::new(), |(name, since)| {
        format!(
            " Waiting for the lock of {name} for {} s.",
            since.elapsed().as_secs()
        )
    });
    format!("{named}{}", archivefs_core::lock_note::waiting_now())
}

/// A frame slower than this is reported: the owner's limit, one second.
/// `EMUWIZ_FRAME_WATCH_MS` sets another figure (read once at start).
const STALL: Duration = Duration::from_secs(1);

fn stall_limit() -> Duration {
    std::env::var("EMUWIZ_FRAME_WATCH_MS")
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .filter(|ms| *ms >= 100)
        .map_or(STALL, Duration::from_millis)
}
const SAMPLE: Duration = Duration::from_millis(500);

/// The drawing thread's own counters, as the kernel keeps them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Counters {
    pub read_bytes: u64,
    pub cpu_ticks: u64,
}

#[derive(Default)]
struct Frame {
    number: u64,
    started: Option<Instant>,
    page: String,
    action: Option<(Instant, String)>,
    /// How many times the stall has been said (once per stall time, so a
    /// long one says again which wait it is in).
    reports: u32,
}

#[derive(Default)]
struct Shared {
    frame: Mutex<Frame>,
}

type Sink = Arc<dyn Fn(String) + Send + Sync>;
type Probe = Arc<dyn Fn() -> (Counters, String) + Send + Sync>;

pub(super) struct FrameWatch {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    stall: Duration,
    sink: Sink,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Counters and kernel wait channel of thread `tid` of this process.
fn kernel_probe(tid: i32) -> (Counters, String) {
    let base = format!("/proc/self/task/{tid}");
    let read = |name: &str| std::fs::read_to_string(format!("{base}/{name}")).unwrap_or_default();
    let read_bytes = read("io")
        .lines()
        .find_map(|line| line.strip_prefix("rchar: "))
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    // Fields 14 and 15 (user and system time), counted after the name, which
    // may itself hold spaces.
    let stat = read("stat");
    let cpu_ticks = stat
        .rsplit_once(')')
        .map(|(_, rest)| {
            rest.split_whitespace()
                .skip(11)
                .take(2)
                .filter_map(|value| value.parse::<u64>().ok())
                .sum()
        })
        .unwrap_or(0);
    (
        Counters {
            read_bytes,
            cpu_ticks,
        },
        read("wchan"),
    )
}

impl FrameWatch {
    /// Watches the calling thread, reporting to the session log.
    pub(super) fn of_this_thread() -> Self {
        // SAFETY: gettid takes no arguments and cannot fail.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        Self::start(
            stall_limit(),
            SAMPLE,
            Arc::new(move || kernel_probe(tid)),
            Arc::new(|line| eprintln!("EmuWiz: {line}")),
        )
    }

    fn start(stall: Duration, every: Duration, probe: Probe, sink: Sink) -> Self {
        let shared = Arc::new(Shared::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped, out) = (shared.clone(), stop.clone(), sink.clone());
        let _ = std::thread::Builder::new()
            .name("frame-watch".into())
            .spawn(move || {
                // The counters as they were before the frame being timed.
                let mut before = (0, Instant::now(), probe().0);
                while !stopped.load(Ordering::Relaxed) {
                    std::thread::sleep(every);
                    let (number, started) = {
                        let frame = lock(&seen.frame);
                        (frame.number, frame.started)
                    };
                    let Some(started) = started else {
                        before = (number, Instant::now(), probe().0);
                        continue;
                    };
                    if before.0 != number && started.elapsed() < stall {
                        before = (number, Instant::now(), probe().0);
                    }
                    if started.elapsed() < stall {
                        continue;
                    }
                    let (now, waiting) = probe();
                    let mut frame = lock(&seen.frame);
                    if frame.number != number
                        || frame.started.is_none()
                        || frame.reports >= 20
                        || started.elapsed() < stall * (frame.reports + 1)
                    {
                        continue;
                    }
                    frame.reports += 1;
                    let action = frame.action.as_ref().map_or_else(
                        || "none".to_string(),
                        |(at, what)| format!("{what}, {} s ago", at.elapsed().as_secs()),
                    );
                    out(format!(
                        "the window has not drawn for {} s. Page: {}. Last action: {action}. \
                         Drawing thread since {} s ago: read {} MB, used {} CPU ticks, \
                         waiting in {}.{}",
                        started.elapsed().as_secs(),
                        frame.page,
                        before.1.elapsed().as_secs(),
                        now.read_bytes.saturating_sub(before.2.read_bytes) / (1024 * 1024),
                        now.cpu_ticks.saturating_sub(before.2.cpu_ticks),
                        if waiting.is_empty() || waiting == "0" {
                            "nothing (running)"
                        } else {
                            &waiting
                        },
                        waiting_for_now(),
                    ));
                }
            });
        Self {
            shared,
            stop,
            stall,
            sink,
        }
    }

    pub(super) fn begin(&self, page: impl FnOnce() -> String, action: Option<&str>) {
        let page = page();
        let mut frame = lock(&self.shared.frame);
        frame.number += 1;
        frame.started = Some(Instant::now());
        if let Some(action) = action {
            frame.action = Some((Instant::now(), format!("{action} on {page}")));
        }
        frame.page = page;
        frame.reports = 0;
        SECTIONS.with(|sections| sections.borrow_mut().clear());
        LAST_CHECKPOINT.with(|last| last.set(Some(Instant::now())));
    }

    pub(super) fn end(&self) -> Duration {
        let mut frame = lock(&self.shared.frame);
        let Some(started) = frame.started.take() else {
            return Duration::ZERO;
        };
        let length = started.elapsed();
        if length >= self.stall {
            (self.sink)(format!(
                "that frame took {:.1} s in all (page {}).{}",
                started.elapsed().as_secs_f32(),
                frame.page,
                take_slowest_sections()
            ));
        }
        length
    }
}

impl Drop for FrameWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_frame_names_its_slowest_parts() {
        let (watch, lines) = watched();
        watch.begin(|| "Games".into(), None);
        timed("fast", || ());
        timed("slow part", || {
            std::thread::sleep(Duration::from_millis(150))
        });
        timed("slow part", || {
            std::thread::sleep(Duration::from_millis(60))
        });
        std::thread::sleep(Duration::from_millis(120));
        watch.end();
        let said = lock(&lines).join("\n");
        assert!(said.contains("Slowest parts: slow part 0.2 s"), "{said}");
        assert!(!said.contains("fast"), "{said}");
        // The next frame starts with none.
        watch.begin(|| "Games".into(), None);
        assert_eq!(take_slowest_sections(), "");
    }

    fn watched() -> (FrameWatch, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = lines.clone();
        let reads = std::sync::atomic::AtomicU64::new(0);
        let watch = FrameWatch::start(
            Duration::from_millis(100),
            Duration::from_millis(10),
            Arc::new(move || {
                let n = reads.fetch_add(1, Ordering::Relaxed);
                (
                    Counters {
                        read_bytes: n * 1024 * 1024,
                        cpu_ticks: n,
                    },
                    "folio_wait".into(),
                )
            }),
            Arc::new(move |line| lock(&kept).push(line)),
        );
        (watch, lines)
    }

    #[test]
    fn a_wait_for_a_lock_another_thread_holds_is_named_while_it_lasts_and_not_after() {
        let mutex = Arc::new(Mutex::new(0_u8));
        assert_eq!(waiting_for_now(), "", "nothing awaited");
        let held = mutex.lock().unwrap();
        let waiter = {
            let mutex = mutex.clone();
            std::thread::spawn(move || {
                let _held = lock_named(&mutex, "the test lock");
            })
        };
        let began = Instant::now();
        while !waiting_for_now().contains("the test lock") {
            assert!(began.elapsed() < Duration::from_secs(5), "never named");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(held);
        waiter.join().unwrap();
        assert_eq!(waiting_for_now(), "", "named no longer once it is taken");
    }

    #[test]
    fn a_stalled_frame_is_reported_with_page_and_action_and_again_while_it_lasts() {
        let (watch, lines) = watched();
        watch.begin(|| "Games".into(), Some("click"));
        std::thread::sleep(Duration::from_millis(400));
        watch.end();
        let lines = lock(&lines);
        assert!(lines.len() >= 2, "{lines:?}");
        assert!(lines[0].contains("Page: Games"), "{lines:?}");
        assert!(lines[0].contains("click on Games"), "{lines:?}");
        assert!(lines[0].contains("folio_wait"), "{lines:?}");
        assert!(lines.last().unwrap().contains("in all"), "{lines:?}");
    }

    #[test]
    fn quick_frames_and_idle_time_say_nothing() {
        let (watch, lines) = watched();
        for _ in 0..5 {
            watch.begin(|| "Home".into(), None);
            watch.end();
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(lock(&lines).is_empty());
    }

    #[test]
    fn the_real_probe_reads_this_thread() {
        // SAFETY: gettid takes no arguments and cannot fail.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        let before = kernel_probe(tid).0;
        let bytes = std::fs::read("/proc/self/status").unwrap();
        assert!(kernel_probe(tid).0.read_bytes >= before.read_bytes + bytes.len() as u64 / 2);
    }
}
