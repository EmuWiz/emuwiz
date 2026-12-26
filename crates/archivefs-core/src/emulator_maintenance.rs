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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
    /// Emulator name -> the exact build (commit) that was rolled back, so a
    /// differently written version string cannot let it back in.
    #[serde(default)]
    pub held_commits: BTreeMap<String, String>,
}

/// One spelling of a version for comparing holds: trimmed, lower case, no
/// leading `v`. Used for storing and for comparing, nowhere else.
#[must_use]
pub fn normalise_version(version: &str) -> String {
    let v = version.trim().to_ascii_lowercase();
    v.strip_prefix('v').unwrap_or(&v).to_string()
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
            held_commits: BTreeMap::new(),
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
        // And across processes: a second EmuWiz cannot interleave a write.
        let _file_lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("json.lock"))
            .ok()
            .and_then(|f| f.lock().ok().map(|()| f));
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
            .insert(emulator.to_string(), normalise_version(rolled_back_from));
    }

    /// Pins the exact build that was rolled back.
    pub fn hold_commit(&mut self, emulator: &str, commit: &str) {
        self.held_commits
            .insert(emulator.to_string(), commit.to_ascii_lowercase());
    }

    #[must_use]
    pub fn is_commit_held(&self, emulator: &str, commit: &str) -> bool {
        self.held_commits
            .get(emulator)
            .is_some_and(|c| c.eq_ignore_ascii_case(commit))
    }

    /// "Resume automatic updates" for one emulator.
    pub fn resume_automatic(&mut self, emulator: &str) -> bool {
        let commit = self.held_commits.remove(emulator).is_some();
        self.held_back.remove(emulator).is_some() || commit
    }

    #[must_use]
    pub fn is_held(&self, emulator: &str, version: &str) -> bool {
        self.held_back
            .get(emulator)
            .is_some_and(|v| *v == normalise_version(version))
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
        .filter(|r| {
            r.result.status == UpdateStatus::UpdateAvailable && r.result.installed_version.is_some()
        })
        .filter_map(|row| {
            let result = &row.result;
            let to = result.available_version.clone()?;
            let name = result.emulator.label().to_string();
            // Every install method is named: a new one will not compile until
            // it is placed here deliberately.
            // The owner's own xemu-kvm build is never replaced, whatever
            // discovery labelled it.
            let owners_build = result
                .executable_path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("xemu-kvm"));
            let lane = if owners_build {
                UpdateLane::Manual {
                    why: "This is your own build; EmuWiz never replaces it.".into(),
                }
            } else if let Some(page) =
                crate::emulator_download::official_page(result.emulator.label())
            {
                UpdateLane::Manual {
                    why: format!("A newer version is available from its official page: {page}"),
                }
            } else {
                match row.install_method {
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
                                command: "Use your system's software updater for this program"
                                    .into(),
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
                }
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

/// A name as `apt-get -s` prints it: a package, optionally `:architecture`.
fn valid_apt_name(name: &str) -> bool {
    match name.split_once(':') {
        Some((package, arch)) => {
            valid_package_name(package)
                && !arch.is_empty()
                && arch.len() <= 20
                && arch.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        }
        None => valid_package_name(name),
    }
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

const QUICK_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);
const UPDATE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// The text a privileged command that outlived its time limit reports. Such a
/// command was NOT stopped, so what it did is not known.
const STILL_RUNNING: &str = "is still running after the time limit";

fn still_running(error: &str) -> bool {
    error.contains(STILL_RUNNING)
}

/// How many apt steps (an install or a put-back run as root) are in progress
/// in this process, and whether the newest one is really working yet.
struct AptControl {
    steps: AtomicUsize,
    working: AtomicBool,
    cancel: AtomicBool,
}

impl AptControl {
    const fn new() -> Self {
        Self {
            steps: AtomicUsize::new(0),
            working: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
        }
    }

    fn state(&self) -> AptStepState {
        if self.steps.load(Ordering::SeqCst) == 0 {
            AptStepState::Idle
        } else if self.working.load(Ordering::SeqCst) {
            AptStepState::Working
        } else {
            AptStepState::WaitingForPassword
        }
    }
}

/// The one in use by the program; tests make their own so they never share
/// it with each other.
static APT: AptControl = AptControl::new();

/// Where an apt step is. While it only waits for the system password prompt
/// nothing has been changed and the player can cancel; once apt is working
/// EmuWiz holds its own exit so a closing window cannot break apt's output
/// pipe in the middle of dpkg. A logout or shutdown is never blocked by this
/// (only the window's close button is held).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AptStepState {
    Idle,
    WaitingForPassword,
    Working,
}

#[must_use]
pub fn apt_step_state() -> AptStepState {
    APT.state()
}

/// True only once apt is really working: the one moment closing is held.
#[must_use]
pub fn apt_step_running() -> bool {
    apt_step_state() == AptStepState::Working
}

/// Asks a step that is still waiting for the password to stop, changing
/// nothing. Ignored once apt is working (a started change is never cut off).
pub fn cancel_apt_password_wait() {
    APT.cancel.store(true, Ordering::SeqCst);
}

/// The privilege prompt (polkit's `pkexec`) keeps its own process name until
/// the password is accepted, then becomes the command it runs. True while the
/// process is still the prompt.
fn still_asking(pid: u32, program: &str) -> bool {
    let wanted = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program);
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|name| {
            let name = name.trim();
            !name.is_empty() && wanted.starts_with(name)
        })
        .unwrap_or(false)
}

struct AptStep;

impl AptStep {
    fn enter() -> Self {
        APT.working.store(false, Ordering::SeqCst);
        APT.cancel.store(false, Ordering::SeqCst);
        APT.steps.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for AptStep {
    fn drop(&mut self) {
        if APT.steps.fetch_sub(1, Ordering::SeqCst) == 1 {
            APT.working.store(false, Ordering::SeqCst);
            APT.cancel.store(false, Ordering::SeqCst);
        }
    }
}

/// Set by the window every frame: a game is being started or is running, so
/// a background pass waits (looked at again before each item).
static GAME_RUNNING: AtomicBool = AtomicBool::new(false);

pub fn set_game_running(running: bool) {
    GAME_RUNNING.store(running, Ordering::SeqCst);
}

#[must_use]
pub fn game_running() -> bool {
    GAME_RUNNING.load(Ordering::SeqCst)
}

/// Runs external programs. The real one is [`SystemRunner`]; tests inject a
/// fake so successful, failed and interrupted runs (and the order of what is
/// written around them) can be checked without touching the system.
pub trait CommandRunner: Sync {
    /// A read-only or user-level command.
    fn run(
        &self,
        program: &str,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<String, String>;
    /// A command that changes the system as root: never killed on timeout,
    /// because stopping a privileged package run half way can leave the
    /// package database damaged.
    fn run_privileged(
        &self,
        program: &str,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<String, String>;
}

/// The real thing.
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<String, String> {
        run_command_opts(program, args, limit, true, &APT)
    }
    fn run_privileged(
        &self,
        program: &str,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<String, String> {
        run_command_opts(program, args, limit, false, &APT)
    }
}

fn run_command_opts(
    program: &str,
    args: &[&str],
    limit: std::time::Duration,
    kill_on_timeout: bool,
    control: &AptControl,
) -> Result<String, String> {
    run_command_with(program, args, limit, kill_on_timeout, control, &|child| {
        child.kill()
    })
}

/// [`run_command_opts`] with the way a still-asking prompt is stopped made
/// injectable (so a refused stop can be tested).
fn run_command_with(
    program: &str,
    args: &[&str],
    limit: std::time::Duration,
    kill_on_timeout: bool,
    control: &AptControl,
    stop: &dyn Fn(&mut std::process::Child) -> std::io::Result<()>,
) -> Result<String, String> {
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
    let mut asked_at = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let mut answered = false;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if !kill_on_timeout && asked_at.elapsed() >= std::time::Duration::from_millis(200) {
            asked_at = std::time::Instant::now();
            if !still_asking(child.id(), program) {
                // The password was accepted: apt is working. From here a
                // started change is never cut off.
                answered = true;
                control.working.store(true, Ordering::SeqCst);
                control.cancel.store(false, Ordering::SeqCst);
            } else if !answered && control.cancel.swap(false, Ordering::SeqCst) {
                if stop(&mut child).is_ok() {
                    let _ = child.wait();
                    return Err("the password prompt was cancelled; nothing was changed".into());
                }
                // The stop was refused: the command may still go on, so it
                // is treated as working (never "nothing was changed") and
                // the window stays held until it ends.
                answered = true;
                control.working.store(true, Ordering::SeqCst);
            }
        }
        if started.elapsed() > limit {
            if kill_on_timeout {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not finish in time"));
            }
            // Still only the prompt: nothing was changed and nothing could
            // start later without the hold and the lock, so stop it.
            if !answered && still_asking(child.id(), program) && stop(&mut child).is_ok() {
                let _ = child.wait();
                return Err(
                    "the password prompt was not answered in time and was closed; nothing was changed"
                        .into(),
                );
            }
            control.working.store(true, Ordering::SeqCst);
            // Left running on purpose; reap it in the background.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Err(format!(
                "{program} {STILL_RUNNING}; it was not stopped. Check the package manager before trying again"
            ));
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

/// Holds the folder's lock (across processes) until dropped, so two EmuWiz
/// processes never update, roll back or record at the same time.
struct DirLock(std::fs::File);

impl DirLock {
    fn take(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".emuwiz-maintenance.lock"))
            .map_err(|e| e.to_string())?;
        file.lock().map_err(|e| e.to_string())?;
        Ok(Self(file))
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

// ---------------------------------------------------------------- apt ----

/// What apt says it would do, worked out read-only (`apt-get -s`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AptPreview {
    pub package: String,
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
    /// The version each OTHER upgraded package has now (name, version): what
    /// an Undo must install again, so version-locked companions (a data
    /// package of exactly the same version) go back with the main one.
    pub previous_versions: Vec<(String, String)>,
}

/// More new dependencies than this means a person must look first.
pub const SMALL_DEPENDENCY_SET: usize = 5;

impl AptPreview {
    /// Whether this change is small and safe enough for a simple
    /// confirmation. (Distribution updates are never automatic.)
    #[must_use]
    pub fn is_simple(&self) -> bool {
        self.removed.is_empty()
            && self.newly_installed.len() <= SMALL_DEPENDENCY_SET
            && self.rollback_available
    }

    /// Whether the confirmation may be accepted: never with removals, and
    /// without a rollback only after the player ticked that they understand.
    #[must_use]
    pub fn may_install(&self, accepted_no_rollback: bool) -> bool {
        self.removed.is_empty() && (self.rollback_available || accepted_no_rollback)
    }

    /// The part of the preview an approval covers: what will change.
    fn same_change_as(&self, other: &Self) -> bool {
        self.package == other.package
            && self.installed_version == other.installed_version
            && self.candidate_version == other.candidate_version
            && self.upgraded == other.upgraded
            && self.newly_installed == other.newly_installed
            && self.removed == other.removed
    }
}

/// Parses `apt-get -s` output: `Inst name [old] (new source)`, `Remv name [ver]`,
/// `Purg name [ver]`. Names may carry `:architecture` (a removal of an i386
/// library must not be missed). Any Inst/Remv/Purg line that cannot be read
/// is an error: the caller refuses rather than guess.
/// Upgraded, newly installed and removed package names.
pub type AptLists = (Vec<String>, Vec<String>, Vec<String>);

pub fn parse_apt_simulation(text: &str) -> Result<AptLists, String> {
    let (mut up, mut new, mut rem) = (Vec::new(), Vec::new(), Vec::new());
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(kind) = words.next() else { continue };
        if !matches!(kind, "Inst" | "Remv" | "Purg") {
            continue;
        }
        let name = words
            .next()
            .filter(|n| valid_apt_name(n))
            .ok_or_else(|| format!("could not read this apt line, so nothing was run: {line}"))?;
        let has_old_version = words.next().is_some_and(|w| w.starts_with('['));
        match kind {
            "Inst" if has_old_version => up.push(name.to_string()),
            "Inst" => new.push(name.to_string()),
            _ => rem.push(name.to_string()),
        }
    }
    Ok((up, new, rem))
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

fn installed_package_version(r: &dyn CommandRunner, package: &str) -> Result<String, String> {
    let v = r.run("dpkg-query", &["-W", "-f=${Version}", package], QUICK_LIMIT)?;
    valid_package_version(&v)
        .then_some(v)
        .ok_or_else(|| "the package manager reported an unexpected version".into())
}

/// Read-only: what would an update of `package` do, and can it be undone?
pub fn apt_preview(package: &str) -> Result<AptPreview, String> {
    apt_preview_with(&SystemRunner, package)
}

/// [`apt_preview`] with an injectable command runner. Rollback availability
/// is the same rule [`distribution_rollback`] enforces: a repository must
/// still serve the exact current version.
pub fn apt_preview_with(r: &dyn CommandRunner, package: &str) -> Result<AptPreview, String> {
    if !valid_package_name(package) {
        return Err("not a package name".into());
    }
    let installed_version = installed_package_version(r, package)?;
    let policy = r.run("apt-cache", &["policy", package], QUICK_LIMIT)?;
    let candidate_version = policy
        .lines()
        .find_map(|l| {
            l.trim()
                .strip_prefix("Candidate:")
                .map(|v| v.trim().to_string())
        })
        .filter(|v| valid_package_version(v))
        .ok_or("apt offers no candidate version")?;
    let sim = r.run(
        "apt-get",
        &["-s", "install", "--only-upgrade", "--no-remove", package],
        UPDATE_LIMIT,
    )?;
    let (upgraded, newly_installed, removed) = parse_apt_simulation(&sim)?;
    // Putting back means every package this update changes, not only the
    // main one (version-locked companions move with it).
    let mut cannot_be_put_back: Vec<String> = Vec::new();
    let mut previous_versions: Vec<(String, String)> = Vec::new();
    if !policy_serves_version(&policy, &installed_version) {
        cannot_be_put_back.push(package.to_string());
    }
    for name in upgraded
        .iter()
        .filter(|n| n.split(':').next() != Some(package))
    {
        match companion_state(r, name) {
            Some((version, served)) => {
                if !served {
                    cannot_be_put_back.push(name.clone());
                }
                previous_versions.push((name.clone(), version));
            }
            None => cannot_be_put_back.push(name.clone()),
        }
    }
    let (rollback_available, rollback_note) = if cannot_be_put_back.is_empty() {
        (
            true,
            if upgraded.len() > 1 {
                format!(
                    "The repositories still carry the current version of all {} packages this changes, so it can be put back.",
                    upgraded.len()
                )
            } else {
                "The repositories still carry the current version, so it can be put back."
                    .to_string()
            },
        )
    } else {
        (
            false,
            format!(
                "Rollback not available for this update: the repositories no longer serve the current version of {}.",
                cannot_be_put_back.join(", ")
            ),
        )
    };
    Ok(AptPreview {
        package: package.to_string(),
        installed_version,
        candidate_version,
        upgraded,
        newly_installed,
        removed,
        rollback_available,
        rollback_note,
        previous_versions,
    })
}

/// The version of `name` installed now and whether a repository still serves
/// it. `None` for an unreadable answer: a promise is never made on a guess.
fn companion_state(r: &dyn CommandRunner, name: &str) -> Option<(String, bool)> {
    if !valid_apt_name(name) {
        return None;
    }
    let version = installed_package_version(r, name).ok()?;
    let served = r
        .run("apt-cache", &["policy", name], QUICK_LIMIT)
        .is_ok_and(|policy| policy_serves_version(&policy, &version));
    Some((version, served))
}

/// What putting an earlier version back would do, worked out read-only
/// (`apt-get -s`): every package it would install, downgrade or upgrade, and
/// anything it would remove. Shown to the player before the system password
/// prompt, and compared again after the lock is taken.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AptRollbackPreview {
    pub package: String,
    pub from_version: String,
    pub to_version: String,
    /// Packages apt would change (the target included).
    pub changed: Vec<String>,
    pub newly_installed: Vec<String>,
    /// Every package put back, as `name=version`, the main package first.
    pub put_back: Vec<String>,
    /// Packages the update newly installed. An Undo leaves them in place
    /// (removing them is never done automatically); the player is told.
    pub left_in_place: Vec<String>,
}

/// Read-only: what would putting the earlier version of `record` back do?
/// Refuses (nothing is run as root) when apt would remove anything, cannot
/// work the change out, or when the repositories no longer carry the version.
pub fn apt_rollback_preview(
    record: &DistributionUpdateRecord,
) -> Result<AptRollbackPreview, String> {
    apt_rollback_preview_with(&SystemRunner, record)
}

pub fn apt_rollback_preview_with(
    r: &dyn CommandRunner,
    record: &DistributionUpdateRecord,
) -> Result<AptRollbackPreview, String> {
    if !valid_package_name(&record.package)
        || !valid_package_version(&record.from_version)
        || !valid_package_version(&record.to_version)
    {
        return Err("the saved update record is not valid; nothing was rolled back".into());
    }
    if installed_package_version(r, &record.package)? != record.to_version {
        return Err("the package changed since this update; nothing was rolled back".into());
    }
    let policy = r.run("apt-cache", &["policy", &record.package], QUICK_LIMIT)?;
    if !policy_serves_version(&policy, &record.from_version) {
        return Err(format!(
            "rollback not available: the repositories no longer carry {} {}",
            record.package, record.from_version
        ));
    }
    let put_back = rollback_targets(record)?;
    for (name, version) in &record.also_changed {
        let policy = r.run("apt-cache", &["policy", name], QUICK_LIMIT)?;
        if !policy_serves_version(&policy, version) {
            return Err(format!(
                "rollback not available: the repositories no longer carry {name} {version}"
            ));
        }
    }
    let target = put_back.join(" ");
    let mut args = vec!["-s", "install", "--no-remove", "--allow-downgrades"];
    args.extend(put_back.iter().map(String::as_str));
    let simulation = r.run("apt-get", &args, UPDATE_LIMIT).map_err(|e| {
        format!(
            "apt cannot put {target} back without removing or breaking something ({e}); nothing was changed"
        )
    })?;
    let (changed, newly_installed, removed) = parse_apt_simulation(&simulation)?;
    if !removed.is_empty() {
        return Err(format!(
            "putting {target} back would remove {}; EmuWiz will not do that. Nothing was changed",
            removed.join(", ")
        ));
    }
    if !changed
        .iter()
        .any(|n| n.split(':').next() == Some(record.package.as_str()))
    {
        return Err("apt would not change the package; there is nothing to put back".into());
    }
    Ok(AptRollbackPreview {
        package: record.package.clone(),
        from_version: record.from_version.clone(),
        to_version: record.to_version.clone(),
        changed,
        newly_installed,
        put_back,
        left_in_place: record.newly_installed.clone(),
    })
}

/// `name=version` for the main package and every other package the update
/// changed, checked as names apt can be given.
fn rollback_targets(record: &DistributionUpdateRecord) -> Result<Vec<String>, String> {
    let mut targets = vec![format!("{}={}", record.package, record.from_version)];
    for (name, version) in &record.also_changed {
        if !valid_apt_name(name) || !valid_package_version(version) {
            return Err("the saved update record is not valid; nothing was rolled back".into());
        }
        targets.push(format!("{name}={version}"));
    }
    if record.newly_installed.iter().any(|n| !valid_apt_name(n)) {
        return Err("the saved update record is not valid; nothing was rolled back".into());
    }
    Ok(targets)
}

/// Sent to root with the command: what apt would change, as `Inst name` /
/// `Remv name` lines in byte order. The root side works the same list out
/// again once the password is accepted, and stops if it differs.
fn change_fingerprint(installed: &[String], removed: &[String]) -> String {
    let mut lines: Vec<String> = installed
        .iter()
        .map(|n| format!("Inst {n}"))
        .chain(removed.iter().map(|n| format!("Remv {n}")))
        .collect();
    lines.sort();
    lines.join("\n")
}

/// Runs as root after the password was accepted: simulates the same apt
/// command again, and installs only if the list of packages is exactly the
/// one that was shown (packages can change while the prompt is open).
const GUARDED_APT: &str = r#"exp=$1; shift
[ -n "$exp" ] || { echo "no list of packages to compare with; nothing was changed" >&2; exit 74; }
sim=$(apt-get -s "$@") || { echo "apt could not work out the change as administrator (a held or broken package?); nothing was changed" >&2; exit 76; }
now=$(printf '%s\n' "$sim" | awk '/^(Inst|Remv|Purg) /{print $1" "$2}' | LC_ALL=C sort)
[ "$now" = "$exp" ] || { echo "the packages apt would change are no longer the ones you were shown; nothing was changed" >&2; exit 75; }
exec apt-get "$@""#;

/// The command line for `pkexec`: the guard script, the expected list and
/// then apt's own arguments.
fn guarded_apt_args<'a>(expected: &'a str, apt_args: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "/usr/bin/env",
        "DEBIAN_FRONTEND=noninteractive",
        "/bin/sh",
        "-c",
        GUARDED_APT,
        "emuwiz-apt",
        expected,
    ];
    args.extend_from_slice(apt_args);
    args
}

