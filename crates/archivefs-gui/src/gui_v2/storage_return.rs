//! Storage that comes back: while the library holds games on storage that was
//! away or did not answer, that storage is asked again now and then, off the
//! window thread and through the storage gate (a mount still silent is not
//! waited on again). When one answers, the library is read again, as after
//! any other change, so its games stop being "on storage not connected"
//! without a restart. One question at a time; nothing is written.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use archivefs_core::catalogue_health::{FolderFinding, FolderState};
use eframe::egui;

use super::library::Library;

/// How often storage that is away is asked again.
const AGAIN_AFTER: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(super) struct StorageReturn {
    asking: Option<Receiver<bool>>,
    next: Option<Instant>,
}

impl StorageReturn {
    /// True when storage the library holds as away now answers: the library
    /// should be read again. Asks again only while nothing else is loading.
    pub(super) fn take_reload(
        &mut self,
        context: &egui::Context,
        library: &Library,
        loading: bool,
    ) -> bool {
        let away: Vec<FolderFinding> = library
            .storage_findings
            .iter()
            .map(|(finding, _)| finding)
            .filter(|finding| {
                matches!(
                    finding.state,
                    FolderState::Away | FolderState::NotResponding
                )
            })
            .cloned()
            .collect();
        if away.is_empty() {
            *self = Self::default();
            return false;
        }
        if let Some(asking) = &self.asking {
            match asking.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Ok(back) => {
                    self.asking = None;
                    self.next = Some(Instant::now() + AGAIN_AFTER);
                    if back {
                        log::debug!("gui_v2 library: storage that was away answers again");
                    }
                    return back;
                }
                Err(TryRecvError::Disconnected) => {
                    self.asking = None;
                    self.next = Some(Instant::now() + AGAIN_AFTER);
                    return false;
                }
            }
        }
        let now = Instant::now();
        let due = *self.next.get_or_insert(now + AGAIN_AFTER);
        if loading || now < due {
            context.request_repaint_after(due.saturating_duration_since(now).max(AGAIN_AFTER / 3));
            return false;
        }
        let (answer, asking) = channel();
        let waking = context.clone();
        let started = std::thread::Builder::new()
            .name("storage-return".into())
            .spawn(move || {
                let _ = answer.send(answers_again(&away, current_findings()));
                waking.request_repaint();
            });
        if started.is_ok() {
            self.asking = Some(asking);
        } else {
            self.next = Some(now + AGAIN_AFTER);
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

/// Some storage that was away (or did not answer) is no longer found so:
/// it answers again.
fn answers_again(away: &[FolderFinding], now: Option<Vec<FolderFinding>>) -> bool {
    now.is_some_and(|now| away.iter().any(|finding| !now.contains(finding)))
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
    fn storage_counts_as_back_only_when_a_finding_has_gone() {
        let away = [finding("/drive/games", FolderState::NotResponding)];
        // Still silent, or the library could not be read: not back.
        assert!(!answers_again(&away, Some(away.to_vec())));
        assert!(!answers_again(&away, None));
        // It answers: back.
        assert!(answers_again(&away, Some(Vec::new())));
        // Found differently (now away rather than silent): read again too.
        assert!(answers_again(
            &away,
            Some(vec![finding("/drive/games", FolderState::Away)])
        ));
    }

    #[test]
    fn nothing_is_asked_while_no_storage_is_away() {
        let context = egui::Context::default();
        let mut back = StorageReturn::default();
        assert!(!back.take_reload(&context, &Library::default(), false));
        assert!(back.asking.is_none() && back.next.is_none());
    }
}
