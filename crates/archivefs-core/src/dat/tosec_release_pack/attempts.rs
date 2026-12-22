//! Pack imports that did not end with the pack imported, and why.
//!
//! Every import is noted here before it reads anything, and the note goes
//! when the import is done. What is left says what happened, so the page can
//! show it with its reason, and the next start knows what to do:
//!
//! - interrupted (the program ended): done again at the next start;
//! - stopped by something that can pass (a full disk, a missing drive): tried
//!   once at each start;
//! - the pack itself is damaged or is no catalogue pack: only when the file
//!   has changed;
//! - cancelled by the person: only when they ask.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// An import that ended with the program this often is no longer started by
/// itself: it could be what ends the program.
pub const MAX_INTERRUPTIONS: u32 = 3;
const KEPT: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    /// Under way; found so at a start, it was interrupted.
    Running,
    /// Stopped by something outside the pack.
    Stopped,
    /// The pack cannot be imported as it is.
    Damaged,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportAttempt {
    pub source: PathBuf,
    /// Which file it was: path, size and time. `None` for a folder.
    #[serde(default)]
    pub file_key: Option<String>,
    /// Whether the import also ticks what suits the library.
    pub one_step: bool,
    pub state: AttemptState,
    #[serde(default)]
    pub reason: String,
    /// How many times in a row the program ended during it.
    #[serde(default)]
    pub interruptions: u32,
}

impl ImportAttempt {
    /// Whether a start does it again, for a file that is there now.
    fn due(&self, key_now: Option<&str>) -> bool {
        let changed = self.file_key.as_deref() != key_now;
        match self.state {
            AttemptState::Running => changed || self.interruptions < MAX_INTERRUPTIONS,
            AttemptState::Stopped => true,
            AttemptState::Damaged => changed,
            AttemptState::Cancelled => false,
        }
    }

    /// What the page says about it.
    pub fn text(&self) -> String {
        match self.state {
            AttemptState::Running if self.interruptions >= MAX_INTERRUPTIONS => format!(
                "Not imported: EmuWiz closed during this import {} times, so it no longer starts by itself.",
                self.interruptions
            ),
            AttemptState::Running => {
                "Not finished: EmuWiz was closed during this import. It is done again at the next start.".into()
            }
            AttemptState::Stopped => format!(
                "Not imported: {} EmuWiz tries again at the next start.",
                sentence(&self.reason)
            ),
            AttemptState::Damaged => format!(
                "Not imported: {} EmuWiz does not try this file again by itself unless it changes.",
                sentence(&self.reason)
            ),
            AttemptState::Cancelled => {
                "Not imported: you cancelled it. It does not start again by itself.".into()
            }
        }
    }

    /// What the button that imports it now says.
    pub fn button(&self) -> &'static str {
        if self.state == AttemptState::Cancelled {
            "Import now"
        } else {
            "Try again"
        }
    }
}

fn sentence(reason: &str) -> String {
    let reason = reason.trim();
    if reason.ends_with(['.', '!', '?']) {
        reason.to_string()
    } else {
        format!("{reason}.")
    }
}

/// Where the notes are: beside the saved packs.
pub fn attempts_path(packs_path: &Path) -> PathBuf {
    packs_path.with_file_name("pack_import_attempts.json")
}

/// Path, size and time of a file, in the form downloads are remembered by.
pub fn file_key(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok().filter(|meta| meta.is_file())?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_secs());
    Some(format!("{}|{}|{modified}", path.display(), meta.len()))
}