/// What an update through the package manager changed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DistributionUpdateRecord {
    pub package: String,
    pub emulator: String,
    pub from_version: String,
    pub to_version: String,
    pub finished_unix: u64,
    /// The other packages the update upgraded and the version each had
    /// before (name, version): an Undo puts them all back. Older records
    /// have none.
    #[serde(default)]
    pub also_changed: Vec<(String, String)>,
    /// Packages the update newly installed; an Undo leaves them in place.
    #[serde(default)]
    pub newly_installed: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct AptPendingRecord {
    package: String,
    emulator: String,
    from_version: String,
    started_unix: u64,
    #[serde(default)]
    also_changed: Vec<(String, String)>,
    #[serde(default)]
    newly_installed: Vec<String>,
}

fn apt_pending_path(dir: &Path, package: &str) -> PathBuf {
    dir.join(format!("{package}.apt-pending.json"))
}

fn apt_record_path(dir: &Path, package: &str, finished: u64) -> PathBuf {
    dir.join(format!("{package}-apt-{finished}.json"))
}

fn apt_rolledback_path(dir: &Path, package: &str, finished: u64) -> PathBuf {
    dir.join(format!("{package}-apt-rolledback-{finished}.json"))
}

/// Settles an apt update that started but never recorded its end (a crash or
/// a closed window): if the package version changed, the Undo record is
/// written now; otherwise the marker is simply removed.
pub fn reconcile_distribution_pending(
    r: &dyn CommandRunner,
    record_dir: &Path,
    package: &str,
) -> Result<(), String> {
    let path = apt_pending_path(record_dir, package);
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(());
    };
    let Ok(pending) = serde_json::from_slice::<AptPendingRecord>(&bytes) else {
        return Err("an unreadable unfinished-update marker is in the way; it was kept".into());
    };
    if pending.package != package || !valid_package_version(&pending.from_version) {
        return Err("an invalid unfinished-update marker was kept".into());
    }
    let now = installed_package_version(r, package)?;
    if now != pending.from_version {
        let record = DistributionUpdateRecord {
            package: package.to_string(),
            emulator: pending.emulator,
            from_version: pending.from_version,
            to_version: now,
            finished_unix: now_unix(),
            also_changed: pending.also_changed,
            newly_installed: pending.newly_installed,
        };
        write_json_atomic(
            &apt_record_path(record_dir, package, record.finished_unix),
            &record,
        )
        .map_err(|e| format!("could not write the Undo record: {e}"))?;
    }
    let _ = std::fs::remove_file(path);
    Ok(())
}

/// Settles every unfinished apt marker in `record_dir` (see
/// [`reconcile_distribution_pending`]); run on a worker at start-up/schedule.
pub fn reconcile_all_distribution_pending(r: &dyn CommandRunner, record_dir: &Path) {
    // Under the folder's lock, like every other writer of these records.
    let Ok(_lock) = DirLock::take(record_dir) else {
        return;
    };
    for entry in std::fs::read_dir(record_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(package) = name.strip_suffix(".apt-pending.json")
            && valid_package_name(package)
        {
            let _ = reconcile_distribution_pending(r, record_dir, package);
        }
    }
}

/// Settles unfinished apt markers in the default folder so Undo is there
/// whether or not automatic checks are on. Run once on a worker after
/// start-up, never on the window's thread.
pub fn settle_unfinished_updates() {
    if let Some(dir) = default_record_dir() {
        reconcile_all_distribution_pending(&SystemRunner, &dir);
    }
}

/// The newest update record per package that has not been rolled back.
#[must_use]
pub fn latest_distribution_records(record_dir: &Path) -> Vec<DistributionUpdateRecord> {
    let mut done: BTreeSet<(String, u64)> = BTreeSet::new();
    let mut found: Vec<DistributionUpdateRecord> = Vec::new();
    for entry in std::fs::read_dir(record_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(rec) = serde_json::from_slice::<DistributionUpdateRecord>(&bytes) else {
            continue;
        };
        if !valid_package_name(&rec.package)
            || !valid_package_version(&rec.from_version)
            || !valid_package_version(&rec.to_version)
        {
            continue;
        }
        if name.contains("-apt-rolledback-") {
            done.insert((rec.package, rec.finished_unix));
        } else if name.contains("-apt-") && name.ends_with(".json") {
            found.push(rec);
        }
    }
    let mut newest: BTreeMap<String, DistributionUpdateRecord> = BTreeMap::new();
    for rec in found
        .into_iter()
        .filter(|r| !done.contains(&(r.package.clone(), r.finished_unix)))
    {
        if newest
            .get(&rec.package)
            .is_none_or(|old| old.finished_unix <= rec.finished_unix)
        {
            newest.insert(rec.package.clone(), rec);
        }
    }
    newest.into_values().collect()
}

/// Whether the program is closed, with Running and Unknown kept apart all the
/// way to the message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Closed {
    Yes,
    Running,
    /// EmuWiz cannot tell; the process that could not be ruled out, if known.
    Cannot(Option<String>),
    /// The shared running check could not look: its own sentence, shown as
    /// it is (never wrapped inside another sentence).
    CannotCheck(String),
}

impl Closed {
    /// Reads the process table (read-only). `extra_names` are more names the
    /// program runs under (an apt package's binaries).
    #[must_use]
    pub fn of_program(executable: &Path, extra_names: &[String]) -> Self {
        Self::from_evidence(crate::emulator_update::probe_executable_quiescence_detail(
            executable,
            extra_names,
        ))
    }

    #[must_use]
    pub fn from_evidence(
        evidence: (crate::emulator_update::QuiescenceEvidence, Option<String>),
    ) -> Self {
        use crate::emulator_update::QuiescenceEvidence as Q;
        match evidence {
            (Q::Stopped, _) => Self::Yes,
            (Q::Running, _) => Self::Running,
            (Q::Unknown, who) => Self::Cannot(who),
        }
    }

    /// Two independent observations of the same program: any `Running` wins,
    /// then any `Cannot`; `Yes` only when both say so. (The shared running
    /// check joins the exact-program probe this way.)
    #[must_use]
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Running, _) | (_, Self::Running) => Self::Running,
            (Self::CannotCheck(message), _) | (_, Self::CannotCheck(message)) => {
                Self::CannotCheck(message)
            }
            (Self::Cannot(a), Self::Cannot(b)) => Self::Cannot(a.or(b)),
            (Self::Cannot(who), Self::Yes) | (Self::Yes, Self::Cannot(who)) => Self::Cannot(who),
            (Self::Yes, Self::Yes) => Self::Yes,
        }
    }

    /// The refusal to show, or `None` when it is closed.
    fn refusal(&self, name: &str) -> Option<String> {
        match self {
            Self::Yes => None,
            Self::Running => Some(format!("{name} is running; close it and try again")),
            Self::CannotCheck(message) => Some(format!(
                "{}; nothing was changed",
                message.trim_end_matches('.')
            )),
            Self::Cannot(who) => Some(format!(
                "EmuWiz can't tell whether {name} is closed{}; nothing was changed",
                who.as_ref()
                    .map(|w| format!(" ({w} could not be ruled out)"))
                    .unwrap_or_default()
            )),
        }
    }
}

/// Whether the program is closed: the shared running check
/// (`emulator_running_now`, the one rule every writer uses) and this module's
/// exact-program probe both look, and the worse answer stands, so the two can
/// never disagree in favour of "closed". Unknown is never closed. Runs on a
/// worker, never on the window's thread.
fn closed_now(emulator: &str, executable: &Path, extra_names: &[String]) -> Closed {
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence as Seen;
    let shared = crate::memory_card_inventory::restore_guard::emulator_running_now(
        emulator,
        Some(executable),
        &|_| false,
    );
    let shared = match shared.state {
        Seen::Closed => Closed::Yes,
        Seen::Running | Seen::CardInUse => Closed::Running,
        Seen::Unknown => match shared.message {
            Some(message) => Closed::CannotCheck(message),
            None => Closed::Cannot(None),
        },
    };
    Closed::of_program(executable, extra_names).combine(shared)
}

