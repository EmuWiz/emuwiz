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
    /// The runner's word: `experimental`, [`PROVEN_IN_EMULATOR`] or `verified`. Never shown as it is: [`JobRecord::standing`] decides.
    #[serde(default)]
    pub proof: String,
    #[serde(default)]
    pub reproduced: bool,
    /// File name beside `job.json` holding every number behind a proof.
    #[serde(default)]
    pub evidence: Option<String>,
    /// The version of the check that proved it; 0 when the record does not say.
    #[serde(default)]
    pub check_version: u32,
    /// What was seen in the emulator, in one or two plain sentences.
    #[serde(default)]
    pub verification: String,
    /// What the person asked for when this was found (a goal id or their question). Not a statement about the finding.
    #[serde(default)]
    pub looked_for: String,
    /// Name of the method that promoted it, so it can always be told apart from the verified cheats EmuWiz came with.
    #[serde(default)]
    pub method: String,
    /// The four things a promotion to verified rests on.
    #[serde(default)]
    pub criteria: Criteria,
    /// The date the person confirmed it while playing. Kept apart from every automatic proof, and never changes one.
    #[serde(default)]
    pub confirmed_by_owner: Option<String>,
    /// File name beside `job.json`: the game's screen with the code. Read it with [`read_picture`].
    #[serde(default)]
    pub picture: Option<String>,
    /// The same moment without the code.
    #[serde(default)]
    pub picture_without: Option<String>,
}

impl RecordFinding {
    /// Both pictures, with the code first. One alone shows nothing to compare, so it counts as none.
    pub fn picture_pair(&self) -> Option<[&str; 2]> {
        Some([self.picture.as_deref()?, self.picture_without.as_deref()?])
    }
}

/// One requirement for a verified finding, with what was done and seen.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Criterion {
    #[serde(default)]
    pub met: bool,
    #[serde(default)]
    pub text: String,
    /// Only for the game version: the SHA-1 of the exact file the proof ran on.
    #[serde(default)]
    pub sha1: Option<String>,
}

impl Criterion {
    fn holds(&self) -> bool {
        self.met && !self.text.trim().is_empty()
    }
}

/// All four are needed. One that is not in the record counts as not met.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Criteria {
    #[serde(default)]
    pub game_version: Criterion,
    #[serde(default)]
    pub intended_effect: Criterion,
    #[serde(default)]
    pub repeatability: Criterion,
    #[serde(default)]
    pub negative_controls: Criterion,
}

/// How far a finding may be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Experimental,
    ProvenInEmulator,
    Verified,
}

/// How far a running job has got.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct Progress {
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub candidates_left: Option<u32>,
    #[serde(default)]
    pub minutes_used: f64,
    #[serde(default)]
    pub minutes_budget: f64,
}

/// One address or idea the job is testing; kept so a restart does not repeat finished experiments.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Candidate {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub description: String,
    /// `untested`, `tested_no` or `tested_yes`.
    #[serde(default)]
    pub state: String,
}

/// The five ways a job ends (or waits), in the person's terms. A pause for a game, a used budget and an unsuccessful
/// search are not failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    PausedForGame,
    BudgetUsed,
    NothingFound,
    /// The check could not show it either way; it says nothing against the code.
    Inconclusive,
    Failed,
    /// Proven in the emulator, not verified.
    FoundProven,
    FoundVerified,
}

/// The word a job writes for a finding its emulator check proved: the game itself went on counting from a number written there once.
/// That does not say what the game counts there, so it is not the same as verified.
pub const PROVEN_IN_EMULATOR: &str = "proven_in_emulator";

/// The oldest check whose proof is believed. Earlier ones only saw that a value written by the code itself stayed as written, which is
/// also true for memory the game does not use.
pub const TRUSTED_CHECK_VERSION: u32 = 3;

/// The oldest check whose promotion to verified is believed. Raise it when the criteria change: older promotions then read as proven in
/// the emulator until the job is run again.
pub const VERIFIED_CHECK_VERSION: u32 = 3;

