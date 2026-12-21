//! Persistent automatic-maintenance preferences and the bulk update plan for
//! the Emulator Updates workflow.
//!
//! Preferences say whether EmuWiz checks for updates by itself, whether it may
//! install the safe ones by itself, and which emulators are left alone. A
//! missing or damaged file means the defaults: check automatically, never
//! install without being asked. Nothing here changes an installation: the plan
//! only names what the existing, journalled update machinery may do.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::emulator_update::UpdateStatus;
use crate::emulator_update_centre::{InstallMethod, UpdateCentreRow};

const FILE_NAME: &str = "emulator_maintenance.json";
const DEFAULT_CHECK_HOURS: u32 = 24;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MaintenancePrefs {
    /// Look for updates in the background, at most every `check_hours`.
    #[serde(default = "yes")]
    pub auto_check: bool,
    /// Install updates EmuWiz can apply itself (with Undo) without asking.
    #[serde(default)]
    pub auto_install: bool,
    #[serde(default = "default_hours")]
    pub check_hours: u32,
    /// Emulator names (as labelled) the player excluded from automatic work.
    #[serde(default)]
    pub opted_out: BTreeSet<String>,
    #[serde(default)]
    pub last_check_unix: u64,
}

fn yes() -> bool {
    true
}
fn default_hours() -> u32 {
    DEFAULT_CHECK_HOURS
}

impl Default for MaintenancePrefs {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_install: false,
            check_hours: DEFAULT_CHECK_HOURS,
            opted_out: BTreeSet::new(),
            last_check_unix: 0,
        }
    }
}

impl MaintenancePrefs {
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        crate::app_dirs::config_dir()
            .ok()
            .map(|d| d.join(FILE_NAME))
    }

    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Writes the whole file or nothing (temporary file, then rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    #[must_use]
    pub fn check_due(&self, now_unix: u64) -> bool {
        self.auto_check
            && now_unix.saturating_sub(self.last_check_unix)
                >= u64::from(self.check_hours.max(1)) * 3600
    }
}

/// How one pending update would be applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateLane {
    /// EmuWiz replaces the program itself through the staged, journalled
    /// update with a checksum and Undo.
    SelfManaged,
    /// `flatpak update` for the user's own installation, remembering the
    /// previous commit so it can be put back.
    FlatpakUser { app_id: String },
    /// Owned by the distribution: EmuWiz never replaces it. The exact command
    /// to run is shown instead.
    DistributionCommand { command: String },
    /// Nothing automatic is possible; `why` says what to do.
    Manual { why: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedUpdate {
    pub emulator: String,
    pub executable_path: PathBuf,
    pub from: Option<String>,
    pub to: String,
    pub lane: UpdateLane,
    /// True when the player's preferences allow doing it without asking.
    pub automatic: bool,
}

/// Every pending update with the way it would be applied. Opted-out
/// emulators are listed as `Manual` so nothing is hidden, but never automatic.
#[must_use]
pub fn bulk_update_plan(rows: &[UpdateCentreRow], prefs: &MaintenancePrefs) -> Vec<PlannedUpdate> {
    rows.iter()
        .filter(|r| r.result.status == UpdateStatus::UpdateAvailable)
        .filter_map(|row| {
            let result = &row.result;
            let to = result.available_version.clone()?;
            let name = result.emulator.label().to_string();
            let opted_out = prefs.opted_out.contains(&name);
            let lane = match row.install_method {
                InstallMethod::FlatpakUser => {
                    match crate::emulator_resolve::wrapper_target(&result.executable_path) {
                        Some(crate::emulator_resolve::WrapperTarget::Flatpak(app_id)) => {
                            UpdateLane::FlatpakUser { app_id }
                        }
                        _ => UpdateLane::Manual {
                            why: "Update it with: flatpak update".into(),
                        },
                    }
                }
                InstallMethod::FlatpakSystem => UpdateLane::DistributionCommand {
                    command: "flatpak update".into(),
                },
                InstallMethod::DistroPackage => UpdateLane::DistributionCommand {
                    command: "sudo apt install --only-upgrade <package>".into(),
                },
                _ => match &row.auto_unavailable_reason {
                    None => UpdateLane::SelfManaged,
                    Some(why) => UpdateLane::Manual { why: why.clone() },
                },
            };
            let automatic = prefs.auto_install
                && !opted_out
                && matches!(
                    lane,
                    UpdateLane::SelfManaged | UpdateLane::FlatpakUser { .. }
                );
            Some(PlannedUpdate {
                emulator: name,
                executable_path: result.executable_path.clone(),
                from: result.installed_version.clone(),
                to,
                lane,
                automatic,
            })
        })
        .collect()
}

/// What a user-level Flatpak update changed, kept so it can be put back.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FlatpakUpdateRecord {
    pub app_id: String,
    pub from_commit: String,
    pub to_commit: String,
    pub from_version: Option<String>,
    pub finished_unix: u64,
}

