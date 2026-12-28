//! Timed marks for a long job, so a run of the window can be timed and its
//! reading shared out by phase from the program's own log, without tracing.
//!
//! [`mark`] writes one log line with the time since the job's first mark and
//! the bytes this thread read since the last one (`rchar`: all reads, cached
//! or not; `read_bytes`: what came from the disk), taken from
//! `/proc/thread-self/io`. A job runs on one worker thread, so the figures
//! are that job's own.
use std::cell::RefCell;
use std::time::Instant;

struct Clock {
    started: Instant,
    last: Instant,
    rchar: u64,
    disk: u64,
}

thread_local! {
    static CLOCK: RefCell<Option<Clock>> = const { RefCell::new(None) };
}

fn thread_io() -> (u64, u64) {
    let Ok(text) = std::fs::read_to_string("/proc/thread-self/io") else {
        return (0, 0);
    };
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    (field("rchar:"), field("read_bytes:"))
}

/// Starts a job's marks: the next [`mark`] counts from here.
pub fn begin(job: &str) {
    let (rchar, disk) = thread_io();
    let now = Instant::now();
    CLOCK.with(|clock| {
        *clock.borrow_mut() = Some(Clock {
            started: now,
            last: now,
            rchar,
            disk,
        });
    });
    log::info!("{job}: started");
}

/// Says what has been done since the last mark, how long it took and how much
/// was read, and how long the job has run.
pub fn mark(what: &str) {
    let (rchar, disk) = thread_io();
    let now = Instant::now();
    CLOCK.with(|clock| {
        let mut clock = clock.borrow_mut();
        // A job that runs on a thread of its own (a pass in its worker) has
        // not begun: its first mark begins it, and says nothing yet.
        if clock.is_none() {
            *clock = Some(Clock {
                started: now,
                last: now,
                rchar,
                disk,
            });
            return;
        }
        let Some(clock) = clock.as_mut() else {
            return;
        };
        log::info!(
            "  {what}: {:.1} s, read {} MB ({} MB from disk); job {:.1} s",
            now.duration_since(clock.last).as_secs_f64(),
            rchar.saturating_sub(clock.rchar) / (1024 * 1024),
            disk.saturating_sub(clock.disk) / (1024 * 1024),
            now.duration_since(clock.started).as_secs_f64()
        );
        clock.last = now;
        clock.rchar = rchar;
        clock.disk = disk;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_reads_its_own_io_and_marks_before_a_start_do_nothing() {
        mark("first mark of a thread only begins");
        let (before, _) = thread_io();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), vec![7u8; 3 << 20]).unwrap();
        let _ = std::fs::read(file.path()).unwrap();
        let (after, _) = thread_io();
        assert!(after >= before + (3 << 20), "{before} -> {after}");
        begin("test job");
        mark("after the start");
    }
}
