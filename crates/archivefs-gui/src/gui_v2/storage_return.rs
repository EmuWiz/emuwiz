//! Storage that comes back: while the library holds games on storage that was
//! away or did not answer, that storage is asked again now and then, off the
//! window thread and through the storage gate (a mount still silent is not
//! waited on again). When one answers, the library is read again, as after
//! any other change, so its games stop being "on storage not connected"
//! without a restart. One question at a time; nothing is written.
//!
//! A drive that only sometimes answers in time would otherwise have the whole
//! library read again every few seconds: after a reload that ends with
//! storage away again, the next question waits twice as long (at most
//! [`LONGEST_WAIT`]), and back to [`FIRST_WAIT`] once all storage answers.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use archivefs_core::catalogue_health::{FolderFinding, FolderState};
use eframe::egui;

use super::library::Library;

/// How long after a load storage that is away is first asked again.
const FIRST_WAIT: Duration = Duration::from_secs(15);
/// The longest wait between two questions.
const LONGEST_WAIT: Duration = Duration::from_secs(300);

pub(super) struct StorageReturn {
    asking: Option<Receiver<bool>>,
    next: Option<Instant>,
    wait: Duration,
    /// The library was read again because storage answered; if storage is
    /// away again after that read, the wait grows.
    reloaded: bool,
    /// Storage answered, and the library is to be read again once no review
    /// a fresh library would throw away is open.
    wanted: bool,
}

impl Default for StorageReturn {
    fn default() -> Self {
        Self {
            asking: None,
            next: None,
            wait: FIRST_WAIT,
            reloaded: false,
            wanted: false,
        }
    }
}

fn is_away(finding: &FolderFinding) -> bool {
    matches!(
        finding.state,
        FolderState::Away | FolderState::NotResponding
    )
}

impl StorageReturn {
    /// True when the library should be read again now: storage that was away
    /// answers, nothing is loading, and no review a fresh library would throw
    /// away (missing games, duplicate results, a duplicate move) is open; the
    /// request is kept until it is closed.
    pub(super) fn reload_due(
        &mut self,
        context: &egui::Context,
        library: &Library,
        loading: bool,
        reviewing: bool,
    ) -> bool {
        if !self.wanted {
            self.wanted = self.take_reload(context, library, loading);
        }
        if self.wanted && !loading && !reviewing {
            self.wanted = false;
            return true;
        }
        false
    }

    /// True when storage the library holds as away now answers: the library
    /// should be read again. Asks only while nothing else is loading.
    pub(super) fn take_reload(
        &mut self,
        context: &egui::Context,
        library: &Library,
        loading: bool,
    ) -> bool {
        if loading {
            return false;
        }
        if !library
            .storage_findings
            .iter()
            .any(|(finding, _)| is_away(finding))
        {
            *self = Self::default();
            return false;
        }
        if std::mem::take(&mut self.reloaded) {
            // Read again, and storage is away again: wait longer this time.
            self.wait = (self.wait * 2).min(LONGEST_WAIT);
            self.next = None;
        }
        if let Some(asking) = &self.asking {
            let back = match asking.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Ok(back) => back,
                Err(TryRecvError::Disconnected) => false,
            };
            self.asking = None;
            self.next = Some(Instant::now() + self.wait);
            if back {
                log::debug!("gui_v2 library: storage that was away answers again");
                self.reloaded = true;
                // Renames that waited for this storage follow now, once.
                super::catch_up_follows_in_background();
            }
            return back;
        }
        let now = Instant::now();
        let due = *self.next.get_or_insert(now + self.wait);
        if now < due {
            context.request_repaint_after(due - now);
            return false;
        }
        // Only now, when a question starts: which storage is away.
        let away: Vec<FolderFinding> = library
            .storage_findings
            .iter()
            .map(|(finding, _)| finding)
            .filter(|finding| is_away(finding))
            .cloned()
            .collect();
        let (answer, asking) = channel();
        let waking = context.clone();
        let started = std::thread::Builder::new()
            .name("storage-return".into())
            .spawn(move || {
                let _ = answer.send(answers_again(&away, current_findings()));
                waking.request_repaint();
            });
        match started {
            Ok(_) => self.asking = Some(asking),
            Err(_) => self.next = Some(now + self.wait),
        }
        false
    }
}