/// What a job says whose results came from a check that is no longer believed.
pub const OLD_CHECK_REASON: &str =
    "checked with an older test that could be wrong: these results count as experimental";

/// What the runner wrote about one job.
#[derive(Debug, Clone, PartialEq, Deserialize)]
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
    #[serde(default)]
    pub progress: Option<Progress>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub failure_kind: Option<String>,
    #[serde(default)]
    pub candidates: Vec<Candidate>,
    #[serde(default)]
    pub can_retry: Option<bool>,
    #[serde(default)]
    pub game_sha1: Option<String>,
    /// What was asked, as the runner recorded it.
    #[serde(default)]
    pub request: Option<RecordRequest>,
}

/// The part of the original request the page needs to start the same investigation again.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct RecordRequest {
    #[serde(default)]
    pub system: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub minutes: Option<u32>,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub objective: Option<JobObjective>,
    /// The game file (a path) the job was about.
    #[serde(default)]
    pub game: Option<String>,
}

impl JobRecord {
    /// The outcome the runner wrote, or, for a record written before `outcome` existed, the one its state and reason mean.
    /// `None` while the job is still going or was stopped by the person.
    pub fn end_state(&self) -> Option<Outcome> {
        let best = self.best_standing();
        let (verified, proven) = (
            best == Some(Standing::Verified),
            best == Some(Standing::ProvenInEmulator),
        );
        match self.outcome.as_deref() {
            Some("paused_for_game") => return Some(Outcome::PausedForGame),
            Some("budget_used") => return Some(Outcome::BudgetUsed),
            Some("nothing_found") => return Some(Outcome::NothingFound),
            Some("inconclusive") if !verified && !proven => return Some(Outcome::Inconclusive),
            Some("failed") => return Some(Outcome::Failed),
            // Only with a finding whose proof is believed; the word alone is not proof.
            Some("found_verified" | "found_proven") if verified => {
                return Some(Outcome::FoundVerified);
            }
            Some("found_verified" | "found_proven") if proven => return Some(Outcome::FoundProven),
            _ => {}
        }
        match self.state.as_str() {
            "waiting_for_resources" => Some(Outcome::PausedForGame),
            "failed" => Some(Outcome::Failed),
            "stopped" if self.reason.starts_with("stopped: budget used") => {
                Some(Outcome::BudgetUsed)
            }
            "done" if verified => Some(Outcome::FoundVerified),
            "done" if proven => Some(Outcome::FoundProven),
            "done" => Some(Outcome::NothingFound),
            _ => None,
        }
    }

    /// Whether the page offers to do it again: the runner's word, else any end that is not a verified find, and a job the
    /// person stopped.
    pub fn retry_offered(&self) -> bool {
        self.can_retry.unwrap_or(match self.end_state() {
            Some(Outcome::FoundVerified | Outcome::FoundProven) => false,
            Some(_) => true,
            None => self.state == "stopped",
        })
    }

    /// The one rule for how far a finding may be trusted; the stored word alone is never enough.
    /// Proven: the current check proved it and its evidence is named. Verified: that, and all four criteria are met with what was seen, the numbers are
    /// kept, and the proof ran on this exact game file.
    pub fn standing(&self, finding: &RecordFinding) -> Standing {
        let known = finding.proof == "verified" || finding.proof == PROVEN_IN_EMULATOR;
        let evidence = finding.evidence.as_deref().is_some_and(|e| !e.is_empty());
        let seen = evidence && !finding.verification.trim().is_empty();
        if !known || !seen || finding.check_version < TRUSTED_CHECK_VERSION {
            return Standing::Experimental;
        }
        let all = self.criteria(finding).iter().all(|(met, _)| *met);
        let by_method =
            !finding.method.is_empty() && finding.check_version >= VERIFIED_CHECK_VERSION;
        if finding.proof == "verified" && all && by_method {
            Standing::Verified
        } else {
            Standing::ProvenInEmulator
        }
    }

