//! The one research job record: what to investigate in a game, with what budget, and how it ended.
//!
//! The Research Centre page writes the request side (objective, preset, budget, job key); the research runner writes the
//! record (`<collection>/research/jobs/<job_key>/job.json`) and keeps it permanently. Only an explicit action by the person
//! ever removes one: no cleaner, cache rule or age does. A later queue, or "all games of this system", is a list of these
//! same records.
//!
//! The job key is the exact game checksum plus the objective plus the engine version, so an investigation that is
//! running or finished is never started again; the page shows its earlier result instead.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cheat_finder::assistant_goals::Goal;

/// Longest free-text question kept.
pub const MAX_QUESTION: usize = 500;
/// Largest record file read.
const MAX_RECORD: u64 = 1024 * 1024;

/// What to look for. Serialised as the request's `objective` object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobObjective {
    /// `hidden_content` (developer menus, debug modes, level selects: what the research tools look for today),
    /// `goal` (one of the guided cheat goals) or `question` (the person's own words).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The sentence the research runner adds to what the model is asked (not part of the job key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
}

impl JobObjective {
    pub fn hidden_content() -> Self {
        Self {
            kind: "hidden_content".into(),
            goal_id: None,
            text: None,
            instruction: None,
        }
    }

    pub fn goal(goal: Goal) -> Self {
        Self {
            kind: "goal".into(),
            goal_id: Some(goal.id().into()),
            text: None,
            instruction: Some(format!(
                "Find out how to get \"{}\" in this game: a cheat code or a memory value. Test it in the emulator and record only what the emulator reproduces.",
                goal.title()
            )),
        }
    }

    /// A question in the person's own words; blank text is refused, long text is cut.
    pub fn question(text: &str) -> Option<Self> {
        let clean: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
        if clean.is_empty() {
            return None;
        }
        let text: String = clean.chars().take(MAX_QUESTION).collect();
        Some(Self {
            kind: "question".into(),
            goal_id: None,
            instruction: Some(format!(
                "Answer this question about the game by reading its code and testing in the emulator; record only what the emulator reproduces: {text}"
            )),
            text: Some(text),
        })
    }

    /// The same objective always gives the same string (it is part of the job key).
    pub fn canonical(&self) -> String {
        match self.kind.as_str() {
            "goal" => format!("goal:{}", self.goal_id.as_deref().unwrap_or("")),
            "question" => format!(
                "question:{}",
                self.text.as_deref().unwrap_or("").to_lowercase()
            ),
            _ => "hidden_content".into(),
        }
    }

    /// Plain words for the page.
    pub fn describe(&self) -> String {
        match self.kind.as_str() {
            "goal" => self
                .goal_id
                .as_deref()
                .and_then(Goal::from_id)
                .map(|g| g.title().to_string())
                .unwrap_or_else(|| "a cheat goal".into()),
            "question" => format!("Your question: {}", self.text.as_deref().unwrap_or("")),
            _ => "Hidden menus, debug modes and level selects".into(),
        }
    }
}

/// How much one job may use. A job that uses it up without a verified result stops itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobBudget {
    pub minutes_per_game: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_minutes: Option<u32>,
    /// Local models only (the default); a paid service needs this switched off on purpose.
    #[serde(default = "yes")]
    pub local_only: bool,
}

fn yes() -> bool {
    true
}

impl Default for JobBudget {
    fn default() -> Self {
        Self {
            minutes_per_game: 12,
            total_minutes: None,
            local_only: true,
        }
    }
}

/// The key of one investigation: exact game checksum + objective + engine version. Lower-case hex.
pub fn job_key(game_sha1: &str, objective: &JobObjective, engine_version: &str) -> String {
    let text = format!(
        "{}|{}|{}",
        game_sha1.trim().to_lowercase(),
        objective.canonical(),
        engine_version
    );
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RecordFinding {
    pub id: String,
    #[serde(default)]
    pub title: String,
    /// `experimental` or `verified`; anything else reads as experimental.
    #[serde(default)]
    pub proof: String,
}

/// What the runner wrote about one job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct JobRecord {
    pub job_key: String,
    /// `queued`, `waiting_for_resources`, `running`, `verifying`, `paused`, `done`, `stopped` or `failed`.
    pub state: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub lease: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub findings: Vec<RecordFinding>,
}

impl JobRecord {
    /// The same rule as the research runner: a finished investigation (`done`), or one that used its whole budget
    /// without a verified result, is not started again; the page shows its earlier result instead. A failed job, one the
    /// person stopped, or one left "running" by a crash may be started again and keeps its findings.
    pub fn blocks_a_new_start(&self) -> bool {
        self.state == "done"
            || (self.state == "stopped" && self.reason.starts_with("stopped: budget used"))
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.state.as_str(), "done" | "stopped" | "failed")
    }
}

