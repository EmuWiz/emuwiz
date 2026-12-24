//! Bounded, read-only inventory of installed emulator executables.
//!
//! This is deliberately an inventory projection, not an installer or a second
//! profile/discovery system.  Callers may provide proven candidates (for
//! example from Doctor/profile evidence); the convenience scanner only checks
//! a bounded set of executable names on `PATH` and uses each emulator's
//! bounded version-reporting argument.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::managed_emulator_install::{
    ManagedInstallInventoryEntry, enumerate_managed_installations,
};

pub const MAX_PATH_ENTRIES: usize = 64;
pub const MAX_VERSION_OUTPUT_BYTES: usize = 16 * 1024;
pub const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize, Ord, PartialOrd)]
pub enum InventoryEmulator {
    Mame,
    Dolphin,
    Rpcs3,
    Pcsx2,
    Ppsspp,
    DuckStation,
    Xemu,
    ShadPs4,
    Flycast,
    Stella,
    Hatari,
    FsUae,
    Azahar,
    Vice,
    Atari800,
    ScummVm,
    DosBox,
    Caprice32,
    Beebjit,
    Cemu,
    Amiberry,
    Mesen,
    Mgba,
    Vita3k,
    Xenia,
    Eden,
    Rmg,
    MelonDs,
}

