//! Client for the ROSETTA research backend (the owner's private Python tools).
//!
//! The backend is NOT part of this repository: it lives in the person's own ROSETTA
//! collection folder and is driven through one small JSON command-line bridge
//! (`tools/rosetta_bridge.py`). Every call here starts one short-lived process, writes any
//! request body (including an optional API key) to its standard input, never to the
//! command line, and reads one JSON object back. Research itself runs in a separate,
//! detached worker the bridge starts; nothing here blocks on it, and nothing here starts
//! research unless `job_start` is called (an explicit Start press in the GUI).
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The oldest research helper (`tools/rosetta_bridge.py` in the ROSETTA folder) this build can drive. The helper lives outside
/// this repository, so a stale copy would otherwise be used silently. Version 2 made `job-status --from N` follow the latest job;
/// version 3 builds the supported-systems list from `rosetta_systems.py` (SNES added); version 4 lets a job carry an objective (`objective.instruction` is added to what the model is asked). Version 5 holds a lease from Big Brain's resource controller while a job uses Big Brain's model (`rosetta_lease.py`). and keeps one permanent record per investigation (`rosetta_record.py`). Raise it with `BRIDGE_VERSION` whenever a
/// platform is added or a command changes, and sync `tools/rosetta/` with the working helper in the same change.
pub const REQUIRED_HELPER_VERSION: u64 = 8;

/// The research helper scripts shipped inside this build (source: `tools/rosetta/`): the generic JSON bridge, the job runner, the
/// provider layer and the per-system profile table. No game data, no findings, no keys, no personal paths (a test guards that). The
/// research engine and the collection stay in the person's own ROSETTA folder. Every non-test `.py` file in `tools/rosetta/` must be
/// listed here (a test fails otherwise), so a new dependency cannot be forgotten and later platforms need only a table entry.
pub const HELPER_FILES: [(&str, &str); 11] = [
    (
        "rosetta_bridge.py",
        include_str!("../../../tools/rosetta/rosetta_bridge.py"),
    ),
    (
        "rosetta_context.py",
        include_str!("../../../tools/rosetta/rosetta_context.py"),
    ),
    (
        "rosetta_job.py",
        include_str!("../../../tools/rosetta/rosetta_job.py"),
    ),
    (
        "rosetta_lease.py",
        include_str!("../../../tools/rosetta/rosetta_lease.py"),
    ),
    (
        "rosetta_providers.py",
        include_str!("../../../tools/rosetta/rosetta_providers.py"),
    ),
    (
        "rosetta_record.py",
        include_str!("../../../tools/rosetta/rosetta_record.py"),
    ),
    (
        "rosetta_scan.py",
        include_str!("../../../tools/rosetta/rosetta_scan.py"),
    ),
    (
        "rosetta_switch_job.py",
        include_str!("../../../tools/rosetta/rosetta_switch_job.py"),
    ),
    (
        "rosetta_systems.py",
        include_str!("../../../tools/rosetta/rosetta_systems.py"),
    ),
    (
        "rosetta_value_job.py",
        include_str!("../../../tools/rosetta/rosetta_value_job.py"),
    ),
    (
        "rosetta_verify.py",
        include_str!("../../../tools/rosetta/rosetta_verify.py"),
    ),
];

/// What `install_helper` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperUpdate {
    /// These files were written (the replaced ones are kept as `<name>.previous`).
    Installed(Vec<String>),
    /// Everything was already as shipped.
    AlreadyCurrent,
    /// The folder already holds a newer helper (this version); nothing was changed.
    KeptNewer(u64),
}

fn bridge_version_of(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("BRIDGE_VERSION = "))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// Writes `bytes` as `<dir>/<name>` without ever following a link: the destination must not be a symlink or a non-file, and the
/// data goes to a fresh temp file created exclusively (`O_EXCL | O_NOFOLLOW`, so an existing file or link there is an error, never
/// written through) which is then renamed into place (a rename replaces a name, it never writes through one).
fn write_beside(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dest = dir.join(name);
    match std::fs::symlink_metadata(&dest) {
        Ok(m) if !m.file_type().is_file() => {
            return Err(std::io::Error::other(format!(
                "{} is not a regular file; refusing to replace it",
                dest.display()
            )));
        }
        _ => {}
    }
    let temp = dir.join(format!(".{name}.new-{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)?;
    let done = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&temp, &dest));
    if done.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    done
}

/// The `BRIDGE_VERSION` of the shipped helper.
pub fn shipped_helper_version() -> Option<u64> {
    bridge_version_of(HELPER_FILES[0].1)
}