    /// The four requirements as [`Self::standing`] counts them, in the order game version, intended effect, repeatability,
    /// negative controls: whether each is met, and what was done and seen. The game version is met only for this exact file.
    pub fn criteria<'a>(&self, finding: &'a RecordFinding) -> [(bool, &'a str); 4] {
        let c = &finding.criteria;
        let same_file = match (&c.game_version.sha1, &self.game_sha1) {
            (Some(a), Some(b)) => !a.is_empty() && a.eq_ignore_ascii_case(b),
            _ => false,
        };
        let of = |x: &'a Criterion| (x.holds(), x.text.trim());
        let (version, text) = of(&c.game_version);
        [
            (version && same_file, text),
            of(&c.intended_effect),
            of(&c.repeatability),
            of(&c.negative_controls),
        ]
    }

    fn best_standing(&self) -> Option<Standing> {
        let all: Vec<Standing> = self.findings.iter().map(|f| self.standing(f)).collect();
        [
            Standing::Verified,
            Standing::ProvenInEmulator,
            Standing::Experimental,
        ]
        .into_iter()
        .find(|s| all.contains(s))
    }

    /// A job whose stored proof is no longer believed may be started again. The file is not changed.
    fn distrust_old_checks(&mut self) {
        let standings: Vec<Standing> = self.findings.iter().map(|f| self.standing(f)).collect();
        let mut found = false;
        for (finding, standing) in self.findings.iter_mut().zip(standings) {
            if standing == Standing::Experimental && finding.proof != "experimental" {
                finding.proof = "experimental".into();
                found = true;
            }
        }
        if found {
            self.state = "stopped".into();
            self.reason = OLD_CHECK_REASON.into();
        }
    }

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
#[derive(Debug, Clone, PartialEq)]
pub enum RecordLookup {
    None,
    Found(Box<JobRecord>),
    /// The record exists but cannot be read: never treated as "no earlier job".
    Unreadable(String),
}

/// Largest picture read from a record folder; an emulator screen is far smaller.
const MAX_PICTURE: u64 = 4 * 1024 * 1024;

/// Reads one PNG lying directly beside a record. A name that points anywhere else, a link, or a large file is refused.
/// Blocking file read: call from a worker thread.
pub fn read_picture(collection: &Path, key: &str, name: &str) -> Result<Vec<u8>, String> {
    let plain = name.ends_with(".png")
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && name.len() <= 200;
    if !valid_key(key) || !plain {
        return Err("the record names no picture of its own".into());
    }
    let folder = collection.join("research").join("jobs").join(key);
    let say = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => "the picture is no longer there".to_string(),
        kind => format!("the picture cannot be read ({kind})"),
    };
    if !fs::symlink_metadata(&folder).map_err(say)?.is_dir() {
        return Err("the record folder is not a folder".into());
    }
    let path = folder.join(name);
    let meta = fs::symlink_metadata(&path).map_err(say)?;
    if !meta.is_file() || meta.len() > MAX_PICTURE {
        return Err("the picture is not a normal small file".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|f| f.take(MAX_PICTURE).read_to_end(&mut bytes))
        .map_err(say)?;
    Ok(bytes)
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
        Ok(mut r) if r.job_key == key => {
            r.distrust_old_checks();
            RecordLookup::Found(Box::new(r))
        }
        Ok(_) => RecordLookup::Unreadable("the record belongs to another job".into()),
        Err(_) => RecordLookup::Unreadable("the record cannot be understood".into()),
    }
}

/// Most records listed at once (newest first).
pub const MAX_RECORDS: usize = 100;

/// What looking at all the records of one system found.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordsScan {
    /// The records cannot be looked at (plain reason); never shown as "no investigations".
    Unavailable(String),
    List(Vec<JobRecord>),
}

