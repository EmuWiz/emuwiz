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
}

/// Compares game by game while the library is counted.
#[derive(Debug, Default)]
pub struct Compare {
    before: Option<(u64, HashSet<i64>)>,
    saved_as_verified: HashSet<i64>,
    /// Saved as verified, but the result does not hold now.
    outdated: Vec<i64>,
    tally: ChangeTally,
}

fn read<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write<T: Serialize>(path: &Path, what: &T) -> Result<()> {
    crate::atomic_write_text(path, &serde_json::to_string(what).unwrap_or_default())
}

/// Where the games verified before the change are noted, and the saved results
/// that no longer hold.
pub fn paths() -> Result<(PathBuf, PathBuf)> {
    Ok((
        crate::app_dirs::data_path("verified_before_change.json")?,
        crate::app_dirs::data_path("outdated_results.json")?,
    ))
}

/// Notes the games verified now, before the catalogues change. `outdated` is
/// what the last count wrote ([`Compare::finish`]).
pub fn note_before(database: &Path, outdated: &Path, note: &Path, now: u64) -> Result<usize> {
    let outdated: HashSet<i64> = read(outdated).unwrap_or_default();
    let mut verified: Vec<i64> = crate::Database::open_read_only(database)?
        .games_saved_as_verified()?
        .into_iter()
        .filter(|id| !outdated.contains(id))
        .collect();
    verified.sort_unstable();
    let count = verified.len();
    write(
        note,
        &Before {
            since_unix_seconds: now,
            verified,
        },
    )?;
    Ok(count)
}

impl Compare {
    pub fn start(database: &Path, note: &Path) -> Result<Self> {
        let before: Option<Before> = read(note);
        Ok(Self {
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
            (true, false) if now.needs_checking_again + now.ready_to_check > 0 => {
                tally.to_recheck += 1;
            }
            (true, false)
                if now.file_moved > 0
                    || now.waiting.contains_key(&WaitingFor::FileAccess)
                    || now.waiting.contains_key(&WaitingFor::NetworkStorage) =>
            {
                tally.not_reachable += 1;
            }
            (true, false) => tally.lost += 1,
        }
    }

    /// The result, `None` when no change was noted.
    pub fn finish(self, outdated: &Path) -> Result<Option<ChangeTally>> {
        write(outdated, &self.outdated)?;
        Ok(self.before.map(|(since_unix_seconds, _)| ChangeTally {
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
            })
        );
        assert_eq!(read::<Vec<i64>>(&outdated), Some(vec![2]));
        let nothing_noted = Compare::default().finish(&outdated).unwrap();
        assert_eq!(nothing_noted, None);
    }
}