/// Installs the shipped helper into `<collection>/tools/`, which must already be a real folder (it holds the research engine).
/// Never replaces a newer helper with an older bundle. The complete bundle is staged and checked (the bridge must start and report
/// the shipped version, the job runner must parse) before anything in the folder changes; a replaced file is first kept as
/// `<name>.previous`. Symlinks are refused and nothing is written outside that folder.
pub fn install_helper(collection: &Path) -> Result<HelperUpdate, BridgeError> {
    install_files(collection, &HELPER_FILES)
}

fn install_files(collection: &Path, files: &[(&str, &str)]) -> Result<HelperUpdate, BridgeError> {
    let fail = |m: String| BridgeError::Failed(m);
    let tools = collection.join("tools");
    match std::fs::symlink_metadata(&tools) {
        Ok(m) if m.file_type().is_dir() => {}
        _ => {
            return Err(BridgeError::NotFound(format!(
                "{} has no tools folder; choose your ROSETTA collection folder first",
                collection.display()
            )));
        }
    }
    let shipped = bridge_version_of(files[0].1)
        .ok_or_else(|| fail("the bundled helper has no version".to_string()))?;
    for (name, _) in files {
        let target = tools.join(name);
        if let Ok(m) = std::fs::symlink_metadata(&target)
            && (m.file_type().is_symlink() || !m.file_type().is_file())
        {
            return Err(fail(format!(
                "{} is not a regular file; refusing to replace it",
                target.display()
            )));
        }
    }
    let installed = std::fs::read_to_string(tools.join(files[0].0))
        .ok()
        .and_then(|t| bridge_version_of(&t));
    if let Some(v) = installed
        && v > shipped
    {
        return Ok(HelperUpdate::KeptNewer(v));
    }
    // Older, unreadable or missing: replace every differing file. The same version with other contents is the person's own
    // working copy: only fill in files that are missing.
    let replace_differing = installed.is_none_or(|v| v < shipped);
    let mut todo: Vec<(&str, &str, bool)> = Vec::new(); // (name, text, replaces an existing file)
    for (name, text) in files {
        match std::fs::read_to_string(tools.join(name)) {
            Ok(old) if old == *text => {}
            Ok(_) if replace_differing => todo.push((name, text, true)),
            Ok(_) => {}
            // Not UTF-8 (or unreadable) is not the same as missing: the person's file is there, so replacing it needs the same
            // .previous backup, and only when the helper is older.
            Err(_) if tools.join(name).exists() => {
                if replace_differing {
                    todo.push((name, text, true));
                }
            }
            Err(_) => todo.push((name, text, false)),
        }
    }
    if todo.is_empty() {
        return Ok(HelperUpdate::AlreadyCurrent);
    }

    // Stage the complete result and prove it works before touching the folder.
    let stage = tools.join(format!(".helper-staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    let staged = (|| -> Result<(), BridgeError> {
        std::fs::create_dir(&stage)
            .map_err(|e| fail(format!("could not stage the update: {e}")))?;
        for (name, text) in files {
            let final_text = match todo.iter().find(|t| t.0 == *name) {
                Some(t) => t.1.to_string(),
                None => {
                    std::fs::read_to_string(tools.join(name)).unwrap_or_else(|_| text.to_string())
                }
            };
            std::fs::write(stage.join(name), final_text)
                .map_err(|e| fail(format!("could not stage {name}: {e}")))?;
        }
        let probe = RosettaBridge {
            script: stage.join(files[0].0),
            python: "python3".to_string(),
        };
        let reported = probe
            .call(&["version"], None, QUICK)
            .ok()
            .and_then(|v| v.get("bridge_version").and_then(Value::as_u64));
        let wanted = std::fs::read_to_string(stage.join(files[0].0))
            .ok()
            .and_then(|t| bridge_version_of(&t));
        if reported.is_none() || reported != wanted {
            return Err(fail(
                "the updated research tools did not start cleanly, so nothing was changed"
                    .to_string(),
            ));
        }
        for (name, _) in files.iter().skip(1).filter(|f| f.0.ends_with(".py")) {
            let ok = std::process::Command::new("python3")
                .args([
                    "-I",
                    "-c",
                    "import ast,sys; ast.parse(open(sys.argv[1]).read())",
                ])
                .arg(stage.join(name))
                .output()
                .is_ok_and(|o| o.status.success());
            if !ok {
                return Err(fail(format!(
                    "the updated {name} is not valid, so nothing was changed"
                )));
            }
        }
        Ok(())
    })();
    if let Err(e) = staged {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(e);
    }

    // Replace: keep the old file, then swap the staged one in. On any failure put back what was already swapped.
    let mut swapped: Vec<&str> = Vec::new();
    let mut result: Result<(), BridgeError> = Ok(());
    for (name, _, existed) in &todo {
        let target = tools.join(name);
        let step = (|| -> std::io::Result<()> {
            // Neither the backup nor the new file is ever written through a link (see `write_beside`).
            if *existed {
                write_beside(
                    &tools,
                    &format!("{name}.previous"),
                    &std::fs::read(&target)?,
                )?;
            }
            write_beside(&tools, name, &std::fs::read(stage.join(name))?)
        })();
        match step {
            Ok(()) => swapped.push(name),
            Err(e) => {
                result = Err(fail(format!("could not write {name}: {e}")));
                break;
            }
        }
    }
    if result.is_err() {
        for name in &swapped {
            let keep = tools.join(format!("{name}.previous"));
            if keep.exists() {
                let _ = std::fs::copy(&keep, tools.join(name));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&stage);
    result?;
    Ok(HelperUpdate::Installed(
        todo.iter().map(|t| t.0.to_string()).collect(),
    ))
}

/// Longest a quick bridge call (listing, saving, status) may take.
pub const QUICK: Duration = Duration::from_secs(20);
/// Longest a call that talks to a model server (test, models, capability check) may take.
pub const NETWORK: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// The collection folder has no usable bridge script.
    NotFound(String),
    /// The process could not be run, timed out, or printed something that is not JSON.
    Failed(String),
    /// The bridge answered with an `error` message (already free of secrets).
    Reported(String),
}

/// "printed no JSON answer", with the helper's last complaint when it made one (one short line).
fn no_json_answer(stderr: &str) -> String {
    let last = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect::<String>());
    match last {
        Some(line) => format!("the research bridge printed no JSON answer (it said: {line})"),
        None => "the research bridge printed no JSON answer".to_string(),
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m) | Self::Failed(m) | Self::Reported(m) => f.write_str(m),
        }
    }
}
impl std::error::Error for BridgeError {}

