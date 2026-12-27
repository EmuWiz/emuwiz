//! What the person says about trying a game: it worked, it had problems, or
//! it did not start. Kept apart from catalogue verification and from the
//! launch journal: a launch that started proves nothing about whether the
//! game plays, and this answer never changes what a game is identified as.
//!
//! One small file beside the library data. Each answer names the launch it is
//! about (when known), the emulator, core and version that launch used, and the
//! time. An answer for the same launch is replaced, not duplicated. A file that
//! cannot be read is left alone and reported; it is never written over.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FILE: &str = "playability-records.json";
/// Oldest answers go first when there are more than this many.
const KEEP: usize = 20_000;

/// The person's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Playability {
    Worked,
    HadProblems,
    DidNotStart,
}

impl Playability {
    pub fn words(self) -> &'static str {
        match self {
            Self::Worked => "Worked",
            Self::HadProblems => "Had problems",
            Self::DidNotStart => "Did not start",
        }
    }
}

/// One answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayabilityEntry {
    /// The game's file as the library knows it.
    pub path: PathBuf,
    /// The launch journal record this answer is about, when there is one.
    #[serde(default)]
    pub session_id: Option<String>,
    pub emulator: String,
    #[serde(default)]
    pub core: Option<String>,
    #[serde(default)]
    pub emulator_version: Option<String>,
    pub outcome: Playability,
    pub recorded_unix: i64,
}

impl PlayabilityEntry {
    /// "RetroArch (snes9x) 1.19.1", as far as it is known.
    pub fn emulator_words(&self) -> String {
        let mut words = self.emulator.clone();
        if let Some(core) = &self.core {
            words.push_str(&format!(" ({core})"));
        }
        if let Some(version) = &self.emulator_version {
            words.push_str(&format!(" {version}"));
        }
        words
    }
}

/// The answers, in the order given (oldest first).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Document {
    #[serde(default)]
    answers: Vec<PlayabilityEntry>,
}

/// The default folder: beside the library data.
pub fn default_dir() -> Option<PathBuf> {
    crate::app_dirs::data_dir().ok()
}

/// Every answer, oldest first. A missing file is no answers; one that cannot
/// be read is an error and is left as it is.
pub fn load(dir: &Path) -> Result<Vec<PlayabilityEntry>, String> {
    let text = match std::fs::read(dir.join(FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("the saved answers could not be read ({error})")),
    };
    serde_json::from_slice::<Document>(&text)
        .map(|document| document.answers)
        .map_err(|_| "the saved answers are damaged and were left as they are".to_string())
}

/// Saves `entry`, replacing an earlier answer for the same launch. Whole or
/// not at all.
pub fn record(dir: &Path, entry: PlayabilityEntry) -> Result<(), String> {
    use std::io::Write;
    let mut answers = load(dir)?;
    match &entry.session_id {
        Some(id) => answers.retain(|one| one.session_id.as_ref() != Some(id)),
        None => {}
    }
    answers.push(entry);
    if answers.len() > KEEP {
        let extra = answers.len() - KEEP;
        answers.drain(..extra);
    }
    let text = serde_json::to_vec_pretty(&Document { answers }).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    file.write_all(&text).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(dir.join(FILE)).map_err(|e| e.to_string())?;
    Ok(())
}

/// The newest answer for `path`, if any.
pub fn latest_for<'a>(
    answers: &'a [PlayabilityEntry],
    path: &Path,
) -> Option<&'a PlayabilityEntry> {
    answers.iter().rev().find(|one| one.path == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, session: Option<&str>, outcome: Playability, at: i64) -> PlayabilityEntry {
        PlayabilityEntry {
            path: PathBuf::from(path),
            session_id: session.map(str::to_string),
            emulator: "RetroArch".into(),
            core: Some("snes9x".into()),
            emulator_version: Some("1.19.1".into()),
            outcome,
            recorded_unix: at,
        }
    }

    #[test]
    fn no_file_is_no_answers_and_an_answer_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap().is_empty());
        record(
            dir.path(),
            entry("/g/a.sfc", Some("s1"), Playability::Worked, 10),
        )
        .unwrap();
        let answers = load(dir.path()).unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].outcome, Playability::Worked);
        assert_eq!(answers[0].emulator_words(), "RetroArch (snes9x) 1.19.1");
    }

    #[test]
    fn a_new_answer_for_the_same_launch_replaces_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        record(
            dir.path(),
            entry("/g/a.sfc", Some("s1"), Playability::Worked, 10),
        )
        .unwrap();
        record(
            dir.path(),
            entry("/g/a.sfc", Some("s1"), Playability::HadProblems, 20),
        )
        .unwrap();
        let answers = load(dir.path()).unwrap();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].outcome, Playability::HadProblems);
    }

    #[test]
    fn the_newest_answer_for_a_game_wins_and_other_games_are_unaffected() {
        let dir = tempfile::tempdir().unwrap();
        record(
            dir.path(),
            entry("/g/a.sfc", Some("s1"), Playability::HadProblems, 10),
        )
        .unwrap();
        record(
            dir.path(),
            entry("/g/b.sfc", Some("s2"), Playability::Worked, 15),
        )
        .unwrap();
        record(
            dir.path(),
            entry("/g/a.sfc", Some("s3"), Playability::Worked, 20),
        )
        .unwrap();
        let answers = load(dir.path()).unwrap();
        let newest = latest_for(&answers, Path::new("/g/a.sfc")).unwrap();
        assert_eq!(newest.outcome, Playability::Worked);
        assert_eq!(answers.len(), 3, "different launches are all kept");
        assert!(latest_for(&answers, Path::new("/g/none.sfc")).is_none());
    }

    #[test]
    fn a_damaged_file_is_reported_and_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        std::fs::write(&file, b"not json").unwrap();
        assert!(load(dir.path()).is_err());
        let refused = record(dir.path(), entry("/g/a.sfc", None, Playability::Worked, 1));
        assert!(refused.is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"not json");
    }

    #[test]
    fn the_oldest_answers_go_first_when_there_are_too_many() {
        let dir = tempfile::tempdir().unwrap();
        let many: Vec<PlayabilityEntry> = (0..(KEEP as i64 + 3))
            .map(|n| entry("/g/a.sfc", Some(&format!("s{n}")), Playability::Worked, n))
            .collect();
        let text = serde_json::to_vec(&Document { answers: many }).unwrap();
        std::fs::write(dir.path().join(FILE), text).unwrap();
        record(
            dir.path(),
            entry("/g/z.sfc", Some("last"), Playability::DidNotStart, 99_999),
        )
        .unwrap();
        let answers = load(dir.path()).unwrap();
        assert_eq!(answers.len(), KEEP);
        assert_eq!(answers.last().unwrap().outcome, Playability::DidNotStart);
        assert_eq!(answers[0].recorded_unix, 4);
    }
}
