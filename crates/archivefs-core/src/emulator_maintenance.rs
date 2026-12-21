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
    /// Emulator name -> the version the player rolled back from (pinned
    /// automatically after a successful rollback). That exact version is
    /// never installed automatically again; checking for newer versions
    /// continues, the player can still install it by hand, and
    /// [`resume_automatic`](Self::resume_automatic) clears the pin.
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

    /// "Resume automatic updates" for one emulator.
    pub fn resume_automatic(&mut self, emulator: &str) -> bool {
        self.held_back.remove(emulator).is_some()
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
    /// Owned by a distribution package. EmuWiz never replaces the program
    /// with a download; the update runs through the package manager
    /// (`in_app`: the system's polkit prompt is available, so the button can
    /// do it after the player authenticates; otherwise only `command` is
    /// offered to copy). Never automatic: it needs the player's password.
    DistributionPackage {
        package: String,
        command: String,
        in_app: bool,
    },
    /// Owned by the system in a way EmuWiz cannot drive (system Flatpak, or
    /// a package that could not be identified): the exact command is shown.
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
                InstallMethod::DistroPackage => {
                    match crate::emulator_resolve::package_owner(&result.executable_path)
                        .filter(|o| o.manager == "dpkg" && valid_package_name(&o.package))
                    {
                        Some(owner) => UpdateLane::DistributionPackage {
                            command: distribution_update_command(&owner.package),
                            package: owner.package,
                            in_app: privilege_route().is_some(),
                        },
                        None => UpdateLane::DistributionCommand {
                            command: "Use your system's software updater for this program".into(),
                        },
                    }
                }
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

/// A Debian/Ubuntu package name.
#[must_use]
pub fn valid_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'))
}

fn valid_package_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 100
        && !version.starts_with('-')
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '~' | ':' | '-'))
}

/// The command a person can run themselves.
#[must_use]
pub fn distribution_update_command(package: &str) -> String {
    format!("sudo apt-get install --only-upgrade {package}")
}

/// The system's own privilege prompt (polkit), if present. EmuWiz never asks
/// for or stores a password and never runs anything as root by itself.
#[must_use]
pub fn privilege_route() -> Option<&'static str> {
    ["/usr/bin/pkexec", "/bin/pkexec"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
}

/// What apt says it would do, worked out read-only (`apt-get -s`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AptPreview {
    pub installed_version: String,
    pub candidate_version: String,
    /// Packages that would be upgraded (including the target).
    pub upgraded: Vec<String>,
    /// New packages pulled in as dependencies.
    pub newly_installed: Vec<String>,
    /// Packages that would be removed. A non-empty list blocks everything automatic.
    pub removed: Vec<String>,
    /// The exact old version can be put back.
    pub rollback_available: bool,
    pub rollback_note: String,
}

/// More new dependencies than this means a person must look first.
pub const SMALL_DEPENDENCY_SET: usize = 5;

impl AptPreview {
    /// Whether this change is small and safe enough to ever run without a
    /// detailed look. (Distribution updates are never automatic; this
    /// decides whether the confirmation is a simple one.)
    #[must_use]
    pub fn is_simple(&self) -> bool {
        self.removed.is_empty()
            && self.newly_installed.len() <= SMALL_DEPENDENCY_SET
            && self.rollback_available
    }
}

/// Parses `apt-get -s` output: `Inst name [old] (new source)`, `Remv name [ver]`.
#[must_use]
pub fn parse_apt_simulation(text: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (mut up, mut new, mut rem) = (Vec::new(), Vec::new(), Vec::new());
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let (Some(kind), Some(name)) = (words.next(), words.next()) else {
            continue;
        };
        let has_old_version = words.next().is_some_and(|w| w.starts_with('['));
        if !valid_package_name(name) {
            continue;
        }
        match kind {
            "Inst" if has_old_version => up.push(name.to_string()),
            "Inst" => new.push(name.to_string()),
            "Remv" => rem.push(name.to_string()),
            _ => {}
        }
    }
    (up, new, rem)
}

