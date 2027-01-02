//! Who asks for the window to be drawn, for the debug log: a page that draws
//! all the time takes processor time nobody sees the reason for.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// One line for this long.
const EVERY: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Counted {
    since: Option<Instant>,
    frames: u32,
    drawing: Duration,
    asked_by: BTreeMap<String, u32>,
}

impl Counted {
    /// Counts one frame; the finished line when [`EVERY`] has passed.
    fn frame(&mut self, now: Instant, took: Duration, causes: Vec<String>) -> Option<String> {
        let since = *self.since.get_or_insert(now);
        self.frames += 1;
        self.drawing += took;
        for cause in causes {
            *self.asked_by.entry(cause).or_default() += 1;
        }
        (now.saturating_duration_since(since) >= EVERY).then(|| {
            let counted = std::mem::take(self);
            let mut asked: Vec<_> = counted.asked_by.into_iter().collect();
            asked.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
            let asked: Vec<_> = (asked.iter().take(5))
                .map(|(cause, times)| format!("{cause} ({times})"))
                .collect();
            format!(
                "window: {} frames in {:.0} s, {:.1} s in the pages' own code; asked by: {}",
                counted.frames,
                now.saturating_duration_since(since).as_secs_f32(),
                counted.drawing.as_secs_f32(),
                asked.join(", ")
            )
        })
    }
}

thread_local! {
    static COUNTED: RefCell<Counted> = RefCell::default();
}

/// Held while one frame is drawn.
pub(super) struct Frame(Option<(Instant, Vec<String>)>);

/// Starts counting a frame; does nothing unless the debug log is on.
pub(super) fn frame(context: &eframe::egui::Context) -> Frame {
    Frame(log::log_enabled!(log::Level::Debug).then(|| {
        let causes = context.repaint_causes();
        let named = causes.iter().map(|cause| {
            let file = std::path::Path::new(cause.file).file_name();
            let file = file.unwrap_or_default().to_string_lossy();
            format!("{file}:{}", cause.line)
        });
        (Instant::now(), named.collect())
    }))
}

impl Drop for Frame {
    fn drop(&mut self) {
        let Some((started, causes)) = self.0.take() else {
            return;
        };
        let now = Instant::now();
        let line = COUNTED.with(|counted| {
            (counted.try_borrow_mut().ok())
                .and_then(|mut counted| counted.frame(now, now - started, causes))
        });
        if let Some(line) = line {
            log::debug!("{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_names_who_asked_most_and_then_counts_from_the_start() {
        let mut counted = Counted::default();
        let start = Instant::now();
        let took = Duration::from_millis(500);
        let asked = |causes: &[&str]| causes.iter().map(|cause| (*cause).to_owned()).collect();
        assert_eq!(counted.frame(start, took, asked(&["a.rs:1"])), None);
        let half = start + EVERY / 2;
        assert_eq!(counted.frame(half, took, asked(&["b.rs:2"])), None);
        let line = counted.frame(start + EVERY, took, asked(&["b.rs:2"]));
        assert_eq!(
            line.as_deref(),
            Some(
                "window: 3 frames in 10 s, 1.5 s in the pages' own code; \
                 asked by: b.rs:2 (2), a.rs:1 (1)"
            )
        );
        assert_eq!(counted.frame(start + EVERY, took, Vec::new()), None);
    }
}