/// The file names of a package's programs (`dpkg-query -L`), so a process
/// running one of them under another path is still recognised. That includes
/// the real program behind a launcher script (a differently named file under
/// the package's own folder) and what a `/usr/bin` link points at. Empty when
/// unreadable; the check then relies on the program's own names.
fn package_binaries(r: &dyn CommandRunner, package: &str) -> Vec<String> {
    if !valid_package_name(package) {
        return Vec::new();
    }
    let Ok(listing) = r.run("dpkg-query", &["-L", package], QUICK_LIMIT) else {
        return Vec::new();
    };
    program_names(&listing, Path::new("/"))
}

/// Executable regular files in a `dpkg-query -L` listing, read under `root`
/// (`/` in practice).
fn program_names(listing: &str, root: &Path) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt;
    const PROGRAM_PLACES: [&str; 9] = [
        "/usr/bin/",
        "/usr/games/",
        "/usr/sbin/",
        "/bin/",
        "/usr/local/bin/",
        "/usr/lib/",
        "/usr/libexec/",
        "/usr/share/",
        "/opt/",
    ];
    let mut names: BTreeSet<String> = BTreeSet::new();
    for line in listing.lines() {
        if names.len() >= 400 {
            break;
        }
        if !line.starts_with('/') || !PROGRAM_PLACES.iter().any(|d| line.starts_with(d)) {
            continue;
        }
        let path = root.join(line.trim_start_matches('/'));
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            continue;
        }
        for candidate in [Some(path.clone()), std::fs::canonicalize(&path).ok()]
            .into_iter()
            .flatten()
        {
            if let Some(name) = candidate.file_name().and_then(|n| n.to_str())
                && !name.ends_with(".so")
                && !name.contains(".so.")
            {
                names.insert(name.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// Updates one distribution package through apt behind the system's polkit
/// prompt (`pkexec`). `approved` is the preview the player confirmed: the run
/// is refused if what would change is no longer the same, and it installs
/// exactly `package=candidate`.
pub fn distribution_update(
    package: &str,
    emulator: &str,
    executable: &Path,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
    approved: &AptPreview,
    accept_no_rollback: bool,
) -> Result<DistributionUpdateRecord, String> {
    let closed = closed_now(
        emulator,
        executable,
        &package_binaries(&SystemRunner, package),
    );
    distribution_update_with(
        &SystemRunner,
        privilege_route(),
        closed,
        package,
        emulator,
        record_dir,
        trigger,
        approved,
        accept_no_rollback,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn distribution_update_with(
    r: &dyn CommandRunner,
    route: Option<&str>,
    closed: Closed,
    package: &str,
    emulator: &str,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
    approved: &AptPreview,
    accept_no_rollback: bool,
) -> Result<DistributionUpdateRecord, String> {
    trigger.permit()?;
    let _lock = DirLock::take(record_dir)?;
    trigger.with_fresh(|trigger| {
        distribution_update_locked(
            r,
            route,
            closed,
            package,
            emulator,
            record_dir,
            trigger,
            approved,
            accept_no_rollback,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn distribution_update_locked(
    r: &dyn CommandRunner,
    route: Option<&str>,
    closed: Closed,
    package: &str,
    emulator: &str,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
    approved: &AptPreview,
    accept_no_rollback: bool,
) -> Result<DistributionUpdateRecord, String> {
    trigger.permit()?;
    if !valid_package_name(package) || approved.package != package {
        return Err("not the package that was approved".into());
    }
    reconcile_distribution_pending(r, record_dir, package)?;
    let preview = apt_preview_with(r, package)?;
    if !preview.same_change_as(approved) {
        return Err(
            "what apt would change is different from what you were shown; look again".into(),
        );
    }
    if !preview.removed.is_empty() {
        return Err(format!(
            "this update would remove {}; do it yourself in a terminal after reading what apt says",
            preview.removed.join(", ")
        ));
    }
    if !preview.rollback_available && !accept_no_rollback {
        return Err("rollback not available for this update; confirm explicitly to go on".into());
    }
    if let Some(why) = closed.refusal(emulator) {
        return Err(why);
    }
    let Some(route) = route else {
        return Err(format!(
            "this computer has no system password prompt (polkit) EmuWiz can use; run this yourself: {}",
            distribution_update_command(package)
        ));
    };
    let from_version = preview.installed_version.clone();
    write_json_atomic(
        &apt_pending_path(record_dir, package),
        &AptPendingRecord {
            package: package.to_string(),
            emulator: emulator.to_string(),
            from_version: from_version.clone(),
            started_unix: now_unix(),
            also_changed: preview.previous_versions.clone(),
            newly_installed: preview.newly_installed.clone(),
        },
    )
    .map_err(|e| format!("could not save the Undo information first: {e}"))?;
    let target = format!("{package}={}", preview.candidate_version);
    let outcome = {
        // EmuWiz holds its own exit while apt runs.
        let _step = AptStep::enter();
        let expected = change_fingerprint(
            &preview
                .upgraded
                .iter()
                .chain(&preview.newly_installed)
                .cloned()
                .collect::<Vec<_>>(),
            &[],
        );
        if expected.is_empty() {
            return Err("apt reported no change to make; nothing was changed".into());
        }
        r.run_privileged(
            route,
            &guarded_apt_args(
                &expected,
                &["install", "--only-upgrade", "--no-remove", "-y", &target],
            ),
            UPDATE_LIMIT,
        )
    };
    // Whatever apt said, look at what is installed now and record it.
    let now = installed_package_version(r, package);
    let changed = now.as_ref().is_ok_and(|v| *v != from_version);
    if let (Ok(v), true) = (&now, changed) {
        let record = DistributionUpdateRecord {
            package: package.to_string(),
            emulator: emulator.to_string(),
            from_version,
            to_version: v.clone(),
            finished_unix: now_unix(),
            also_changed: preview.previous_versions.clone(),
            newly_installed: preview.newly_installed.clone(),
        };
        write_json_atomic(
            &apt_record_path(record_dir, package, record.finished_unix),
            &record,
        )
        .map_err(|e| {
            format!("the package changed, but the Undo record could not be written: {e}")
        })?;
        let _ = std::fs::remove_file(apt_pending_path(record_dir, package));
        return match outcome {
            Ok(_) => Ok(record),
            Err(e) => Err(format!(
                "apt reported a problem ({e}) but the package is now {v}; Undo is available"
            )),
        };
    }
    match (outcome, now) {
        // Success from the package manager alone proves nothing: the version
        // is the one from before, so this is not an update.
        (Ok(_), Ok(v)) => {
            let _ = std::fs::remove_file(apt_pending_path(record_dir, package));
            Err(format!(
                "the package manager reported no problem, but {package} is still {v}; it was not updated"
            ))
        }
        // apt outlived the time limit and was left running: what it will do
        // is not known, so the marker stays and nothing is claimed.
        (Err(e), Ok(_)) if still_running(&e) => Err(format!(
            "apt is still running after the time limit and was not stopped; whether {package} was changed is not known yet. The unfinished-update marker was kept: wait for apt to finish, then look at Updates again"
        )),
        (Err(e), Ok(_)) => {
            let _ = std::fs::remove_file(apt_pending_path(record_dir, package));
            Err(format!("{e} (the package was not changed)"))
        }
        // The version cannot be read: keep the marker so it is settled later.
        (_, Err(e)) => Err(format!(
            "could not confirm what apt did ({e}); the unfinished-update marker was kept"
        )),
    }
}

/// Installs the earlier package version again (the repositories must still
/// serve it) and pins the rejected one.
pub fn distribution_rollback(
    record: &DistributionUpdateRecord,
    executable: &Path,
    approved: &AptRollbackPreview,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
    let closed = closed_now(
        &record.emulator,
        executable,
        &package_binaries(&SystemRunner, &record.package),
    );
    distribution_rollback_with(
        &SystemRunner,
        privilege_route(),
        closed,
        record,
        approved,
        prefs_file,
        record_dir,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn distribution_rollback_with(
    r: &dyn CommandRunner,
    route: Option<&str>,
    closed: Closed,
    record: &DistributionUpdateRecord,
    approved: &AptRollbackPreview,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
    if !valid_package_name(&record.package)
        || !valid_package_version(&record.from_version)
        || !valid_package_version(&record.to_version)
    {
        return Err("the saved update record is not valid; nothing was rolled back".into());
    }
    if let Some(why) = closed.refusal("the program") {
        return Err(why);
    }
    let route = route.ok_or_else(|| {
        format!(
            "no system password prompt (polkit) is available; run: sudo apt-get install --no-remove --allow-downgrades {}",
            rollback_targets(record)
                .unwrap_or_default()
                .join(" ")
        )
    })?;
    let _lock = DirLock::take(record_dir)?;
    // Worked out again under the lock: what is shown is what is done, and a
    // removal is never run.
    let current = apt_rollback_preview_with(r, record)?;
    if &current != approved {
        return Err(
            "what apt would change is different from what you were shown; look again".into(),
        );
    }
    let expected = change_fingerprint(
        &current
            .changed
            .iter()
            .chain(&current.newly_installed)
            .cloned()
            .collect::<Vec<_>>(),
        &[],
    );
    if expected.is_empty() {
        return Err("apt reported no change to make; nothing was changed".into());
    }
    let outcome = {
        let _step = AptStep::enter();
        let mut apt_args = vec!["install", "-y", "--no-remove", "--allow-downgrades"];
        apt_args.extend(current.put_back.iter().map(String::as_str));
        r.run_privileged(route, &guarded_apt_args(&expected, &apt_args), UPDATE_LIMIT)
    };
    let now = installed_package_version(r, &record.package);
    if now.as_deref().ok() != Some(record.from_version.as_str()) {
        return Err(match (outcome, now) {
            (Err(e), _) if still_running(&e) => "apt is still running after the time limit and was not stopped; whether the earlier version was put back is not known yet. Wait for apt to finish, then look at Updates again".to_string(),
            (Err(e), _) => format!("the rollback did not happen: {e}"),
            (_, Ok(v)) => format!("the rollback did not reach the earlier version (now {v})"),
            (_, Err(e)) => format!("could not confirm the rollback: {e}"),
        });
    }
    write_json_atomic(
        &apt_rolledback_path(record_dir, &record.package, record.finished_unix),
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

// ------------------------------------------------------ scheduled run ----

/// What the last scheduled maintenance run found; pages just display it.
#[derive(Clone, Debug, Default)]
pub struct ScheduledReport {
    pub checked_unix: u64,
    pub rows: Vec<crate::emulator_update_centre::UpdateCentreRow>,
    pub plan: Vec<PlannedUpdate>,
    pub installed: Vec<String>,
    pub failed: Vec<String>,
    /// Waiting because a game was started during the pass; tried again soon.
    pub deferred: Vec<String>,
    /// No release source could be reached (offline): checked again sooner.
    pub offline: bool,
}

static LATEST: Mutex<Option<std::sync::Arc<ScheduledReport>>> = Mutex::new(None);

/// The newest scheduled result, if any ran in this session.
#[must_use]
pub fn latest_scheduled_report() -> Option<std::sync::Arc<ScheduledReport>> {
    LATEST.lock().ok().and_then(|g| g.clone())
}

/// Retry delay after a check that reached nothing.
const OFFLINE_RETRY_SECS: u64 = 3600;

/// Installs the automatic Flatpak entries of `plan`, one at a time. The
/// preferences are read from `prefs_file` again before each install, so an
/// opt-out, a pin, or automatic installs switched off while earlier ones ran
/// (or while the check was running) are respected. Returns (installed,
/// failed-or-refused) emulator names.
pub fn apply_scheduled_plan(
    r: &dyn CommandRunner,
    plan: &[PlannedUpdate],
    prefs_file: &Path,
    record_dir: &Path,
) -> (Vec<String>, Vec<String>) {
    let done = apply_scheduled_plan_while(r, plan, prefs_file, record_dir, &|| false);
    (done.installed, done.failed)
}

/// What one pass did.
#[derive(Clone, Debug, Default)]
pub struct PassOutcome {
    pub installed: Vec<String>,
    pub failed: Vec<String>,
    /// Left for the next check because a game was started meanwhile.
    pub deferred: Vec<String>,
}

/// [`apply_scheduled_plan`] that asks `hold_off` before EACH item (not only
/// at the start): once a game is being started or played, it stops after the
/// current item and leaves the rest for the next check.
pub fn apply_scheduled_plan_while(
    r: &dyn CommandRunner,
    plan: &[PlannedUpdate],
    prefs_file: &Path,
    record_dir: &Path,
    hold_off: &dyn Fn() -> bool,
) -> PassOutcome {
    let mut out = PassOutcome::default();
    for item in plan.iter().filter(|p| p.automatic) {
        let UpdateLane::FlatpakUser { app_id } = &item.lane else {
            continue;
        };
        if hold_off() {
            out.deferred.push(item.emulator.clone());
            continue;
        }
        let trigger = UpdateTrigger::Scheduled {
            prefs_file,
            emulator: &item.emulator,
            to_version: &item.to,
        };
        match flatpak_update_user_with(r, app_id, &item.emulator, record_dir, trigger) {
            Ok(rec) if rec.changed() => {
                out.installed.push(item.emulator.clone());
            }
            Ok(_) => {}
            Err(e) => out.failed.push(format!("{}: {e}", item.emulator)),
        }
    }
    out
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
    if let Some(dir) = default_record_dir() {
        reconcile_all_distribution_pending(&SystemRunner, &dir);
    }
    let rows = crate::emulator_update_centre::check_all();
    let offline = !rows.is_empty()
        && rows.iter().all(|r| {
            r.result.status != UpdateStatus::UpdateAvailable && r.result.available_version.is_none()
        });
    if offline {
        // Nothing could be reached: look again in an hour, not a full interval.
        let retry_from = now.saturating_sub(
            (u64::from(prefs.check_hours.max(1)) * 3600).saturating_sub(OFFLINE_RETRY_SECS),
        );
        let _ = MaintenancePrefs::update(&prefs_file, |p| p.last_check_unix = retry_from);
    }
    let plan = bulk_update_plan(&rows, &prefs);
    let done = match default_record_dir() {
        Some(dir) => {
            apply_scheduled_plan_while(&SystemRunner, &plan, &prefs_file, &dir, &game_running)
        }
        None => PassOutcome::default(),
    };
    if !done.deferred.is_empty() {
        // Not a full interval: look again in an hour.
        let retry_from = now.saturating_sub(
            (u64::from(prefs.check_hours.max(1)) * 3600).saturating_sub(OFFLINE_RETRY_SECS),
        );
        let _ = MaintenancePrefs::update(&prefs_file, |p| p.last_check_unix = retry_from);
    }
    let PassOutcome {
        installed,
        failed,
        deferred,
    } = done;
    let report = std::sync::Arc::new(ScheduledReport {
        checked_unix: now,
        rows,
        plan,
        installed,
        failed,
        deferred,
        offline,
    });
    if let Ok(mut g) = LATEST.lock() {
        *g = Some(report.clone());
    }
    Some(report)
}

// ------------------------------------------------------------ flatpak ----

/// Who asks for a Flatpak update. An automatic trigger is refused here when
/// the preferences do not allow it, whatever the caller decided. A manual
/// request (`User`) is never gated by the automatic settings.
#[derive(Clone, Copy, Debug)]
pub enum UpdateTrigger<'a> {
    /// The player pressed the button.
    User,
    Automatic {
        prefs: &'a MaintenancePrefs,
        emulator: &'a str,
        to_version: &'a str,
    },
    /// An automatic update whose preferences are read from the file again
    /// once the folder's lock is held, so an opt-out, a pin or a rollback
    /// made while this one waited for the lock is respected.
    Scheduled {
        prefs_file: &'a Path,
        emulator: &'a str,
        to_version: &'a str,
    },
}

impl UpdateTrigger<'_> {
    /// Runs `f` with the preferences current at this moment (call it after
    /// taking the lock).
    fn with_fresh<T>(self, f: impl FnOnce(UpdateTrigger<'_>) -> T) -> T {
        match self {
            Self::Scheduled {
                prefs_file,
                emulator,
                to_version,
            } => {
                let fresh = MaintenancePrefs::load(prefs_file);
                f(UpdateTrigger::Automatic {
                    prefs: &fresh,
                    emulator,
                    to_version,
                })
            }
            other => f(other),
        }
    }

    fn permit(self) -> Result<(), String> {
        match self {
            Self::User => Ok(()),
            Self::Scheduled { .. } => self.with_fresh(|trigger| trigger.permit()),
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

impl FlatpakUpdateRecord {
    /// Whether the installed build really is another one than before. False
    /// means the newest build was installed already: no update, no Undo.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.from_commit != self.to_commit
    }
}

/// Written (fsynced) before an update starts, removed when the final record
/// exists: a crash in between leaves what is needed to put the app back.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PendingFlatpakUpdate {
    pub app_id: String,
    pub from_commit: String,
    pub started_unix: u64,
}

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

fn flatpak_commit(r: &dyn CommandRunner, app_id: &str) -> Result<String, String> {
    let commit = r.run(
        "flatpak",
        &["info", "--user", "--show-commit", app_id],
        QUICK_LIMIT,
    )?;
    valid_commit(&commit)
        .then_some(commit)
        .ok_or_else(|| "flatpak reported an unexpected commit id".into())
}

fn flatpak_version(r: &dyn CommandRunner, app_id: &str) -> Option<String> {
    r.run("flatpak", &["info", "--user", app_id], QUICK_LIMIT)
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.trim()
                    .strip_prefix("Version:")
                    .map(|v| v.trim().to_string())
            })
        })
}

/// The commit the remote currently offers for an installed Flatpak.
fn flatpak_remote_commit(r: &dyn CommandRunner, app_id: &str) -> Result<String, String> {
    let origin = r.run(
        "flatpak",
        &["info", "--user", "--show-origin", app_id],
        QUICK_LIMIT,
    )?;
    let origin = origin.trim();
    if origin.is_empty()
        || !origin
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("flatpak reported an unexpected remote name".into());
    }
    let commit = r.run(
        "flatpak",
        &["remote-info", "--user", "--show-commit", origin, app_id],
        QUICK_LIMIT * 3,
    )?;
    valid_commit(commit.trim())
        .then(|| commit.trim().to_string())
        .ok_or_else(|| "the remote reported an unexpected commit id".into())
}

fn flatpak_running(r: &dyn CommandRunner, app_id: &str) -> Result<bool, String> {
    Ok(
        r.run("flatpak", &["ps", "--columns=application"], QUICK_LIMIT)?
            .lines()
            .any(|l| l.trim() == app_id),
    )
}

fn pending_path(dir: &Path, app_id: &str) -> PathBuf {
    dir.join(format!("{app_id}.pending.json"))
}

/// Updates that started but never recorded their end (a crash, a power loss
/// or a closed window): each can be put back with [`flatpak_restore_pending`].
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

/// "Put back" for an unfinished update: if the app is already at the saved
/// commit the marker is just removed; otherwise the app is returned to it.
pub fn flatpak_restore_pending(
    pending: &PendingFlatpakUpdate,
    record_dir: &Path,
) -> Result<(), String> {
    flatpak_restore_pending_with(&SystemRunner, pending, record_dir)
}

pub fn flatpak_restore_pending_with(
    r: &dyn CommandRunner,
    pending: &PendingFlatpakUpdate,
    record_dir: &Path,
) -> Result<(), String> {
    if !valid_app_id(&pending.app_id) || !valid_commit(&pending.from_commit) {
        return Err("the saved marker is not valid; nothing was changed".into());
    }
    let _lock = DirLock::take(record_dir)?;
    // A background update may have finished while this waited for the lock:
    // the marker as it is NOW decides, not the one shown earlier.
    let marker = std::fs::read(pending_path(record_dir, &pending.app_id))
        .ok()
        .and_then(|b| serde_json::from_slice::<PendingFlatpakUpdate>(&b).ok());
    let Some(marker) = marker else {
        // Already put back (a second press is harmless), or the update
        // finished meanwhile and must not be undone by a stale button.
        if flatpak_commit(r, &pending.app_id)? == pending.from_commit {
            return Ok(());
        }
        return Err(format!(
            "the update of {} finished or was settled while you waited; nothing was put back. Use Undo if you want the earlier version",
            pending.app_id
        ));
    };
    if marker.app_id != pending.app_id || !valid_commit(&marker.from_commit) {
        return Err("the saved marker is not valid; nothing was changed".into());
    }
    let pending = &marker;
    if flatpak_running(r, &pending.app_id)? {
        return Err(format!("{} is running; close it first", pending.app_id));
    }
    if flatpak_commit(r, &pending.app_id)? != pending.from_commit {
        let commit = format!("--commit={}", pending.from_commit);
        r.run(
            "flatpak",
            &[
                "update",
                "--user",
                "-y",
                "--noninteractive",
                &commit,
                &pending.app_id,
            ],
            UPDATE_LIMIT,
        )?;
        if flatpak_commit(r, &pending.app_id)? != pending.from_commit {
            return Err("the app did not return to the saved version; the marker was kept".into());
        }
    }
    let _ = std::fs::remove_file(pending_path(record_dir, &pending.app_id));
    Ok(())
}

/// The newest valid update record per Flatpak that has not been rolled back,
/// for the Undo buttons.
#[must_use]
pub fn latest_flatpak_records(record_dir: &Path) -> Vec<FlatpakUpdateRecord> {
    let mut rolled_back: BTreeSet<(String, u64)> = BTreeSet::new();
    let mut found: Vec<FlatpakUpdateRecord> = Vec::new();
    for entry in std::fs::read_dir(record_dir)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") || name.contains(".pending.") || name.contains("-apt-") {
            continue;
        }
        if name.contains("-rolledback-") {
            if let Ok(bytes) = std::fs::read(entry.path())
                && let Ok((rec, _)) =
                    serde_json::from_slice::<(FlatpakUpdateRecord, String)>(&bytes)
            {
                rolled_back.insert((rec.app_id, rec.finished_unix));
            }
        } else if let Ok(record) = load_record(&entry.path()) {
            found.push(record);
        }
    }
    let mut newest: BTreeMap<String, FlatpakUpdateRecord> = BTreeMap::new();
    for record in found
        .into_iter()
        .filter(|r| !rolled_back.contains(&(r.app_id.clone(), r.finished_unix)))
    {
        if newest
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
/// running, while an earlier update is unresolved, and, for an automatic
/// trigger, when the preferences forbid it or the remote's newest commit is
/// the one that was rolled back. System-level Flatpaks and distribution
/// packages are never touched here. When nothing changed no record is
/// written and the returned record has equal commits.
pub fn flatpak_update_user(
    app_id: &str,
    emulator: &str,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
) -> Result<FlatpakUpdateRecord, String> {
    flatpak_update_user_with(&SystemRunner, app_id, emulator, record_dir, trigger)
}

pub fn flatpak_update_user_with(
    r: &dyn CommandRunner,
    app_id: &str,
    emulator: &str,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
) -> Result<FlatpakUpdateRecord, String> {
    // An early refusal writes nothing; the settings are read again once the
    // lock is held, so a rollback or an opt-out made while this waited counts.
    trigger.permit()?;
    let _lock = DirLock::take(record_dir)?;
    trigger.with_fresh(|trigger| flatpak_update_locked(r, app_id, emulator, record_dir, trigger))
}

fn flatpak_update_locked(
    r: &dyn CommandRunner,
    app_id: &str,
    emulator: &str,
    record_dir: &Path,
    trigger: UpdateTrigger<'_>,
) -> Result<FlatpakUpdateRecord, String> {
    trigger.permit()?;
    if !valid_app_id(app_id) {
        return Err("not a Flatpak application id".into());
    }
    if pending_path(record_dir, app_id).exists() {
        return Err(format!(
            "an earlier update of {emulator} did not finish; put it back first (it is listed on the Updates page)"
        ));
    }
    if flatpak_running(r, app_id)? {
        return Err(format!("{app_id} is running; close it before updating"));
    }
    let from_commit = flatpak_commit(r, app_id)?;
    let remote_commit = flatpak_remote_commit(r, app_id);
    if let UpdateTrigger::Automatic { prefs, .. } = trigger {
        // An automatic update must know what it is about to install.
        let remote = remote_commit
            .as_ref()
            .map_err(|e| format!("could not check what is on offer ({e}); not updated"))?;
        if prefs.is_commit_held(emulator, remote) {
            return Err(format!(
                "{emulator}'s newest build is the one you rolled back from; it was not updated"
            ));
        }
    }
    let from_version = flatpak_version(r, app_id);
    let unchanged = |from_commit: &str| FlatpakUpdateRecord {
        app_id: app_id.to_string(),
        emulator: emulator.to_string(),
        to_version: from_version.clone(),
        from_commit: from_commit.to_string(),
        to_commit: from_commit.to_string(),
        from_version: from_version.clone(),
        finished_unix: now_unix(),
    };
    if remote_commit.as_deref().ok() == Some(from_commit.as_str()) {
        return Ok(unchanged(&from_commit));
    }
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
    let outcome = r.run(
        "flatpak",
        &["update", "--user", "-y", "--noninteractive", app_id],
        UPDATE_LIMIT,
    );
    let to_commit = match flatpak_commit(r, app_id) {
        Ok(c) => c,
        Err(e) => {
            return Err(format!(
                "could not confirm what the update did ({e}); the unfinished-update marker was kept so it can be put back"
            ));
        }
    };
    if to_commit == from_commit {
        let _ = std::fs::remove_file(&pending);
        // `flatpak update` ends successfully with "Nothing to do" when its
        // source cannot be reached, so its answer alone proves nothing.
        return Err(match (outcome, remote_commit) {
            (Err(e), _) => format!("{e} (nothing was changed)"),
            (Ok(_), Err(_)) => "its Flatpak source could not be reached. Check your internet \
                 connection and try again; nothing was changed"
                .into(),
            (Ok(_), Ok(_)) => {
                "Flatpak did not install the newer version it offers; nothing was changed".into()
            }
        });
    }
    let record = FlatpakUpdateRecord {
        app_id: app_id.to_string(),
        emulator: emulator.to_string(),
        to_version: flatpak_version(r, app_id),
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
    match outcome {
        Ok(_) => Ok(record),
        Err(e) => Err(format!(
            "flatpak reported a problem ({e}) but the app changed; Undo is available"
        )),
    }
}

/// Puts a Flatpak back to the commit recorded before its update. Refuses
/// while the app runs or if it changed since. On success the rejected version
/// and build are pinned so automatic updates do not undo the rollback.
pub fn flatpak_rollback_user(
    record: &FlatpakUpdateRecord,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
    flatpak_rollback_user_with(&SystemRunner, record, prefs_file, record_dir)
}

pub fn flatpak_rollback_user_with(
    r: &dyn CommandRunner,
    record: &FlatpakUpdateRecord,
    prefs_file: Option<&Path>,
    record_dir: &Path,
) -> Result<(), String> {
    validate_record(record)?;
    let _lock = DirLock::take(record_dir)?;
    if flatpak_running(r, &record.app_id)? {
        return Err(format!(
            "{} is running; close it before rolling back",
            record.app_id
        ));
    }
    if flatpak_commit(r, &record.app_id)? != record.to_commit {
        return Err("the application changed since this update; nothing was rolled back".into());
    }
    let commit = format!("--commit={}", record.from_commit);
    let outcome = r.run(
        "flatpak",
        &[
            "update",
            "--user",
            "-y",
            "--noninteractive",
            &commit,
            &record.app_id,
        ],
        UPDATE_LIMIT,
    );
    if flatpak_commit(r, &record.app_id)? != record.from_commit {
        return Err(match outcome {
            Err(e) => format!("the rollback did not happen: {e}"),
            Ok(_) => "the rollback did not reach the earlier version".into(),
        });
    }
    journal_rollback(record, prefs_file, record_dir)
}

/// Records a finished rollback and pins the rejected version and build.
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
        &record_dir.join(format!(
            "{}-rolledback-{}.json",
            record.app_id, record.finished_unix
        )),
        &(record.clone(), &pinned),
    )
    .map_err(|e| format!("rolled back, but the journal could not be written: {e}"))?;
    if let Some(file) = prefs_file {
        let name = if record.emulator.is_empty() {
            record.app_id.clone()
        } else {
            record.emulator.clone()
        };
        MaintenancePrefs::update(file, |p| {
            p.hold_after_rollback(&name, &pinned);
            p.hold_commit(&name, &record.to_commit);
        })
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
        let plan = bulk_update_plan(std::slice::from_ref(&cemu), &prefs);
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
                &AptPreview::default(),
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
        let (up, new, rem) = parse_apt_simulation(sim).unwrap();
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

    /// Real-world demonstration, never run by default: one Flatpak update and
    /// one rollback in a SCRATCH Flatpak user dir. Needs `EMUWIZ_DEMO_DIR`
    /// (scratch folder) and a `FLATPAK_USER_DIR` inside it, holding an app
    /// installed at an older commit, named by `EMUWIZ_DEMO_APP`.
    #[test]
    #[ignore = "real Flatpak update in a scratch user installation"]
    fn demo_flatpak_update_then_rollback_pins() {
        let scratch = PathBuf::from(std::env::var("EMUWIZ_DEMO_DIR").expect("EMUWIZ_DEMO_DIR"));
        let user_dir = PathBuf::from(std::env::var("FLATPAK_USER_DIR").expect("FLATPAK_USER_DIR"));
        assert!(
            user_dir.starts_with(&scratch),
            "FLATPAK_USER_DIR must be inside the scratch folder"
        );
        let app = std::env::var("EMUWIZ_DEMO_APP").expect("EMUWIZ_DEMO_APP");
        let records = scratch.join("records");
        let prefs_file = scratch.join("prefs.json");
        std::fs::create_dir_all(&records).unwrap();
        let before = flatpak_commit(&SystemRunner, &app).unwrap();
        println!("before: {before}");
        // Automatic updates are OFF by default: a manual update still works.
        let off = MaintenancePrefs::default();
        assert!(!off.auto_install);
        let rec = flatpak_update_user(&app, "Demo app", &records, UpdateTrigger::User).unwrap();
        println!(
            "updated: {} -> {} (version {:?})",
            rec.from_commit, rec.to_commit, rec.to_version
        );
        assert_eq!(rec.from_commit, before);
        assert_ne!(rec.to_commit, before);
        assert_eq!(latest_flatpak_records(&records).len(), 1);
        flatpak_rollback_user(&rec, Some(&prefs_file), &records).unwrap();
        assert_eq!(flatpak_commit(&SystemRunner, &app).unwrap(), before);
        let p = MaintenancePrefs::load(&prefs_file);
        println!("pinned: {:?}", p.held_back);
        assert!(p.held_back.contains_key("Demo app"));
        // Automatic trigger now refuses the rejected version.
        let mut auto = p.clone();
        auto.auto_install = true;
        let refused = flatpak_update_user(
            &app,
            "Demo app",
            &records,
            UpdateTrigger::Automatic {
                prefs: &auto,
                emulator: "Demo app",
                to_version: rec.to_version.as_deref().unwrap_or(""),
            },
        );
        println!("automatic after rollback: {refused:?}");
        assert!(refused.is_err() || rec.to_version.is_none());
        assert_eq!(
            flatpak_commit(&SystemRunner, &app).unwrap(),
            before,
            "no silent reinstall"
        );
    }

    // ---- injectable runner -------------------------------------------------

    use std::sync::Mutex as StdMutex;

    type Scripted = (String, String, Vec<Result<String, String>>);

    /// Answers commands from a script and records every call in order.
    struct Fake {
        calls: StdMutex<Vec<String>>,
        /// (program, first-args prefix) -> answers, popped in order; the last repeats.
        script: StdMutex<Vec<Scripted>>,
        /// Whether EmuWiz held its exit while a privileged command ran.
        step_seen: std::sync::atomic::AtomicBool,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                calls: StdMutex::default(),
                script: StdMutex::default(),
                step_seen: std::sync::atomic::AtomicBool::new(false),
            }
        }
        fn on(
            self,
            program: &str,
            args_prefix: &str,
            answers: Vec<Result<String, String>>,
        ) -> Self {
            self.script
                .lock()
                .unwrap()
                .push((program.into(), args_prefix.into(), answers));
            self
        }
        fn answer(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let line = format!("{program} {}", args.join(" "));
            self.calls.lock().unwrap().push(line.clone());
            let mut script = self.script.lock().unwrap();
            for (p, prefix, answers) in script.iter_mut() {
                if p == program && line[program.len() + 1..].starts_with(prefix.as_str()) {
                    return if answers.len() > 1 {
                        answers.remove(0)
                    } else {
                        answers[0].clone()
                    };
                }
            }
            Err(format!("unscripted: {line}"))
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CommandRunner for Fake {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _l: std::time::Duration,
        ) -> Result<String, String> {
            self.answer(program, args)
        }
        fn run_privileged(
            &self,
            program: &str,
            args: &[&str],
            _l: std::time::Duration,
        ) -> Result<String, String> {
            if apt_step_state() != AptStepState::Idle {
                self.step_seen
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            self.answer(program, args)
        }
    }

    fn c(n: char) -> String {
        n.to_string().repeat(64)
    }

    fn flatpak_fake(commits: Vec<Result<String, String>>, remote: &str) -> Fake {
        Fake::new()
            .on("flatpak", "ps", vec![Ok(String::new())])
            .on("flatpak", "info --user --show-commit", commits)
            .on(
                "flatpak",
                "info --user --show-origin",
                vec![Ok("flathub".into())],
            )
            .on("flatpak", "remote-info", vec![Ok(remote.to_string())])
            .on(
                "flatpak",
                "info --user app",
                vec![Ok("Version: 1.0".into())],
            )
            .on("flatpak", "update", vec![Ok(String::new())])
    }

    #[test]
    fn a_flatpak_update_writes_the_pending_marker_first_then_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let rec = flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
            .unwrap();
        assert_eq!(
            (rec.from_commit.as_str(), rec.to_commit.as_str()),
            (c('a').as_str(), c('b').as_str())
        );
        let calls = fake.calls();
        let update_at = calls
            .iter()
            .position(|l| l.contains("update --user"))
            .unwrap();
        assert!(update_at > 0);
        assert!(
            pending_flatpak_updates(dir.path()).is_empty(),
            "pending removed after the record"
        );
        assert_eq!(latest_flatpak_records(dir.path()).len(), 1);
    }

    #[test]
    fn a_noop_update_writes_no_record_and_keeps_the_real_undo() {
        let dir = tempfile::tempdir().unwrap();
        let real = FlatpakUpdateRecord {
            app_id: "app.x.Y".into(),
            emulator: "Y".into(),
            to_version: None,
            from_commit: c('a'),
            to_commit: c('b'),
            from_version: None,
            finished_unix: 5,
        };
        write_json_atomic(&dir.path().join("app.x.Y-5.json"), &real).unwrap();
        let fake = flatpak_fake(vec![Ok(c('b'))], &c('b'));
        let rec = flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
            .unwrap();
        assert_eq!(rec.from_commit, rec.to_commit);
        assert!(
            !fake.calls().iter().any(|l| l.contains("update --user")),
            "nothing to update"
        );
        assert_eq!(latest_flatpak_records(dir.path()), vec![real]);
    }

    /// Seen in the window 2026-12-25: without a connection `flatpak update`
    /// says "Nothing to do", ends successfully, and EmuWiz said "updated".
    #[test]
    fn an_update_that_changed_nothing_is_never_a_success() {
        for (remote, words) in [
            (Err("exited with 1".to_string()), "could not be reached"),
            (Ok(c('b')), "did not install the newer version"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('a'))], &c('b'));
            fake.script
                .lock()
                .unwrap()
                .retain(|(_, prefix, _)| prefix != "remote-info");
            let fake = fake.on("flatpak", "remote-info", vec![remote]);
            let err =
                flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
                    .unwrap_err();
            assert!(
                err.contains(words) && err.contains("nothing was changed"),
                "{err}"
            );
            assert!(fake.calls().iter().any(|l| l.contains("update --user")));
            assert!(latest_flatpak_records(dir.path()).is_empty());
            assert!(pending_flatpak_updates(dir.path()).is_empty());
        }
    }

    #[test]
    fn an_interrupted_update_keeps_the_marker_and_blocks_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        // The update "fails" and the commit cannot be read afterwards.
        let fake = Fake::new()
            .on("flatpak", "ps", vec![Ok(String::new())])
            .on(
                "flatpak",
                "info --user --show-commit",
                vec![Ok(c('a')), Err("gone".into())],
            )
            .on(
                "flatpak",
                "info --user --show-origin",
                vec![Ok("flathub".into())],
            )
            .on("flatpak", "remote-info", vec![Ok(c('b'))])
            .on(
                "flatpak",
                "info --user app",
                vec![Ok("Version: 1.0".into())],
            )
            .on("flatpak", "update", vec![Err("killed".into())]);
        let err = flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
            .unwrap_err();
        assert!(err.contains("marker was kept"), "{err}");
        assert_eq!(pending_flatpak_updates(dir.path()).len(), 1);
        let again = flatpak_update_user_with(
            &flatpak_fake(vec![Ok(c('a'))], &c('b')),
            "app.x.Y",
            "Y",
            dir.path(),
            UpdateTrigger::User,
        );
        assert!(
            again.unwrap_err().contains("did not finish"),
            "never overwrites an unresolved marker"
        );
        // Put it back: already at the saved commit, so the marker just goes.
        let p = pending_flatpak_updates(dir.path()).remove(0);
        flatpak_restore_pending_with(&flatpak_fake(vec![Ok(c('a'))], &c('b')), &p, dir.path())
            .unwrap();
        assert!(pending_flatpak_updates(dir.path()).is_empty());
    }

    #[test]
    fn a_rolled_back_flatpak_is_pinned_by_a_prefixed_version_and_by_commit() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        let rec = FlatpakUpdateRecord {
            app_id: "app.x.Y".into(),
            emulator: "Y".into(),
            to_version: Some("v2.0".into()),
            from_commit: c('a'),
            to_commit: c('b'),
            from_version: Some("1.0".into()),
            finished_unix: 7,
        };
        write_json_atomic(&dir.path().join("app.x.Y-7.json"), &rec).unwrap();
        let fake = flatpak_fake(vec![Ok(c('b')), Ok(c('a'))], &c('b'));
        flatpak_rollback_user_with(&fake, &rec, Some(&prefs), dir.path()).unwrap();
        assert!(
            latest_flatpak_records(dir.path()).is_empty(),
            "a rolled-back update has no Undo left"
        );
        let p = MaintenancePrefs::load(&prefs);
        assert!(p.is_held("Y", "2.0") && p.is_held("Y", "v2.0") && p.is_held("Y", "V2.0"));
        assert!(p.is_commit_held("Y", &c('b')));
        // Automatic: offers the same build under another spelling of the version.
        let mut auto = p.clone();
        auto.auto_install = true;
        let fake = flatpak_fake(vec![Ok(c('a'))], &c('b'));
        let refused = flatpak_update_user_with(
            &fake,
            "app.x.Y",
            "Y",
            dir.path(),
            UpdateTrigger::Automatic {
                prefs: &auto,
                emulator: "Y",
                to_version: "9.9",
            },
        );
        assert!(refused.unwrap_err().contains("rolled back"));
        assert!(!fake.calls().iter().any(|l| l.contains("update --user")));
        // A manual request still goes ahead.
        assert!(
            flatpak_update_user_with(
                &flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b')),
                "app.x.Y",
                "Y",
                dir.path(),
                UpdateTrigger::User
            )
            .is_ok()
        );
    }

    fn killed_update_fake(reads: Vec<Result<String, String>>) -> Fake {
        let fake = flatpak_fake(reads, &c('b'));
        fake.script
            .lock()
            .unwrap()
            .retain(|(_, prefix, _)| prefix != "update");
        fake.on("flatpak", "update", vec![Err("killed".into())])
    }

    fn calls_that_change(fake: &Fake) -> usize {
        fake.calls()
            .iter()
            .filter(|l| l.contains("update --user"))
            .count()
    }

    #[test]
    fn killed_before_deployment_keeps_the_old_build_and_put_back_is_safe_twice() {
        let dir = tempfile::tempdir().unwrap();
        // The run dies during the update; the commit then cannot be read by it.
        let fake = killed_update_fake(vec![Ok(c('a')), Err("process gone".into())]);
        let err = flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
            .unwrap_err();
        assert!(err.contains("marker was kept"), "{err}");
        let pending = pending_flatpak_updates(dir.path());
        assert_eq!(pending.len(), 1);
        assert!(latest_flatpak_records(dir.path()).is_empty());
        // The next update is blocked while the marker stands.
        let blocked = flatpak_fake(vec![Ok(c('a'))], &c('b'));
        assert!(
            flatpak_update_user_with(&blocked, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
                .is_err()
        );
        assert_eq!(calls_that_change(&blocked), 0);
        // Put back: still the old build, so nothing is changed; twice is fine.
        let put_back = flatpak_fake(vec![Ok(c('a'))], &c('b'));
        flatpak_restore_pending_with(&put_back, &pending[0], dir.path()).unwrap();
        flatpak_restore_pending_with(&put_back, &pending[0], dir.path()).unwrap();
        assert_eq!(calls_that_change(&put_back), 0);
        assert!(pending_flatpak_updates(dir.path()).is_empty());
    }

    #[test]
    fn killed_after_deployment_is_put_back_to_the_old_build_once_and_twice_is_safe() {
        let dir = tempfile::tempdir().unwrap();
        let fake = killed_update_fake(vec![Ok(c('a')), Err("process gone".into())]);
        let _ = flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User);
        let pending = pending_flatpak_updates(dir.path());
        assert_eq!(pending.len(), 1, "the marker survives the kill");
        // The new build had in fact been deployed: it reads b, then a again
        // once put back.
        let put_back = flatpak_fake(vec![Ok(c('b')), Ok(c('a'))], &c('b'));
        flatpak_restore_pending_with(&put_back, &pending[0], dir.path()).unwrap();
        assert_eq!(calls_that_change(&put_back), 1, "restored exactly once");
        assert!(
            put_back
                .calls()
                .iter()
                .any(|l| l.contains(&format!("--commit={}", c('a'))))
        );
        assert!(pending_flatpak_updates(dir.path()).is_empty());
        // A second Put back (a double click, a restart) changes nothing more.
        flatpak_restore_pending_with(&put_back, &pending[0], dir.path()).unwrap();
        assert_eq!(calls_that_change(&put_back), 1);
    }

    fn planned(name: &str, app: &str) -> PlannedUpdate {
        PlannedUpdate {
            emulator: name.into(),
            executable_path: PathBuf::from("/x"),
            from: Some("1.0".into()),
            to: "2.0".into(),
            lane: UpdateLane::FlatpakUser { app_id: app.into() },
            automatic: true,
        }
    }

    #[test]
    fn a_scheduled_pass_installs_what_the_saved_settings_still_allow() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        MaintenancePrefs::update(&prefs, |p| p.auto_install = true).unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let (done, failed) =
            apply_scheduled_plan(&fake, &[planned("Y", "app.x.Y")], &prefs, dir.path());
        assert_eq!((done, failed), (vec!["Y".to_string()], Vec::new()));
        assert_eq!(latest_flatpak_records(dir.path()).len(), 1);
    }

    #[test]
    fn a_scheduled_pass_respects_an_opt_out_saved_while_it_was_checking() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        MaintenancePrefs::update(&prefs, |p| p.auto_install = true).unwrap();
        // The plan was made with the emulator allowed; then the person opts out.
        MaintenancePrefs::update(&prefs, |p| {
            p.opted_out.insert("Y".into());
        })
        .unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let (done, failed) =
            apply_scheduled_plan(&fake, &[planned("Y", "app.x.Y")], &prefs, dir.path());
        assert!(done.is_empty());
        assert_eq!(failed.len(), 1);
        assert_eq!(calls_that_change(&fake), 0, "nothing was installed");
    }

    #[test]
    fn a_scheduled_pass_respects_automatic_install_switched_off_during_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        MaintenancePrefs::update(&prefs, |p| p.auto_install = true).unwrap();
        MaintenancePrefs::update(&prefs, |p| p.auto_install = false).unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let plan = [planned("Y", "app.x.Y"), planned("Z", "app.x.Z")];
        let (done, _) = apply_scheduled_plan(&fake, &plan, &prefs, dir.path());
        assert!(done.is_empty());
        assert_eq!(calls_that_change(&fake), 0);
    }

    #[test]
    fn a_scheduled_pass_respects_a_rollback_pin_made_during_the_check() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        MaintenancePrefs::update(&prefs, |p| {
            p.auto_install = true;
            p.hold_after_rollback("Y", "2.0");
        })
        .unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let (done, failed) =
            apply_scheduled_plan(&fake, &[planned("Y", "app.x.Y")], &prefs, dir.path());
        assert!(done.is_empty() && failed.len() == 1);
        assert_eq!(calls_that_change(&fake), 0);
    }

    #[test]
    fn an_apt_confirmation_blocks_removals_and_needs_a_ticked_box_without_rollback() {
        let with_rollback = AptPreview {
            package: "vice".into(),
            rollback_available: true,
            ..AptPreview::default()
        };
        assert!(with_rollback.may_install(false));
        let without = AptPreview {
            rollback_available: false,
            ..with_rollback.clone()
        };
        assert!(!without.may_install(false), "no promise of a rollback");
        assert!(without.may_install(true), "accepted by the person");
        let removes = AptPreview {
            removed: vec!["libfoo".into()],
            ..with_rollback
        };
        assert!(!removes.may_install(true), "removals are never accepted");
    }

    // -- SAFETY CHECK: Flatpak "is it running" does not depend on /proc ------

    /// A made-up /proc with a process whose exe link cannot be read (what
    /// another user's or root's process looks like). `/proc` evidence for a
    /// standalone program is therefore Unknown, and stays strict.
    fn proc_with_unreadable_process() -> tempfile::TempDir {
        let proc = tempfile::tempdir().unwrap();
        let pid = proc.path().join("4242");
        std::fs::create_dir_all(&pid).unwrap();
        // Not a symlink: read_link fails, exactly as for an unreadable exe.
        std::fs::write(pid.join("exe"), b"").unwrap();
        proc
    }

    #[test]
    fn an_unreadable_process_keeps_the_standalone_check_strict() {
        let proc = proc_with_unreadable_process();
        let program = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(
            crate::emulator_update::probe_executable_quiescence_at(program.path(), proc.path()),
            crate::emulator_update::QuiescenceEvidence::Unknown
        );
    }

    #[test]
    fn a_flatpak_update_asks_flatpak_not_proc_and_goes_ahead_when_it_is_not_running() {
        // The unreadable process exists, yet the Flatpak route never looks at it.
        let _proc = proc_with_unreadable_process();
        let dir = tempfile::tempdir().unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        assert!(
            flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
                .is_ok()
        );
        assert!(
            fake.calls().iter().any(|l| l.starts_with("flatpak ps")),
            "it asked Flatpak which apps are running"
        );
    }

    #[test]
    fn a_running_flatpak_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        fake.script
            .lock()
            .unwrap()
            .retain(|(_, prefix, _)| prefix != "ps");
        let fake = fake.on("flatpak", "ps", vec![Ok("app.x.Y\n".into())]);
        let err = flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
            .unwrap_err();
        assert!(err.contains("running"), "{err}");
        assert!(!fake.calls().iter().any(|l| l.contains("update --user")));
    }

    #[test]
    fn a_failed_flatpak_query_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        fake.script
            .lock()
            .unwrap()
            .retain(|(_, prefix, _)| prefix != "ps");
        let fake = fake.on("flatpak", "ps", vec![Err("no session".into())]);
        assert!(
            flatpak_update_user_with(&fake, "app.x.Y", "Y", dir.path(), UpdateTrigger::User)
                .is_err()
        );
        assert!(!fake.calls().iter().any(|l| l.contains("update --user")));
    }

    /// Reads real system processes (not a separate process space); changes
    /// nothing. Run by hand: `--ignored`.
    #[test]
    #[ignore = "reads the real /proc and asks the real flatpak; read-only"]
    fn real_processes_do_not_stop_the_flatpak_check() {
        let unreadable = std::fs::read_dir("/proc")
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            })
            .filter(|e| std::fs::read_link(e.path().join("exe")).is_err())
            .count();
        eprintln!("processes with an unreadable exe link: {unreadable}");
        if let Ok(running) = flatpak_running(&SystemRunner, "org.example.NotInstalled") {
            assert!(!running);
        }
        // A program that is not running here, against the real process table.
        let program = tempfile::NamedTempFile::new().unwrap();
        let closed = Closed::of_program(program.path(), &[]);
        eprintln!("answer for a program that is not running: {closed:?}");
        assert_eq!(closed, Closed::Yes);
    }

    // -- SAFETY CHECK: unreadable processes, excused only on readable evidence --

    /// One process in a made-up /proc. `exe`: a readable link to a program;
    /// `None` leaves an unreadable one. A missing leaf is an unreadable leaf.
    fn proc_process(
        proc: &Path,
        pid: &str,
        exe: Option<&Path>,
        comm: Option<&str>,
        cmdline: Option<&str>,
        cgroup: Option<&str>,
    ) {
        let dir = proc.join(pid);
        std::fs::create_dir_all(&dir).unwrap();
        match exe {
            Some(target) => std::os::unix::fs::symlink(target, dir.join("exe")).unwrap(),
            None => std::fs::write(dir.join("exe"), b"").unwrap(),
        }
        if let Some(c) = comm {
            std::fs::write(dir.join("comm"), format!("{c}\n")).unwrap();
        }
        if let Some(c) = cmdline {
            std::fs::write(dir.join("cmdline"), c.replace(' ', "\0")).unwrap();
        }
        if let Some(c) = cgroup {
            std::fs::write(dir.join("cgroup"), c).unwrap();
        }
    }

    fn closed_in(proc: &Path, program: &Path) -> Closed {
        Closed::from_evidence(
            crate::emulator_update::probe_executable_quiescence_detail_at(program, proc, &[]),
        )
    }

    fn program_in(dir: &Path) -> PathBuf {
        let program = dir.join("vice-emu");
        std::fs::write(&program, b"program").unwrap();
        program
    }

    #[test]
    fn an_unreadable_root_process_with_an_unrelated_name_is_excused() {
        let dir = tempfile::tempdir().unwrap();
        let proc = tempfile::tempdir().unwrap();
        let program = program_in(dir.path());
        proc_process(
            proc.path(),
            "100",
            None,
            Some("kworker"),
            Some("kworker/0:1"),
            Some("0::/system.slice/cron.service\n"),
        );
        assert_eq!(closed_in(proc.path(), &program), Closed::Yes);
    }

    #[test]
    fn an_unreadable_process_whose_command_line_names_the_program_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let proc = tempfile::tempdir().unwrap();
        let program = program_in(dir.path());
        proc_process(
            proc.path(),
            "101",
            None,
            Some("sh"),
            Some("sh -c /opt/games/vice-emu --fullscreen"),
            Some("0::/user.slice\n"),
        );
        match closed_in(proc.path(), &program) {
            Closed::Cannot(Some(who)) => assert!(who.contains("101"), "{who}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unreadable_process_with_any_unreadable_leaf_is_refused() {
        for (comm, cmdline, cgroup) in [
            (None, Some("x"), Some("0::/\n")),
            (Some("x"), None, Some("0::/\n")),
            (Some("x"), Some("x"), None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let proc = tempfile::tempdir().unwrap();
            let program = program_in(dir.path());
            proc_process(proc.path(), "102", None, comm, cmdline, cgroup);
            assert!(
                matches!(closed_in(proc.path(), &program), Closed::Cannot(_)),
                "{comm:?} {cmdline:?} {cgroup:?}"
            );
        }
    }

    #[test]
    fn a_renamed_program_run_by_the_same_person_is_refused_by_its_readable_exe() {
        let dir = tempfile::tempdir().unwrap();
        let proc = tempfile::tempdir().unwrap();
        let program = program_in(dir.path());
        // The same file under another name (a hard link): same device and inode.
        let renamed = dir.path().join("totally-different-name");
        std::fs::hard_link(&program, &renamed).unwrap();
        proc_process(
            proc.path(),
            "103",
            Some(&renamed),
            Some("totally-different"),
            Some("totally-different-name"),
            Some("0::/user.slice\n"),
        );
        assert_eq!(closed_in(proc.path(), &program), Closed::Running);
    }

    #[test]
    fn running_and_unknown_say_different_things() {
        let running = Closed::Running.refusal("VICE").unwrap();
        assert!(running.contains("close it and try again"), "{running}");
        let unknown = Closed::Cannot(Some("process 7 (sh)".into()))
            .refusal("VICE")
            .unwrap();
        assert!(
            unknown.contains("can't tell") && unknown.contains("process 7"),
            "{unknown}"
        );
        assert!(!unknown.contains("close it and try again"));
        assert!(Closed::Yes.refusal("VICE").is_none());
        // The shared check's own sentence stands as it is, not wrapped in
        // another sentence's brackets.
        let shared = Closed::CannotCheck(
            "EmuWiz could not check whether VICE is running (it was asked at the wrong moment)."
                .into(),
        )
        .refusal("VICE")
        .unwrap();
        assert_eq!(
            shared,
            "EmuWiz could not check whether VICE is running (it was asked at the wrong moment); nothing was changed"
        );
        assert!(!shared.contains("could not be ruled out"));
        assert_eq!(
            Closed::CannotCheck("x".into()).combine(Closed::Cannot(None)),
            Closed::CannotCheck("x".into())
        );
        assert_eq!(
            Closed::CannotCheck("x".into()).combine(Closed::Running),
            Closed::Running
        );
    }

    /// A MAME-style update: the data package must go back at exactly the
    /// same version, or apt refuses and the promised Undo does not work.
    const BACK_SIM_WITH_DATA: &str =
        "Inst vice [2.0] (1.0 x [amd64])\nInst vice-data [2.0] (1.0 x [amd64])\n";

    fn vice_record_with_data() -> DistributionUpdateRecord {
        DistributionUpdateRecord {
            also_changed: vec![("vice-data".into(), "1.0".into())],
            newly_installed: vec!["vice-extra".into()],
            ..vice_record()
        }
    }

    #[test]
    fn an_update_records_the_old_version_of_every_package_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let sim = "Inst vice [1.0] (2.0 x [amd64])\nInst vice-data [1.0] (2.0 x [amd64])\nInst vice-extra (2.0 x [amd64])\n";
        let fake = apt_fake(
            vec![
                Ok("1.0".into()),
                Ok("1.0".into()),
                Ok("1.0".into()),
                Ok("1.0".into()),
                Ok("2.0".into()),
            ],
            sim,
            POLICY,
        );
        let approved = apt_preview_with(&fake, "vice").unwrap();
        assert_eq!(
            approved.previous_versions,
            vec![("vice-data".to_string(), "1.0".to_string())]
        );
        let rec = distribution_update_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &approved,
            false,
        )
        .unwrap();
        assert_eq!(rec.also_changed, vec![("vice-data".into(), "1.0".into())]);
        assert_eq!(rec.newly_installed, vec!["vice-extra".to_string()]);
        // The root command guards the same list, and it is the one shown.
        let real = fake
            .calls()
            .into_iter()
            .find(|l| l.starts_with("/usr/bin/pkexec"))
            .unwrap();
        assert!(
            real.contains("emuwiz-apt Inst vice\nInst vice-data\nInst vice-extra install"),
            "{real}"
        );
        // The record on disk keeps them for Undo after a restart.
        assert_eq!(latest_distribution_records(dir.path()), vec![rec]);
    }

    #[test]
    fn an_old_undo_record_without_the_new_fields_is_still_readable() {
        let dir = tempfile::tempdir().unwrap();
        let old = r#"{"package":"vice","emulator":"VICE","from_version":"1.0","to_version":"2.0","finished_unix":9}"#;
        std::fs::write(apt_record_path(dir.path(), "vice", 9), old).unwrap();
        let found = latest_distribution_records(dir.path());
        assert_eq!(found.len(), 1);
        assert!(found[0].also_changed.is_empty() && found[0].newly_installed.is_empty());
    }

    #[test]
    fn an_undo_names_every_changed_package_in_the_simulation_and_the_real_command() {
        let dir = tempfile::tempdir().unwrap();
        let rec = vice_record_with_data();
        let fake = rollback_fake(
            Ok(BACK_SIM_WITH_DATA.into()),
            vec![Ok("2.0".into()), Ok("2.0".into()), Ok("1.0".into())],
        );
        let approved = apt_rollback_preview_with(&fake, &rec).unwrap();
        assert_eq!(
            approved.put_back,
            vec!["vice=1.0".to_string(), "vice-data=1.0".to_string()]
        );
        assert_eq!(approved.left_in_place, vec!["vice-extra".to_string()]);
        distribution_rollback_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            &rec,
            &approved,
            None,
            dir.path(),
        )
        .unwrap();
        let calls = fake.calls();
        assert!(
            calls
                .iter()
                .any(|l| l
                    == "apt-get -s install --no-remove --allow-downgrades vice=1.0 vice-data=1.0"),
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|l| *l
                == format!("/usr/bin/pkexec /usr/bin/env DEBIAN_FRONTEND=noninteractive /bin/sh -c {GUARDED_APT} emuwiz-apt Inst vice\nInst vice-data install -y --no-remove --allow-downgrades vice=1.0 vice-data=1.0")),
            "{calls:?}"
        );
    }

    #[test]
    fn an_undo_is_refused_when_a_changed_package_is_no_longer_served() {
        let rec = vice_record_with_data();
        let gone = "vice-data:\n  Installed: 2.0\n  Version table:\n *** 2.0 100\n        100 /var/lib/dpkg/status\n";
        let fake = Fake::new()
            .on("dpkg-query", "-W", vec![Ok("2.0".into())])
            .on("apt-cache", "policy vice-data", vec![Ok(gone.to_string())])
            .on("apt-cache", "policy vice", vec![Ok(POLICY.to_string())])
            .on("apt-get", "-s", vec![Ok(BACK_SIM_WITH_DATA.to_string())]);
        let err = apt_rollback_preview_with(&fake, &rec).unwrap_err();
        assert!(err.contains("vice-data 1.0"), "{err}");
    }

    /// The root side of the command, run for real with a stand-in apt-get:
    /// packages that changed while the password was being asked stop it.
    #[test]
    fn the_root_command_stops_when_the_packages_changed_during_the_password_wait() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let ran = dir.path().join("ran");
        let sim = dir.path().join("sim");
        let stub = bin.join("apt-get");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = -s ]; then cat '{}'; else echo \"$@\" > '{}'; fi\n",
                sim.display(),
                ran.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let run = |expected: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", GUARDED_APT, "emuwiz-apt", expected])
                .args(["install", "--only-upgrade", "--no-remove", "-y", "vice=2.0"])
                .env("PATH", &path)
                .output()
                .unwrap()
        };
        // Unchanged: apt runs, with the same arguments.
        std::fs::write(&sim, "Inst vice [1.0] (2.0 x [amd64])\n").unwrap();
        let out = run("Inst vice");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            std::fs::read_to_string(&ran).unwrap().trim(),
            "install --only-upgrade --no-remove -y vice=2.0"
        );
        std::fs::remove_file(&ran).unwrap();
        // Another package joined the change while waiting: nothing runs.
        std::fs::write(
            &sim,
            "Inst vice [1.0] (2.0 x [amd64])\nInst other [1] (2 x [amd64])\n",
        )
        .unwrap();
        let out = run("Inst vice");
        assert_eq!(out.status.code(), Some(75));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("nothing was changed"),
            "{out:?}"
        );
        assert!(!ran.exists(), "apt was not started");
        // An empty expected list and a failing root simulation each refuse,
        // with their own reason.
        std::fs::write(&sim, "Inst vice [1.0] (2.0 x [amd64])\n").unwrap();
        let out = run("");
        assert_eq!(out.status.code(), Some(74));
        assert!(!ran.exists());
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = -s ]; then echo 'E: held packages' >&2; exit 100; fi\ntouch '{}'\n",
                ran.display()
            ),
        )
        .unwrap();
        let out = run("Inst vice");
        assert_eq!(out.status.code(), Some(76));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("could not work out the change"),
            "{out:?}"
        );
        assert!(!ran.exists());
        // A removal appearing is stopped the same way.
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nif [ \"$1\" = -s ]; then cat '{}'; else echo \"$@\" > '{}'; fi\n",
                sim.display(),
                ran.display()
            ),
        )
        .unwrap();
        std::fs::write(&sim, "Inst vice [1.0] (2.0 x [amd64])\nRemv libx [1]\n").unwrap();
        assert_eq!(run("Inst vice").status.code(), Some(75));
        assert!(!ran.exists());
    }

    #[test]
    fn an_apt_update_is_refused_with_the_matching_message() {
        let dir = tempfile::tempdir().unwrap();
        let sim = "Inst vice [1.0] (2.0 x [amd64])\n";
        let fake = apt_fake(vec![Ok("1.0".into())], sim, POLICY);
        let approved = apt_preview_with(&fake, "vice").unwrap();
        for (closed, expect) in [
            (Closed::Running, "close it and try again"),
            (Closed::Cannot(None), "can't tell"),
        ] {
            let err = distribution_update_with(
                &fake,
                Some("/usr/bin/pkexec"),
                closed,
                "vice",
                "VICE",
                dir.path(),
                UpdateTrigger::User,
                &approved,
                false,
            )
            .unwrap_err();
            assert!(err.contains(expect), "{err}");
        }
        assert!(
            !fake
                .calls()
                .iter()
                .any(|l| l.starts_with("/usr/bin/pkexec"))
        );
    }

    #[test]
    fn apt_lines_for_other_architectures_are_not_skipped() {
        let sim = "Remv libfoo:i386 [1.0]\nPurg libbar:i386 [1.0]\nInst vice [1] (2 x [amd64])\n";
        let (_, _, rem) = parse_apt_simulation(sim).unwrap();
        assert_eq!(
            rem,
            vec!["libfoo:i386".to_string(), "libbar:i386".to_string()]
        );
        assert!(
            parse_apt_simulation("Remv $(evil) [1]\n").is_err(),
            "unreadable lines refuse"
        );
        assert!(parse_apt_simulation("Inst\n").is_err());
    }

    fn apt_fake(installed: Vec<Result<String, String>>, sim: &str, policy: &str) -> Fake {
        Fake::new()
            .on("dpkg-query", "-W", installed)
            .on("apt-cache", "policy", vec![Ok(policy.to_string())])
            .on("apt-get", "-s", vec![Ok(sim.to_string())])
            .on("/usr/bin/pkexec", "/usr/bin/env", vec![Ok(String::new())])
    }

    const POLICY: &str = "vice:\n  Installed: 1.0\n  Candidate: 2.0\n  Version table:\n     2.0 500\n        500 http://a.b/ubuntu noble/universe amd64 Packages\n *** 1.0 500\n        500 http://a.b/ubuntu noble/universe amd64 Packages\n";

    #[test]
    fn an_apt_update_runs_only_what_was_approved_with_no_remove() {
        let dir = tempfile::tempdir().unwrap();
        let sim = "Inst vice [1.0] (2.0 x [amd64])\n";
        let fake = apt_fake(
            vec![Ok("1.0".into()), Ok("1.0".into()), Ok("2.0".into())],
            sim,
            POLICY,
        );
        let approved = apt_preview_with(&fake, "vice").unwrap();
        assert!(approved.rollback_available);
        let rec = distribution_update_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &approved,
            false,
        )
        .unwrap();
        assert_eq!(
            (rec.from_version.as_str(), rec.to_version.as_str()),
            ("1.0", "2.0")
        );
        let real = fake
            .calls()
            .into_iter()
            .find(|l| l.starts_with("/usr/bin/pkexec"))
            .unwrap();
        assert!(
            real.contains("--no-remove") && real.ends_with("vice=2.0"),
            "{real}"
        );
        assert_eq!(latest_distribution_records(dir.path()), vec![rec]);
        assert!(!apt_pending_path(dir.path(), "vice").exists());
    }

    /// apt ends successfully but the installed version is the one from before.
    #[test]
    fn an_apt_success_that_changed_nothing_is_never_an_update() {
        let dir = tempfile::tempdir().unwrap();
        let fake = apt_fake(
            vec![Ok("1.0".into())],
            "Inst vice [1.0] (2.0 x [amd64])\n",
            POLICY,
        );
        let approved = apt_preview_with(&fake, "vice").unwrap();
        let err = distribution_update_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &approved,
            false,
        )
        .unwrap_err();
        assert!(err.contains("still 1.0"), "{err}");
        assert!(
            fake.calls()
                .iter()
                .any(|l| l.starts_with("/usr/bin/pkexec"))
        );
        assert!(latest_distribution_records(dir.path()).is_empty());
        assert!(!apt_pending_path(dir.path(), "vice").exists());
    }

    #[test]
    fn an_apt_change_that_differs_from_the_preview_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let shown = apt_fake(
            vec![Ok("1.0".into())],
            "Inst vice [1.0] (2.0 x [amd64])\n",
            POLICY,
        );
        let approved = apt_preview_with(&shown, "vice").unwrap();
        // By the time of the run apt also wants to remove something.
        let now = apt_fake(
            vec![Ok("1.0".into())],
            "Inst vice [1.0] (2.0 x [amd64])\nRemv libfoo:i386 [1]\n",
            POLICY,
        );
        let err = distribution_update_with(
            &now,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &approved,
            false,
        )
        .unwrap_err();
        assert!(err.contains("different"), "{err}");
        assert!(!now.calls().iter().any(|l| l.starts_with("/usr/bin/pkexec")));
    }

    #[test]
    fn an_apt_error_that_still_changed_the_package_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let sim = "Inst vice [1.0] (2.0 x [amd64])\n";
        let mut fake = apt_fake(
            vec![Ok("1.0".into()), Ok("1.0".into()), Ok("2.0".into())],
            sim,
            POLICY,
        );
        fake.script
            .lock()
            .unwrap()
            .retain(|(p, _, _)| p != "/usr/bin/pkexec");
        fake = fake.on(
            "/usr/bin/pkexec",
            "/usr/bin/env",
            vec![Err("interrupted".into())],
        );
        let approved = apt_preview_with(&fake, "vice").unwrap();
        let err = distribution_update_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &approved,
            false,
        )
        .unwrap_err();
        assert!(err.contains("Undo is available"), "{err}");
        assert_eq!(latest_distribution_records(dir.path()).len(), 1);
    }

    #[test]
    fn a_cached_deb_alone_is_not_a_promise_of_rollback() {
        let policy = "vice:\n  Candidate: 2.0\n  Version table:\n     2.0 500\n        500 http://a.b x Packages\n *** 1.0 100\n        100 /var/lib/dpkg/status\n";
        let fake = apt_fake(
            vec![Ok("1.0".into())],
            "Inst vice [1.0] (2.0 x [amd64])\n",
            policy,
        );
        let p = apt_preview_with(&fake, "vice").unwrap();
        assert!(!p.rollback_available && p.rollback_note.contains("not available"));
        let dir = tempfile::tempdir().unwrap();
        let err = distribution_update_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &p,
            false,
        )
        .unwrap_err();
        assert!(err.contains("rollback not available"));
    }

    fn vice_record() -> DistributionUpdateRecord {
        DistributionUpdateRecord {
            package: "vice".into(),
            emulator: "VICE".into(),
            from_version: "1.0".into(),
            to_version: "2.0".into(),
            finished_unix: 9,
            also_changed: Vec::new(),
            newly_installed: Vec::new(),
        }
    }

    const BACK_SIM: &str = "Inst vice [2.0] (1.0 x [amd64])\n";

    fn rollback_fake(sim: Result<String, String>, versions: Vec<Result<String, String>>) -> Fake {
        Fake::new()
            .on("dpkg-query", "-W", versions)
            .on("apt-cache", "policy", vec![Ok(POLICY.to_string())])
            .on("apt-get", "-s", vec![sim])
            .on("/usr/bin/pkexec", "/usr/bin/env", vec![Ok(String::new())])
    }

    #[test]
    fn an_apt_rollback_uses_the_same_rule_and_clears_the_undo() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        let rec = vice_record();
        write_json_atomic(&apt_record_path(dir.path(), "vice", 9), &rec).unwrap();
        // Shown, looked at again under the lock, then read after the run.
        let fake = rollback_fake(
            Ok(BACK_SIM.into()),
            vec![Ok("2.0".into()), Ok("2.0".into()), Ok("1.0".into())],
        );
        let approved = apt_rollback_preview_with(&fake, &rec).unwrap();
        distribution_rollback_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            &rec,
            &approved,
            Some(&prefs),
            dir.path(),
        )
        .unwrap();
        assert!(latest_distribution_records(dir.path()).is_empty());
        assert!(MaintenancePrefs::load(&prefs).is_held("VICE", "v2.0"));
    }

    #[test]
    fn the_apt_rollback_is_simulated_first_and_run_with_no_remove_and_these_exact_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let rec = vice_record();
        let fake = rollback_fake(
            Ok(BACK_SIM.into()),
            vec![Ok("2.0".into()), Ok("2.0".into()), Ok("1.0".into())],
        );
        let approved = apt_rollback_preview_with(&fake, &rec).unwrap();
        assert_eq!(approved.changed, vec!["vice".to_string()]);
        distribution_rollback_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            &rec,
            &approved,
            None,
            dir.path(),
        )
        .unwrap();
        let calls = fake.calls();
        let simulated = calls
            .iter()
            .position(|l| l == "apt-get -s install --no-remove --allow-downgrades vice=1.0")
            .expect("the change was simulated with --no-remove");
        let ran = calls
            .iter()
            .position(|l| {
                *l == format!("/usr/bin/pkexec /usr/bin/env DEBIAN_FRONTEND=noninteractive /bin/sh -c {GUARDED_APT} emuwiz-apt Inst vice install -y --no-remove --allow-downgrades vice=1.0")
            })
            .expect("the privileged step has exactly these arguments");
        assert!(simulated < ran, "simulation first: {calls:?}");
        assert!(
            fake.step_seen.load(std::sync::atomic::Ordering::SeqCst),
            "the apt step is registered while the root command runs"
        );
    }

    #[test]
    fn an_apt_rollback_that_would_remove_something_is_refused_before_any_root_command() {
        let dir = tempfile::tempdir().unwrap();
        let rec = vice_record();
        let fake = rollback_fake(
            Ok("Inst vice [2.0] (1.0 x [amd64])\nRemv libvice-extra [2.0]\n".into()),
            vec![Ok("2.0".into())],
        );
        let err = apt_rollback_preview_with(&fake, &rec).unwrap_err();
        assert!(err.contains("would remove libvice-extra"), "{err}");
        // Even holding an old approval, nothing is run as root.
        let stale = AptRollbackPreview {
            package: "vice".into(),
            from_version: "1.0".into(),
            to_version: "2.0".into(),
            changed: vec!["vice".into()],
            ..AptRollbackPreview::default()
        };
        let err = distribution_rollback_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            &rec,
            &stale,
            None,
            dir.path(),
        )
        .unwrap_err();
        assert!(err.contains("would remove"), "{err}");
        assert!(
            !fake
                .calls()
                .iter()
                .any(|l| l.starts_with("/usr/bin/pkexec"))
        );
    }

    #[test]
    fn an_apt_rollback_apt_cannot_work_out_is_refused_and_a_changed_plan_needs_a_new_look() {
        let dir = tempfile::tempdir().unwrap();
        let rec = vice_record();
        let failing = rollback_fake(
            Err("E: Unable to correct problems".into()),
            vec![Ok("2.0".into())],
        );
        let err = apt_rollback_preview_with(&failing, &rec).unwrap_err();
        assert!(err.contains("without removing or breaking"), "{err}");
        // What apt now says differs from what was shown.
        let fake = rollback_fake(
            Ok("Inst vice [2.0] (1.0 x [amd64])\nInst vice-data [2.0] (1.0 x [amd64])\n".into()),
            vec![Ok("2.0".into())],
        );
        let shown = AptRollbackPreview {
            package: "vice".into(),
            from_version: "1.0".into(),
            to_version: "2.0".into(),
            changed: vec!["vice".into()],
            ..AptRollbackPreview::default()
        };
        let err = distribution_rollback_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            &rec,
            &shown,
            None,
            dir.path(),
        )
        .unwrap_err();
        assert!(err.contains("different from what you were shown"), "{err}");
        assert!(
            !fake
                .calls()
                .iter()
                .any(|l| l.starts_with("/usr/bin/pkexec"))
        );
    }

    #[test]
    fn rollback_availability_rests_on_every_package_the_update_changes() {
        let sim = "Inst vice [1.0] (2.0 x [amd64])\nInst vice-data [1.0] (2.0 x [amd64])\n";
        let gone = "vice-data:\n  Installed: 1.0\n  Candidate: 2.0\n  Version table:\n     2.0 500\n        500 http://a.b/ubuntu noble/universe amd64 Packages\n *** 1.0 100\n        100 /var/lib/dpkg/status\n";
        let build = |companion_policy: &str| {
            Fake::new()
                .on("dpkg-query", "-W", vec![Ok("1.0".into())])
                .on(
                    "apt-cache",
                    "policy vice-data",
                    vec![Ok(companion_policy.to_string())],
                )
                .on("apt-cache", "policy vice", vec![Ok(POLICY.to_string())])
                .on("apt-get", "-s", vec![Ok(sim.to_string())])
        };
        let both = apt_preview_with(
            &build(&gone.replace(
                " *** 1.0 100\n        100 /var/lib/dpkg/status\n",
                " *** 1.0 500\n        500 http://a.b/ubuntu noble/universe amd64 Packages\n",
            )),
            "vice",
        )
        .unwrap();
        assert!(both.rollback_available, "{}", both.rollback_note);
        let one = apt_preview_with(&build(gone), "vice").unwrap();
        assert!(!one.rollback_available);
        assert!(
            one.rollback_note.contains("vice-data"),
            "{}",
            one.rollback_note
        );
    }

    #[test]
    fn apt_outliving_its_time_limit_keeps_the_marker_and_claims_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let sim = "Inst vice [1.0] (2.0 x [amd64])\n";
        let fake = Fake::new()
            .on("dpkg-query", "-W", vec![Ok("1.0".into())])
            .on("apt-cache", "policy", vec![Ok(POLICY.to_string())])
            .on("apt-get", "-s", vec![Ok(sim.to_string())])
            .on(
                "/usr/bin/pkexec",
                "/usr/bin/env",
                vec![Err(format!(
                    "pkexec {STILL_RUNNING}; it was not stopped. Check"
                ))],
            );
        let approved = apt_preview_with(&fake, "vice").unwrap();
        let err = distribution_update_with(
            &fake,
            Some("/usr/bin/pkexec"),
            Closed::Yes,
            "vice",
            "VICE",
            dir.path(),
            UpdateTrigger::User,
            &approved,
            false,
        )
        .unwrap_err();
        assert!(err.contains("is not known"), "{err}");
        assert!(!err.contains("was not changed"), "{err}");
        assert!(
            apt_pending_path(dir.path(), "vice").exists(),
            "the marker is kept"
        );
    }

    #[test]
    fn an_automatic_update_rereads_the_settings_after_waiting_for_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        MaintenancePrefs::update(&prefs, |p| p.auto_install = true).unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let lock = DirLock::take(dir.path()).unwrap();
        let result = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                flatpak_update_user_with(
                    &fake,
                    "app.x.Y",
                    "Y",
                    dir.path(),
                    UpdateTrigger::Scheduled {
                        prefs_file: &prefs,
                        emulator: "Y",
                        to_version: "2.0",
                    },
                )
            });
            // The player rolls back (which pins) while the update waits.
            std::thread::sleep(std::time::Duration::from_millis(300));
            MaintenancePrefs::update(&prefs, |p| p.hold_after_rollback("Y", "2.0")).unwrap();
            drop(lock);
            worker.join().unwrap()
        });
        let err = result.unwrap_err();
        assert!(err.contains("rolled back and is held"), "{err}");
        assert!(
            !fake.calls().iter().any(|l| l.contains("update --user")),
            "nothing was installed"
        );
    }

    #[test]
    fn put_back_looks_at_the_marker_again_after_taking_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let pending = PendingFlatpakUpdate {
            app_id: "app.x.Y".into(),
            from_commit: c('a'),
            started_unix: 1,
        };
        // The background update finished while the player waited: no marker.
        let fake = flatpak_fake(vec![Ok(c('b'))], &c('b'));
        let err = flatpak_restore_pending_with(&fake, &pending, dir.path()).unwrap_err();
        assert!(err.contains("finished or was settled"), "{err}");
        assert!(
            !fake.calls().iter().any(|l| l.contains("update --user")),
            "a finished update is not undone by a stale button"
        );
        // Already at the saved build: a second press is harmless.
        let back = flatpak_fake(vec![Ok(c('a'))], &c('b'));
        flatpak_restore_pending_with(&back, &pending, dir.path()).unwrap();
    }

    #[test]
    fn a_scheduled_pass_looks_again_before_each_item_and_stops_for_a_game() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("p.json");
        MaintenancePrefs::update(&prefs, |p| p.auto_install = true).unwrap();
        let fake = flatpak_fake(vec![Ok(c('a')), Ok(c('b'))], &c('b'));
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let hold = || asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1;
        let plan = [planned("Y", "app.x.Y"), planned("Z", "app.x.Z")];
        let done = apply_scheduled_plan_while(&fake, &plan, &prefs, dir.path(), &hold);
        assert_eq!(done.installed, vec!["Y".to_string()]);
        assert_eq!(done.deferred, vec!["Z".to_string()]);
        assert!(
            !fake.calls().iter().any(|l| l.contains("app.x.Z")),
            "nothing of the second item ran: {:?}",
            fake.calls()
        );
    }

    #[test]
    fn the_marker_clean_up_waits_for_the_lock_the_updater_holds() {
        let dir = tempfile::tempdir().unwrap();
        write_json_atomic(
            &apt_pending_path(dir.path(), "vice"),
            &AptPendingRecord {
                package: "vice".into(),
                emulator: "VICE".into(),
                from_version: "1.0".into(),
                started_unix: 1,
                also_changed: Vec::new(),
                newly_installed: Vec::new(),
            },
        )
        .unwrap();
        let fake = apt_fake(vec![Ok("2.0".into())], "", POLICY);
        let lock = DirLock::take(dir.path()).unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| reconcile_all_distribution_pending(&fake, dir.path()));
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(
                apt_pending_path(dir.path(), "vice").exists(),
                "not touched while an updater holds the lock"
            );
            drop(lock);
            worker.join().unwrap();
        });
        assert_eq!(latest_distribution_records(dir.path()).len(), 1);
    }

    #[test]
    fn a_launcher_script_and_its_real_program_are_both_named_by_the_package() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let make = |rel: &str, mode: u32| {
            let path = root.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"x").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        make("usr/lib/vice/x64sc-real", 0o755);
        make("usr/lib/vice/libvice.so.3", 0o755);
        make("usr/share/doc/vice/copyright", 0o644);
        std::fs::create_dir_all(root.path().join("usr/bin")).unwrap();
        symlink("../lib/vice/x64sc-real", root.path().join("usr/bin/x64sc")).unwrap();
        let listing = "/usr/bin/x64sc\n/usr/lib/vice/x64sc-real\n/usr/lib/vice/libvice.so.3\n/usr/share/doc/vice/copyright\n/etc/vice.conf\n";
        let names = program_names(listing, root.path());
        assert_eq!(names, vec!["x64sc".to_string(), "x64sc-real".to_string()]);
    }

    /// Real child processes (never apt): the prompt stand-in is `sleep`, which
    /// keeps its name like pkexec does while it asks; `sh -c 'exec sleep'`
    /// changes name like pkexec does once the password is accepted. Each test
    /// has its own [`AptControl`], so none shares state with another.

    #[test]
    fn cancelling_while_the_password_is_still_being_asked_stops_it_and_changes_nothing() {
        let control = AptControl::new();
        control.cancel.store(true, Ordering::SeqCst);
        let started = std::time::Instant::now();
        let outcome = run_command_opts(
            "sleep",
            &["5"],
            std::time::Duration::from_secs(60),
            false,
            &control,
        );
        let error = outcome.unwrap_err();
        assert!(error.contains("cancelled; nothing was changed"), "{error}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "stopped at once, not after the command"
        );
    }

    #[test]
    fn a_refused_cancel_is_treated_as_working_and_never_as_nothing_changed() {
        let control = AptControl::new();
        control.steps.store(1, Ordering::SeqCst);
        control.cancel.store(true, Ordering::SeqCst);
        let outcome = run_command_with(
            "sleep",
            &["1"],
            std::time::Duration::from_secs(60),
            false,
            &control,
            &|_| Err(std::io::Error::other("refused")),
        );
        assert_eq!(outcome, Ok(String::new()), "the command went on to the end");
        assert_eq!(
            control.state(),
            AptStepState::Working,
            "the window stays held"
        );
    }

    #[test]
    fn a_prompt_still_open_at_the_time_limit_is_stopped_and_changes_nothing() {
        let control = AptControl::new();
        let started = std::time::Instant::now();
        let error = run_command_opts(
            "sleep",
            &["30"],
            std::time::Duration::from_millis(600),
            false,
            &control,
        )
        .unwrap_err();
        assert!(error.contains("nothing was changed"), "{error}");
        assert!(!still_running(&error));
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn a_cancel_after_the_password_was_accepted_never_cuts_the_work_off() {
        let control = AptControl::new();
        let outcome = std::thread::scope(|scope| {
            let run = scope.spawn(|| {
                run_command_opts(
                    "sh",
                    &["-c", "exec sleep 2"],
                    std::time::Duration::from_secs(60),
                    false,
                    &control,
                )
            });
            // The command has changed name (the password was accepted).
            std::thread::sleep(std::time::Duration::from_millis(700));
            control.cancel.store(true, Ordering::SeqCst);
            run.join().unwrap()
        });
        assert_eq!(outcome, Ok(String::new()), "the started work finished");
    }

    #[test]
    fn two_observations_of_one_program_combine_to_the_worst() {
        let who = || Closed::Cannot(Some("process 4 (x)".into()));
        assert_eq!(Closed::Yes.combine(Closed::Yes), Closed::Yes);
        assert_eq!(Closed::Yes.combine(Closed::Running), Closed::Running);
        assert_eq!(who().combine(Closed::Running), Closed::Running);
        assert_eq!(Closed::Yes.combine(who()), who());
        assert_eq!(who().combine(Closed::Yes), who());
    }

    #[test]
    fn a_stale_unfinished_apt_marker_becomes_an_undo_record() {
        let dir = tempfile::tempdir().unwrap();
        write_json_atomic(
            &apt_pending_path(dir.path(), "vice"),
            &AptPendingRecord {
                package: "vice".into(),
                emulator: "VICE".into(),
                from_version: "1.0".into(),
                started_unix: 1,
                also_changed: Vec::new(),
                newly_installed: Vec::new(),
            },
        )
        .unwrap();
        let fake = apt_fake(vec![Ok("2.0".into())], "", POLICY);
        reconcile_distribution_pending(&fake, dir.path(), "vice").unwrap();
        let found = latest_distribution_records(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].to_version, "2.0");
    }

    /// Demonstration part 2: an update is started and its process is cut
    /// off (the demo kills the test process mid-update); this finds the
    /// unfinished marker and puts the app back. Scratch Flatpak dir only.
    #[test]
    #[ignore = "real Flatpak update in a scratch user installation"]
    fn demo_update_for_interruption() {
        let scratch = PathBuf::from(std::env::var("EMUWIZ_DEMO_DIR").expect("EMUWIZ_DEMO_DIR"));
        let user_dir = PathBuf::from(std::env::var("FLATPAK_USER_DIR").expect("FLATPAK_USER_DIR"));
        assert!(user_dir.starts_with(&scratch));
        let app = std::env::var("EMUWIZ_DEMO_APP").expect("EMUWIZ_DEMO_APP");
        let _ = flatpak_update_user(
            &app,
            "Demo app",
            &scratch.join("records"),
            UpdateTrigger::User,
        );
    }

    #[test]
    #[ignore = "real Flatpak update in a scratch user installation"]
    fn demo_put_back_after_interruption() {
        let scratch = PathBuf::from(std::env::var("EMUWIZ_DEMO_DIR").expect("EMUWIZ_DEMO_DIR"));
        let user_dir = PathBuf::from(std::env::var("FLATPAK_USER_DIR").expect("FLATPAK_USER_DIR"));
        assert!(user_dir.starts_with(&scratch));
        let records = scratch.join("records");
        let pending = pending_flatpak_updates(&records);
        println!("unfinished: {pending:?}");
        assert_eq!(pending.len(), 1, "the interrupted update left its marker");
        // A new update is refused while the marker exists.
        let app = std::env::var("EMUWIZ_DEMO_APP").expect("EMUWIZ_DEMO_APP");
        let refused = flatpak_update_user(&app, "Demo app", &records, UpdateTrigger::User);
        println!("second update while unresolved: {refused:?}");
        assert!(refused.is_err());
        flatpak_restore_pending(&pending[0], &records).unwrap();
        assert!(pending_flatpak_updates(&records).is_empty());
        println!(
            "restored to {}",
            flatpak_commit(&SystemRunner, &app).unwrap()
        );
        // Put back twice is safe: the second time there is nothing to do.
        flatpak_restore_pending(&pending[0], &records).unwrap();
        println!(
            "put back a second time: ok, still {}",
            flatpak_commit(&SystemRunner, &app).unwrap()
        );
    }
}

/// Real apt and dpkg, run only in a disposable container (see the module).
#[cfg(test)]
mod real_apt_proof;