/// True if `apt-cache policy` lists `version` with a source other than the
/// local dpkg database (so a repository can still serve it).
#[must_use]
pub fn policy_serves_version(policy: &str, version: &str) -> bool {
    let mut in_table = false;
    let mut in_version = false;
    for line in policy.lines() {
        if line.trim() == "Version table:" {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        if line.starts_with("        ") {
            if in_version && line.contains("://") {
                return true;
            }
        } else {
            in_version = line.split_whitespace().find(|w| *w != "***") == Some(version);
        }
    }
    false
}

/// Read-only: what would an update of `package` do, and can it be undone?
pub fn apt_preview(package: &str) -> Result<AptPreview, String> {
    if !valid_package_name(package) {
        return Err("not a package name".into());
    }
    let installed_version = installed_package_version(package)?;
    let policy = run_command("apt-cache", &["policy", package], QUICK_LIMIT)?;
    let candidate_version = policy
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("Candidate:")
                .map(|v| v.trim().to_string())
        })
        .filter(|v| valid_package_version(v))
        .ok_or("apt offers no candidate version")?;
    let sim = run_command(
        "apt-get",
        &["-s", "install", "--only-upgrade", package],
        UPDATE_LIMIT,
    )?;
    let (upgraded, newly_installed, removed) = parse_apt_simulation(&sim);
    let cached = std::fs::read_dir("/var/cache/apt/archives")
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let v = installed_version.replace(':', "%3a");
            n.starts_with(&format!("{package}_{v}_")) && n.ends_with(".deb")
        });
    let served = policy_serves_version(&policy, &installed_version);
    let (rollback_available, rollback_note) = if served {
        (
            true,
            "The repositories still carry the current version, so it can be put back.".into(),
        )
    } else if cached {
        (
            true,
            "The current version's package file is in the local cache, so it can be put back."
                .into(),
        )
    } else {
        (false, "Rollback not available for this update: the repositories no longer serve the current version and no copy is cached.".into())
    };
    Ok(AptPreview {
        installed_version,
        candidate_version,
        upgraded,
        newly_installed,
        removed,
        rollback_available,
        rollback_note,
    })
}

/// What an update through the package manager changed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DistributionUpdateRecord {
    pub package: String,
    pub emulator: String,
    pub from_version: String,
    pub to_version: String,
    pub finished_unix: u64,
}

fn installed_package_version(package: &str) -> Result<String, String> {
    let v = run_command("dpkg-query", &["-W", "-f=${Version}", package], QUICK_LIMIT)?;
    valid_package_version(&v)
        .then_some(v)
        .ok_or_else(|| "the package manager reported an unexpected version".into())
}

/// Updates one distribution package through apt behind the system's polkit
/// prompt (`pkexec`). Refuses when the program is in use or the trigger is
/// not allowed. The previous version is recorded first so
/// [`distribution_rollback`] can install it again.
pub fn distribution_update(
    package: &str,
    emulator: &str,
    executable: &Path,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
    accept_no_rollback: bool,
) -> Result<DistributionUpdateRecord, String> {
    trigger.permit()?;
    if !valid_package_name(package) {
        return Err("not a package name".into());
    }
    let preview = apt_preview(package)?;
    if !preview.removed.is_empty() {
        return Err(format!(
            "this update would remove {}; do it yourself in a terminal after reading what apt says",
            preview.removed.join(", ")
        ));
    }
    if !preview.rollback_available && !accept_no_rollback {
        return Err("rollback not available for this update; confirm explicitly to go on".into());
    }
    if crate::emulator_update::probe_executable_quiescence(executable)
        != crate::emulator_update::QuiescenceEvidence::Stopped
    {
        return Err(format!(
            "{emulator} may be running; close it before updating"
        ));
    }
    let Some(route) = privilege_route() else {
        return Err(format!(
            "this computer has no system password prompt (polkit) EmuWiz can use; run this yourself: {}",
            distribution_update_command(package)
        ));
    };
    let from_version = installed_package_version(package)?;
    write_json_atomic(
        &record_dir.join(format!("{package}.apt-pending.json")),
        &(package, &from_version, now_unix()),
    )
    .map_err(|e| format!("could not save the Undo information first: {e}"))?;
    run_command(
        route,
        &[
            "/usr/bin/env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "install",
            "--only-upgrade",
            "-y",
            package,
        ],
        UPDATE_LIMIT,
    )?;
    let record = DistributionUpdateRecord {
        package: package.to_string(),
        emulator: emulator.to_string(),
        from_version,
        to_version: installed_package_version(package)?,
        finished_unix: now_unix(),
    };
    write_json_atomic(
        &record_dir.join(format!("{package}-apt-{}.json", record.finished_unix)),
        &record,
    )
    .map_err(|e| format!("updated, but the Undo record could not be written: {e}"))?;
    let _ = std::fs::remove_file(record_dir.join(format!("{package}.apt-pending.json")));
    Ok(record)
}

