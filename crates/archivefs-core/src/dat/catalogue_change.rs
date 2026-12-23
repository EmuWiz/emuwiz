//! What a change of the catalogues did to the results: how many games were
//! newly verified, and how many lost their verified result.
//!
//! The verified games are noted before the change. Every later count of the
//! library compares game by game, so a game that is only checked again is
//! neither, and one gained never hides one lost.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::collection_counts::{Buckets, WaitingFor};
use crate::Result;

/// The games verified before the change.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Before {
    since_unix_seconds: u64,
    verified: Vec<i64>,
    /// The library had not been counted, so some of these may be saved as
    /// verified although their result did not hold any more.
    #[serde(default)]
    uncounted: bool,
}

/// What the last count found, for the note of the next change.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Counted {
    /// The change it compared with.
    since_unix_seconds: Option<u64>,
    /// Saved as verified, but the result does not hold now.
    outdated: Vec<i64>,
    /// Verified before that change and not checked again yet.
    waiting: Vec<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangeTally {
    pub since_unix_seconds: u64,
    pub newly_verified: usize,
    /// Verified before, and checked or without a catalogue now.
    pub lost: usize,
    /// Verified before; not checked again yet.
    pub to_recheck: usize,
    /// Verified before; the file cannot be reached to check it again.
    pub not_reachable: usize,
    /// Saved as verified, but the result does not hold. The library had not
    /// been counted before the change, so since when is not known.
    pub since_unknown: usize,
}

/// Compares game by game while the library is counted.
#[derive(Debug, Default)]
pub struct Compare {
    before: Option<(u64, HashSet<i64>)>,
    uncounted: bool,
    saved_as_verified: HashSet<i64>,
    outdated: Vec<i64>,
    waiting: Vec<i64>,
    tally: ChangeTally,
}

fn read<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write<T: Serialize>(path: &Path, what: &T) -> Result<()> {
    crate::atomic_write_text(path, &serde_json::to_string(what).unwrap_or_default())
}

/// Where the games verified before the change are noted, and what the last
/// count found.
pub fn paths() -> Result<(PathBuf, PathBuf)> {
    Ok((
        crate::app_dirs::data_path("verified_before_change.json")?,
        crate::app_dirs::data_path("last_count_games.json")?,
    ))
}

/// The games verified now, taken before the catalogues change and saved once
/// they have: a change that fails leaves the earlier note as it is.
#[derive(Debug)]
pub struct VerifiedNow(Before);

impl VerifiedNow {
    /// `counted` is what the last count wrote ([`Compare::finish`]). Games that
    /// still wait to be checked again after the change noted in `note` stay
    /// in: what becomes of them is not told yet.
    pub fn take(database: &Path, counted: &Path, note: &Path, now: u64) -> Result<Self> {
        let counted: Option<Counted> = read(counted);
        let uncounted = counted.is_none();
        let counted = counted.unwrap_or_default();
        let outdated: HashSet<i64> = counted.outdated.into_iter().collect();
        let mut verified: Vec<i64> = crate::Database::open_read_only(database)?
            .games_saved_as_verified()?
            .into_iter()
            .filter(|id| !outdated.contains(id))
            .collect();
        if let Some(before) = read::<Before>(note) {
            verified.extend(
                if counted.since_unix_seconds == Some(before.since_unix_seconds) {
                    counted.waiting
                } else {
                    // Not counted since: what became of them is not known.
                    before.verified
                },
            );
        }
        verified.sort_unstable();
        verified.dedup();
        Ok(Self(Before {
            since_unix_seconds: now,
            verified,
            uncounted,
        }))
    }

    pub fn save(&self, note: &Path) -> Result<()> {
        write(note, &self.0)
    }
}

impl Compare {
    pub fn start(database: &Path, note: &Path) -> Result<Self> {
        let before: Option<Before> = read(note);
        Ok(Self {
            uncounted: before.as_ref().is_some_and(|before| before.uncounted),
            before: before.map(|b| (b.since_unix_seconds, b.verified.into_iter().collect())),
            saved_as_verified: crate::Database::open_read_only(database)?
                .games_saved_as_verified()?
                .into_iter()
                .collect(),
            ..Default::default()
        })
    }

    /// One game of the count, with the parts that hold only that game.
    pub fn game(&mut self, id: i64, now: &Buckets) {
        if now.verified == 0 && self.saved_as_verified.contains(&id) {
            self.outdated.push(id);
        }
        let Some((_, before)) = &self.before else {
            return;
        };
        let tally = &mut self.tally;
        match (before.contains(&id), now.verified > 0) {
            (true, true) | (false, false) => {}
            (false, true) => tally.newly_verified += 1,
            (true, false)
                if now.needs_checking_again + now.ready_to_check + now.tried_again_later > 0 =>
            {
                tally.to_recheck += 1;
                self.waiting.push(id);
            }
            (true, false)
                if now.file_moved > 0
                    || now.waiting.contains_key(&WaitingFor::FileAccess)
                    || now.waiting.contains_key(&WaitingFor::NetworkStorage) =>
            {
                tally.not_reachable += 1;
                self.waiting.push(id);
            }
            (true, false) if self.uncounted && self.saved_as_verified.contains(&id) => {
                tally.since_unknown += 1;
            }
            (true, false) => tally.lost += 1,
        }
    }

