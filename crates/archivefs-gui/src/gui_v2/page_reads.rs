//! The short reads of the page being looked at, on one worker of their own.
//!
//! A scan, a library load or a large move holds the ordinary commands for
//! minutes. What a page only reads does not wait behind them: it is read here,
//! one after the other. Nothing here writes, and every read opens the library
//! database read-only by itself, so it sees only what was saved whole.
use super::backend::{Command, Event, Payload, contained, execute};
use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often a read is tried again while another task is saving to the
/// library. Each try waits up to five seconds for the database.
const TRIES_WHILE_BUSY: u8 = 12;
/// Two tries of one read are at least this far apart.
const BETWEEN_TRIES: Duration = Duration::from_secs(1);

struct Waiting {
    id: u64,
    command: Command,
    tries: u8,
}

#[derive(Default)]
struct Line {
    waiting: VecDeque<Waiting>,
    closed: bool,
}

impl Line {
    /// The next read: one a person waits for before a whole-library count.
    fn next(&mut self) -> Option<Waiting> {
        let first = self
            .waiting
            .iter()
            .position(|read| !matches!(read.command, Command::BuildProblemSummary { .. }))
            .unwrap_or(0);
        self.waiting.remove(first)
    }

    /// Only one game's details are looked at: those of a game left again
    /// before they were read give up their place.
    fn add(&mut self, read: Waiting) {
        if matches!(read.command, Command::Detail { .. }) {
            self.waiting
                .retain(|other| !matches!(other.command, Command::Detail { .. }));
        }
        self.waiting.push_back(read);
    }
}

#[derive(Clone, Default)]
pub(super) struct PageReads(Arc<(Mutex<Line>, Condvar)>);

impl PageReads {
    fn line(&self) -> MutexGuard<'_, Line> {
        self.0
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn add(&self, id: u64, command: Command) {
        self.line().add(Waiting {
            id,
            command,
            tries: 0,
        });
        self.0.1.notify_one();
    }

    /// Ends the lane: what still waits is dropped, the read running finishes.
    pub(super) fn close(&self) {
        let mut line = self.line();
        line.closed = true;
        line.waiting.clear();
        self.0.1.notify_all();
    }

    fn take(&self) -> Option<Waiting> {
        let mut line = self.line();
        loop {
            if line.closed {
                return None;
            }
            if let Some(read) = line.next() {
                return Some(read);
            }
            line = self
                .0
                .1
                .wait(line)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// Puts a read the busy library refused in line again, unless a newer one
    /// for the same page came meanwhile.
    fn again(&self, read: Waiting) {
        let mut line = self.line();
        let left = matches!(read.command, Command::Detail { .. })
            && line
                .waiting
                .iter()
                .any(|other| matches!(other.command, Command::Detail { .. }));
        if !line.closed && !left {
            line.waiting.push_back(read);
        }
    }

    /// Reads until the lane is closed.
    pub(super) fn run(self, answers: Sender<Event>, context: eframe::egui::Context) {
        while let Some(Waiting { id, command, tries }) = self.take() {
            if tries == 0 && answers.send(Event::Started(id)).is_err() {
                return;
            }
            context.request_repaint();
            let same = command.read_again();
            let began = Instant::now();
            let outcome = contained(|| execute(id, command, &answers));
            // Another task is saving: the page goes on saying that it loads.
            if let Some(command) = same
                && tries + 1 < TRIES_WHILE_BUSY
                && is_busy(&outcome)
            {
                std::thread::sleep(BETWEEN_TRIES.saturating_sub(began.elapsed()));
                self.again(Waiting {
                    id,
                    command,
                    tries: tries + 1,
                });
                continue;
            }
            if answers.send(Event::Finished { id, outcome }).is_err() {
                return;
            }
            context.request_repaint();
        }
    }
}

fn is_busy(outcome: &Result<Payload, String>) -> bool {
    outcome
        .as_ref()
        .is_err_and(|error| archivefs_core::says_library_is_busy(error))
}
