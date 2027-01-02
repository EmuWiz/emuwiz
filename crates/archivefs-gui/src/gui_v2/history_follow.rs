//! What followed each rename (artwork, manuals, game lists, playlists, cheat
//! files), read for History away from the window.
//!
//! These records grow to hundreds of megabytes on a large library, so the
//! window never waits for them: History shows its entries at once, and
//! what followed is added when it has been read. A record that did not change
//! is kept, so reading the library again reads none of them again.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::rename_apply::RenameTransaction;
use archivefs_core::dat::rom_organisation::by_name_follow;
use archivefs_core::dat::rom_organisation::game_rename::rename_group_of;
use archivefs_core::dat::rom_organisation::playlist_follow::{self, PlaylistRecord};
use eframe::egui;

use super::history_view::{HistoryEntry, Source};

pub(super) const READING: &str = "Reading what followed each rename (artwork, game lists, playlists and cheat files). Everything else is here already.";
pub(super) const READING_FOR_UNDO: &str =
    "EmuWiz is still reading what followed this rename. Undo can be confirmed when it is done.";
pub(super) const NOT_KNOWN_FOR_UNDO: &str = "What followed this rename (artwork, manuals, game lists, playlists and cheat files) could not be read, so it cannot be listed here. Undo still puts it back where it can, and says what it could not.";
const NOT_READ: &str =
    "What followed each rename could not be read just now. Open History again to try once more.";

/// Size, time and number of a record file; `None` when there is none.
type Stamp = Option<(u64, i64, i64, u64)>;

/// What followed one entry.
#[derive(Clone, Debug, Default)]
struct Followed {
    playlists: Option<Arc<Result<PlaylistRecord, String>>>,
    by_name: Option<String>,
}

#[derive(Clone, Debug)]
struct Kept {
    steps: Vec<String>,
    stamps: Vec<Stamp>,
    followed: Followed,
}

type Records = HashMap<String, Kept>;

/// The records wanted: each entry's id with the steps it is made of.
#[derive(Clone, Debug, Default, PartialEq)]
struct Wanted {
    journals: PathBuf,
    entries: Vec<(String, Vec<String>)>,
}

#[derive(Default)]
pub(super) struct HistoryFollow {
    kept: Arc<Records>,
    /// Asked for and not read yet.
    wanted: Option<Wanted>,
    job: Option<Receiver<Records>>,
    failed: bool,
}

/// The entries with the steps whose records belong to them: the one row of a
/// bulk rename carries every step's, a step listed on its own only its own.
fn wanted(entries: &[HistoryEntry], renames: &[RenameTransaction], journals: &Path) -> Wanted {
    let mut groups: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut own: HashMap<&str, (&RenameTransaction, Option<String>)> = HashMap::new();
    for transaction in renames {
        let group = rename_group_of(transaction).map(|group| group.id);
        if let Some(id) = &group {
            groups
                .entry(id.clone())
                .or_default()
                .push(&transaction.transaction_id);
        }
        own.entry(&transaction.transaction_id)
            .or_insert((transaction, group));
    }
    let entries = entries
        .iter()
        .filter(|entry| entry.source == Source::CanonicalOrganisation)
        .filter_map(|entry| {
            let (step, group) = own.get(entry.transaction_id.as_str())?;
            let steps = group
                .as_ref()
                .filter(|_| entry.transaction.entries.len() > step.entries.len())
                .and_then(|id| groups.get(id))
                .map_or_else(
                    || vec![entry.transaction_id.clone()],
                    |steps| steps.iter().map(ToString::to_string).collect(),
                );
            Some((entry.transaction_id.clone(), steps))
        })
        .collect();
    Wanted {
        journals: journals.to_path_buf(),
        entries,
    }
}

fn stamps(folder: &Path, steps: &[String]) -> Vec<Stamp> {
    steps
        .iter()
        .flat_map(|id| ["json", "by-name"].map(|kind| folder.join(format!("{id}.{kind}"))))
        .map(|path| {
            let found = std::fs::metadata(path).ok()?;
            Some((found.len(), found.mtime(), found.mtime_nsec(), found.ino()))
        })
        .collect()
}