/// Installs the earlier package version again (if the repositories still
/// carry it) and pins the rejected one.
pub fn distribution_rollback(
    record: &DistributionUpdateRecord,
    executable: &Path,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
    if !valid_package_name(&record.package)
        || !valid_package_version(&record.from_version)
        || !valid_package_version(&record.to_version)
    {
        return Err("the saved update record is not valid; nothing was rolled back".into());
    }
    if crate::emulator_update::probe_executable_quiescence(executable)
        != crate::emulator_update::QuiescenceEvidence::Stopped
    {
        return Err("the program may be running; close it before rolling back".into());
    }
    let route = privilege_route().ok_or_else(|| {
        format!(
            "no system password prompt (polkit) is available; run: sudo apt-get install --allow-downgrades {}={}",
            record.package, record.from_version
        )
    })?;
    if installed_package_version(&record.package)? != record.to_version {
        return Err("the package changed since this update; nothing was rolled back".into());
    }
    // The exact version must be one the repositories still list.
    let policy = run_command("apt-cache", &["policy", &record.package], QUICK_LIMIT)?;
    if !policy_serves_version(&policy, &record.from_version) {
        return Err(format!(
            "the repositories no longer carry {} {}, so it cannot be put back by EmuWiz",
            record.package, record.from_version
        ));
    }
    let target = format!("{}={}", record.package, record.from_version);
    run_command(
        route,
        &[
            "/usr/bin/env",
            "DEBIAN_FRONTEND=noninteractive",
            "apt-get",
            "install",
            "-y",
            "--allow-downgrades",
            &target,
        ],
        UPDATE_LIMIT,
    )?;
    if installed_package_version(&record.package)? != record.from_version {
        return Err("the rollback did not reach the earlier version".into());
    }
    write_json_atomic(
        &record_dir.join(format!(
            "{}-apt-rolledback-{}.json",
            record.package,
            now_unix()
        )),
        record,
    )
    .map_err(|e| format!("rolled back, but the journal could not be written: {e}"))?;
    if let Some(file) = prefs_file {
        MaintenancePrefs::update(file, |p| {
            p.hold_after_rollback(&record.emulator, &record.to_version);
        })
        .map_err(|e| format!("rolled back, but the pin could not be saved: {e}"))?;
    }
    Ok(())
}

/// What the last scheduled maintenance run found; pages just display it.
#[derive(Clone, Debug, Default)]
pub struct ScheduledReport {
    pub checked_unix: u64,
    pub rows: Vec<crate::emulator_update_centre::UpdateCentreRow>,
    pub plan: Vec<PlannedUpdate>,
    pub installed: Vec<String>,
    pub failed: Vec<String>,
}

static LATEST: Mutex<Option<std::sync::Arc<ScheduledReport>>> = Mutex::new(None);

/// The newest scheduled result, if any ran in this session.
#[must_use]
pub fn latest_scheduled_report() -> Option<std::sync::Arc<ScheduledReport>> {
    LATEST.lock().ok().and_then(|g| g.clone())
}