/// The notes. A missing or unreadable file is none: they only say what to
/// show and to do again.
pub fn load(packs_path: &Path) -> Vec<ImportAttempt> {
    std::fs::read_to_string(attempts_path(packs_path))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save(packs_path: &Path, attempts: &[ImportAttempt]) -> crate::Result<()> {
    let path = attempts_path(packs_path);
    if attempts.is_empty() && !path.exists() {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(attempts)
        .map_err(|error| crate::ArchiveFsError::Config(error.to_string()))?;
    crate::atomic_write_text(&path, &text)
}

/// Notes that `source` is being imported now. `by_itself`: a start does it
/// again, so an interruption before counts on.
pub fn begin(
    packs_path: &Path,
    source: &Path,
    one_step: bool,
    by_itself: bool,
) -> crate::Result<()> {
    let mut attempts = load(packs_path);
    let key = file_key(source);
    let interruptions = attempts
        .iter()
        .find(|one| {
            by_itself
                && one.source == source
                && one.file_key == key
                && one.state == AttemptState::Running
        })
        .map_or(0, |one| one.interruptions);
    attempts.retain(|one| one.source != source);
    attempts.push(ImportAttempt {
        source: source.to_path_buf(),
        file_key: key,
        one_step,
        state: AttemptState::Running,
        reason: String::new(),
        // Counted now: nothing can be written once the program has ended.
        interruptions: interruptions + 1,
    });
    let excess = attempts.len().saturating_sub(KEPT);
    attempts.drain(..excess);
    save(packs_path, &attempts)
}

/// Notes how the import of `source` ended; `None` when it is done.
pub fn end(
    packs_path: &Path,
    source: &Path,
    ended: Option<(AttemptState, String)>,
) -> crate::Result<()> {
    let mut attempts = load(packs_path);
    match ended {
        None => attempts.retain(|one| one.source != source),
        Some((state, reason)) => {
            for one in attempts.iter_mut().filter(|one| one.source == source) {
                one.state = state;
                one.reason = reason.clone();
                one.interruptions = 0;
            }
        }
    }
    save(packs_path, &attempts)
}

/// The import a start does again, if any. `is_there` says whether the file
/// or folder is there and answers.
pub fn due_at_start(packs_path: &Path, is_there: impl Fn(&Path) -> bool) -> Option<ImportAttempt> {
    load(packs_path)
        .into_iter()
        .rev()
        .find(|one| is_there(&one.source) && one.due(file_key(&one.source).as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_ending_has_its_own_rule_for_the_next_start() {
        let temp = tempfile::tempdir().unwrap();
        let packs = temp.path().join("packs.json");
        let zip = temp.path().join("pack.zip");
        std::fs::write(&zip, "one").unwrap();
        let due = || due_at_start(&packs, |path| path.exists()).is_some();
        let ends = |state, why: &str| {
            begin(&packs, &zip, true, false).unwrap();
            end(&packs, &zip, Some((state, why.into()))).unwrap();
            load(&packs).pop().unwrap()
        };
        assert!(!due(), "nothing is noted yet");
        assert!(!attempts_path(&packs).exists());

        let stopped = ends(AttemptState::Stopped, "the disk is full");
        assert!(due());
        assert!(stopped.text().contains("the disk is full."));
        assert_eq!(stopped.button(), "Try again");
        // Its drive is away: nothing to do, and it stays listed.
        assert!(due_at_start(&packs, |_| false).is_none());
        assert_eq!(load(&packs).len(), 1);

        let cancelled = ends(AttemptState::Cancelled, "");
        assert!(!due());
        assert_eq!(cancelled.button(), "Import now");

        let damaged = ends(AttemptState::Damaged, "it is no ZIP");
        assert!(!due());
        assert!(damaged.text().contains("it is no ZIP."));
        std::fs::write(&zip, "another file").unwrap();
        assert!(due(), "the file has changed");

        begin(&packs, &zip, true, false).unwrap();
        end(&packs, &zip, None).unwrap();
        assert!(load(&packs).is_empty());
        std::fs::write(attempts_path(&packs), "not json").unwrap();
        assert!(!due());
    }

    #[test]
    fn an_import_that_keeps_ending_the_program_stops_starting_by_itself() {
        let temp = tempfile::tempdir().unwrap();
        let packs = temp.path().join("packs.json");
        let zip = temp.path().join("pack.zip");
        std::fs::write(&zip, "one").unwrap();
        let due = || due_at_start(&packs, |path| path.exists()).is_some();
        begin(&packs, &zip, true, false).unwrap();
        for _ in 1..MAX_INTERRUPTIONS {
            assert!(due());
            begin(&packs, &zip, true, true).unwrap();
        }
        assert!(!due());
        assert!(load(&packs)[0].text().contains("3 times"));
        // The person can still ask, and that starts the count again.
        begin(&packs, &zip, true, false).unwrap();
        assert!(due());
    }
}
