//! What a picture repair left as it is, from History alone.
//!
//! After a repair a step's follow record holds a done event whose `skipped`
//! lists the files it did not handle, each with one of four fixed reasons
//! ([`Left`]). Those are left on purpose: they are not a pending update, hold
//! no mark and block nothing, and they are listed for as long as the files
//! are there. Anything else in `skipped` (a move that failed, a file that
//! could not be read) is not one of those: it stays a warning.
//!
//! Reading the records touches no game drive; [`StepLeft::still_there`] and
//! [`StepLeft::put_right`] look at files and belong on a worker.

use super::playlist_follow::{PlaylistEvent, Target, events_of, record_folder};
use std::path::{Path, PathBuf};

/// Why a file was left as it is. The recorded words are fixed: the repair
/// writes them and this reads them back, so neither matches other text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Left {
    /// Its name is also the name of a game that was not renamed.
    SharedName,
    /// A different picture has the name.
    Conflict,
    /// Matched by file name only: not ticked.
    NotMatched,
    /// Whose picture it is could not be told.
    Unresolved,
}

impl Left {
    pub const ALL: [Left; 4] = [
        Self::SharedName,
        Self::Conflict,
        Self::NotMatched,
        Self::Unresolved,
    ];

    /// The words written in the record.
    #[must_use]
    pub const fn recorded(self) -> &'static str {
        match self {
            Self::SharedName => "its name is also the name of a game that was not renamed",
            Self::Conflict => "a different picture has the name",
            Self::NotMatched => "matched by file name only",
            Self::Unresolved => "whose picture it is could not be told",
        }
    }

    /// The reason a record holds, if it is one of the four.
    #[must_use]
    pub fn from_recorded(words: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|one| one.recorded() == words)
    }
}

/// The follow's own words for a name another file or game held.
pub(super) fn a_name_clash(said: &str) -> bool {
    said == "two renamed games share this name"
        || said.ends_with(" shares the name")
        || said.contains(" already exists and was kept")
}

/// The first of `skipped` that failed for a reason of its own: neither left on
/// purpose nor a name clash, and not known to be gone from a folder that can
/// be looked in.
pub(super) fn first_failure(skipped: &[(PathBuf, String)]) -> Option<&(PathBuf, String)> {
    skipped.iter().find(|(file, why)| {
        let gone = std::fs::symlink_metadata(file)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            && file.parent().is_some_and(Path::is_dir);
        Left::from_recorded(why).is_none() && !a_name_clash(why) && !gone
    })
}

/// What one rename's latest done picture follow left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepLeft {
    /// The rename's History id.
    pub id: String,
    /// Left on purpose, with why.
    pub left: Vec<(PathBuf, Left)>,
    /// Not left on purpose (any other reason): a warning, or still waiting for
    /// the repair. Each with the words recorded.
    pub other: Vec<(PathBuf, String)>,
    /// The files the repair put right: those its earlier event skipped that
    /// the later one does not (found in `<id>.repaired`, when it is there).
    pub handled: Vec<PathBuf>,
}

impl StepLeft {
    /// Count of files left for one reason.
    #[must_use]
    pub fn count(&self, why: Left) -> usize {
        self.left.iter().filter(|(_, one)| *one == why).count()
    }

    /// The same, keeping only what is still at its place now. Looks at files.
    #[must_use]
    pub fn still_there(&self) -> Self {
        // Only a file that is really gone is dropped: a folder that does not
        // answer or cannot be read says nothing about the file in it.
        let there = |file: &Path| {
            std::fs::symlink_metadata(file).map_or_else(
                |error| error.kind() != std::io::ErrorKind::NotFound,
                |_| true,
            )
        };
        Self {
            id: self.id.clone(),
            left: self
                .left
                .iter()
                .filter(|(file, _)| there(file))
                .cloned()
                .collect(),
            other: self
                .other
                .iter()
                .filter(|(file, _)| there(file))
                .cloned()
                .collect(),
            handled: self.handled.clone(),
        }
    }

    /// How many of `handled` are no longer at the name they were skipped
    /// under. Looks at files.
    #[must_use]
    pub fn put_right(&self) -> usize {
        self.handled
            .iter()
            .filter(|file| {
                std::fs::symlink_metadata(file)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            })
            .count()
    }
}

/// The latest done picture follow of a step, as what it left. `None`: no such
/// event, or it left nothing. History only; no file is looked at.
#[must_use]
pub fn left_of_step(journal_dir: &Path, id: &str) -> Option<StepLeft> {
    let events = events_of(journal_dir, id);
    let latest = events
        .iter()
        .rev()
        .find(|event| event.target == Target::RomMedia && !event.planned)?;
    if latest.skipped.is_empty() {
        return None;
    }
    let mut step = StepLeft {
        id: id.to_string(),
        ..Default::default()
    };
    for (file, why) in &latest.skipped {
        match Left::from_recorded(why) {
            Some(why) => step.left.push((file.clone(), why)),
            None => step.other.push((file.clone(), why.clone())),
        }
    }
    let kept: std::collections::BTreeSet<&PathBuf> =
        latest.skipped.iter().map(|(file, _)| file).collect();
    step.handled = repaired_event(journal_dir, id)
        .into_iter()
        .flat_map(|event| event.skipped)
        .map(|(file, _)| file)
        .filter(|file| !kept.contains(file))
        .collect();
    Some(step)
}

/// Every step of `ids` that has anything left. History only.
#[must_use]
pub fn left_of_all(journal_dir: &Path, ids: &[String]) -> Vec<StepLeft> {
    ids.iter()
        .filter_map(|id| left_of_step(journal_dir, id))
        .collect()
}

/// The event the repair kept when it replaced a step's: `<id>.repaired` beside
/// the record. Absent for a step never repaired, or unreadable.
fn repaired_event(journal_dir: &Path, id: &str) -> Option<PlaylistEvent> {
    let safe = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let path = record_folder(journal_dir).join(format!("{id}.repaired"));
    let bytes = if safe {
        std::fs::read(path).ok()?
    } else {
        return None;
    };
    serde_json::from_slice(&bytes).ok()
}