/// Reads the job records of one system, newest first. Blocking: call from a worker thread. A record that cannot be
/// understood is left out of the list but makes the answer `Unavailable` only when nothing at all could be read.
pub fn list_records(collection: &Path, system_id: &str) -> RecordsScan {
    let jobs = collection.join("research").join("jobs");
    let entries = match fs::read_dir(&jobs) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return RecordsScan::List(Vec::new()),
        Err(e) => {
            return RecordsScan::Unavailable(format!(
                "the investigations cannot be read ({})",
                e.kind()
            ));
        }
    };
    let (mut list, mut bad) = (Vec::new(), 0usize);
    for entry in entries.filter_map(Result::ok) {
        let key = entry.file_name().to_string_lossy().into_owned();
        if !valid_key(&key) || !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        match find_record(collection, &key) {
            RecordLookup::Found(r) => {
                if r.request.as_ref().is_some_and(|q| q.system == system_id) {
                    list.push(*r);
                }
            }
            RecordLookup::Unreadable(_) => bad += 1,
            RecordLookup::None => {}
        }
    }
    if list.is_empty() && bad > 0 {
        return RecordsScan::Unavailable(format!(
            "{bad} investigation record(s) could not be read"
        ));
    }
    list.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| a.job_key.cmp(&b.job_key))
    });
    list.truncate(MAX_RECORDS);
    RecordsScan::List(list)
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

    /// A record with one finding, read back from disk as the page reads it.
    fn read_back(finding: &str) -> Box<JobRecord> {
        let dir = tempfile::tempdir().unwrap();
        let key = job_key(SHA, &JobObjective::hidden_content(), "3");
        let folder = dir.path().join("research/jobs").join(&key);
        fs::create_dir_all(&folder).unwrap();
        let text = format!(
            r#"{{"job_key":"{key}","state":"done","reason":"1 found","game_sha1":"{SHA}","findings":[{finding}]}}"#
        );
        fs::write(folder.join("job.json"), text).unwrap();
        let RecordLookup::Found(r) = find_record(dir.path(), &key) else {
            panic!("not found");
        };
        r
    }

    fn finding(proof: &str, more: &str) -> String {
        format!(
            r#"{{"id":"run#1","title":"t","verification":"set to 5 once, it went on with 4, 3","evidence":"v.json","proof":"{proof}"{more}}}"#
        )
    }

    #[test]
    fn a_proof_from_an_older_check_or_an_unknown_word_is_experimental_and_may_be_tried_again() {
        for (proof, more) in [
            ("verified", ""),
            ("verified", r#","check_version":2"#),
            ("something_new", r#","check_version":99"#),
            (PROVEN_IN_EMULATOR, ""),
            (PROVEN_IN_EMULATOR, r#","check_version":2"#),
        ] {
            let r = read_back(&finding(proof, more));
            assert_eq!(
                r.standing(&r.findings[0]),
                Standing::Experimental,
                "{proof}{more}"
            );
            assert_eq!(r.reason, OLD_CHECK_REASON);
            assert!(!r.blocks_a_new_start());
        }
        // No evidence named: the word alone proves nothing.
        let r = read_back(&format!(
            r#"{{"id":"a","proof":"{PROVEN_IN_EMULATOR}","check_version":3}}"#
        ));
        assert_eq!(r.standing(&r.findings[0]), Standing::Experimental);
        let r = read_back(&finding(PROVEN_IN_EMULATOR, r#","check_version":3"#));
        assert_eq!(r.standing(&r.findings[0]), Standing::ProvenInEmulator);
        assert!(r.blocks_a_new_start());
        assert_eq!(r.end_state(), Some(Outcome::FoundProven));
    }

    #[test]
    fn verified_needs_all_four_criteria_this_exact_game_file_and_a_named_method() {
        let criteria = |skip: &str, sha: &str| {
            let all: Vec<String> = [
                "game_version",
                "intended_effect",
                "repeatability",
                "negative_controls",
            ]
            .iter()
            .filter(|n| **n != skip)
            .map(|n| format!(r#""{n}":{{"met":true,"text":"seen","sha1":"{sha}"}}"#))
            .collect();
            format!(
                r#","check_version":3,"method":"write_once","criteria":{{{}}}"#,
                all.join(",")
            )
        };
        let standing = |more: &str| {
            let r = read_back(&finding("verified", more));
            r.standing(&r.findings[0])
        };
        let full = criteria("", SHA);
        assert_eq!(standing(&full), Standing::Verified);
        for missing in [
            "game_version",
            "intended_effect",
            "repeatability",
            "negative_controls",
        ] {
            assert_eq!(
                standing(&criteria(missing, SHA)),
                Standing::ProvenInEmulator,
                "{missing}"
            );
        }
        for weaker in [
            criteria("", "0000000000000000000000000000000000000000"),
            full.replace(r#""text":"seen""#, r#""text":" ""#),
            full.replace("true", "false"),
            full.replace(r#""method":"write_once","#, ""),
            r#","check_version":99"#.to_string(),
        ] {
            assert_eq!(standing(&weaker), Standing::ProvenInEmulator, "{weaker}");
        }
        // All four, but the runner itself only says proven, or an older check: never more than it says.
        let r = read_back(&finding(PROVEN_IN_EMULATOR, &full));
        assert_eq!(r.standing(&r.findings[0]), Standing::ProvenInEmulator);
        let old = full.replace(r#""check_version":3"#, r#""check_version":2"#);
        assert_eq!(standing(&old), Standing::Experimental);
    }

    #[test]
    fn a_picture_is_read_only_from_beside_its_own_record() {
        let dir = tempfile::tempdir().unwrap();
        let key = "a".repeat(64);
        let folder = dir.path().join("research/jobs").join(&key);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("with.png"), b"made-up").unwrap();
        fs::write(dir.path().join("outside.png"), b"outside").unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside.png"), folder.join("link.png"))
            .unwrap();
        let read = |name: &str| read_picture(dir.path(), &key, name);
        assert_eq!(read("with.png").unwrap(), b"made-up");
        for refused in [
            "link.png",
            "../../../outside.png",
            "/etc/hostname.png",
            "job.json",
            "..png",
            "",
        ] {
            assert!(read(refused).is_err(), "{refused}");
        }
        assert_eq!(
            read("gone.png").unwrap_err(),
            "the picture is no longer there"
        );
        assert!(read_picture(dir.path(), "../jobs", "with.png").is_err());
    }

    #[test]
    fn one_picture_alone_is_no_pair() {
        let of = |more: &str| {
            read_back(&finding("experimental", more)).findings[0]
                .picture_pair()
                .map(|p| p.map(str::to_string))
        };
        assert_eq!(of(r#","picture":"a.png""#), None);
        assert_eq!(
            of(r#","picture":"a.png","picture_without":"b.png""#),
            Some(["a.png".to_string(), "b.png".to_string()])
        );
    }

    #[test]
    fn the_persons_own_confirmation_is_kept_apart_and_changes_no_proof() {
        let r = read_back(&finding(
            PROVEN_IN_EMULATOR,
            r#","check_version":3,"confirmed_by_owner":"2027-01-02""#,
        ));
        assert_eq!(
            r.findings[0].confirmed_by_owner.as_deref(),
            Some("2027-01-02")
        );
        assert_eq!(r.standing(&r.findings[0]), Standing::ProvenInEmulator);
    }

    #[test]
    fn the_records_of_one_system_are_listed_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            list_records(dir.path(), "megadrive"),
            RecordsScan::List(Vec::new())
        );
        let mut keys = Vec::new();
        for (i, (system, at)) in [
            ("megadrive", "2026-12-30 10:00"),
            ("snes", "2026-12-30 11:00"),
            ("megadrive", "2026-12-31 09:00"),
        ]
        .into_iter()
        .enumerate()
        {
            let key = job_key(&format!("{i:040x}"), &JobObjective::hidden_content(), "1");
            let folder = dir.path().join("research/jobs").join(&key);
            fs::create_dir_all(&folder).unwrap();
            fs::write(
                folder.join("job.json"),
                format!(
                    r#"{{"job_key":"{key}","state":"failed","reason":"r","started_at":"{at}","request":{{"system":"{system}","mode":"independent","profiles":["p"],"game":"/made/up/g{i}.md","objective":{{"kind":"goal","goal_id":"lives"}}}}}}"#
                ),
            )
            .unwrap();
            keys.push(key);
        }
        let RecordsScan::List(list) = list_records(dir.path(), "megadrive") else {
            panic!("unavailable");
        };
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].job_key, keys[2]);
        let q = list[0].request.as_ref().unwrap();
        assert_eq!(q.game.as_deref(), Some("/made/up/g2.md"));
        assert_eq!(
            q.objective.as_ref().unwrap().goal_id.as_deref(),
            Some("lives")
        );
        // Only records nobody can read: unavailable, never "none".
        let bad = job_key(&format!("{:040x}", 9), &JobObjective::hidden_content(), "1");
        let folder = dir.path().join("research/jobs").join(&bad);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("job.json"), "{oops").unwrap();
        let only_bad = tempfile::tempdir().unwrap();
        fs::create_dir_all(only_bad.path().join("research/jobs").join(&bad)).unwrap();
        fs::write(
            only_bad
                .path()
                .join("research/jobs")
                .join(&bad)
                .join("job.json"),
            "{oops",
        )
        .unwrap();
        assert!(matches!(
            list_records(only_bad.path(), "megadrive"),
            RecordsScan::Unavailable(_)
        ));
    }

    #[test]
    fn the_end_of_a_job_is_told_apart_and_only_a_real_failure_is_a_failure() {
        let rec = |state: &str, reason: &str, outcome: Option<&str>, proof: &str| JobRecord {
            job_key: "k".into(),
            state: state.into(),
            reason: reason.into(),
            lease: None,
            started_at: None,
            ended_at: None,
            findings: if proof.is_empty() {
                vec![]
            } else {
                vec![
                    serde_json::from_value(serde_json::json!({
                        "id": "a#1", "title": "t", "proof": proof, "reproduced": true, "evidence": "v.json",
                        "verification": "seen", "check_version": TRUSTED_CHECK_VERSION,
                    }))
                    .unwrap(),
                ]
            },
            progress: None,
            outcome: outcome.map(String::from),
            failure_kind: None,
            candidates: vec![],
            can_retry: None,
            game_sha1: None,
            request: None,
        };
        assert_eq!(
            rec(
                "stopped",
                "stopped: budget used, nothing verified",
                None,
                "experimental"
            )
            .end_state(),
            Some(Outcome::BudgetUsed)
        );
        assert_eq!(
            rec("waiting_for_resources", "", None, "").end_state(),
            Some(Outcome::PausedForGame)
        );
        assert_eq!(
            rec(
                "done",
                "finished within the budget: nothing found",
                None,
                ""
            )
            .end_state(),
            Some(Outcome::NothingFound)
        );
        assert_eq!(
            rec("done", "1 found", None, PROVEN_IN_EMULATOR).end_state(),
            Some(Outcome::FoundProven)
        );
        assert_eq!(
            rec("failed", "model stopped", None, "").end_state(),
            Some(Outcome::Failed)
        );
        assert_eq!(rec("stopped", "stopped by you", None, "").end_state(), None);
        assert_eq!(rec("running", "", None, "").end_state(), None);
        // The runner's own word wins.
        assert_eq!(
            rec("done", "", Some("budget_used"), "").end_state(),
            Some(Outcome::BudgetUsed)
        );
        assert!(rec("stopped", "stopped by you", None, "").retry_offered());
        assert!(!rec("done", "", Some("found_proven"), PROVEN_IN_EMULATOR).retry_offered());
        // "found_verified" with a finding that lacks the criteria is only proven.
        // Inconclusive says nothing against a code, and never hides a proof that is there.
        assert_eq!(
            rec("done", "", Some("inconclusive"), "").end_state(),
            Some(Outcome::Inconclusive)
        );
        assert_eq!(
            rec("done", "", Some("inconclusive"), PROVEN_IN_EMULATOR).end_state(),
            Some(Outcome::FoundProven)
        );
        assert_eq!(
            rec("done", "", Some("found_verified"), "verified").end_state(),
            Some(Outcome::FoundProven)
        );
        // The runner's word without a believed finding is not a verified find.
        assert_eq!(
            rec(
                "stopped",
                OLD_CHECK_REASON,
                Some("found_verified"),
                "experimental"
            )
            .end_state(),
            None
        );
        let mut r = rec("failed", "x", None, "");
        r.can_retry = Some(false);
        assert!(!r.retry_offered());
    }
}