/// One saved provider profile, as the bridge lists it. The key is never included: only
/// whether one is saved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub minutes_per_game: u32,
    #[serde(default)]
    pub max_turns: u32,
    /// Result of the last capability check; `None` = not checked yet.
    #[serde(default)]
    pub tools_ok: Option<bool>,
    #[serde(default)]
    pub vision: Option<bool>,
    #[serde(default)]
    pub has_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Capability {
    pub ok: bool,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct JobStatus {
    #[serde(default)]
    pub job_id: Option<String>,
    /// `idle`, `running`, `paused` or `finished`.
    pub state: String,
    #[serde(default)]
    pub progress: Option<Value>,
    #[serde(default)]
    pub next_line: usize,
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub results: Vec<Value>,
    #[serde(default)]
    pub errors: Vec<Value>,
}

/// What the person asked to research. `games` are absolute paths of plain game files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JobRequest {
    pub system: String,
    /// `independent`, `documented` or `combined`.
    pub mode: String,
    pub profiles: Vec<String>,
    pub games: Vec<String>,
    /// The same budget for every model, so a comparison is fair. `None`: each profile's own budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// What to look for; `None` is the tools' usual search for hidden menus and debug modes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objective: Option<crate::research_job::JobObjective>,
    /// The person asked for an investigation that already ended to be done again. Without it the runner refuses a
    /// repeat and shows the earlier result.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

#[derive(Debug, Clone)]
pub struct RosettaBridge {
    script: PathBuf,
    python: String,
}

impl RosettaBridge {
    /// The collection folder this bridge belongs to (the folder holding `tools/`).
    pub fn collection_root(&self) -> Option<PathBuf> {
        self.script.parent()?.parent().map(Path::to_path_buf)
    }

    /// Finds the bridge in a ROSETTA collection folder. The script must be a regular file
    /// (not a link), so a planted link cannot redirect what gets run.
    pub fn locate(collection: &Path) -> Result<Self, BridgeError> {
        let script = collection.join("tools").join("rosetta_bridge.py");
        match std::fs::symlink_metadata(&script) {
            Ok(meta) if meta.file_type().is_file() => Ok(Self {
                script,
                python: "python3".to_string(),
            }),
            _ => Err(BridgeError::NotFound(format!(
                "no ROSETTA research tools found in {} (expected tools/rosetta_bridge.py)",
                collection.display()
            ))),
        }
    }

    /// Uses another interpreter or wrapper (tests use a shell script as a fake bridge).
    pub fn with_interpreter(mut self, program: &str) -> Self {
        self.python = program.to_string();
        self
    }

    fn call(
        &self,
        args: &[&str],
        body: Option<&Value>,
        limit: Duration,
    ) -> Result<Value, BridgeError> {
        let mut command = Command::new(&self.python);
        if self.python == "python3" {
            command.arg("-I");
        }
        let mut child = command
            .arg(&self.script)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                BridgeError::Failed(format!("could not start the research bridge: {e}"))
            })?;
        if let Some(mut stdin) = child.stdin.take()
            && let Some(body) = body
        {
            // A broken pipe means the bridge already exited; its answer says why.
            let _ = stdin.write_all(body.to_string().as_bytes());
        }
        let mut stdout = child.stdout.take().expect("piped");
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            text
        });
        // Kept (bounded) so "printed no JSON answer" can say what the helper complained about.
        let mut stderr = child.stderr.take().expect("piped");
        let error_reader = std::thread::spawn(move || {
            // Drained to the end so the helper never blocks on a full pipe; only the tail is kept.
            let (mut tail, mut chunk) = (Vec::<u8>::new(), [0u8; 4096]);
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&chunk[..n]);
                if tail.len() > 8192 {
                    tail.drain(..tail.len() - 8192);
                }
            }
            String::from_utf8_lossy(&tail).into_owned()
        });
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if started.elapsed() > limit => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(BridgeError::Failed(format!(
                        "the research bridge did not answer within {} seconds",
                        limit.as_secs()
                    )));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(BridgeError::Failed(e.to_string())),
            }
        }
        let text = reader.join().unwrap_or_default();
        let last = text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let value: Value = serde_json::from_str(last).map_err(|_| {
            BridgeError::Failed(no_json_answer(&error_reader.join().unwrap_or_default()))
        })?;
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return Err(BridgeError::Reported(message.to_string()));
        }
        Ok(value)
    }

    fn field<T: for<'de> Deserialize<'de>>(value: &Value, key: &str) -> Result<T, BridgeError> {
        serde_json::from_value(value.get(key).cloned().unwrap_or(Value::Null))
            .map_err(|e| BridgeError::Failed(format!("unexpected answer for {key}: {e}")))
    }

    pub fn providers(&self) -> Result<Vec<Profile>, BridgeError> {
        Self::field(&self.call(&["providers"], None, QUICK)?, "profiles")
    }

    /// `api_key`: `None` keeps the saved key, `Some("")` removes it, text replaces it.
    pub fn save_provider(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<(), BridgeError> {
        self.call(
            &["provider-save"],
            Some(&json!({ "profile": profile, "api_key": api_key })),
            QUICK,
        )
        .map(|_| ())
    }

    pub fn delete_provider(&self, name: &str) -> Result<(), BridgeError> {
        self.call(&["provider-delete", name], None, QUICK)
            .map(|_| ())
    }

    fn form(profile: &Profile, api_key: Option<&str>) -> Value {
        json!({ "profile": profile, "api_key": api_key })
    }

    /// Model discovery against the configured address (works on an unsaved form).
    pub fn models(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<Vec<String>, BridgeError> {
        Self::field(
            &self.call(&["models"], Some(&Self::form(profile, api_key)), NETWORK)?,
            "models",
        )
    }

    pub fn test_connection(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<(bool, String), BridgeError> {
        let v = self.call(&["test"], Some(&Self::form(profile, api_key)), NETWORK)?;
        Ok((
            v.get("ok").and_then(Value::as_bool).unwrap_or(false),
            v.get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ))
    }

    pub fn capabilities(
        &self,
        profile: &Profile,
        api_key: Option<&str>,
    ) -> Result<Vec<(String, Capability)>, BridgeError> {
        let v = self.call(
            &["capabilities"],
            Some(&Self::form(profile, api_key)),
            NETWORK,
        )?;
        let map: serde_json::Map<String, Value> = Self::field(&v, "capabilities")?;
        map.into_iter()
            .map(|(k, c)| {
                serde_json::from_value(c)
                    .map(|c| (k, c))
                    .map_err(|e| BridgeError::Failed(e.to_string()))
            })
            .collect()
    }

    /// Refuses a research helper older than [`REQUIRED_HELPER_VERSION`] (or one that does not report a version at all).
    pub fn check_version(&self) -> Result<(), BridgeError> {
        let found = self
            .call(&["version"], None, QUICK)
            .ok()
            .and_then(|v| v.get("bridge_version").and_then(Value::as_u64));
        match found {
            Some(n) if n >= REQUIRED_HELPER_VERSION => Ok(()),
            other => Err(BridgeError::Failed(format!(
                "The research tools in your ROSETTA folder are out of date (version {}, this EmuWiz needs {REQUIRED_HELPER_VERSION} or newer). Update the tools folder from your current ROSETTA copy; nothing was started.",
                other.map_or_else(|| "unknown".to_string(), |n| n.to_string())
            ))),
        }
    }

    /// `(system id, supported, reason when not)`.
    pub fn systems(&self) -> Result<Vec<(String, bool, String)>, BridgeError> {
        let v = self.call(&["systems"], None, QUICK)?;
        let map: serde_json::Map<String, Value> = Self::field(&v, "systems")?;
        Ok(map
            .into_iter()
            .map(|(k, s)| {
                (
                    k,
                    s.get("supported").and_then(Value::as_bool).unwrap_or(false),
                    s.get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                )
            })
            .collect())
    }

    /// Starts a research worker. Call only from an explicit Start press.
    pub fn job_start(&self, request: &JobRequest) -> Result<String, BridgeError> {
        let v = self.call(
            &["job-start"],
            Some(&serde_json::to_value(request).expect("plain data")),
            QUICK,
        )?;
        Self::field(&v, "job_id")
    }

    pub fn job_status(&self, from_line: usize) -> Result<JobStatus, BridgeError> {
        let from = from_line.to_string();
        let v = self.call(&["job-status", "--from", &from], None, QUICK)?;
        serde_json::from_value(v)
            .map_err(|e| BridgeError::Failed(format!("unexpected status: {e}")))
    }

    /// Records (or takes back) the person's own word that a finding worked while they played. It never changes a proof.
    /// Answers the date now on record.
    pub fn finding_confirm(
        &self,
        job_key: &str,
        finding_id: &str,
        confirmed: bool,
    ) -> Result<Option<String>, BridgeError> {
        let v = self.call(
            &["finding-confirm"],
            Some(&serde_json::json!({
                "job_key": job_key, "finding_id": finding_id, "confirmed": confirmed
            })),
            QUICK,
        )?;
        Self::field(&v, "confirmed_by_owner")
    }

    pub fn job_pause(&self) -> Result<(), BridgeError> {
        self.call(&["job-pause"], None, QUICK).map(|_| ())
    }
    pub fn job_resume(&self) -> Result<(), BridgeError> {
        self.call(&["job-resume"], None, QUICK).map(|_| ())
    }
    pub fn job_stop(&self) -> Result<(), BridgeError> {
        self.call(&["job-stop"], None, QUICK).map(|_| ())
    }

    /// Every finished research run (for comparing models).
    pub fn compare(&self) -> Result<Vec<Value>, BridgeError> {
        Self::field(&self.call(&["compare"], None, QUICK)?, "runs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake bridge: a shell script that records its arguments and standard input, then prints `reply`.
    fn fake(dir: &Path, reply: &str) -> RosettaBridge {
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        let script = dir.join("tools/rosetta_bridge.py");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$@\" > \"{d}/args.txt\"\ncat > \"{d}/stdin.txt\"\necho '{reply}'\n",
                d = dir.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        RosettaBridge::locate(dir)
            .unwrap()
            .with_interpreter("/bin/sh")
    }

    #[test]
    fn a_helper_that_prints_no_json_says_what_it_complained_about() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        let script = dir.path().join("tools/rosetta_bridge.py");
        std::fs::write(
            &script,
            "#!/bin/sh\ncat > /dev/null\necho 'oops' >&2\necho 'ModuleNotFoundError: no module named x' >&2\necho 'not json'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bridge = RosettaBridge::locate(dir.path())
            .unwrap()
            .with_interpreter("/bin/sh");
        let error = bridge.job_pause().unwrap_err().to_string();
        assert!(error.contains("printed no JSON answer"), "{error}");
        assert!(error.contains("ModuleNotFoundError"), "{error}");
        assert_eq!(
            no_json_answer(""),
            "the research bridge printed no JSON answer"
        );
    }

    #[test]
    fn missing_tools_are_reported_not_run() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            RosettaBridge::locate(dir.path()),
            Err(BridgeError::NotFound(_))
        ));
    }

    #[test]
    fn a_linked_bridge_script_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        std::fs::write(dir.path().join("real.py"), "x").unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("real.py"),
            dir.path().join("tools/rosetta_bridge.py"),
        )
        .unwrap();
        assert!(matches!(
            RosettaBridge::locate(dir.path()),
            Err(BridgeError::NotFound(_))
        ));
    }

    #[test]
    fn the_key_goes_to_standard_input_never_the_command_line_and_is_not_listed_back() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), r#"{"ok": true}"#);
        let profile = Profile {
            name: "home".into(),
            base_url: "http://127.0.0.1:8080/v1".into(),
            ..Default::default()
        };
        bridge
            .save_provider(&profile, Some("k-test-value"))
            .unwrap();
        let args = std::fs::read_to_string(dir.path().join("args.txt")).unwrap();
        let stdin = std::fs::read_to_string(dir.path().join("stdin.txt")).unwrap();
        assert_eq!(args.trim(), "provider-save");
        assert!(!args.contains("k-test-value"));
        assert!(stdin.contains("k-test-value"));
        let listed = fake(
            dir.path(),
            r#"{"profiles": [{"name": "home", "base_url": "http://x/v1", "has_key": true}]}"#,
        )
        .providers()
        .unwrap();
        assert!(listed[0].has_key);
        assert_eq!(listed[0].name, "home");
    }

    #[test]
    fn an_error_answer_is_returned_as_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), r#"{"error": "snes: not supported yet"}"#);
        let request = JobRequest {
            system: "snes".into(),
            mode: "independent".into(),
            profiles: vec![],
            games: vec![],
            minutes: None,
            max_turns: None,
            objective: None,
            again: false,
        };
        assert_eq!(
            bridge.job_start(&request),
            Err(BridgeError::Reported("snes: not supported yet".into()))
        );
    }

    #[test]
    fn job_status_parses_progress_lines_and_results() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(
            dir.path(),
            r#"{"job_id":"j1","state":"running","progress":{"i":1,"total":2},"next_line":3,"lines":["a","b","c"],"results":[],"errors":[]}"#,
        );
        let s = bridge.job_status(0).unwrap();
        assert_eq!(
            (s.state.as_str(), s.next_line, s.lines.len()),
            ("running", 3, 3)
        );
    }

    #[test]
    fn a_silent_or_hung_bridge_times_out_without_leaving_a_process() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("tools")).unwrap();
        std::fs::write(
            dir.path().join("tools/rosetta_bridge.py"),
            "#!/bin/sh\nexec sleep 30\n",
        )
        .unwrap();
        let bridge = RosettaBridge::locate(dir.path())
            .unwrap()
            .with_interpreter("/bin/sh");
        let started = Instant::now();
        let err = bridge
            .call(&["providers"], None, Duration::from_millis(300))
            .unwrap_err();
        assert!(matches!(err, BridgeError::Failed(m) if m.contains("did not answer")));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn non_json_output_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), "not json");
        assert!(matches!(bridge.systems(), Err(BridgeError::Failed(_))));
    }
    #[test]
    fn a_helper_older_than_required_is_refused_and_a_current_one_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let old = fake(dir.path(), r#"{"bridge_version":1}"#);
        let err = old.check_version().unwrap_err().to_string();
        assert!(
            err.contains("out of date") && err.contains("version 1"),
            "{err}"
        );
        let dir = tempfile::tempdir().unwrap();
        let current = fake(
            dir.path(),
            &format!(r#"{{"bridge_version":{REQUIRED_HELPER_VERSION}}}"#),
        );
        assert!(current.check_version().is_ok());
    }

    #[test]
    fn a_helper_that_reports_no_version_is_treated_as_out_of_date() {
        // An old helper answers an unknown command with an error object (or nothing useful).
        let dir = tempfile::tempdir().unwrap();
        let bridge = fake(dir.path(), r#"{"error":"unknown command"}"#);
        let err = bridge.check_version().unwrap_err().to_string();
        assert!(
            err.contains("out of date") && err.contains("unknown"),
            "{err}"
        );
    }
    #[test]
    fn the_shipped_helper_reports_the_version_this_build_requires() {
        assert_eq!(shipped_helper_version(), Some(REQUIRED_HELPER_VERSION));
    }

    #[test]
    fn every_helper_script_in_the_source_folder_is_in_the_bundle() {
        // A dependency added to tools/rosetta/ but forgotten in HELPER_FILES would be missing after an update.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/rosetta");
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            if name.ends_with(".py") && !name.starts_with("test_") {
                assert!(
                    HELPER_FILES.iter().any(|f| f.0 == name),
                    "{name} is not in HELPER_FILES"
                );
            }
        }
    }

    #[test]
    fn the_bundle_holds_no_personal_paths_or_secrets() {
        for (name, text) in HELPER_FILES {
            for bad in ["/home/", "/mnt/", "davedap", "192.168."] {
                assert!(!text.contains(bad), "{name} contains {bad}");
            }
        }
    }

    fn helper_dir(old_version: Option<u64>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(tools.join("local_researcher.py"), "engine, untouched").unwrap();
        if let Some(v) = old_version {
            std::fs::write(
                tools.join("rosetta_bridge.py"),
                format!("BRIDGE_VERSION = {v}\n"),
            )
            .unwrap();
        }
        dir
    }

    fn read(dir: &tempfile::TempDir, name: &str) -> String {
        std::fs::read_to_string(dir.path().join("tools").join(name)).unwrap()
    }

    #[test]
    fn an_older_helper_file_that_is_not_utf8_is_backed_up_not_treated_as_missing() {
        let dir = helper_dir(Some(1));
        let raw: &[u8] = &[0xff, 0xfe, b'm', b'i', b'n', b'e'];
        std::fs::write(dir.path().join("tools/rosetta_providers.py"), raw).unwrap();
        install_helper(dir.path()).unwrap();
        assert_eq!(
            std::fs::read(dir.path().join("tools/rosetta_providers.py.previous")).unwrap(),
            raw,
            "the person's undecodable file is kept byte for byte before it is replaced"
        );
    }

    #[test]
    fn an_older_helper_is_replaced_whole_keeping_the_old_and_the_engine() {
        let dir = helper_dir(Some(1));
        let HelperUpdate::Installed(names) = install_helper(dir.path()).unwrap() else {
            panic!("expected an install");
        };
        assert_eq!(names.len(), HELPER_FILES.len());
        for (name, text) in HELPER_FILES {
            assert_eq!(read(&dir, name), text);
        }
        assert_eq!(
            read(&dir, "rosetta_bridge.py.previous"),
            "BRIDGE_VERSION = 1\n"
        );
        assert_eq!(read(&dir, "local_researcher.py"), "engine, untouched");
        // no staging folder or half-written file is left behind
        let left: Vec<_> = std::fs::read_dir(dir.path().join("tools"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        // and a second update changes nothing
        assert_eq!(
            install_helper(dir.path()).unwrap(),
            HelperUpdate::AlreadyCurrent
        );
    }

    #[test]
    fn a_missing_helper_is_installed_in_full() {
        let dir = helper_dir(None);
        assert!(matches!(
            install_helper(dir.path()).unwrap(),
            HelperUpdate::Installed(n) if n.len() == HELPER_FILES.len()
        ));
        assert!(!dir.path().join("tools/rosetta_bridge.py.previous").exists());
    }

    #[test]
    fn a_newer_helper_is_never_replaced_by_the_older_bundle() {
        let dir = helper_dir(Some(shipped_helper_version().unwrap() + 5));
        let newer = read(&dir, "rosetta_bridge.py");
        let update = install_helper(dir.path()).unwrap();
        assert_eq!(
            update,
            HelperUpdate::KeptNewer(shipped_helper_version().unwrap() + 5)
        );
        assert_eq!(read(&dir, "rosetta_bridge.py"), newer);
        assert!(!dir.path().join("tools/rosetta_job.py").exists());
        assert!(!dir.path().join("tools/rosetta_bridge.py.previous").exists());
    }

    #[test]
    fn the_same_version_keeps_the_persons_copy_and_only_fills_in_missing_files() {
        let v = shipped_helper_version().unwrap();
        let dir = helper_dir(None);
        // the person's own working copy: same version, their own edit
        let own = format!("{}\n# my local note\n", HELPER_FILES[0].1);
        std::fs::write(dir.path().join("tools/rosetta_bridge.py"), &own).unwrap();
        assert_eq!(v, shipped_helper_version().unwrap());
        let HelperUpdate::Installed(names) = install_helper(dir.path()).unwrap() else {
            panic!("the other files are missing");
        };
        assert!(!names.contains(&"rosetta_bridge.py".to_string()));
        assert_eq!(read(&dir, "rosetta_bridge.py"), own);
        assert_eq!(names.len(), HELPER_FILES.len() - 1);
    }

    #[test]
    fn a_bundle_that_does_not_start_is_refused_and_nothing_changes() {
        let dir = helper_dir(Some(1));
        let broken = [(
            "rosetta_bridge.py",
            "BRIDGE_VERSION = 9\nraise SystemExit('broken')\n",
        )];
        let err = install_files(dir.path(), &broken).unwrap_err().to_string();
        assert!(err.contains("did not start cleanly"), "{err}");
        assert_eq!(read(&dir, "rosetta_bridge.py"), "BRIDGE_VERSION = 1\n");
        assert!(!dir.path().join("tools/rosetta_bridge.py.previous").exists());
        assert!(
            std::fs::read_dir(dir.path().join("tools"))
                .unwrap()
                .all(|e| !e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".helper-staging"))
        );
    }

    #[test]
    fn a_job_runner_that_does_not_parse_is_refused() {
        let dir = helper_dir(Some(1));
        let bundle = [
            (
                "rosetta_bridge.py",
                "BRIDGE_VERSION = 9\nimport sys\nprint('{\"bridge_version\": 9}')\n",
            ),
            ("rosetta_job.py", "def broken(:\n"),
        ];
        let err = install_files(dir.path(), &bundle).unwrap_err().to_string();
        assert!(err.contains("rosetta_job.py is not valid"), "{err}");
        assert_eq!(read(&dir, "rosetta_bridge.py"), "BRIDGE_VERSION = 1\n");
    }

    #[test]
    fn install_helper_refuses_a_missing_tools_folder_and_a_symlinked_target() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            install_helper(dir.path()),
            Err(BridgeError::NotFound(_))
        ));
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let elsewhere = dir.path().join("elsewhere.py");
        std::fs::write(&elsewhere, "keep me").unwrap();
        std::os::unix::fs::symlink(&elsewhere, tools.join("rosetta_job.py")).unwrap();
        assert!(matches!(
            install_helper(dir.path()),
            Err(BridgeError::Failed(_))
        ));
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "keep me");
    }

    #[test]
    fn a_symlinked_backup_or_temp_path_is_refused_and_its_target_is_untouched() {
        for link_name in [
            "rosetta_bridge.py.previous".to_string(),
            format!(".rosetta_bridge.py.new-{}", std::process::id()),
            ".rosetta_bridge.py.new".to_string(),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let tools = dir.path().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            std::fs::write(tools.join("rosetta_bridge.py"), "old helper").unwrap();
            let outside = dir.path().join("outside.txt");
            std::fs::write(&outside, "keep me").unwrap();
            std::os::unix::fs::symlink(&outside, tools.join(&link_name)).unwrap();
            let result = install_helper(dir.path());
            assert_eq!(
                std::fs::read_to_string(&outside).unwrap(),
                "keep me",
                "{link_name} was written through"
            );
            // the fixed `.new` name is no longer used at all, so only the other two paths must make the install fail
            if link_name != ".rosetta_bridge.py.new" {
                assert!(result.is_err(), "{link_name}");
                assert_eq!(
                    std::fs::read_to_string(tools.join("rosetta_bridge.py")).unwrap(),
                    "old helper"
                );
            }
        }
    }

    /// The helper's own tests, among them the ten addresses of a real game that an older check called verified wrongly.
    #[test]
    fn the_research_helpers_own_tests_pass_with_python() {
        let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/rosetta");
        for (name, needs) in [
            (
                "test_rosetta_verify.py",
                "test_the_ten_bytes_that_fooled_the_held_value_check",
            ),
            (
                "test_rosetta_value_job.py",
                "test_a_proven_finding_is_not_verified_while_one_requirement_is_missing",
            ),
            (
                "test_rosetta_record.py",
                "test_a_verified_from_the_older_check",
            ),
            ("test_rosetta_context.py", "test_a_model_that_comes_back"),
            (
                "test_rosetta_switch_job.py",
                "test_another_screen_is_proven_with_two_pictures_and_never_verified",
            ),
        ] {
            let out = match std::process::Command::new("python3")
                .args(["-I", "-B", "-W", "ignore", name, "-v"])
                .current_dir(&tools)
                .output()
            {
                Ok(out) => out,
                Err(e) if std::env::var_os("CI").is_none() => {
                    eprintln!("NOT RUN, no Python here: {e}");
                    return;
                }
                Err(e) => panic!("the helper's tests must run in CI: {e}"),
            };
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{name}: {said}");
            assert!(said.contains(needs), "{name} did not run {needs}: {said}");
        }
    }

    #[test]
    fn the_shipped_helper_passes_its_own_self_test() {
        // The self-test is the regression guard for `job-status --from N` and the systems table (it fails on the old helper).
        let Ok(python) = std::process::Command::new("python3")
            .arg("--version")
            .output()
        else {
            return; // no Python here: the self-test runs wherever Python exists
        };
        assert!(python.status.success());
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        install_helper(dir.path()).unwrap();
        std::fs::write(
            tools.join("test_rosetta_bridge.py"),
            include_str!("../../../tools/rosetta/test_rosetta_bridge.py"),
        )
        .unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "test_rosetta_bridge.py"])
            .current_dir(&tools)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