/// One scheduled pass: check when due, install only what the saved
/// preferences allow without asking (own Flatpaks, with Undo), publish the
/// result. Blocking: run on a low-priority worker. Returns None when not due.
#[must_use]
pub fn run_scheduled_maintenance(now: u64) -> Option<std::sync::Arc<ScheduledReport>> {
    let prefs_file = MaintenancePrefs::default_path()?;
    let prefs = MaintenancePrefs::load(&prefs_file);
    if !prefs.check_due(now) {
        return None;
    }
    // Recorded first so a failure cannot make this retry every minute.
    let _ = MaintenancePrefs::update(&prefs_file, |p| p.last_check_unix = now);
    let rows = crate::emulator_update_centre::check_all();
    let plan = bulk_update_plan(&rows, &prefs);
    let (mut installed, mut failed) = (Vec::new(), Vec::new());
    if let Some(dir) = default_record_dir() {
        for item in plan.iter().filter(|p| p.automatic) {
            if let UpdateLane::FlatpakUser { app_id } = &item.lane {
                let trigger = UpdateTrigger::Automatic {
                    prefs: &prefs,
                    emulator: &item.emulator,
                    to_version: &item.to,
                };
                match flatpak_update_user(app_id, &item.emulator, &dir, trigger) {
                    Ok(_) => installed.push(item.emulator.clone()),
                    Err(e) => failed.push(format!("{}: {e}", item.emulator)),
                }
            }
        }
    }
    let report = std::sync::Arc::new(ScheduledReport {
        checked_unix: now,
        rows,
        plan,
        installed,
        failed,
    });
    if let Ok(mut g) = LATEST.lock() {
        *g = Some(report.clone());
    }
    Some(report)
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
    /// The emulator's name as labelled (the key the preferences use).
    #[serde(default)]
    pub emulator: String,
    /// The version installed by this update: what a rollback rejects.
    #[serde(default)]
    pub to_version: Option<String>,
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
    run_command("flatpak", args, limit)
}