    /// The result, `None` when no change was noted.
    pub fn finish(self, counted: &Path) -> Result<Option<ChangeTally>> {
        let since_unix_seconds = self.before.map(|(since, _)| since);
        write(
            counted,
            &Counted {
                since_unix_seconds,
                outdated: self.outdated,
                waiting: self.waiting,
            },
        )?;
        Ok(since_unix_seconds.map(|since_unix_seconds| ChangeTally {
            since_unix_seconds,
            ..self.tally
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_gained_never_hides_one_lost() {
        let verified = Buckets {
            verified: 1,
            ..Default::default()
        };
        let no_match = Buckets {
            checked_no_match: 1,
            ..Default::default()
        };
        let again = Buckets {
            needs_checking_again: 1,
            ..Default::default()
        };
        let away = Buckets {
            waiting: [(WaitingFor::FileAccess, 1)].into(),
            ..Default::default()
        };
        let mut compare = Compare {
            before: Some((7, [1, 2, 3, 4].into())),
            saved_as_verified: [1, 2].into(),
            ..Default::default()
        };
        compare.game(1, &verified);
        compare.game(2, &no_match);
        compare.game(3, &again);
        compare.game(4, &away);
        compare.game(5, &verified);
        compare.game(6, &no_match);
        let folder = tempfile::tempdir().unwrap();
        let outdated = folder.path().join("outdated.json");
        assert_eq!(
            compare.finish(&outdated).unwrap(),
            Some(ChangeTally {
                since_unix_seconds: 7,
                newly_verified: 1,
                lost: 1,
                to_recheck: 1,
                not_reachable: 1,
                since_unknown: 0,
            })
        );
        assert_eq!(
            read::<Counted>(&outdated),
            Some(Counted {
                since_unix_seconds: Some(7),
                outdated: vec![2],
                waiting: vec![3, 4],
            })
        );
        let nothing_noted = Compare::default().finish(&outdated).unwrap();
        assert_eq!(nothing_noted, None);
    }

    /// On a copy of the owner's library 286 saved results had lapsed long
    /// before; using a pack before the first count called them lost.
    #[test]
    fn a_result_that_lapsed_before_an_uncounted_change_is_not_called_lost() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        let (database, counted, note) = (at("library.sqlite3"), at("counted"), at("note"));
        crate::Database::open_or_create(&database).unwrap();
        let take = || VerifiedNow::take(&database, &counted, &note, 7).unwrap();
        // dev.10.4 writes no such file, and before the first count ends there
        // is none either.
        assert!(take().0.uncounted);
        take().save(&note).unwrap();
        assert!(Compare::start(&database, &note).unwrap().uncounted);
        write(&counted, &Counted::default()).unwrap();
        assert!(!take().0.uncounted);

        let tally = |uncounted| {
            let mut compare = Compare {
                before: Some((7, [1, 2].into())),
                uncounted,
                // 2 was checked again since, without a match: really lost.
                saved_as_verified: [1].into(),
                ..Default::default()
            };
            let no_match = Buckets {
                checked_no_match: 1,
                ..Default::default()
            };
            compare.game(1, &no_match);
            compare.game(2, &no_match);
            (compare.tally.lost, compare.tally.since_unknown)
        };
        assert_eq!(tally(false), (2, 0));
        assert_eq!(tally(true), (1, 1));
    }

    #[test]
    fn a_second_change_keeps_the_games_that_still_wait_after_the_first() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        let (database, counted, note) = (at("library.sqlite3"), at("counted"), at("note"));
        crate::Database::open_or_create(&database).unwrap();
        let first = Before {
            since_unix_seconds: 7,
            verified: vec![1, 2, 3],
            uncounted: false,
        };
        write(&note, &first).unwrap();
        let noted = |since| {
            write(
                &counted,
                &Counted {
                    since_unix_seconds: Some(since),
                    waiting: vec![3],
                    ..Default::default()
                },
            )
            .unwrap();
            VerifiedNow::take(&database, &counted, &note, 9).unwrap()
        };
        assert_eq!(noted(7).0.verified, [3], "1 and 2 were told");
        let second = noted(5);
        assert_eq!(second.0.verified, [1, 2, 3], "nothing was counted since");
        // Until the change is made, the first note stands.
        assert_eq!(read::<Before>(&note).unwrap().since_unix_seconds, 7);
        second.save(&note).unwrap();
        assert_eq!(read::<Before>(&note).unwrap().since_unix_seconds, 9);
    }
}