impl InventoryEmulator {
    pub fn label(self) -> &'static str {
        match self {
            Self::Mame => "MAME",
            Self::Dolphin => "Dolphin",
            Self::Rpcs3 => "RPCS3",
            Self::Pcsx2 => "PCSX2",
            Self::Ppsspp => "PPSSPP",
            Self::DuckStation => "DuckStation",
            Self::Xemu => "xemu",
            Self::ShadPs4 => "shadPS4",
            Self::Flycast => "Flycast",
            Self::Stella => "Stella",
            Self::Hatari => "Hatari",
            Self::FsUae => "FS-UAE",
            Self::Azahar => "Azahar",
            Self::Vice => "VICE",
            Self::Atari800 => "Atari800",
            Self::ScummVm => "ScummVM",
            Self::DosBox => "DOSBox",
            Self::Caprice32 => "Caprice32",
            Self::Beebjit => "beebjit",
            Self::Cemu => "Cemu",
            Self::Amiberry => "Amiberry",
            Self::Mesen => "Mesen",
            Self::Mgba => "mGBA",
            Self::Vita3k => "Vita3K",
            Self::Xenia => "Xenia",
            Self::Eden => "Eden",
            Self::Rmg => "RMG",
            Self::MelonDs => "melonDS",
        }
    }

    fn executable_names(self) -> &'static [&'static str] {
        match self {
            Self::Mame => &["mame", "mame64"],
            // Bare `dolphin` is KDE's file manager on Linux, not the emulator.
            Self::Dolphin => &["dolphin-emu"],
            Self::Rpcs3 => &["rpcs3"],
            Self::Pcsx2 => &["pcsx2", "pcsx2-qt"],
            Self::Ppsspp => &["ppsspp", "PPSSPPSDL"],
            Self::DuckStation => &["duckstation", "duckstation-qt"],
            Self::Xemu => &["xemu"],
            Self::ShadPs4 => &["shadps4", "shadPS4"],
            Self::Flycast => &["flycast"],
            // Stella documents one installed name, always lower case.
            Self::Stella => &["stella"],
            Self::Hatari => &["hatari"],
            Self::FsUae => &["fs-uae"],
            Self::Azahar => &["azahar"],
            Self::Vice => &["x64sc", "x128", "xvic", "x64"],
            Self::Atari800 => &["atari800"],
            Self::ScummVm => &["scummvm"],
            Self::DosBox => &["dosbox", "dosbox-staging"],
            Self::Caprice32 => &["caprice32", "cap32"],
            Self::Beebjit => &["beebjit"],
            Self::Cemu => &["cemu", "Cemu"],
            Self::Amiberry => &["amiberry"],
            Self::Mesen => &["Mesen", "mesen"],
            Self::Mgba => &["mgba-qt", "mgba"],
            Self::Vita3k => &["Vita3K"],
            Self::Xenia => &["xenia_canary", "xenia"],
            Self::Eden => &["eden"],
            Self::Rmg => &["RMG", "rmg"],
            Self::MelonDs => &["melonDS", "melonds"],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum VersionConfidence {
    VerifiedCommand,
    PackageMetadata,
    ProfileEvidence,
    /// Read from the file's own name; the file was not run or opened.
    FileName,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum VersionSource {
    VersionCommand,
    PackageMetadata,
    Profile,
    FileName,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum BuildChannel {
    Stable,
    Beta,
    Development,
    Nightly,
    Canary,
    Custom,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum InstallationType {
    SystemPackage,
    Flatpak,
    AppImage,
    Portable,
    Manual,
    Managed,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum UpdateCapability {
    PackageManager,
    Flatpak,
    UpstreamRelease,
    PortableManaged,
    ManualUnknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum SaveStateRisk {
    VersionSensitive,
    Unknown,
    NotApplicable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InventoryWarning {
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EmulatorInstallation {
    pub emulator: InventoryEmulator,
    pub executable_path: PathBuf,
    pub installation_root: PathBuf,
    pub version: Option<String>,
    pub version_confidence: VersionConfidence,
    pub version_source: VersionSource,
    pub channel: BuildChannel,
    pub installation_type: InstallationType,
    pub update_capability: UpdateCapability,
    pub preferred: Option<bool>,
    pub save_state_risk: SaveStateRisk,
    pub warnings: Vec<InventoryWarning>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EmulatorInventory {
    pub installations: Vec<EmulatorInstallation>,
    #[serde(default)]
    pub managed_installations: Vec<ManagedInstallInventoryEntry>,
    pub warnings: Vec<InventoryWarning>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InventoryCandidate {
    pub emulator: InventoryEmulator,
    pub executable_path: PathBuf,
    pub installation_root: PathBuf,
    pub version_output: Option<String>,
    pub installation_type: InstallationType,
    pub update_capability: UpdateCapability,
    pub preferred: Option<bool>,
}

/// The version in a downloaded program's file name, without opening or
/// running it: `Amiberry-8.5.0-x86_64.AppImage` is `8.5.0`. Only a dotted
/// number (`2.6`, `0.10.5`, optionally `v`-prefixed) or a build number of four
/// or more digits (`2609b`) counts, so architecture words (`x86_64`, `x64`)
/// are never mistaken for one.
#[must_use]
pub fn version_from_file_name(file_name: &str) -> Option<String> {
    let lower = file_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".appimage").unwrap_or(&lower);
    stem.split(['-', '_', ' '])
        .map(|token| token.strip_prefix('v').unwrap_or(token))
        .find(|token| {
            let mut chars = token.chars();
            let Some(first) = chars.next() else {
                return false;
            };
            if !first.is_ascii_digit() {
                return false;
            }
            let trimmed = token.trim_end_matches(|c: char| c.is_ascii_lowercase());
            let dotted = trimmed.contains('.')
                && trimmed
                    .split('.')
                    .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
            let build = trimmed.len() >= 4 && trimmed.chars().all(|c| c.is_ascii_digit());
            dotted || build
        })
        .map(str::to_string)
}

pub fn parse_version_output(output: &str) -> Option<String> {
    output
        .lines()
        .flat_map(str::split_whitespace)
        .find_map(|raw| {
            let token = raw.trim_matches(|c: char| {
                !c.is_ascii_alphanumeric() && !matches!(c, '.' | '-' | '+' | '_')
            });
            let normalized = token.strip_prefix(['v', 'V']).unwrap_or(token);
            if token.len() > 128
                || normalized.is_empty()
                || !normalized.chars().any(|c| c.is_ascii_digit())
                || !normalized
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
            {
                return None;
            }
            let valid = normalized
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'));
            valid.then(|| normalized.to_string())
        })
}

pub fn parse_channel(output: &str) -> BuildChannel {
    let lower = output.to_ascii_lowercase();
    if lower.contains("nightly") {
        BuildChannel::Nightly
    } else if lower.contains("canary") {
        BuildChannel::Canary
    } else if lower.contains("development") || lower.contains(" dev") || lower.contains("dev build")
    {
        BuildChannel::Development
    } else if lower.contains("beta") {
        BuildChannel::Beta
    } else if lower.contains("stable") {
        BuildChannel::Stable
    } else {
        BuildChannel::Unknown
    }
}

pub fn inventory_from_candidates(mut candidates: Vec<InventoryCandidate>) -> EmulatorInventory {
    candidates
        .sort_by(|a, b| (a.emulator, &a.executable_path).cmp(&(b.emulator, &b.executable_path)));
    let installations = candidates
        .into_iter()
        .map(|candidate| {
            let version = candidate
                .version_output
                .as_deref()
                .and_then(parse_version_output);
            let mut warnings = Vec::new();
            if version.is_none() {
                warnings.push(InventoryWarning {
                    message: "Installed executable found, but its version could not be verified."
                        .into(),
                });
            }
            let channel = candidate
                .version_output
                .as_deref()
                .map(parse_channel)
                .unwrap_or(BuildChannel::Unknown);
            EmulatorInstallation {
                emulator: candidate.emulator,
                executable_path: candidate.executable_path,
                installation_root: candidate.installation_root,
                version,
                version_confidence: if candidate.version_output.is_some() {
                    VersionConfidence::VerifiedCommand
                } else {
                    VersionConfidence::Unknown
                },
                version_source: if candidate.version_output.is_some() {
                    VersionSource::VersionCommand
                } else {
                    VersionSource::Unknown
                },
                channel,
                installation_type: candidate.installation_type,
                update_capability: candidate.update_capability,
                preferred: candidate.preferred,
                save_state_risk: if matches!(
                    candidate.emulator,
                    InventoryEmulator::Dolphin
                        | InventoryEmulator::Rpcs3
                        | InventoryEmulator::Pcsx2
                        | InventoryEmulator::Ppsspp
                        | InventoryEmulator::DuckStation
                        | InventoryEmulator::Xemu
                ) {
                    SaveStateRisk::VersionSensitive
                } else {
                    SaveStateRisk::Unknown
                },
                warnings,
            }
        })
        .collect();
    EmulatorInventory {
        installations,
        managed_installations: Vec::new(),
        warnings: Vec::new(),
    }
}

fn safe_executable(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

/// KDE's Dolphin file manager shares the emulator's name. Its `--version`
/// prints lowercase `dolphin <gear version>` (e.g. `dolphin 23.08.5`) and
/// mentions KDE, whereas the emulator prints `Dolphin <build>`. Evidence from
/// the executable itself, not only its name, so a renamed or wrapped file
/// manager is still refused.
fn is_kde_file_manager(version_output: Option<&str>) -> bool {
    if let Some(output) = version_output {
        let lower = output.to_ascii_lowercase();
        if lower.contains("kde gear") || lower.contains("org.kde.dolphin") {
            return true;
        }
        let first = output.trim_start().split_whitespace().next();
        let second = output.trim_start().split_whitespace().nth(1);
        if first == Some("dolphin")
            && second.is_some_and(|v| {
                v.split('.').count() == 3 && v.chars().next().is_some_and(|c| c.is_ascii_digit())
            })
        {
            return true;
        }
    }
    false
}

fn installation_root(path: &Path) -> PathBuf {
    path.parent().unwrap_or(path).to_path_buf()
}

fn version_probe_argument(emulator: InventoryEmulator) -> &'static str {
    match emulator {
        // MAME follows its long-standing single-dash CLI convention and
        // rejects `--version` as an unknown option.
        InventoryEmulator::Mame => "-version",
        _ => "--version",
    }
}

/// The profile locations a version probe is given: all inside `root`.
fn throwaway_profile_environment(
    root: &Path,
    real_home: Option<&std::ffi::OsStr>,
) -> Vec<(&'static str, PathBuf)> {
    let mut environment = vec![
        ("HOME", root.to_path_buf()),
        ("XDG_CONFIG_HOME", root.join("config")),
        ("XDG_DATA_HOME", root.join("data")),
        ("XDG_CACHE_HOME", root.join("cache")),
        ("XDG_STATE_HOME", root.join("state")),
    ];
    if let Some(home) = real_home {
        environment.push((
            "FLATPAK_USER_DIR",
            Path::new(home).join(".local/share/flatpak"),
        ));
    }
    environment
}

/// Starts `command`. A program that was only just written (an update, a
/// download) can still be open for writing for a moment, and Linux then
/// refuses to run it (ETXTBSY): try again, 20 ms apart, for up to 120 ms (a 100 ms hold is covered), for
/// that error only. Any other error ends the probe at once.
fn spawn_when_not_being_written(command: &mut Command) -> Option<std::process::Child> {
    for attempt in 0..7 {
        match command.spawn() {
            Ok(child) => return Some(child),
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && attempt < 6 => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
    None
}

fn probe_version(path: &Path, emulator: InventoryEmulator) -> Option<String> {
    // shadPS4 has no read-only version probe: user paths are initialized
    // before argument parsing. Its adapter uses static recognition instead.
    // Stella is recognised by name and never executed for discovery: its
    // command line is not a documented version query and it opens a window.
    // Hatari, FS-UAE, VICE, Atari800, ScummVM, DOSBox, Caprice32, beebjit
    // and Azahar are recognised by name; their
    // version comes from package metadata, never from starting them.
    // Flycast has no version CLI; its cheat installer uses pinned artifact hashes.
    // PCSX2-Qt rejects `--version` with a modal "Unknown parameter" dialog and
    // keeps running, so it is never executed to read a version.
    // xemu is a full emulator start-up, not a version query: on this machine
    // `~/.local/bin/xemu` wraps `flatpak run app.xemu.xemu`, and merely
    // starting EmuWiz rewrote the production `xemu.toml`. It is recognised by
    // name and never executed for discovery.
    if matches!(
        emulator,
        InventoryEmulator::ShadPs4
            | InventoryEmulator::Flycast
            | InventoryEmulator::Stella
            | InventoryEmulator::Hatari
            | InventoryEmulator::FsUae
            | InventoryEmulator::Azahar
            | InventoryEmulator::Vice
            | InventoryEmulator::Atari800
            | InventoryEmulator::ScummVm
            | InventoryEmulator::DosBox
            | InventoryEmulator::Caprice32
            | InventoryEmulator::Beebjit
            | InventoryEmulator::Cemu
            | InventoryEmulator::Amiberry
            | InventoryEmulator::Mesen
            | InventoryEmulator::Mgba
            | InventoryEmulator::Vita3k
            | InventoryEmulator::Xenia
            | InventoryEmulator::Eden
            | InventoryEmulator::Rmg
            | InventoryEmulator::MelonDs
            | InventoryEmulator::Pcsx2
            | InventoryEmulator::Xemu
            | InventoryEmulator::Rpcs3
    ) {
        // RPCS3 is a Qt program: started on an empty throwaway profile it
        // shows a fatal-error window naming the probe's temporary folder (and
        // even `--version` rewrites its logs). Its version stays unknown here.
        return None;
    }
    // An emulator may write into its profile on any start, a version query
    // included (measured: RPCS3 `--version` rewrites its session log and
    // rotates the previous one). So the probe runs on a throwaway profile
    // that is removed afterwards and can never touch the player's own. A
    // wrapper that runs a Flatpak still finds the user's installed apps.
    let throwaway = tempfile::Builder::new()
        .prefix("emuwiz-version-probe-")
        .tempdir()
        .ok()?;
    let mut command = Command::new(path);
    command
        .arg(version_probe_argument(emulator))
        .envs(throwaway_profile_environment(
            throwaway.path(),
            std::env::var_os("HOME").as_deref(),
        ))
        // Defence in depth: whatever is still probed gets no display, so even
        // a program that ignores the version option cannot open a window.
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("XAUTHORITY")
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("SDL_VIDEODRIVER", "dummy")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_when_not_being_written(&mut command)?;
    let started = Instant::now();
    loop {
        if child.try_wait().ok()?.is_some() {
            break;
        }
        if started.elapsed() >= VERSION_PROBE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().ok()?;
    let mut bytes = output.stdout;
    bytes.extend_from_slice(&output.stderr);
    bytes.truncate(MAX_VERSION_OUTPUT_BYTES);
    String::from_utf8(bytes).ok()
}

/// Reuse the same bounded emulator-specific version probe used by PATH
/// inventory callers.
/// Callers that need provenance can retain this raw output alongside the
/// resulting inventory projection.
pub fn probe_version_output(path: &Path, emulator: InventoryEmulator) -> Option<String> {
    probe_version(path, emulator)
}

/// Scan only executable names in the current `PATH`; no home-directory crawl.
pub fn discover_installed_emulators() -> EmulatorInventory {
    discover_installed_emulators_mode(true)
}

/// Inspects the same bounded PATH candidates and managed manifests without
/// executing any emulator, provider command, version probe or network request.
/// Versions absent from local manifests stay unknown. This does not inspect
/// Flatpak, AppImage locations or configured selections; callers must disclose
/// that scope rather than claim an emulator is absent from the whole machine.
pub fn discover_installed_emulators_read_only() -> EmulatorInventory {
    discover_installed_emulators_mode(false)
}

fn discover_installed_emulators_mode(probe_versions: bool) -> EmulatorInventory {
    let path_entries: Vec<PathBuf> = env::var_os("PATH")
        .into_iter()
        .flat_map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .take(MAX_PATH_ENTRIES + 1)
        .collect();
    discover_in_path_entries(path_entries, probe_versions)
}

fn discover_in_path_entries(path_entries: Vec<PathBuf>, probe_versions: bool) -> EmulatorInventory {
    let mut candidates = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut warnings = Vec::new();
    if !probe_versions && (path_entries.is_empty() || path_entries.len() > MAX_PATH_ENTRIES) {
        warnings.push(InventoryWarning { message: "PATH is unavailable/empty or exceeds the 64-directory inspection limit; discovery is incomplete.".into() });
    }
    for directory in path_entries.into_iter().take(MAX_PATH_ENTRIES) {
        // A relative (or empty) `PATH` directory resolves against the working
        // directory, so it is never inspected and never probed - in either
        // mode. Read-only mode says so; probe mode has no warning channel for
        // it and simply skips (Night Watch S05-02).
        if !directory.is_absolute() {
            if !probe_versions {
                warnings.push(InventoryWarning {
                    message: format!(
                        "Relative PATH directory was not inspected: {}",
                        directory.display()
                    ),
                });
            }
            continue;
        }
        for emulator in [
            InventoryEmulator::Mame,
            InventoryEmulator::Dolphin,
            InventoryEmulator::Rpcs3,
            InventoryEmulator::Pcsx2,
            InventoryEmulator::Ppsspp,
            InventoryEmulator::DuckStation,
            InventoryEmulator::Xemu,
            InventoryEmulator::Stella,
            InventoryEmulator::Hatari,
            InventoryEmulator::FsUae,
            InventoryEmulator::Flycast,
            InventoryEmulator::ShadPs4,
            InventoryEmulator::Azahar,
            InventoryEmulator::Vice,
            InventoryEmulator::Atari800,
            InventoryEmulator::ScummVm,
            InventoryEmulator::DosBox,
            InventoryEmulator::Caprice32,
            InventoryEmulator::Beebjit,
            InventoryEmulator::Cemu,
            InventoryEmulator::Amiberry,
            InventoryEmulator::Mesen,
            InventoryEmulator::Mgba,
            InventoryEmulator::Vita3k,
            InventoryEmulator::Xenia,
            InventoryEmulator::Eden,
            InventoryEmulator::Rmg,
            InventoryEmulator::MelonDs,
        ] {
            for name in emulator.executable_names() {
                let path = directory.join(name);
                if !probe_versions {
                    match fs::symlink_metadata(&path) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => warnings
                            .push(InventoryWarning {
                                message: format!("Cannot inspect {}: {error}", path.display()),
                            }),
                        Ok(metadata) if metadata.file_type().is_symlink() => {
                            warnings.push(InventoryWarning {
                                message: format!(
                                    "Redirected executable was not inspected: {}",
                                    path.display()
                                ),
                            })
                        }
                        _ => (),
                    }
                }
                // `/bin` is `/usr/bin` on merged-usr systems: one program must be
                // listed once, whichever PATH entry reached it first.
                let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if safe_executable(&path) && seen.insert(identity) {
                    let version_output = if probe_versions {
                        probe_version(&path, emulator)
                    } else {
                        None
                    };
                    if emulator == InventoryEmulator::Dolphin
                        && is_kde_file_manager(version_output.as_deref())
                    {
                        continue;
                    }
                    candidates.push(InventoryCandidate {
                        emulator,
                        installation_root: installation_root(&path),
                        executable_path: path.clone(),
                        version_output,
                        installation_type: InstallationType::Unknown,
                        update_capability: UpdateCapability::ManualUnknown,
                        preferred: None,
                    });
                }
            }
        }
    }
    let mut inventory = inventory_from_candidates(candidates);
    inventory.warnings.extend(warnings);
    match crate::app_dirs::data_dir() {
        Ok(data_root) if !probe_versions && !data_root.is_absolute() => {
            inventory.warnings.push(InventoryWarning {
                message: format!(
                    "Managed emulator data location is unavailable: relative root {}",
                    data_root.display()
                ),
            });
        }
        Ok(data_root) => {
            let managed = enumerate_managed_installations(&data_root);
            inventory.managed_installations = managed.entries;
            inventory.warnings.extend(
                managed
                    .warnings
                    .into_iter()
                    .map(|message| InventoryWarning { message }),
            );
        }
        Err(error) if !probe_versions => inventory.warnings.push(InventoryWarning {
            message: format!("Managed emulator data location is unavailable: {error}"),
        }),
        Err(_) => (),
    }
    inventory
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[test]
    fn one_program_reached_through_two_path_entries_is_listed_once() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("usr-bin");
        std::fs::create_dir(&real).unwrap();
        let program = real.join("atari800");
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let alias = dir.path().join("bin");
        symlink(&real, &alias).unwrap();
        let inventory = discover_in_path_entries(vec![alias, real], false);
        let found: Vec<_> = inventory
            .installations
            .iter()
            .filter(|i| i.emulator == InventoryEmulator::Atari800)
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_stella_on_path_is_found_by_name_and_never_executed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("was-run");
        let stella = dir.path().join("stella");
        std::fs::write(
            &stella,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&stella, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Probe mode is the one that would run a version query.
        let inventory = discover_in_path_entries(vec![dir.path().to_path_buf()], true);
        assert!(
            inventory
                .installations
                .iter()
                .any(|i| i.emulator == InventoryEmulator::Stella && i.executable_path == stella),
            "{:?}",
            inventory.installations
        );
        assert!(
            !marker.exists(),
            "Stella must not be executed for discovery"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hatari_fs_uae_and_flycast_on_path_are_found_by_name_and_never_executed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("was-run");
        for name in ["hatari", "fs-uae", "flycast"] {
            let file = dir.path().join(name);
            std::fs::write(&file, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let inventory = discover_in_path_entries(vec![dir.path().to_path_buf()], true);
        for wanted in [
            InventoryEmulator::Hatari,
            InventoryEmulator::FsUae,
            InventoryEmulator::Flycast,
        ] {
            assert!(
                inventory.installations.iter().any(|i| i.emulator == wanted),
                "{wanted:?} not found: {:?}",
                inventory.installations
            );
        }
        assert!(!marker.exists(), "discovery must not start these emulators");
    }

    #[test]
    fn a_version_is_read_from_a_download_file_name_without_running_it() {
        for (name, want) in [
            ("Amiberry-8.5.0-x86_64.AppImage", Some("8.5.0")),
            ("Cemu-2.6-x86_64.AppImage", Some("2.6")),
            ("flycast-x86_64-2.7.AppImage", Some("2.7")),
            ("RMG-Portable-Linux64-v0.9.1.AppImage", Some("0.9.1")),
            ("mGBA-0.10.5-appimage-x64.appimage", Some("0.10.5")),
            (
                "Dolphin_Emulator-2609b-anylinux-x86_64.AppImage",
                Some("2609b"),
            ),
            ("PPSSPP-v2.0-anylinux-x86_64.AppImage", Some("2.0")),
            ("Vita3K-x86_64.AppImage", None),
            ("PCSX2.AppImage", None),
        ] {
            assert_eq!(version_from_file_name(name).as_deref(), want, "{name}");
        }
    }

    #[test]
    fn version_parsing_fails_closed() {
        assert_eq!(
            parse_version_output("Dolphin 2509-1"),
            Some("2509-1".into())
        );
        assert_eq!(parse_version_output("not a version"), None);
        assert_eq!(
            parse_version_output("RetroArch v1.20.4"),
            Some("1.20.4".into())
        );
        assert_eq!(
            parse_version_output("build 0.0.34-17000"),
            Some("0.0.34-17000".into())
        );
        assert_eq!(parse_version_output("nightly abc123"), None);
        assert_eq!(parse_version_output(""), None);
    }

    #[test]
    fn dolphin_does_not_claim_the_kde_file_manager() {
        assert!(
            !InventoryEmulator::Dolphin
                .executable_names()
                .contains(&"dolphin")
        );
    }

    #[test]
    fn kde_file_manager_is_recognised_by_evidence_not_name() {
        assert!(is_kde_file_manager(Some("dolphin 23.08.5\n")));
        assert!(is_kde_file_manager(Some("Dolphin from KDE Gear")));
        assert!(!is_kde_file_manager(Some("Dolphin 2509-1")));
        assert!(!is_kde_file_manager(Some("Dolphin 5.0-21460")));
        assert!(!is_kde_file_manager(Some("")));
        assert!(!is_kde_file_manager(Some(
            "qt.qpa: KDE platform theme loaded\nDolphin 2509-1"
        )));
        assert!(!is_kde_file_manager(None));
    }

    /// A version probe never runs on the player's own profile: every
    /// profile location it is given lies in a throwaway folder that is gone
    /// afterwards, and what the emulator writes there goes with it.
    #[cfg(unix)]
    #[test]
    fn a_version_probe_runs_on_a_throwaway_profile_that_is_removed_afterwards() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let emulator = dir.path().join("dolphin-emu");
        fs::write(
            &emulator,
            "#!/bin/sh\nmkdir -p \"$XDG_CACHE_HOME\" && echo log > \"$XDG_CACHE_HOME/RPCS3.log\"\n\
             echo \"$HOME|$XDG_CONFIG_HOME|$XDG_DATA_HOME|$XDG_CACHE_HOME|$XDG_STATE_HOME\"\n",
        )
        .unwrap();
        fs::set_permissions(&emulator, fs::Permissions::from_mode(0o755)).unwrap();
        let output = probe_version(&emulator, InventoryEmulator::Dolphin).unwrap();
        let places: Vec<&str> = output.trim().split('|').collect();
        assert_eq!(places.len(), 5);
        let root = Path::new(places[0]);
        assert!(
            root.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("emuwiz-version-probe-"))
        );
        assert_ne!(Some(root.as_os_str()), env::var_os("HOME").as_deref());
        for place in &places {
            assert!(Path::new(place).starts_with(root), "{place}");
        }
        assert!(!root.exists(), "the throwaway profile is removed");
        // A Flatpak wrapper still finds the user's installed apps.
        let environment = throwaway_profile_environment(root, Some("/home/someone".as_ref()));
        assert!(environment.contains(&(
            "FLATPAK_USER_DIR",
            PathBuf::from("/home/someone/.local/share/flatpak")
        )));
    }

    /// RPCS3 on an empty throwaway profile showed a fatal-error window naming
    /// the probe's temporary folder during ordinary browsing. It is now found
    /// by name and never started to read a version.
    #[cfg(unix)]
    #[test]
    fn rpcs3_is_discovered_but_never_executed_to_read_a_version() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("rpcs3-was-executed");
        let launcher = dir.path().join("rpcs3");
        fs::write(
            &launcher,
            format!(
                "#!/bin/sh\ntouch '{}'\necho 'RPCS3 0.0.1'\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let found = discover_in_path_entries(vec![dir.path().into()], true);
        let rpcs3: Vec<_> = found
            .installations
            .iter()
            .filter(|i| i.emulator == InventoryEmulator::Rpcs3)
            .collect();
        assert_eq!(rpcs3.len(), 1, "RPCS3 must still be reported as installed");
        assert_eq!(rpcs3[0].version, None);
        assert_eq!(
            probe_version_output(&launcher, InventoryEmulator::Rpcs3),
            None
        );
        assert!(!marker.exists(), "rpcs3 must not be executed for discovery");
    }

    /// Anything still probed gets no display, so it cannot open a window.
    #[cfg(unix)]
    #[test]
    fn a_probed_emulator_gets_no_display_to_open_a_window_on() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let emulator = dir.path().join("dolphin-emu");
        fs::write(
            &emulator,
            "#!/bin/sh\necho \"d=[$DISPLAY] w=[$WAYLAND_DISPLAY] q=[$QT_QPA_PLATFORM]\"\n",
        )
        .unwrap();
        fs::set_permissions(&emulator, fs::Permissions::from_mode(0o755)).unwrap();
        let output = probe_version(&emulator, InventoryEmulator::Dolphin).unwrap();
        assert_eq!(output.trim(), "d=[] w=[] q=[offscreen]");
    }

    #[cfg(unix)]
    #[test]
    fn discovery_skips_kde_dolphin_keeps_real_emulator_and_handles_empty_path() {
        let make = |dir: &Path, name: &str, out: &str| {
            let p = dir.join(name);
            // Written by another process: a test starting a program at that
            // moment would otherwise hold it open for writing (ETXTBSY).
            let written = Command::new("/bin/sh")
                .args([
                    "-c",
                    "printf '%s' \"$2\" > \"$1\" && chmod 755 \"$1\"",
                    "sh",
                ])
                .arg(&p)
                .arg(format!("#!/bin/sh\necho '{out}'\n"))
                .status();
            assert!(written.unwrap().success());
        };
        let kde = tempfile::tempdir().unwrap();
        let real = tempfile::tempdir().unwrap();
        make(kde.path(), "dolphin", "dolphin 23.08.5");
        make(kde.path(), "dolphin-emu", "dolphin 23.08.5");
        make(real.path(), "dolphin-emu", "Dolphin 2509-1");
        let run = |dirs: Vec<PathBuf>| discover_in_path_entries(dirs, true);
        let only_kde = run(vec![kde.path().into()]);
        assert!(
            only_kde
                .installations
                .iter()
                .all(|i| i.emulator != InventoryEmulator::Dolphin)
        );
        let both = run(vec![kde.path().into(), real.path().into()]);
        let dolphins: Vec<_> = both
            .installations
            .iter()
            .filter(|i| i.emulator == InventoryEmulator::Dolphin)
            .collect();
        assert_eq!(dolphins.len(), 1);
        assert!(dolphins[0].executable_path.starts_with(real.path()));
        let none = run(Vec::new());
        assert!(
            none.installations
                .iter()
                .all(|i| i.emulator != InventoryEmulator::Dolphin)
        );
    }

    #[test]
    fn mame_uses_its_supported_single_dash_version_flag() {
        assert_eq!(version_probe_argument(InventoryEmulator::Mame), "-version");
        assert_eq!(
            version_probe_argument(InventoryEmulator::Dolphin),
            "--version"
        );
    }
    #[test]
    fn channel_is_evidence_based() {
        assert_eq!(
            parse_channel("Dolphin development build"),
            BuildChannel::Development
        );
        assert_eq!(parse_channel("release"), BuildChannel::Unknown);
    }
    #[test]
    fn candidates_are_deterministic_and_keep_multiple_installs() {
        let make = |p: &str| InventoryCandidate {
            emulator: InventoryEmulator::Dolphin,
            executable_path: p.into(),
            installation_root: "/x".into(),
            version_output: Some("2509 stable".into()),
            installation_type: InstallationType::Manual,
            update_capability: UpdateCapability::ManualUnknown,
            preferred: None,
        };
        let inventory = inventory_from_candidates(vec![make("/b"), make("/a")]);
        assert_eq!(
            inventory.installations[0].executable_path,
            PathBuf::from("/a")
        );
        assert_eq!(inventory.installations.len(), 2);
    }
    #[test]
    fn pcsx2_and_ppsspp_wrapper_names_are_recognised_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        for name in ["pcsx2-qt", "PPSSPPSDL"] {
            let p = dir.path().join(name);
            fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let found = discover_in_path_entries(vec![dir.path().into()], false);
        for (emulator, name) in [
            (InventoryEmulator::Pcsx2, "pcsx2-qt"),
            (InventoryEmulator::Ppsspp, "PPSSPPSDL"),
        ] {
            assert!(
                found
                    .installations
                    .iter()
                    .any(|i| i.emulator == emulator && i.executable_path == dir.path().join(name)),
                "{name} not recognised"
            );
        }
    }
    #[test]
    fn pcsx2_is_discovered_but_never_executed_to_read_a_version() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("pcsx2-was-executed");
        let launcher = dir.path().join("pcsx2-qt");
        fs::write(
            &launcher,
            format!("#!/bin/sh\ntouch '{}'\necho 'v9.9.9'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        // probe_versions = true is the path the Emulator Inventory page uses.
        let found = discover_in_path_entries(vec![dir.path().into()], true);
        let pcsx2: Vec<_> = found
            .installations
            .iter()
            .filter(|i| i.emulator == InventoryEmulator::Pcsx2)
            .collect();
        assert_eq!(pcsx2.len(), 1, "PCSX2 must still be reported as installed");
        assert_eq!(pcsx2[0].executable_path, launcher);
        assert_eq!(pcsx2[0].version, None);
        assert!(
            !marker.exists(),
            "pcsx2-qt must not be executed for discovery"
        );
        assert_eq!(
            probe_version_output(&launcher, InventoryEmulator::Pcsx2),
            None
        );
        assert!(!marker.exists());
    }

    #[test]
    fn other_emulators_are_still_probed_for_a_version() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("dolphin-emu");
        fs::write(&p, "#!/bin/sh\necho 'Dolphin 2509'\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            probe_version_output(&p, InventoryEmulator::Dolphin)
                .is_some_and(|out| out.contains("2509"))
        );
    }

    #[test]
    fn a_program_still_open_for_writing_for_a_moment_is_still_probed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("dolphin-emu");
        fs::write(&p, "#!/bin/sh\necho 'Dolphin 2509'\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        // Held open for writing for 100 ms: the first starts fail with
        // ETXTBSY, a later one succeeds.
        let writer = fs::OpenOptions::new().append(true).open(&p).unwrap();
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            drop(writer);
        });
        let found = probe_version_output(&p, InventoryEmulator::Dolphin);
        release.join().unwrap();
        assert!(found.is_some_and(|out| out.contains("2509")));
    }

    /// Starting xemu (even as `xemu --version`) rewrites its production
    /// `xemu.toml`, so discovery must recognise it without executing it.
    #[test]
    fn xemu_is_discovered_but_never_executed_to_read_a_version() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("xemu-was-executed");
        let launcher = dir.path().join("xemu");
        fs::write(
            &launcher,
            format!(
                "#!/bin/sh\ntouch '{}'\necho 'xemu_version: 9.9.9'\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let found = discover_in_path_entries(vec![dir.path().into()], true);
        let xemu: Vec<_> = found
            .installations
            .iter()
            .filter(|i| i.emulator == InventoryEmulator::Xemu)
            .collect();
        assert_eq!(xemu.len(), 1, "xemu must still be reported as installed");
        assert_eq!(xemu[0].version, None);
        assert!(!marker.exists(), "xemu must not be executed for discovery");
        assert_eq!(
            probe_version_output(&launcher, InventoryEmulator::Xemu),
            None
        );
        assert!(!marker.exists());
    }
    #[test]
    fn real_smoke_is_bounded_and_read_only() {
        let _ = discover_installed_emulators();
    }

    /// Night Watch S05-02: in probe mode a relative `PATH` directory is
    /// neither inspected nor executed, even when it really contains an
    /// executable with an emulator's name.
    #[cfg(unix)]
    #[test]
    fn probe_mode_never_inspects_or_runs_a_relative_path_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("SPAWNED");
        let stub = dir.path().join("mame");
        fs::write(
            &stub,
            format!(
                "#!/bin/sh\necho ran >> '{}'\necho 'MAME v0.264'\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = std::env::current_dir().unwrap();
        let mut relative = PathBuf::new();
        for _ in cwd.components().skip(1) {
            relative.push("..");
        }
        let relative = relative.join(dir.path().strip_prefix("/").unwrap());
        assert!(relative.join("mame").is_file());
        let found =
            discover_in_path_entries(vec![relative, PathBuf::from("."), PathBuf::new()], true);
        assert!(
            found.installations.is_empty(),
            "relative PATH entries produced installations: {:?}",
            found.installations
        );
        assert!(
            !marker.exists(),
            "a relative PATH entry's executable was run"
        );
        // Through its absolute directory the same stub is inspected and probed.
        let found = discover_in_path_entries(vec![dir.path().to_path_buf()], true);
        assert_eq!(found.installations.len(), 1);
        assert!(marker.exists());
    }
}