fn run_command(program: &str, args: &[&str], limit: std::time::Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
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
            return Err(format!("{program} did not finish in time"));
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

/// The newest valid update record per Flatpak, for the Undo buttons.
#[must_use]
pub fn latest_flatpak_records(record_dir: &Path) -> Vec<FlatpakUpdateRecord> {
    let mut newest: BTreeMap<String, FlatpakUpdateRecord> = BTreeMap::new();
    for entry in std::fs::read_dir(record_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json")
            || name.contains(".pending.")
            || name.contains("-rolledback-")
            || name.contains("-apt-")
        {
            continue;
        }
        if let Ok(record) = load_record(&entry.path())
            && newest
                .get(&record.app_id)
                .is_none_or(|old| old.finished_unix <= record.finished_unix)
        {
            newest.insert(record.app_id.clone(), record);
        }
    }
    newest.into_values().collect()
}

/// Where update records are kept.
#[must_use]
pub fn default_record_dir() -> Option<PathBuf> {
    crate::app_dirs::config_dir()
        .ok()
        .map(|d| d.join("emulator_update_records"))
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
    emulator: &str,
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
    let to_version = run_flatpak(&["info", "--user", app_id], QUICK_LIMIT)
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.trim()
                    .strip_prefix("Version:")
                    .map(|v| v.trim().to_string())
            })
        });
    let record = FlatpakUpdateRecord {
        app_id: app_id.to_string(),
        emulator: emulator.to_string(),
        to_version,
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
pub fn flatpak_rollback_user(
    record: &FlatpakUpdateRecord,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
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
    if flatpak_commit(&record.app_id)? != record.from_commit {
        return Err("the rollback did not reach the earlier version".into());
    }
    // A successful rollback pins automatically (recovery is never gated by
    // the automatic-update settings): that version is not reinstalled by
    // itself, newer ones are still looked for.
    journal_rollback(record, prefs_file, record_dir)
}

/// Records a finished rollback and pins the rejected version.
fn journal_rollback(
    record: &FlatpakUpdateRecord,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
    let pinned = record
        .to_version
        .clone()
        .unwrap_or_else(|| record.to_commit.clone());
    write_json_atomic(
        &record_dir.join(format!("{}-rolledback-{}.json", record.app_id, now_unix())),
        &(record.clone(), &pinned),
    )
    .map_err(|e| format!("rolled back, but the journal could not be written: {e}"))?;
    if let Some(file) = prefs_file {
        let name = if record.emulator.is_empty() {
            record.app_id.clone()
        } else {
            record.emulator.clone()
        };
        MaintenancePrefs::update(file, |p| p.hold_after_rollback(&name, &pinned))
            .map_err(|e| format!("rolled back, but the pin could not be saved: {e}"))?;
    }
    Ok(())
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
        // A dpkg-owned file (host-dependent) gets the package lane; otherwise
        // the plain command. Never automatic either way.
        assert!(
            matches!(
                plan[1].lane,
                UpdateLane::DistributionCommand { .. } | UpdateLane::DistributionPackage { .. }
            ) && !plan[1].automatic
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
            "PCSX2",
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
                "PCSX2",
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
            emulator: String::new(),
            to_version: None,
            from_commit: "a".repeat(64),
            to_commit: "b".repeat(64),
            from_version: None,
            finished_unix: 0,
        };
        assert!(
            flatpak_rollback_user(&bad, None, Path::new("."))
                .unwrap_err()
                .contains("not valid")
        );
        let dir = tempfile::tempdir().unwrap();
        assert!(flatpak_update_user("--commit=abc", "X", dir.path(), UpdateTrigger::User).is_err());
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

    #[test]
    fn turning_automatic_off_never_blocks_a_manual_request() {
        assert!(UpdateTrigger::User.permit().is_ok());
        let off = MaintenancePrefs::default();
        assert!(
            UpdateTrigger::Automatic {
                prefs: &off,
                emulator: "X",
                to_version: "1"
            }
            .permit()
            .is_err()
        );
    }

    #[test]
    fn a_successful_rollback_pins_and_resume_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        let record = FlatpakUpdateRecord {
            app_id: "net.pcsx2.PCSX2".into(),
            emulator: "PCSX2".into(),
            to_version: Some("2.9.0".into()),
            from_commit: "a".repeat(64),
            to_commit: "b".repeat(64),
            from_version: Some("2.8.2".into()),
            finished_unix: 1,
        };
        journal_rollback(&record, Some(&prefs), dir.path()).unwrap();
        let mut p = MaintenancePrefs::load(&prefs);
        assert!(p.is_held("PCSX2", "2.9.0"));
        assert!(!p.is_held("PCSX2", "2.9.1"), "a newer version is not held");
        assert!(p.resume_automatic("PCSX2") && !p.is_held("PCSX2", "2.9.0"));
    }

    #[test]
    fn package_names_and_versions_are_checked_before_any_command() {
        assert!(valid_package_name("vice") && valid_package_name("libsdl2-2.0-0"));
        for bad in ["", "-x", "a b", "A", "a;b", "$(x)"] {
            assert!(!valid_package_name(bad), "{bad}");
        }
        assert!(valid_package_version("1:3.7.1+dfsg1-2build3"));
        assert!(!valid_package_version("--force"));
        let dir = tempfile::tempdir().unwrap();
        assert!(
            distribution_update(
                "--x",
                "VICE",
                Path::new("/usr/bin/x64sc"),
                dir.path(),
                UpdateTrigger::User,
                false
            )
            .is_err()
        );
        assert_eq!(
            distribution_update_command("vice"),
            "sudo apt-get install --only-upgrade vice"
        );
    }

    #[test]
    fn apt_simulation_and_policy_are_read_correctly() {
        let sim = "Inst vice [3.7.1-2build3] (3.7.1-2build4 Ubuntu:24.04/noble [amd64])\nInst libnew (1.0 Ubuntu:24.04/noble [amd64])\nRemv oldthing [1.0]\nConf vice (x)\n";
        let (up, new, rem) = parse_apt_simulation(sim);
        assert_eq!(
            (up, new, rem),
            (
                vec!["vice".into()],
                vec!["libnew".into()],
                vec!["oldthing".into()]
            )
        );
        let policy = "vice:\n  Installed: 3.7.1-2build3\n  Candidate: 3.7.1-2build4\n  Version table:\n     3.7.1-2build4 500\n        500 http://archive.ubuntu.com/ubuntu noble/universe amd64 Packages\n *** 3.7.1-2build3 100\n        100 /var/lib/dpkg/status\n";
        assert!(policy_serves_version(policy, "3.7.1-2build4"));
        assert!(
            !policy_serves_version(policy, "3.7.1-2build3"),
            "dpkg status alone cannot serve it"
        );
    }

    #[test]
    fn a_change_that_removes_packages_is_never_simple() {
        let mut p = AptPreview {
            rollback_available: true,
            ..AptPreview::default()
        };
        assert!(p.is_simple());
        p.removed.push("x".into());
        assert!(!p.is_simple());
        p.removed.clear();
        p.newly_installed = (0..=SMALL_DEPENDENCY_SET)
            .map(|i| format!("l{i}"))
            .collect();
        assert!(!p.is_simple());
    }
}
