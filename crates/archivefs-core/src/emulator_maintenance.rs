//! Persistent automatic-maintenance preferences and the bulk update plan for
//! the Emulator Updates workflow.
//!
//! Preferences say whether EmuWiz checks for updates by itself, whether it may
//! install the safe ones by itself, and which emulators are left alone. A
//! missing file means the defaults (check automatically, never install
//! without being asked); a damaged file is kept as `.bad` and the defaults are
//! used. The plan only names what the existing, journalled machinery may do,
//! and the executors refuse on their own when an automatic trigger is not
//! allowed by the preferences.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::emulator_update::UpdateStatus;
use crate::emulator_update_centre::{InstallMethod, UpdateCentreRow};

const FILE_NAME: &str = "emulator_maintenance.json";
const DEFAULT_CHECK_HOURS: u32 = 24;

/// Preference writes in this process never interleave.
static PREFS_WRITE: Mutex<()> = Mutex::new(());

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
    /// Emulator name -> the version the player rolled back from. That exact
    /// version is never installed automatically again; the player can still
    /// choose it by hand, and a newer one clears the hold.
    #[serde(default)]
    pub held_back: BTreeMap<String, String>,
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
            held_back: BTreeMap::new(),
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

    /// Reads the file. A missing file is the defaults; a damaged one is
    /// copied to `<name>.bad` (never overwritten once kept) and the defaults
    /// are used.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        match serde_json::from_slice(&bytes) {
            Ok(prefs) => prefs,
            Err(_) => {
                let bad = path.with_extension("json.bad");
                if !bad.exists() {
                    let _ = std::fs::write(&bad, &bytes);
                }
                Self::default()
            }
        }
    }

    /// Writes the whole file or nothing (fsynced temporary file, then rename).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let _guard = PREFS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        self.save_locked(path)
    }

    fn save_locked(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    /// Reads, changes and writes under one lock, so two settings changes in
    /// this process cannot overwrite each other.
    pub fn update(path: &Path, change: impl FnOnce(&mut Self)) -> std::io::Result<Self> {
        let _guard = PREFS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
        let mut prefs = Self::load(path);
        change(&mut prefs);
        prefs.save_locked(path)?;
        Ok(prefs)
    }

    #[must_use]
    pub fn check_due(&self, now_unix: u64) -> bool {
        self.auto_check
            && now_unix.saturating_sub(self.last_check_unix)
                >= u64::from(self.check_hours.max(1)) * 3600
    }

    /// After a rollback: do not put that version back by itself.
    pub fn hold_after_rollback(&mut self, emulator: &str, rolled_back_from: &str) {
        self.held_back
            .insert(emulator.to_string(), rolled_back_from.to_string());
    }

    #[must_use]
    pub fn is_held(&self, emulator: &str, version: &str) -> bool {
        self.held_back.get(emulator).is_some_and(|v| v == version)
    }

    /// May an update of `emulator` start without the player asking?
    #[must_use]
    pub fn allows_automatic(&self, emulator: &str) -> bool {
        self.auto_install && !self.opted_out.contains(emulator)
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
    /// Owned by the distribution or the system: EmuWiz never replaces it. The
    /// exact command to run is shown instead.
    DistributionCommand { command: String },
    /// Nothing automatic is possible (hand-built or custom installs such as
    /// xemu-kvm, unknown methods); `why` says what to do.
    Manual { why: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedUpdate {
    pub emulator: String,
    pub executable_path: PathBuf,
    pub from: Option<String>,
    pub to: String,
    pub lane: UpdateLane,
    /// True only when the preferences allow doing it without asking, the
    /// emulator is not opted out, the version is not held back, and the lane
    /// is one EmuWiz can apply with recovery protection.
    pub automatic: bool,
}

/// Every pending update with the way it would be applied. Opted-out and
/// held-back emulators keep their real lane (so a manual update stays
/// possible) but are never `automatic`.
#[must_use]
pub fn bulk_update_plan(rows: &[UpdateCentreRow], prefs: &MaintenancePrefs) -> Vec<PlannedUpdate> {
    rows.iter()
        .filter(|r| r.result.status == UpdateStatus::UpdateAvailable)
        .filter_map(|row| {
            let result = &row.result;
            let to = result.available_version.clone()?;
            let name = result.emulator.label().to_string();
            // Every install method is named: a new one will not compile until
            // it is placed here deliberately.
            let lane = match row.install_method {
                InstallMethod::FlatpakUser => {
                    match crate::emulator_resolve::wrapper_target(&result.executable_path) {
                        Some(crate::emulator_resolve::WrapperTarget::Flatpak(app_id)) => {
                            UpdateLane::FlatpakUser { app_id }
                        }
                        _ => UpdateLane::Manual {
                            why: "Update it with: flatpak update --user".into(),
                        },
                    }
                }
                InstallMethod::FlatpakSystem => UpdateLane::DistributionCommand {
                    command: "flatpak update".into(),
                },
                InstallMethod::DistroPackage => UpdateLane::DistributionCommand {
                    command: "sudo apt install --only-upgrade <package>".into(),
                },
                InstallMethod::AppImage | InstallMethod::Binary => {
                    match &row.auto_unavailable_reason {
                        None => UpdateLane::SelfManaged,
                        Some(why) => UpdateLane::Manual { why: why.clone() },
                    }
                }
                InstallMethod::Custom => UpdateLane::Manual {
                    why: row.auto_unavailable_reason.clone().unwrap_or_else(|| {
                        "This install was set up by hand; update it the way you installed it."
                            .into()
                    }),
                },
            };
            let automatic = prefs.allows_automatic(&name)
                && !prefs.is_held(&name, &to)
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

/// Who asks for a Flatpak update. An automatic trigger is refused here when
/// the preferences do not allow it, whatever the caller decided.
#[derive(Clone, Copy, Debug)]
pub enum UpdateTrigger<'a> {
    /// The player pressed the button.
    User,
    Automatic {
        prefs: &'a MaintenancePrefs,
        emulator: &'a str,
        to_version: &'a str,
    },
}

impl UpdateTrigger<'_> {
    fn permit(self) -> Result<(), String> {
        match self {
            Self::User => Ok(()),
            Self::Automatic {
                prefs,
                emulator,
                to_version,
            } => {
                if !prefs.allows_automatic(emulator) {
                    Err(format!(
                        "automatic updates are off for {emulator}; it was not updated"
                    ))
                } else if prefs.is_held(emulator, to_version) {
                    Err(format!(
                        "{emulator} {to_version} was rolled back and is held; it was not updated"
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }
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

/// Written (fsynced) before an update starts, removed when the final record
/// exists: a crash in between leaves what is needed to put the app back.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PendingFlatpakUpdate {
    pub app_id: String,
    pub from_commit: String,
    pub started_unix: u64,
}

const QUICK_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);
const UPDATE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// Application ids are reverse-DNS names; nothing else is ever passed on.
#[must_use]
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && id.contains('.')
        && !id.starts_with(['-', '.'])
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// An OSTree commit id: 64 hex digits (40 accepted for older remotes).
#[must_use]
pub fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64) && commit.chars().all(|c| c.is_ascii_hexdigit())
}

fn run_flatpak(args: &[&str], limit: std::time::Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new("flatpak")
        .args(args)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Read both pipes while waiting, so a large answer cannot block the child.
    let mut out = child.stdout.take().ok_or("no output pipe")?;
    let mut err = child.stderr.take().ok_or("no error pipe")?;
    let out_reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = out.by_ref().take(4 << 20).read_to_end(&mut b);
        b
    });
    let err_reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = err.by_ref().take(1 << 20).read_to_end(&mut b);
        b
    });
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err("flatpak did not finish in time".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if !status.success() {
        return Err(String::from_utf8_lossy(&stderr)
            .trim()
            .chars()
            .take(400)
            .collect());
    }
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

fn flatpak_commit(app_id: &str) -> Result<String, String> {
    let commit = run_flatpak(&["info", "--user", "--show-commit", app_id], QUICK_LIMIT)?;
    valid_commit(&commit)
        .then_some(commit)
        .ok_or_else(|| "flatpak reported an unexpected commit id".into())
}

fn flatpak_running(app_id: &str) -> Result<bool, String> {
    Ok(run_flatpak(&["ps", "--columns=application"], QUICK_LIMIT)?
        .lines()
        .any(|l| l.trim() == app_id))
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn write_json_atomic(path: &Path, value: &impl Serialize) -> Result<(), String> {
    use std::io::Write;
    let dir = path.parent().ok_or("no folder for the record")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    tmp.write_all(&serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    tmp.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

fn pending_path(dir: &Path, app_id: &str) -> PathBuf {
    dir.join(format!("{app_id}.pending.json"))
}

/// Updates that started but never recorded their end (a crash or power
/// loss): each can be put back with its `from_commit`.
#[must_use]
pub fn pending_flatpak_updates(record_dir: &Path) -> Vec<PendingFlatpakUpdate> {
    std::fs::read_dir(record_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".pending.json"))
        .filter_map(|e| {
            serde_json::from_slice::<PendingFlatpakUpdate>(&std::fs::read(e.path()).ok()?).ok()
        })
        .filter(|p| valid_app_id(&p.app_id) && valid_commit(&p.from_commit))
        .collect()
}

/// Reads a saved record, refusing anything that is not a plain application id
/// and commit (a record is data from disk, never trusted).
pub fn load_record(path: &Path) -> Result<FlatpakUpdateRecord, String> {
    let record: FlatpakUpdateRecord =
        serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    validate_record(&record)?;
    Ok(record)
}

fn validate_record(record: &FlatpakUpdateRecord) -> Result<(), String> {
    if !valid_app_id(&record.app_id)
        || !valid_commit(&record.from_commit)
        || !valid_commit(&record.to_commit)
    {
        return Err("the saved update record is not valid; nothing was rolled back".into());
    }
    Ok(())
}

/// Updates one of the player's own (user-level) Flatpaks. Refuses while it is
/// running and, for an automatic trigger, when the preferences forbid it. The
/// commit before the update is saved first, so a crash can be put right and
/// [`flatpak_rollback_user`] can restore it. System-level Flatpaks and
/// distribution packages are never touched here.
pub fn flatpak_update_user(
    app_id: &str,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
) -> Result<FlatpakUpdateRecord, String> {
    trigger.permit()?;
    if !valid_app_id(app_id) {
        return Err("not a Flatpak application id".into());
    }
    if flatpak_running(app_id)? {
        return Err(format!("{app_id} is running; close it before updating"));
    }
    let from_commit = flatpak_commit(app_id)?;
    let from_version = run_flatpak(&["info", "--user", app_id], QUICK_LIMIT)
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.trim()
                    .strip_prefix("Version:")
                    .map(|v| v.trim().to_string())
            })
        });
    let pending = pending_path(record_dir, app_id);
    write_json_atomic(
        &pending,
        &PendingFlatpakUpdate {
            app_id: app_id.to_string(),
            from_commit: from_commit.clone(),
            started_unix: now_unix(),
        },
    )
    .map_err(|e| format!("could not save the Undo information first: {e}"))?;
    run_flatpak(
        &["update", "--user", "-y", "--noninteractive", app_id],
        UPDATE_LIMIT,
    )?;
    let to_commit = flatpak_commit(app_id)?;
    let record = FlatpakUpdateRecord {
        app_id: app_id.to_string(),
        from_commit,
        to_commit,
        from_version,
        finished_unix: now_unix(),
    };
    write_json_atomic(
        &record_dir.join(format!("{app_id}-{}.json", record.finished_unix)),
        &record,
    )
    .map_err(|e| format!("updated, but the Undo record could not be written: {e}"))?;
    let _ = std::fs::remove_file(&pending);
    Ok(record)
}

/// Puts a Flatpak back to the commit recorded before its update. Refuses
/// while the app runs or if it changed since. Afterwards the caller should
/// [`MaintenancePrefs::hold_after_rollback`] so an automatic update does not
/// undo the rollback.
pub fn flatpak_rollback_user(record: &FlatpakUpdateRecord) -> Result<(), String> {
    validate_record(record)?;
    if flatpak_running(&record.app_id)? {
        return Err(format!(
            "{} is running; close it before rolling back",
            record.app_id
        ));
    }
    if flatpak_commit(&record.app_id)? != record.to_commit {
        return Err("the application changed since this update; nothing was rolled back".into());
    }
    let commit = format!("--commit={}", record.from_commit);
    run_flatpak(
        &[
            "update",
            "--user",
            "-y",
            "--noninteractive",
            &commit,
            &record.app_id,
        ],
        UPDATE_LIMIT,
    )?;
    (flatpak_commit(&record.app_id)? == record.from_commit)
        .then_some(())
        .ok_or_else(|| "the rollback did not reach the earlier version".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator_inventory::{BuildChannel, InventoryEmulator};
    use crate::emulator_update::{UpdateMetadataSource, UpdateResult};

    fn row(
        emulator: InventoryEmulator,
        method: InstallMethod,
        path: &str,
        reason: Option<&str>,
    ) -> UpdateCentreRow {
        UpdateCentreRow {
            result: UpdateResult {
                emulator,
                executable_path: path.into(),
                installed_version: Some("1.0".into()),
                installed_channel: BuildChannel::Stable,
                available_version: Some("2.0".into()),
                available_channel: BuildChannel::Stable,
                status: UpdateStatus::UpdateAvailable,
                source: UpdateMetadataSource::OfficialReleaseApi,
                provenance: String::new(),
                checked_unix_seconds: 0,
                warning: None,
                save_state_warning: false,
            },
            install_method: method,
            install_label: String::new(),
            download_bytes: None,
            release_notes: None,
            channel_pref: BuildChannel::Stable,
            auto_unavailable_reason: reason.map(str::to_string),
            manual: None,
        }
    }

    fn auto_prefs() -> MaintenancePrefs {
        MaintenancePrefs {
            auto_install: true,
            ..MaintenancePrefs::default()
        }
    }

    #[test]
    fn defaults_check_automatically_and_never_install_unasked() {
        let p = MaintenancePrefs::default();
        assert!(p.auto_check && !p.auto_install);
        assert!(p.check_due(1_000_000));
        let q = MaintenancePrefs {
            last_check_unix: 1_000_000 - 3600,
            ..p
        };
        assert!(!q.check_due(1_000_000));
    }

    #[test]
    fn prefs_round_trip_and_a_damaged_file_is_kept_as_bad() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("emulator_maintenance.json");
        let mut p = MaintenancePrefs {
            auto_install: true,
            ..MaintenancePrefs::default()
        };
        p.opted_out.insert("PCSX2".into());
        p.save(&path).unwrap();
        assert_eq!(MaintenancePrefs::load(&path), p);
        std::fs::write(&path, b"{ nope").unwrap();
        assert_eq!(MaintenancePrefs::load(&path), MaintenancePrefs::default());
        assert_eq!(
            std::fs::read(dir.path().join("emulator_maintenance.json.bad")).unwrap(),
            b"{ nope"
        );
    }

    #[test]
    fn two_settings_changes_both_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("p.json");
        MaintenancePrefs::update(&path, |p| p.auto_install = true).unwrap();
        MaintenancePrefs::update(&path, |p| {
            p.opted_out.insert("xemu".into());
        })
        .unwrap();
        let p = MaintenancePrefs::load(&path);
        assert!(p.auto_install && p.opted_out.contains("xemu"));
    }

    #[test]
    fn only_managed_installs_can_become_self_managed() {
        let prefs = auto_prefs();
        // A hand-built xemu-kvm style install, even with no stated reason.
        let kvm = row(
            InventoryEmulator::Xemu,
            InstallMethod::Custom,
            "/h/Applications/xemu-kvm",
            None,
        );
        let distro = row(
            InventoryEmulator::Hatari,
            InstallMethod::DistroPackage,
            "/usr/bin/hatari",
            None,
        );
        let system_flatpak = row(
            InventoryEmulator::Pcsx2,
            InstallMethod::FlatpakSystem,
            "/h/.local/bin/x",
            None,
        );
        let appimage = row(
            InventoryEmulator::Cemu,
            InstallMethod::AppImage,
            "/h/Applications/Cemu.AppImage",
            None,
        );
        let plan = bulk_update_plan(&[kvm, distro, system_flatpak, appimage], &prefs);
        assert!(matches!(plan[0].lane, UpdateLane::Manual { .. }) && !plan[0].automatic);
        assert!(
            matches!(plan[1].lane, UpdateLane::DistributionCommand { .. }) && !plan[1].automatic
        );
        assert!(
            matches!(plan[2].lane, UpdateLane::DistributionCommand { .. }) && !plan[2].automatic
        );
        assert_eq!(plan[3].lane, UpdateLane::SelfManaged);
        assert!(plan[3].automatic);
    }

    #[test]
    fn opted_out_held_and_unrecipe_installs_are_never_automatic() {
        let mut prefs = auto_prefs();
        prefs.opted_out.insert("Cemu".into());
        let cemu = row(
            InventoryEmulator::Cemu,
            InstallMethod::AppImage,
            "/h/Cemu.AppImage",
            None,
        );
        let plan = bulk_update_plan(&[cemu.clone()], &prefs);
        assert_eq!(
            plan[0].lane,
            UpdateLane::SelfManaged,
            "real lane stays visible"
        );
        assert!(!plan[0].automatic);
        prefs.opted_out.clear();
        prefs.hold_after_rollback("Cemu", "2.0");
        assert!(!bulk_update_plan(&[cemu], &prefs)[0].automatic);
        let no_recipe = row(
            InventoryEmulator::Eden,
            InstallMethod::AppImage,
            "/h/Eden.AppImage",
            Some("no recipe"),
        );
        let plan = bulk_update_plan(&[no_recipe], &auto_prefs());
        assert!(matches!(plan[0].lane, UpdateLane::Manual { .. }) && !plan[0].automatic);
    }

    #[test]
    fn an_automatic_trigger_is_refused_by_the_executor_itself() {
        let dir = tempfile::tempdir().unwrap();
        let off = MaintenancePrefs::default();
        let refused = flatpak_update_user(
            "net.pcsx2.PCSX2",
            dir.path(),
            UpdateTrigger::Automatic {
                prefs: &off,
                emulator: "PCSX2",
                to_version: "2",
            },
        );
        assert!(refused.unwrap_err().contains("automatic updates are off"));
        let mut opted = auto_prefs();
        opted.opted_out.insert("PCSX2".into());
        assert!(
            flatpak_update_user(
                "net.pcsx2.PCSX2",
                dir.path(),
                UpdateTrigger::Automatic {
                    prefs: &opted,
                    emulator: "PCSX2",
                    to_version: "2"
                },
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "nothing was written"
        );
    }

    #[test]
    fn ids_and_commits_from_disk_are_validated() {
        assert!(valid_app_id("net.pcsx2.PCSX2"));
        for bad in ["", "--commit=abc", "x; rm -rf /", "noDots", "-a.b", "a b.c"] {
            assert!(!valid_app_id(bad), "{bad}");
        }
        assert!(valid_commit(&"a".repeat(64)));
        assert!(!valid_commit("abc"));
        assert!(!valid_commit(&"g".repeat(64)));
        let bad = FlatpakUpdateRecord {
            app_id: "--user".into(),
            from_commit: "a".repeat(64),
            to_commit: "b".repeat(64),
            from_version: None,
            finished_unix: 0,
        };
        assert!(
            flatpak_rollback_user(&bad)
                .unwrap_err()
                .contains("not valid")
        );
        let dir = tempfile::tempdir().unwrap();
        assert!(flatpak_update_user("--commit=abc", dir.path(), UpdateTrigger::User).is_err());
    }

    #[test]
    fn an_unfinished_update_leaves_a_recoverable_record() {
        let dir = tempfile::tempdir().unwrap();
        write_json_atomic(
            &pending_path(dir.path(), "net.pcsx2.PCSX2"),
            &PendingFlatpakUpdate {
                app_id: "net.pcsx2.PCSX2".into(),
                from_commit: "c".repeat(64),
                started_unix: 1,
            },
        )
        .unwrap();
        let found = pending_flatpak_updates(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].from_commit, "c".repeat(64));
    }
}
