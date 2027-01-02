//! Whether the file behind a shown result is still the one that was read,
//! asked now and then on a worker. Storage that stops answering must not
//! stop the window, so drawing only ever takes an answer that is there.
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(1);

/// The looks for one shown result. Start a new one for a new result.
#[derive(Default)]
pub(super) struct FileLook {
    /// A look under way. One that never comes back is not started again.
    answer: Option<Receiver<bool>>,
    next: Option<Instant>,
}

impl FileLook {
    /// True once a look found the file changed. `still_current` is run on a
    /// worker; `None` when there is nothing to ask at the moment.
    pub(super) fn changed<F>(&mut self, still_current: impl FnOnce() -> Option<F>) -> bool
    where
        F: FnOnce() -> bool + Send + 'static,
    {
        if let Some(answer) = &self.answer {
            let current = match answer.try_recv() {
                Ok(current) => current,
                Err(TryRecvError::Empty) => return false,
                // The look itself failed: nothing is known, look again later.
                Err(TryRecvError::Disconnected) => true,
            };
            self.answer = None;
            self.next = Some(Instant::now() + EVERY);
            return !current;
        }
        if self.next.is_none_or(|at| Instant::now() >= at)
            && let Some(look) = still_current()
        {
            let (sender, receiver) = mpsc::channel();
            self.answer = Some(receiver);
            crate::gui_v2::backend::spawn_worker(move || {
                let _ = sender.send(look());
            });
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_that_hangs_says_nothing_and_is_not_started_again() {
        let mut look = FileLook::default();
        let (answers, waits) = mpsc::channel::<bool>();
        assert!(!look.changed(|| Some(move || waits.recv().unwrap())));
        for _ in 0..3 {
            look.next = None;
            assert!(!look.changed(|| -> Option<fn() -> bool> { panic!("a second look") }));
        }
        // It answers after all.
        answers.send(false).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !look.changed(|| -> Option<fn() -> bool> { panic!("a second look") }) {
            assert!(Instant::now() < deadline, "the answer was not taken");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_unchanged_file_is_not_looked_at_again_at_once() {
        let mut look = FileLook::default();
        let (sender, receiver) = mpsc::channel();
        look.answer = Some(receiver);
        sender.send(true).unwrap();
        assert!(!look.changed(|| -> Option<fn() -> bool> { None }));
        assert!(!look.changed(|| -> Option<fn() -> bool> { panic!("looked again at once") }));
    }
}