/// Reads what changed since `kept`; the rest is taken over as it is.
fn read(wanted: &Wanted, kept: &Records) -> Records {
    let folder = playlist_follow::record_folder(&wanted.journals);
    wanted
        .entries
        .iter()
        .map(|(id, steps)| {
            // Before reading: a record written meanwhile is read again.
            let stamps = stamps(&folder, steps);
            if let Some(known) = kept
                .get(id)
                .filter(|known| known.steps == *steps && known.stamps == stamps)
            {
                return (id.clone(), known.clone());
            }
            let mut events = Vec::new();
            let mut problem = None;
            for step in steps {
                match playlist_follow::load_record(&folder, step) {
                    Ok(Some(record)) => events.extend(record.events),
                    Ok(None) => {}
                    Err(why) => problem = Some(why),
                }
            }
            events.sort_by_key(|event| event.at_unix);
            let playlists = match problem {
                Some(why) => Some(Err(why)),
                None => (!events.is_empty()).then(|| {
                    Ok(PlaylistRecord {
                        version: 1,
                        history_id: id.clone(),
                        events,
                    })
                }),
            };
            let ids: Vec<&str> = steps.iter().map(String::as_str).collect();
            let followed = Followed {
                playlists: playlists.map(Arc::new),
                by_name: by_name_follow::account(&wanted.journals, &ids),
            };
            (
                id.clone(),
                Kept {
                    steps: steps.clone(),
                    stamps,
                    followed,
                },
            )
        })
        .collect()
}

impl HistoryFollow {
    /// The list was made again: what is known is shown at once, and the
    /// records are looked at again.
    pub(super) fn list_changed(
        &mut self,
        entries: &mut [HistoryEntry],
        renames: &[RenameTransaction],
        journals: &Path,
    ) {
        self.wanted = Some(wanted(entries, renames, journals));
        self.failed = false;
        self.attach(entries);
    }

    /// Whether what followed may be incomplete on the page.
    pub(super) fn reading(&self) -> bool {
        self.wanted.is_some() || self.job.is_some()
    }

    /// Whether what followed `entry` could not be read.
    pub(super) fn not_known(&self, entry: &HistoryEntry) -> bool {
        matches!(entry.playlists.as_deref(), Some(Err(_)))
            || (self.failed && !self.kept.contains_key(&entry.transaction_id))
    }

    fn attach(&self, entries: &mut [HistoryEntry]) {
        for entry in entries
            .iter_mut()
            .filter(|entry| entry.source == Source::CanonicalOrganisation)
        {
            if let Some(known) = self.kept.get(&entry.transaction_id) {
                entry.playlists = known.followed.playlists.clone();
                entry.by_name = known.followed.by_name.clone();
            }
        }
    }

    /// Takes what was read and starts what is still wanted: one reader at a
    /// time, however often the list is made again meanwhile.
    pub(super) fn poll(&mut self, context: &egui::Context, entries: &mut [HistoryEntry]) {
        if let Some(job) = &self.job {
            match job.try_recv() {
                Ok(records) => {
                    self.job = None;
                    self.kept = Arc::new(records);
                    self.attach(entries);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    self.failed = true;
                }
            }
        }
        let Some(wanted) = self.wanted.take() else {
            return;
        };
        let (sender, receiver) = channel();
        let (kept, context) = (Arc::clone(&self.kept), context.clone());
        let started = std::thread::Builder::new()
            .name("history-follow".into())
            .spawn(move || {
                let _ = sender.send(read(&wanted, &kept));
                drop(sender);
                context.request_repaint();
            });
        match started {
            Ok(_) => self.job = Some(receiver),
            Err(_) => self.failed = true,
        }
    }

    pub(super) fn show(&self, ui: &mut egui::Ui) {
        if self.reading() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.weak(READING);
            });
        } else if self.failed {
            ui.weak(NOT_READ);
        }
    }

    /// A reader that answers only when the test lets it.
    #[cfg(test)]
    pub(super) fn hold_for_test(&mut self) -> Box<dyn std::any::Any> {
        let (answer, waiting) = channel();
        self.job = Some(waiting);
        Box::new(answer)
    }

    #[cfg(test)]
    pub(super) fn forget_for_test(&mut self) {
        self.kept = Arc::default();
    }

    /// Reads at once, for tests that look at the finished list.
    #[cfg(test)]
    pub(super) fn finish(&mut self, entries: &mut [HistoryEntry]) {
        if let Some(wanted) = self.wanted.take() {
            self.kept = Arc::new(read(&wanted, &self.kept));
            self.attach(entries);
        }
    }
}

#[cfg(test)]
#[path = "history_follow_tests.rs"]
mod tests;
