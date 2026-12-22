//! Size and time of every catalogue file in the list, for the page to show.
//!
//! Looking at thousands of files in every frame made the page stand still. A
//! long list is looked at beside the window every few seconds; until a file
//! has been looked at, the page shows what its last check recorded.

use archivefs_core::dat::sources::recognition::{FileNow, Recogniser, Recognition};
use archivefs_core::dat::sources::{DatSourceEntry, DatSourceRegistry};
use archivefs_core::source_availability::{Bounded, FileFacts, StorageWatch};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

/// Lists up to this long are looked at in the frame itself, as a change on a
/// local disk is then seen at once.
const AT_ONCE: usize = 200;
const LOOK_EVERY: Duration = Duration::from_secs(5);

type Look = Option<Bounded<FileFacts>>;
type Looks = HashMap<PathBuf, Look>;

#[derive(Default)]
pub(super) struct FileLooks {
    held: Looks,
    at: Option<Instant>,
    looking: Option<Receiver<Looks>>,
    /// The list changed while it was being looked at.
    again: bool,
    recogniser: RefCell<Recogniser>,
}

impl FileLooks {
    /// Takes up what was seen and looks again when it is time. Returns whether
    /// a look is under way, so the page has to be drawn again for it.
    pub(super) fn poll(
        &mut self,
        storage: &StorageWatch,
        list: &DatSourceRegistry,
        changed: bool,
    ) -> bool {
        if list.entries().len() <= AT_ONCE {
            return false;
        }
        self.again |= changed;
        if let Some(looking) = &self.looking {
            match looking.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Ok(held) => self.held = held,
                Err(TryRecvError::Disconnected) => {}
            }
            self.looking = None;
            self.at = Some(Instant::now());
        }
        let due = self.again
            || self.at.is_none_or(|at| at.elapsed() >= LOOK_EVERY)
            || self.held.len() < list.entries().len() && !self.knows_all(list);
        if !due {
            return false;
        }
        self.again = false;
        let paths: Vec<PathBuf> = list.entries().iter().map(|e| e.path.clone()).collect();
        let storage = storage.clone();
        let (answer, looking) = channel();
        let started = std::thread::Builder::new()
            .name("catalogue-file-looks".into())
            .spawn(move || {
                let looks = paths
                    .into_iter()
                    .map(|path| {
                        let look = storage.stat_shown(&path, true).known();
                        (path, look)
                    })
                    .collect();
                let _ = answer.send(looks);
            });
        match started {
            Ok(_) => {
                self.looking = Some(looking);
                true
            }
            Err(_) => {
                self.at = Some(Instant::now());
                false
            }
        }
    }

    fn knows_all(&self, list: &DatSourceRegistry) -> bool {
        list.entries()
            .iter()
            .all(|entry| self.held.contains_key(&entry.path))
    }

    /// `None` until the file has been looked at. Never waits.
    pub(super) fn look(
        &self,
        storage: &StorageWatch,
        list: &DatSourceRegistry,
        entry: &DatSourceEntry,
    ) -> Look {
        if list.entries().len() <= AT_ONCE {
            storage.stat_shown(&entry.path, true).known()
        } else {
            self.held.get(&entry.path).cloned().flatten()
        }
    }

    pub(super) fn recognition(
        &self,
        storage: &StorageWatch,
        list: &DatSourceRegistry,
    ) -> Recognition {
        self.recogniser.borrow_mut().recognise(list, |entry| {
            match self.look(storage, list, entry) {
                Some(Bounded::Answered(facts)) => FileNow::Seen(facts.size, facts.modified),
                Some(Bounded::Absent | Bounded::Unreadable(_)) => FileNow::Gone,
                _ => FileNow::NotLookedAt,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::sources::DatSourceKind;

    #[test]
    fn a_long_list_is_looked_at_beside_the_window() {
        let folder = tempfile::tempdir().unwrap();
        let mut list = DatSourceRegistry::new();
        for number in 0..=AT_ONCE {
            let path = folder.path().join(format!("{number}.dat"));
            std::fs::write(&path, "x").unwrap();
            let name = number.to_string();
            list.add(DatSourceEntry::new(
                name.clone(),
                name,
                path,
                DatSourceKind::File,
            ))
            .unwrap();
        }
        let storage = StorageWatch::shared().clone();
        let first = list.entries()[0].clone();
        let mut looks = FileLooks::default();
        assert!(
            looks.look(&storage, &list, &first).is_none(),
            "nothing is looked at by the window itself"
        );
        let settle = |looks: &mut FileLooks, changed: bool| {
            assert!(looks.poll(&storage, &list, changed), "a look was started");
            while looks.poll(&storage, &list, false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        settle(&mut looks, false);
        assert!(matches!(
            looks.look(&storage, &list, &first),
            Some(Bounded::Answered(facts)) if facts.size == 1
        ));

        std::fs::remove_file(&first.path).unwrap();
        settle(&mut looks, true);
        assert_eq!(looks.look(&storage, &list, &first), Some(Bounded::Absent));
    }
}