/// The storage findings as they are now, every look through a gate of its
/// own; `None` when the library cannot be read.
fn current_findings() -> Option<Vec<FolderFinding>> {
    let database = archivefs_core::default_database_path()
        .and_then(archivefs_core::Database::open_read_only)
        .ok()?;
    let gate = archivefs_core::bounded_paths::PathGate::new();
    archivefs_core::catalogue_health::storage_findings(&database, &gate).ok()
}

/// Some folder that was away (or did not answer) is no longer found away or
/// silent at all: it answers again. Away and silent turning into each other
/// is no change worth reading the library for.
fn answers_again(away: &[FolderFinding], now: Option<Vec<FolderFinding>>) -> bool {
    now.is_some_and(|now| {
        away.iter().any(|was| {
            !now.iter()
                .any(|found| found.folder == was.folder && is_away(found))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(folder: &str, state: FolderState) -> FolderFinding {
        FolderFinding {
            folder: folder.into(),
            state,
        }
    }

    #[test]
    fn storage_counts_as_back_only_when_it_is_no_longer_away_or_silent() {
        let away = [finding("/drive/games", FolderState::NotResponding)];
        // Still silent, or the library could not be read: not back.
        assert!(!answers_again(&away, Some(away.to_vec())));
        assert!(!answers_again(&away, None));
        // Silent turning into away (or back) is no reason to read again.
        assert!(!answers_again(
            &away,
            Some(vec![finding("/drive/games", FolderState::Away)])
        ));
        // It answers: back, also when it is found but not confirmed.
        assert!(answers_again(&away, Some(Vec::new())));
        assert!(answers_again(
            &away,
            Some(vec![finding("/drive/games", FolderState::NotConfirmed)])
        ));
    }

    #[test]
    // `Library` has fields only its own module sets: built, then given findings.
    #[allow(clippy::field_reassign_with_default)]
    fn a_return_waits_while_a_review_is_open_and_then_reads_the_library() {
        let context = egui::Context::default();
        let mut library = Library::default();
        library.storage_findings = vec![(finding("/drive/games", FolderState::NotResponding), 3)];
        let mut back = StorageReturn {
            wanted: true,
            ..StorageReturn::default()
        };
        // Duplicate results (or a missing-games review) are open: kept.
        assert!(!back.reload_due(&context, &library, false, true));
        assert!(back.wanted);
        assert!(!back.reload_due(&context, &library, true, false));
        assert!(back.wanted);
        // Closed, nothing loading: read now, once.
        assert!(back.reload_due(&context, &library, false, false));
        assert!(!back.wanted);
        assert!(!back.reload_due(&context, &library, false, false));
    }

    #[test]
    fn nothing_is_asked_while_no_storage_is_away() {
        let context = egui::Context::default();
        let mut back = StorageReturn::default();
        assert!(!back.take_reload(&context, &Library::default(), false));
        assert!(back.asking.is_none() && back.next.is_none());
    }

    #[test]
    // `Library` has fields only its own module sets: built, then given findings.
    #[allow(clippy::field_reassign_with_default)]
    fn a_reload_that_ends_with_storage_away_again_waits_longer_up_to_five_minutes() {
        let context = egui::Context::default();
        let mut library = Library::default();
        library.storage_findings = vec![(
            finding("/drive-that-flips/games", FolderState::NotResponding),
            3,
        )];
        let mut back = StorageReturn::default();
        let mut waits = Vec::new();
        for _ in 0..7 {
            back.reloaded = true;
            assert!(!back.take_reload(&context, &library, false));
            waits.push(back.wait.as_secs());
        }
        assert_eq!(waits, [30, 60, 120, 240, 300, 300, 300]);
        // While a load runs nothing changes.
        back.reloaded = true;
        assert!(!back.take_reload(&context, &library, true));
        assert_eq!(back.wait, LONGEST_WAIT);
        // Once all storage answers, the next time starts at 15 s again.
        assert!(!back.take_reload(&context, &Library::default(), false));
        assert_eq!(back.wait, FIRST_WAIT);
        assert!(!back.reloaded);
    }
}