/// What looking for a job record found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordLookup {
    None,
    Found(Box<JobRecord>),
    /// The record exists but cannot be read: never treated as "no earlier job".
    Unreadable(String),
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Looks for the record of `key`. Blocking read: call from a worker thread.
pub fn find_record(collection: &Path, key: &str) -> RecordLookup {
    if !valid_key(key) {
        return RecordLookup::Unreadable("the job key is not valid".into());
    }
    let path: PathBuf = collection
        .join("research")
        .join("jobs")
        .join(key)
        .join("job.json");
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return RecordLookup::None,
        Err(e) => return RecordLookup::Unreadable(format!("{}", e.kind())),
    };
    if !meta.is_file() || meta.len() > MAX_RECORD {
        return RecordLookup::Unreadable("the record is not a normal small file".into());
    }
    let mut text = String::new();
    if let Err(e) = fs::File::open(&path).and_then(|f| f.take(MAX_RECORD).read_to_string(&mut text))
    {
        return RecordLookup::Unreadable(format!("{}", e.kind()));
    }
    match serde_json::from_str::<JobRecord>(&text) {
        Ok(r) if r.job_key == key => RecordLookup::Found(Box::new(r)),
        Ok(_) => RecordLookup::Unreadable("the record belongs to another job".into()),
        Err(_) => RecordLookup::Unreadable("the record cannot be understood".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "1da4b3fc92a6572e70d748ebad346aeb291f89f3";

    #[test]
    fn the_key_is_stable_and_changes_with_each_part() {
        let hidden = JobObjective::hidden_content();
        let a = job_key(SHA, &hidden, "3");
        assert_eq!(a.len(), 64);
        assert_eq!(a, job_key(&SHA.to_uppercase(), &hidden, "3"));
        assert_ne!(a, job_key(SHA, &hidden, "4"));
        assert_ne!(a, job_key(&SHA.replace('1', "2"), &hidden, "3"));
        assert_ne!(a, job_key(SHA, &JobObjective::goal(Goal::Lives), "3"));
        assert_ne!(
            job_key(SHA, &JobObjective::goal(Goal::Lives), "3"),
            job_key(SHA, &JobObjective::goal(Goal::Health), "3")
        );
    }

    #[test]
    fn a_question_is_cleaned_and_a_blank_one_refused() {
        assert!(JobObjective::question("   \n\t ").is_none());
        let q = JobObjective::question("  Is there a\u{7} level   select? ").unwrap();
        assert_eq!(q.text.as_deref(), Some("Is there a level select?"));
        let long = JobObjective::question(&"x".repeat(900)).unwrap();
        assert_eq!(long.text.unwrap().chars().count(), MAX_QUESTION);
        // The same words in another case are the same question.
        assert_eq!(
            JobObjective::question("Level Select?").unwrap().canonical(),
            JobObjective::question("level select?").unwrap().canonical()
        );
    }

    #[test]
    fn all_twelve_goals_round_trip_their_ids() {
        for goal in Goal::ALL {
            assert_eq!(Goal::from_id(goal.id()), Some(goal));
            assert!(!JobObjective::goal(goal).describe().is_empty());
        }
        assert_eq!(Goal::from_id("nonsense"), None);
    }

    #[test]
    fn the_request_json_uses_the_agreed_names() {
        let json = serde_json::to_value(JobObjective::goal(Goal::Lives)).unwrap();
        assert_eq!(json["kind"], "goal");
        assert_eq!(json["goal_id"], "lives");
        assert!(json.get("text").is_none());
        assert!(
            json["instruction"]
                .as_str()
                .unwrap()
                .contains("Infinite lives")
        );
        assert!(
            serde_json::to_value(JobObjective::hidden_content())
                .unwrap()
                .get("instruction")
                .is_none()
        );
        let budget = serde_json::to_value(JobBudget::default()).unwrap();
        assert_eq!(budget["minutes_per_game"], 12);
        assert_eq!(budget["local_only"], true);
        assert!(budget.get("total_minutes").is_none());
    }

    #[test]
    fn a_record_is_found_kept_and_an_unreadable_one_is_never_none() {
        let dir = tempfile::tempdir().unwrap();
        let key = job_key(SHA, &JobObjective::hidden_content(), "3");
        assert_eq!(find_record(dir.path(), &key), RecordLookup::None);
        let folder = dir.path().join("research/jobs").join(&key);
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("job.json"),
            format!(
                r#"{{"job_key":"{key}","state":"stopped","reason":"stopped: budget used, nothing verified","findings":[{{"id":"run#1","title":"t","proof":"experimental"}}]}}"#
            ),
        )
        .unwrap();
        let RecordLookup::Found(r) = find_record(dir.path(), &key) else {
            panic!("not found");
        };
        assert!(r.is_finished() && r.blocks_a_new_start());
        assert_eq!(r.findings[0].proof, "experimental");
        let mut again = (*r).clone();
        again.reason = "stopped by you".into();
        assert!(!again.blocks_a_new_start());
        again.state = "failed".into();
        assert!(!again.blocks_a_new_start());
        again.state = "running".into();
        assert!(!again.blocks_a_new_start());
        again.state = "done".into();
        assert!(again.blocks_a_new_start());
        fs::write(folder.join("job.json"), "{oops").unwrap();
        assert!(matches!(
            find_record(dir.path(), &key),
            RecordLookup::Unreadable(_)
        ));
        assert!(matches!(
            find_record(dir.path(), "../x"),
            RecordLookup::Unreadable(_)
        ));
    }
}
