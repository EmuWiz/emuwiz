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
//!
//! An import whose pack is registered but whose catalogues are not prepared
//! yet keeps its note with that pack, and the next start prepares them.
//!
//! While "Add compatible catalogues automatically" is off, a start does only
//! those again that the person began. The others stay on the page.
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
    /// Found in Downloads: an earlier EmuWiz began with it, before it kept
    /// notes, and its pack is not here.
    NotImported,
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
    /// The pack is registered under this id; its catalogues are not prepared.
    #[serde(default)]
    pub pack_id: Option<String>,
    /// The person began it; otherwise EmuWiz found it in Downloads. Not known
    /// for a note of an earlier EmuWiz, which then counts as not asked for.
    #[serde(default)]
    pub asked: bool,
}

/// Said where only that switch lets a start carry on.
const IF_AUTOMATIC: &str = " if \u{201c}Add compatible catalogues automatically\u{201d} is on";

impl ImportAttempt {
    fn condition(&self) -> &'static str {
        if self.asked { "" } else { IF_AUTOMATIC }
    }

    /// Whether a start does it again, for a file that is there now.
    fn due(&self, key_now: Option<&str>) -> bool {
        let changed = self.file_key.as_deref() != key_now;
        match self.state {
            AttemptState::Running => changed || self.interruptions < MAX_INTERRUPTIONS,
            AttemptState::Stopped => true,
            AttemptState::Damaged => changed,
            AttemptState::Cancelled | AttemptState::NotImported => false,
        }
    }

    /// What the page says about it.
    pub fn text(&self) -> String {
        if self.pack_id.is_some() && self.interruptions >= MAX_INTERRUPTIONS {
            return format!(
                "Imported, but EmuWiz closed {} times while preparing its catalogues, so it no longer carries on by itself.",
                self.interruptions
            );
        }
        if self.pack_id.is_some() {
            let why = match self.reason.trim() {
                "" => "EmuWiz was closed before that was done.".to_string(),
                reason => sentence(reason),
            };
            return format!(
                "Imported, but its catalogues are not ready to use yet: {why} EmuWiz carries on at the next start{}.",
                self.condition()
            );
        }
        match self.state {
            AttemptState::Running if self.interruptions >= MAX_INTERRUPTIONS => format!(
                "Not imported: EmuWiz closed during this import {} times, so it no longer starts by itself.",
                self.interruptions
            ),
            AttemptState::Running => format!(
                "Not finished: EmuWiz was closed during this import. It is done again at the next start{}.",
                self.condition()
            ),
            AttemptState::Stopped => format!(
                "Not imported: {} EmuWiz tries again at the next start{}.",
                sentence(&self.reason),
                self.condition()
            ),
            AttemptState::Damaged => format!(
                "Not imported: {} EmuWiz does not try this file again by itself unless it changes.",
                sentence(&self.reason)
            ),
            AttemptState::Cancelled => {
                "Not imported: you cancelled it. It does not start again by itself.".into()
            }
            AttemptState::NotImported => "Not imported yet. It is in your Downloads folder.".into(),
        }
    }

    /// What the button that imports it now says.
    pub fn button(&self) -> &'static str {
        if matches!(
            self.state,
            AttemptState::Cancelled | AttemptState::NotImported
        ) {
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

/// Notes that `source` is being imported now. `key` is its [`file_key`],
/// `None` when it cannot be read now. `by_itself`: a start does it again, so
/// an interruption before counts on.
pub fn begin(
    packs_path: &Path,
    source: &Path,
    key: Option<String>,
    one_step: bool,
    by_itself: bool,
) -> crate::Result<()> {
    let mut attempts = load(packs_path);
    let earlier = attempts.iter().find(|one| one.source == source);
    // A file that does not answer now is taken to be the one it was.
    let key = key.or_else(|| earlier.and_then(|one| one.file_key.clone()));
    let same = earlier.filter(|one| one.file_key == key);
    let interruptions = same
        .filter(|one| by_itself && one.state == AttemptState::Running)
        .map_or(0, |one| one.interruptions);
    let pack_id = same.and_then(|one| one.pack_id.clone());
    let asked = !by_itself || earlier.is_some_and(|one| one.asked);
    attempts.retain(|one| one.source != source);
    attempts.push(ImportAttempt {
        source: source.to_path_buf(),
        file_key: key,
        one_step,
        state: AttemptState::Running,
        reason: String::new(),
        // Counted now: nothing can be written once the program has ended.
        interruptions: interruptions + 1,
        pack_id,
        asked,
    });
    let excess = attempts.len().saturating_sub(KEPT);
    attempts.drain(..excess);
    save(packs_path, &attempts)
}

/// Notes that the pack of `source` is registered, and only its catalogues are
/// still to be prepared.
pub fn registered(packs_path: &Path, source: &Path, pack_id: &str) -> crate::Result<()> {
    let mut attempts = load(packs_path);
    for one in attempts.iter_mut().filter(|one| one.source == source) {
        one.pack_id = Some(pack_id.to_string());
    }
    save(packs_path, &attempts)
}

/// Notes the person's Cancel while the import still runs, also when the note
/// of its beginning is not there yet. `key`: the file's key, where known.
pub fn cancelled(packs_path: &Path, source: &Path, key: Option<String>) -> crate::Result<()> {
    let mut attempts = load(packs_path);
    if !attempts.iter().any(|one| one.source == source) {
        attempts.push(ImportAttempt {
            source: source.to_path_buf(),
            file_key: key,
            one_step: true,
            state: AttemptState::Cancelled,
            reason: String::new(),
            interruptions: 0,
            pack_id: None,
            asked: false,
        });
        save(packs_path, &attempts)?;
    }
    end(
        packs_path,
        source,
        Some((AttemptState::Cancelled, String::new())),
    )
}

/// Notes a download that is not imported yet, for the person to decide on.
pub fn not_imported(packs_path: &Path, source: &Path, key: String) -> crate::Result<()> {
    let mut attempts = load(packs_path);
    if attempts.iter().any(|one| one.source == source) {
        return Ok(());
    }
    attempts.push(ImportAttempt {
        source: source.to_path_buf(),
        file_key: Some(key),
        one_step: true,
        state: AttemptState::NotImported,
        reason: String::new(),
        interruptions: 0,
        pack_id: None,
        asked: false,
    });
    save(packs_path, &attempts)
}

/// The pack `pack_id` was removed, or its catalogues are prepared: a start
/// has nothing more to do for it. Returns the keys of the files it was from.
pub fn forget_pack(packs_path: &Path, pack_id: &str) -> crate::Result<Vec<String>> {
    let (done, left): (Vec<_>, Vec<_>) = load(packs_path)
        .into_iter()
        .partition(|one| one.pack_id.as_deref() == Some(pack_id));
    if !done.is_empty() {
        save(packs_path, &left)?;
    }
    Ok(done.into_iter().filter_map(|one| one.file_key).collect())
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

/// The import a start does again, if any, with the key its file has now.
/// `is_there` says whether the file or folder is there and answers. A pack
/// that is registered no longer needs its file. `automatic`: whether
/// catalogues are added by themselves; if not, only what the person began.
pub fn due_at_start(
    packs_path: &Path,
    automatic: bool,
    is_there: impl Fn(&Path) -> bool,
) -> Option<ImportAttempt> {
    let wanted = |one: &ImportAttempt| automatic || one.asked;
    let mut attempts = load(packs_path).into_iter().rev().filter(wanted);
    attempts.find_map(|mut one| {
        let key = if is_there(&one.source) {
            file_key(&one.source)
        } else if one.pack_id.is_some() {
            one.file_key.clone()
        } else {
            return None;
        };
        one.due(key.as_deref()).then(|| {
            one.file_key = key;
            one
        })
    })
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
        let due = || due_at_start(&packs, true, |path| path.exists()).is_some();
        let ends = |state, why: &str| {
            begin(&packs, &zip, file_key(&zip), true, false).unwrap();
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
        assert!(due_at_start(&packs, true, |_| false).is_none());
        assert_eq!(load(&packs).len(), 1);

        let cancelled = ends(AttemptState::Cancelled, "");
        assert!(!due());
        assert_eq!(cancelled.button(), "Import now");

        let damaged = ends(AttemptState::Damaged, "it is no ZIP");
        assert!(!due());
        assert!(damaged.text().contains("it is no ZIP."));
        std::fs::write(&zip, "another file").unwrap();
        assert!(due(), "the file has changed");

        begin(&packs, &zip, file_key(&zip), true, false).unwrap();
        end(&packs, &zip, None).unwrap();
        assert!(load(&packs).is_empty());
        std::fs::write(attempts_path(&packs), "not json").unwrap();
        assert!(!due());
    }

    #[test]
    fn a_cancel_is_noted_before_the_import_has_noted_itself() {
        let temp = tempfile::tempdir().unwrap();
        let packs = temp.path().join("packs.json");
        let zip = temp.path().join("pack.zip");
        std::fs::write(&zip, "one").unwrap();
        cancelled(&packs, &zip, file_key(&zip)).unwrap();
        assert!(due_at_start(&packs, true, |path| path.exists()).is_none());
        assert_eq!(load(&packs)[0].file_key, file_key(&zip));
    }

    #[test]
    fn a_registered_pack_is_carried_on_without_its_file() {
        let temp = tempfile::tempdir().unwrap();
        let packs = temp.path().join("packs.json");
        let zip = temp.path().join("pack.zip");
        std::fs::write(&zip, "one").unwrap();
        let key = file_key(&zip);
        begin(&packs, &zip, key.clone(), true, false).unwrap();
        registered(&packs, &zip, "pack").unwrap();
        let again = due_at_start(&packs, true, |_| false).unwrap();
        assert_eq!(again.pack_id.as_deref(), Some("pack"));
        assert_eq!(again.file_key, key);
        assert!(
            again.text().starts_with("Imported, but"),
            "{}",
            again.text()
        );
        // Asked for while its drive is away: it stays the same file and pack.
        begin(&packs, &zip, None, true, false).unwrap();
        assert_eq!(load(&packs)[0].pack_id.as_deref(), Some("pack"));
        // Another file under this name is another import.
        std::fs::write(&zip, "another").unwrap();
        begin(&packs, &zip, file_key(&zip), true, false).unwrap();
        assert_eq!(load(&packs)[0].pack_id, None);
    }

    #[test]
    fn an_import_that_keeps_ending_the_program_stops_starting_by_itself() {
        let temp = tempfile::tempdir().unwrap();
        let packs = temp.path().join("packs.json");
        let zip = temp.path().join("pack.zip");
        std::fs::write(&zip, "one").unwrap();
        let due = || due_at_start(&packs, true, |path| path.exists()).is_some();
        begin(&packs, &zip, file_key(&zip), true, false).unwrap();
        for _ in 1..MAX_INTERRUPTIONS {
            assert!(due());
            begin(&packs, &zip, file_key(&zip), true, true).unwrap();
        }
        assert!(!due());
        assert!(load(&packs)[0].text().contains("3 times"));
        // The person can still ask, and that starts the count again.
        begin(&packs, &zip, file_key(&zip), true, false).unwrap();
        assert!(due());
    }

    #[test]
    fn with_automatic_catalogues_off_only_what_the_person_began_starts_again() {
        let temp = tempfile::tempdir().unwrap();
        let packs = temp.path().join("packs.json");
        let zip = temp.path().join("pack.zip");
        std::fs::write(&zip, "one").unwrap();
        let due = |automatic| due_at_start(&packs, automatic, |path| path.exists()).is_some();
        // Found in Downloads by EmuWiz itself.
        begin(&packs, &zip, file_key(&zip), true, true).unwrap();
        assert_eq!((due(true), due(false)), (true, false));
        assert!(
            load(&packs)[0]
                .text()
                .ends_with("automatically\u{201d} is on.")
        );
        // The person asked for it, and a start that took it up keeps that.
        for by_itself in [false, true] {
            begin(&packs, &zip, file_key(&zip), true, by_itself).unwrap();
            assert_eq!((due(true), due(false)), (true, true));
            assert!(load(&packs)[0].text().ends_with("at the next start."));
        }
        // A note of an earlier EmuWiz does not say who began it.
        let old = std::fs::read_to_string(attempts_path(&packs)).unwrap();
        assert!(old.contains("\"asked\": true"));
        std::fs::write(
            attempts_path(&packs),
            old.replace("\"asked\": true", "\"unknown\": true"),
        )
        .unwrap();
        assert_eq!((due(true), due(false)), (true, false));
    }
}