const FLATPAK_UPDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

fn run_flatpak(args: &[&str]) -> Result<String, String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("flatpak")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        if started.elapsed() > FLATPAK_UPDATE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("flatpak did not finish in time".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(400)
            .collect());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn flatpak_commit(app_id: &str) -> Result<String, String> {
    run_flatpak(&["info", "--user", "--show-commit", app_id])
}

/// Updates one of the player's own (user-level) Flatpaks. Refuses while it is
/// running. The commit before the update is recorded in `record_dir`, so
/// [`flatpak_rollback_user`] can restore it. System-level Flatpaks and
/// distribution packages are never touched here.
pub fn flatpak_update_user(app_id: &str, record_dir: &Path) -> Result<FlatpakUpdateRecord, String> {
    if app_id.is_empty()
        || app_id.starts_with('-')
        || !app_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("not a Flatpak application id".into());
    }
    if run_flatpak(&["ps", "--columns=application"])?
        .lines()
        .any(|l| l.trim() == app_id)
    {
        return Err(format!("{app_id} is running; close it before updating"));
    }
    let from_commit = flatpak_commit(app_id)?;
    let from_version = run_flatpak(&["info", "--user", app_id]).ok().and_then(|t| {
        t.lines().find_map(|l| {
            l.trim()
                .strip_prefix("Version:")
                .map(|v| v.trim().to_string())
        })
    });
    std::fs::create_dir_all(record_dir).map_err(|e| e.to_string())?;
    run_flatpak(&["update", "--user", "-y", "--noninteractive", app_id])?;
    let to_commit = flatpak_commit(app_id)?;
    let record = FlatpakUpdateRecord {
        app_id: app_id.to_string(),
        from_commit,
        to_commit,
        from_version,
        finished_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };
    let file = record_dir.join(format!("{app_id}-{}.json", record.finished_unix));
    std::fs::write(
        &file,
        serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("updated, but the Undo record could not be written: {e}"))?;
    Ok(record)
}

/// Puts a Flatpak back to the commit recorded before its update.
pub fn flatpak_rollback_user(record: &FlatpakUpdateRecord) -> Result<(), String> {
    if flatpak_commit(&record.app_id)? != record.to_commit {
        return Err("the application changed since this update; nothing was rolled back".into());
    }
    let commit = format!("--commit={}", record.from_commit);
    run_flatpak(&[
        "update",
        "--user",
        "-y",
        "--noninteractive",
        &commit,
        &record.app_id,
    ])?;
    (flatpak_commit(&record.app_id)? == record.from_commit)
        .then_some(())
        .ok_or_else(|| "the rollback did not reach the earlier version".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_check_automatically_and_never_install_unasked() {
        let p = MaintenancePrefs::default();
        assert!(p.auto_check && !p.auto_install);
        assert!(p.check_due(1_000_000));
        let mut q = p.clone();
        q.last_check_unix = 1_000_000 - 3600;
        assert!(!q.check_due(1_000_000));
    }

    #[test]
    fn prefs_round_trip_and_a_damaged_file_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("emulator_maintenance.json");
        let mut p = MaintenancePrefs::default();
        p.auto_install = true;
        p.opted_out.insert("PCSX2".into());
        p.save(&path).unwrap();
        assert_eq!(MaintenancePrefs::load(&path), p);
        std::fs::write(&path, b"{ nope").unwrap();
        assert_eq!(MaintenancePrefs::load(&path), MaintenancePrefs::default());
    }

    #[test]
    fn an_invalid_flatpak_id_is_refused_before_anything_runs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(flatpak_update_user("x; rm -rf /", dir.path()).is_err());
        assert!(flatpak_update_user("--commit=abc", dir.path()).is_err());
        assert!(flatpak_update_user("", dir.path()).is_err());
    }
}
