//! Size and time of every catalogue file in the list, for the page to show.
//!
//! Looking at thousands of files in every frame made the page stand still. A
//! long list is looked at beside the window every few seconds; until a file
//! has been looked at, the page shows what its last check recorded. This goes
//! on whatever page of EmuWiz is open, as others tell about the same files.

use archivefs_core::dat::sources::recognition::{FileNow, Recogniser, Recognition};
use archivefs_core::dat::sources::{DatSourceEntry, DatSourceRegistry};
use archivefs_core::source_availability::{Bounded, FileFacts, StorageWatch};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

/// Lists up to this long are looked at in the frame itself, as a change on a
/// local disk is then seen at once.
const AT_ONCE: usize = 200;
/// Whether the files of this list are looked at beside the window.
pub(super) fn is_long(list: &DatSourceRegistry) -> bool {
    list.entries().len() > AT_ONCE
}

const LOOK_EVERY: Duration = Duration::from_secs(5);
/// Work on the list tells of a change many times a second.
const AFTER_A_CHANGE: Duration = Duration::from_secs(1);

type Look = Option<Bounded<FileFacts>>;
type Looks = HashMap<PathBuf, Look>;

#[derive(Default)]
pub(super) struct FileLooks {
    held: Looks,
    /// When that look was begun, in seconds of the clock.
    held_since: u64,
    /// How often something else was seen than before.
    changes: u64,
    /// The list all files of which were asked for.
    asked_for: Option<u64>,
    at: Option<Instant>,
    looking: Option<(u64, Receiver<Looks>)>,
    /// Somebody was told about the files since the last look was begun.
    read: Cell<bool>,
    /// The list changed while it was being looked at.
    again: bool,
    recogniser: RefCell<Recogniser>,
}

impl FileLooks {
    pub(super) fn changes(&self) -> u64 {
        self.changes
    }

    /// A look is under way or about to be, for something that is shown: it has
    /// to be drawn again then.
    pub(super) fn is_looking(&self) -> bool {
        self.looking.is_some() || self.again && self.read.get()
    }

    /// Something of the files is shown. Only then are they looked at more than
    /// once.
    pub(super) fn is_read(&self) {
        self.read.set(true);
    }

    /// The file was checked after it was looked at, so the look is of an older
    /// one. A check in the future is of a clock that was set back.
    fn older_than_check(&self, entry: &DatSourceEntry) -> bool {
        entry
            .health
            .last_validated_unix_seconds
            .is_some_and(|checked| {
                checked >= self.held_since && checked <= super::now_unix_seconds()
            })
    }

    /// Takes up what was seen, of the list and of the files in `also`, and
    /// looks again when it is time.
    pub(super) fn poll(
        &mut self,
        storage: &StorageWatch,
        list: &DatSourceRegistry,
        also: Vec<PathBuf>,
        changed: bool,
    ) {
        if !is_long(list) {
            return;
        }
        self.again |= changed;
        if let Some((begun, looking)) = &self.looking {
            match looking.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(held) => {
                    if held != self.held
                        || list
                            .entries()
                            .iter()
                            .any(|entry| self.older_than_check(entry))
                    {
                        self.changes += 1;
                    }
                    self.held = held;
                    self.held_since = *begun;
                }
                Err(TryRecvError::Disconnected) => {}
            }
            self.looking = None;
            self.at = Some(Instant::now());
        }
        let since = self.at.map(|at| at.elapsed());
        let wait = if self.again {
            AFTER_A_CHANGE
        } else {
            LOOK_EVERY
        };
        let due = since.is_none_or(|since| self.read.get() && since >= wait)
            || self.asked_for != Some(list.revision()) && !self.knows_all(list);
        if !due {
            return;
        }
        self.again = false;
        self.read.set(false);
        self.asked_for = Some(list.revision());
        let listed = list.entries().iter().map(|entry| entry.path.clone());
        let paths: Vec<PathBuf> = listed.chain(also).collect();
        let storage = storage.clone();
        let begun = super::now_unix_seconds();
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
            Ok(_) => self.looking = Some((begun, looking)),
            Err(_) => self.at = Some(Instant::now()),
        }
    }

    fn knows_all(&self, list: &DatSourceRegistry) -> bool {
        list.entries()
            .iter()
            .all(|entry| self.held.contains_key(&entry.path))
    }

    /// `None` until the file, as it was last checked or later, has been looked
    /// at. Never waits.
    pub(super) fn look(
        &self,
        storage: &StorageWatch,
        list: &DatSourceRegistry,
        entry: &DatSourceEntry,
    ) -> Look {
        if !is_long(list) {
            storage.stat_shown(&entry.path, true).known()
        } else {
            self.held
                .get(&entry.path)
                .filter(|_| !self.older_than_check(entry))
                .cloned()
                .flatten()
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
        let settle = |looks: &mut FileLooks, list: &DatSourceRegistry, changed: bool| {
            let last = looks.at;
            looks.is_read();
            looks.poll(&storage, list, Vec::new(), changed);
            while looks.is_looking() {
                std::thread::sleep(Duration::from_millis(5));
                looks.poll(&storage, list, Vec::new(), false);
            }
            assert!(looks.at != last, "nobody looked");
        };
        settle(&mut looks, &list, false);
        assert_eq!(looks.changes(), 1);
        settle(&mut looks, &list, true);
        assert_eq!(looks.changes(), 1, "the same was seen");
        assert!(matches!(
            looks.look(&storage, &list, &first),
            Some(Bounded::Answered(facts)) if facts.size == 1
        ));

        std::fs::remove_file(&first.path).unwrap();
        settle(&mut looks, &list, true);
        assert_eq!(looks.look(&storage, &list, &first), Some(Bounded::Absent));

        // A check that was made after the look knows better, until the next.
        let entry = list.get_mut(&first.id).unwrap();
        entry.health.last_validated_unix_seconds = Some(looks.held_since);
        let checked = entry.clone();
        assert_eq!(looks.look(&storage, &list, &checked), None);
        let changes = looks.changes();
        while looks.held_since <= checked.health.last_validated_unix_seconds.unwrap() {
            settle(&mut looks, &list, true);
        }
        assert!(looks.changes() > changes, "shown, though the same was seen");
        assert_eq!(looks.look(&storage, &list, &checked), Some(Bounded::Absent));

        // While nothing shows them they are left alone, whatever happens.
        looks.at = Instant::now().checked_sub(LOOK_EVERY);
        looks.poll(&storage, &list, Vec::new(), false);
        looks.poll(&storage, &list, Vec::new(), true);
        assert!(!looks.is_looking());
        looks.is_read();
        looks.poll(&storage, &list, Vec::new(), false);
        assert!(looks.is_looking());
    }
}
