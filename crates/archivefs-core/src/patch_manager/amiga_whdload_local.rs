//! Bounded, read-only inspection of local Amiberry and FS-UAE installations.
//!
//! This adapter consumes already-verified Amiga/WHDLoad context.  Emulator
//! configuration, filenames, and directory names are display context only;
//! they cannot create or replace preservation identity.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use crate::amiga_disk::{
    AmigaDisk, FileSystem, HdfSlaveDiscovery, PartitionTraversalLimits, discover_whdload_slaves,
    inspect_hdf,
};
use crate::identity_source::whdload::SlaveArtifact;

use super::destination_safety::{
    DestinationRootState, DestinationSafetyFailureReason, validate_destination_root,
};

pub const AMIGA_MAX_PROFILES: usize = 24;
pub const AMIGA_MAX_CONFIG_BYTES: u64 = 256 * 1024;
pub const AMIGA_MAX_PROFILE_FILES: usize = 128;
pub const AMIGA_MAX_SAVE_STATE_CANDIDATES: usize = 128;
const MAX_CONFIG_LINES: usize = 8_192;
const MAX_CONFIG_LINE_BYTES: usize = 8 * 1024;
const MAX_UNKNOWN_SETTINGS: usize = 256;
const AMIBERRY_FLATPAK_ID: &str = "com.blitterstudio.amiberry";
/// Where Amiberry 8.5 saves a profile from its own Configurations panel,
/// under the home folder: measured for the native and the Flatpak build
/// (2026-12-05), both write `~/Amiberry/Configurations/<name>.uae`, not the
/// settings folder's `configs`.
const AMIBERRY_SAVED_PROFILES: &str = "Amiberry/Configurations";
const FS_UAE_FLATPAK_ID: &str = "net.fsuae.FS-UAE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmigaEmulatorKind {
    Amiberry,
    FsUae,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmigaInstallationType {
    Native,
    FlatpakUser,
    Portable,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmigaProfileScope {
    User,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmigaWarningKind {
    UnsafePath,
    UnreadablePath,
    SymlinkSkipped,
    SpecialFileSkipped,
    FileTooLarge,
    InvalidUtf8,
    MalformedConfig,
    LineCountLimitReached,
    LineTooLong,
    EntryLimitReached,
    UnsupportedFilesystem,
    HdfRejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaWarning {
    pub kind: AmigaWarningKind,
    pub path: PathBuf,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaExecutable {
    pub path: PathBuf,
    /// Which emulator this program is: from the saved choice or the place it
    /// was found under, never guessed from its file name.
    pub kind: AmigaEmulatorKind,
    pub installation_type: AmigaInstallationType,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaProfile {
    pub profile_id: String,
    pub emulator: AmigaEmulatorKind,
    pub installation_type: AmigaInstallationType,
    pub scope: AmigaProfileScope,
    pub configuration_root: PathBuf,
    pub global_config_path: Option<PathBuf>,
    pub profile_paths: Vec<PathBuf>,
    pub executable_candidates: Vec<AmigaExecutable>,
    pub eligible: bool,
    pub warnings: Vec<AmigaWarning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaProfileDiscovery {
    pub profiles: Vec<AmigaProfile>,
    pub warnings: Vec<AmigaWarning>,
}

impl AmigaProfileDiscovery {
    /// The setups of one emulator a game can be started with. A folder without
    /// settings beside one that has them is the emulator's data folder
    /// (`~/.local/share/amiberry` beside `~/.config/amiberry`), not a second
    /// setup.
    pub fn setups(&self, emulator: AmigaEmulatorKind) -> Vec<&AmigaProfile> {
        let all = || {
            self.profiles
                .iter()
                .filter(|profile| profile.emulator == emulator)
        };
        let with_settings: Vec<_> = all()
            .filter(|profile| profile.global_config_path.is_some())
            .collect();
        if with_settings.is_empty() {
            all().collect()
        } else {
            with_settings
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaProfileDiscoveryRoots {
    pub home: PathBuf,
    pub xdg_config_home: PathBuf,
    pub xdg_data_home: PathBuf,
    pub explicit_configuration_roots: Vec<(AmigaEmulatorKind, PathBuf)>,
    pub portable_configuration_roots: Vec<(AmigaEmulatorKind, PathBuf)>,
    pub explicit_executables: Vec<(AmigaEmulatorKind, PathBuf)>,
    pub known_version_outputs: BTreeMap<PathBuf, String>,
}

impl AmigaProfileDiscoveryRoots {
    pub fn from_environment() -> Option<Self> {
        let home = env::var_os("HOME").map(PathBuf::from)?;
        let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_data_home = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        Some(Self {
            home,
            xdg_config_home,
            xdg_data_home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: crate::emulator_install_choice::chosen_programs("Amiberry")
                .into_iter()
                .map(|path| (AmigaEmulatorKind::Amiberry, path))
                .chain(
                    crate::emulator_install_choice::chosen_programs("FS-UAE")
                        .into_iter()
                        .map(|path| (AmigaEmulatorKind::FsUae, path)),
                )
                .collect(),
            known_version_outputs: BTreeMap::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AmigaMachineProfile {
    pub machine_model: Option<String>,
    pub chipset: Option<String>,
    pub cpu: Option<String>,
    pub fpu: Option<String>,
    pub chip_ram: Option<String>,
    pub fast_ram: Option<String>,
    pub z3_ram: Option<String>,
    pub video_standard: Option<String>,
    pub kickstart_path: Option<PathBuf>,
    pub floppy_mounts: Vec<PathBuf>,
    pub hdf_mounts: Vec<PathBuf>,
    pub controller_present: bool,
    pub audio: Option<String>,
    pub graphics: Option<String>,
    pub whdload_boot: Option<bool>,
    pub unknown: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaConfig {
    pub path: PathBuf,
    pub exists: bool,
    pub readable: bool,
    pub machine: AmigaMachineProfile,
    pub warnings: Vec<AmigaWarning>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmigaKickstartState {
    NotConfigured,
    Missing,
    Unreadable,
    PresentUnverified,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaKickstart {
    pub path: Option<PathBuf>,
    pub state: AmigaKickstartState,
    pub hash_verified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaSlaveCandidate {
    pub provenance_path: Option<String>,
    pub artifact: SlaveArtifact,
    pub from_hdf: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaHdfPartitionInspection {
    pub filesystem: FileSystem,
    pub discovered: Option<HdfSlaveDiscovery>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaHdfInspection {
    pub path: PathBuf,
    pub disk: Option<AmigaDisk>,
    pub partitions: Vec<AmigaHdfPartitionInspection>,
    pub warnings: Vec<AmigaWarning>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AmigaGameRequest {
    /// Only core may supply this already-verified identity.  No emulator path
    /// or slave filename can populate it.
    pub verified_amiga_identity: Option<String>,
    /// Optional emulator-observed context, retained without authority.
    pub emulator_metadata: Option<String>,
    pub bare_slaves: Vec<SlaveArtifact>,
    pub hdf_inspections: Vec<AmigaHdfInspection>,
    /// An externally selected profile can be inspected, but its filename is
    /// never used to map it to identity.
    pub selected_profile_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmigaGameMapping {
    VerifiedIdentity,
    EmulatorMetadataOnly,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaHealth {
    pub detected: bool,
    pub config_readable: bool,
    pub kickstart: AmigaKickstart,
    pub whdload_support_present: bool,
    pub controller_configured: bool,
    pub game_mapping: AmigaGameMapping,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaGameInspection {
    pub game_mapping: AmigaGameMapping,
    pub verified_identity: Option<String>,
    pub emulator_metadata: Option<String>,
    pub config: AmigaConfig,
    pub per_game_config: Option<AmigaConfig>,
    /// Kept all together; this adapter has no best-slave heuristic.
    pub slave_candidates: Vec<AmigaSlaveCandidate>,
    pub hdf_inspections: Vec<AmigaHdfInspection>,
    pub save_state_candidates: Vec<PathBuf>,
    pub save_state_complete: bool,
    pub health: AmigaHealth,
}

#[derive(Clone)]
struct Candidate {
    emulator: AmigaEmulatorKind,
    installation_type: AmigaInstallationType,
    scope: AmigaProfileScope,
    root: PathBuf,
}

/// Finds only documented XDG/Flatpak locations and exact caller-provided
/// roots. It never recursively searches the home directory or launches a binary.
pub fn discover_amiga_profiles(roots: &AmigaProfileDiscoveryRoots) -> AmigaProfileDiscovery {
    let mut candidates = vec![
        Candidate {
            emulator: AmigaEmulatorKind::Amiberry,
            installation_type: AmigaInstallationType::Native,
            scope: AmigaProfileScope::User,
            root: roots.xdg_config_home.join("amiberry"),
        },
        Candidate {
            emulator: AmigaEmulatorKind::Amiberry,
            installation_type: AmigaInstallationType::Native,
            scope: AmigaProfileScope::User,
            root: roots.xdg_data_home.join("amiberry"),
        },
        Candidate {
            emulator: AmigaEmulatorKind::FsUae,
            installation_type: AmigaInstallationType::Native,
            scope: AmigaProfileScope::User,
            root: roots.xdg_config_home.join("fs-uae"),
        },
        Candidate {
            emulator: AmigaEmulatorKind::FsUae,
            installation_type: AmigaInstallationType::Native,
            scope: AmigaProfileScope::User,
            root: roots.xdg_data_home.join("fs-uae"),
        },
        Candidate {
            emulator: AmigaEmulatorKind::Amiberry,
            installation_type: AmigaInstallationType::FlatpakUser,
            scope: AmigaProfileScope::User,
            root: roots
                .home
                .join(".var/app")
                .join(AMIBERRY_FLATPAK_ID)
                .join("config/amiberry"),
        },
        Candidate {
            emulator: AmigaEmulatorKind::FsUae,
            installation_type: AmigaInstallationType::FlatpakUser,
            scope: AmigaProfileScope::User,
            root: roots
                .home
                .join(".var/app")
                .join(FS_UAE_FLATPAK_ID)
                .join("config/fs-uae"),
        },
    ];
    candidates.extend(roots.portable_configuration_roots.iter().cloned().map(
        |(emulator, root)| Candidate {
            emulator,
            installation_type: AmigaInstallationType::Portable,
            scope: AmigaProfileScope::Explicit,
            root,
        },
    ));
    candidates.extend(roots.explicit_configuration_roots.iter().cloned().map(
        |(emulator, root)| Candidate {
            emulator,
            installation_type: AmigaInstallationType::Explicit,
            scope: AmigaProfileScope::Explicit,
            root,
        },
    ));
    candidates
        .sort_by(|a, b| (kind_key(a.emulator), &a.root).cmp(&(kind_key(b.emulator), &b.root)));
    candidates.dedup_by(|a, b| a.emulator == b.emulator && a.root == b.root);
    let executables = discover_executables(roots);
    // The settings folder of each ordinary Amiberry installation; the profiles
    // saved from Amiberry's own window belong to these, once each.
    let amiberry_settings = [
        roots.xdg_config_home.join("amiberry"),
        roots
            .home
            .join(".var/app")
            .join(AMIBERRY_FLATPAK_ID)
            .join("config/amiberry"),
    ];
    let mut profiles = Vec::new();
    let mut warnings = Vec::new();
    for candidate in candidates {
        if profiles.len() >= AMIGA_MAX_PROFILES {
            warnings.push(warning(
                AmigaWarningKind::EntryLimitReached,
                &candidate.root,
                "profile limit reached",
            ));
            break;
        }
        if !candidate.root.exists() && candidate.scope == AmigaProfileScope::User {
            continue;
        }
        let mut profile = validate_profile(candidate, &executables);
        if profile.emulator == AmigaEmulatorKind::Amiberry
            && amiberry_settings.contains(&profile.configuration_root)
        {
            add_saved_amiberry_profiles(&roots.home.join(AMIBERRY_SAVED_PROFILES), &mut profile);
        }
        profiles.push(profile);
    }
    AmigaProfileDiscovery { profiles, warnings }
}

/// Adds the `.uae` profiles a person saved from Amiberry's own window. Only
/// this one folder is read, never below it; other files there (Amiberry keeps
/// `configuration.backup` and its RetroArch file in it) are not profiles.
fn add_saved_amiberry_profiles(directory: &Path, profile: &mut AmigaProfile) {
    if !real_dir(directory) {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut saved: Vec<PathBuf> = entries
        .flatten()
        .take(AMIGA_MAX_PROFILE_FILES * 8)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("uae"))
                && regular(path)
        })
        .collect();
    saved.sort();
    for path in saved {
        if profile.profile_paths.len() >= AMIGA_MAX_PROFILE_FILES {
            profile.warnings.push(warning(
                AmigaWarningKind::EntryLimitReached,
                directory,
                "per-game profile limit reached",
            ));
            break;
        }
        if !profile.profile_paths.contains(&path) {
            profile.profile_paths.push(path);
        }
    }
}

/// Parses caller-supplied version text; discovery itself never executes an emulator.
pub fn parse_amiga_version(output: &str) -> Option<String> {
    let value = output.trim();
    let token = value.split_whitespace().find(|token| {
        token
            .trim_start_matches('v')
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    })?;
    let version: String = token
        .trim_start_matches('v')
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (version.contains('.') && version.len() <= 32).then_some(version)
}

/// Uses the existing bounded HDF/RDB and OFS/FFS APIs. PFS/SFS/MuFS stay
/// detection-only; no alternate traversal implementation exists here.
pub fn inspect_amiga_hdf(
    path: &Path,
    limits: &PartitionTraversalLimits,
    cancel: Option<&AtomicBool>,
) -> AmigaHdfInspection {
    let mut warnings = Vec::new();
    if !safe_regular(path, &mut warnings) {
        return AmigaHdfInspection {
            path: path.into(),
            disk: None,
            partitions: Vec::new(),
            warnings,
        };
    }
    let Ok(disk) = inspect_hdf(path) else {
        warnings.push(warning(
            AmigaWarningKind::HdfRejected,
            path,
            "HDF/RDB inspection rejected image",
        ));
        return AmigaHdfInspection {
            path: path.into(),
            disk: None,
            partitions: Vec::new(),
            warnings,
        };
    };
    let mut partitions = Vec::new();
    for partition in &disk.rdb.partitions {
        match &partition.filesystem {
            FileSystem::Dos(_) => match discover_whdload_slaves(&disk, partition, limits, cancel) {
                Ok(discovered) => partitions.push(AmigaHdfPartitionInspection {
                    filesystem: partition.filesystem.clone(),
                    discovered: Some(discovered),
                    warning: None,
                }),
                Err(error) => partitions.push(AmigaHdfPartitionInspection {
                    filesystem: partition.filesystem.clone(),
                    discovered: None,
                    warning: Some(error.to_string()),
                }),
            },
            other => partitions.push(AmigaHdfPartitionInspection {
                filesystem: other.clone(),
                discovered: None,
                warning: Some("filesystem is detection-only; traversal was not attempted".into()),
            }),
        }
    }
    AmigaHdfInspection {
        path: path.into(),
        disk: Some(disk),
        partitions,
        warnings,
    }
}

/// Inspects a selected profile and supplied preservation context. It never
/// generates evidence, chooses a slave, or associates a profile by its name.
pub fn inspect_amiga_whdload_game(
    profile: &AmigaProfile,
    request: &AmigaGameRequest,
) -> AmigaGameInspection {
    let config = profile.global_config_path.as_ref().map_or_else(
        || absent_config(profile.configuration_root.join("<no-global-config>")),
        |path| inspect_config(path),
    );
    let per_game_config = request
        .selected_profile_path
        .as_ref()
        .filter(|path| profile.profile_paths.contains(path))
        .map(|path| inspect_config(path));
    let kickstart = inspect_kickstart(config.machine.kickstart_path.as_deref());
    let mut slaves: Vec<AmigaSlaveCandidate> = request
        .bare_slaves
        .iter()
        .cloned()
        .map(|artifact| AmigaSlaveCandidate {
            provenance_path: None,
            artifact,
            from_hdf: false,
        })
        .collect();
    for hdf in &request.hdf_inspections {
        for partition in &hdf.partitions {
            if let Some(discovered) = &partition.discovered {
                slaves.extend(discovered.candidates.iter().cloned().map(|candidate| {
                    AmigaSlaveCandidate {
                        provenance_path: Some(candidate.in_image_path),
                        artifact: candidate.artifact,
                        from_hdf: true,
                    }
                }));
            }
        }
    }
    let mut unique = BTreeSet::new();
    slaves.retain(|candidate| {
        unique.insert((
            candidate.artifact.hashes.sha256.clone(),
            candidate.provenance_path.clone(),
        ))
    });
    let game_mapping = if request
        .verified_amiga_identity
        .as_deref()
        .is_some_and(nonempty)
    {
        AmigaGameMapping::VerifiedIdentity
    } else if request.emulator_metadata.as_deref().is_some_and(nonempty) {
        AmigaGameMapping::EmulatorMetadataOnly
    } else {
        AmigaGameMapping::Unavailable
    };
    let (save_state_candidates, save_state_complete) =
        inspect_save_states(&profile.configuration_root);
    let mut health_warnings: Vec<String> = profile
        .warnings
        .iter()
        .chain(config.warnings.iter())
        .map(|warning| warning.detail.clone())
        .collect();
    if slaves.len() > 1 {
        health_warnings
            .push("multiple valid WHDLoad slaves retained; no slave was selected".into());
    }
    let whdload_support_present = [
        profile.configuration_root.join("WHDLoad"),
        profile.configuration_root.join("whdload"),
    ]
    .into_iter()
    .any(|path| real_dir(&path));
    let health = AmigaHealth {
        detected: profile.eligible || !profile.executable_candidates.is_empty(),
        config_readable: config.readable,
        kickstart,
        whdload_support_present,
        controller_configured: config.machine.controller_present,
        game_mapping,
        warnings: health_warnings,
    };
    AmigaGameInspection {
        game_mapping,
        verified_identity: request.verified_amiga_identity.clone(),
        emulator_metadata: request.emulator_metadata.clone(),
        config,
        per_game_config,
        slave_candidates: slaves,
        hdf_inspections: request.hdf_inspections.clone(),
        save_state_candidates,
        save_state_complete,
        health,
    }
}

fn validate_profile(candidate: Candidate, executables: &[AmigaExecutable]) -> AmigaProfile {
    let mut warnings = Vec::new();
    let eligible = if !candidate.root.is_absolute() {
        warnings.push(warning(
            AmigaWarningKind::UnsafePath,
            &candidate.root,
            "configuration path is not absolute",
        ));
        false
    } else if candidate.root.parent().is_none() {
        warnings.push(warning(
            AmigaWarningKind::UnsafePath,
            &candidate.root,
            "filesystem root cannot be an emulator profile",
        ));
        false
    } else {
        match validate_destination_root(&candidate.root) {
            Ok(value) if value.state() == DestinationRootState::Absent => {
                warnings.push(warning(
                    AmigaWarningKind::UnreadablePath,
                    &candidate.root,
                    "configuration root does not exist",
                ));
                false
            }
            Ok(_) => true,
            Err(error) => {
                let kind = match error.reason {
                    DestinationSafetyFailureReason::InspectionFailed => {
                        AmigaWarningKind::UnreadablePath
                    }
                    _ => AmigaWarningKind::UnsafePath,
                };
                warnings.push(warning(
                    kind,
                    &candidate.root,
                    "configuration root was rejected",
                ));
                false
            }
        }
    };
    let global_config_path = global_config(&candidate.root, candidate.emulator, &mut warnings);
    let profile_paths = find_profile_paths(&candidate.root, candidate.emulator, &mut warnings);
    AmigaProfile {
        profile_id: format!("{:?}:{}", candidate.emulator, candidate.root.display()),
        emulator: candidate.emulator,
        installation_type: candidate.installation_type,
        scope: candidate.scope,
        configuration_root: candidate.root,
        global_config_path,
        profile_paths,
        executable_candidates: executables
            .iter()
            .filter(|executable| executable_kind(executable) == candidate.emulator)
            .cloned()
            .collect(),
        eligible,
        warnings,
    }
}

fn kind_key(kind: AmigaEmulatorKind) -> u8 {
    match kind {
        AmigaEmulatorKind::Amiberry => 0,
        AmigaEmulatorKind::FsUae => 1,
    }
}
fn executable_kind(executable: &AmigaExecutable) -> AmigaEmulatorKind {
    executable.kind
}
/// The emulator configuration a launch hands to the emulator. FS-UAE's is
/// `fs-uae.conf` only: `Launcher.ini` holds the FS-UAE Launcher's own
/// preferences, not an Amiga setup, and FS-UAE reads the positional file it
/// is given, so it must never be selected. The file must be a regular,
/// readable file; an unreadable one is reported, never silently replaced.
fn global_config(
    root: &Path,
    kind: AmigaEmulatorKind,
    warnings: &mut Vec<AmigaWarning>,
) -> Option<PathBuf> {
    let names: &[&str] = match kind {
        AmigaEmulatorKind::Amiberry => &["amiberry.conf", "amiberry.uae"],
        AmigaEmulatorKind::FsUae => &["fs-uae.conf"],
    };
    let path = names
        .iter()
        .map(|name| root.join(name))
        .find(|path| regular(path))?;
    if kind == AmigaEmulatorKind::FsUae && File::open(&path).is_err() {
        warnings.push(warning(
            AmigaWarningKind::UnreadablePath,
            &path,
            "fs-uae.conf exists but cannot be read",
        ));
        return None;
    }
    Some(path)
}
fn find_profile_paths(
    root: &Path,
    kind: AmigaEmulatorKind,
    warnings: &mut Vec<AmigaWarning>,
) -> Vec<PathBuf> {
    let directory = match kind {
        AmigaEmulatorKind::Amiberry => root.join("configs"),
        AmigaEmulatorKind::FsUae => root.join("Configurations"),
    };
    let Ok(entries) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    for entry in entries.flatten() {
        if output.len() >= AMIGA_MAX_PROFILE_FILES {
            warnings.push(warning(
                AmigaWarningKind::EntryLimitReached,
                &directory,
                "per-game profile limit reached",
            ));
            break;
        }
        let path = entry.path();
        if regular(&path) {
            output.push(path);
        }
    }
    output.sort();
    output
}
/// The installation the player chose in Emulator Setup wins over every other
/// one found; see [`crate::emulator_install_choice::prefer_chosen`].
fn discover_executables(roots: &AmigaProfileDiscoveryRoots) -> Vec<AmigaExecutable> {
    // Each emulator has its own choice: choosing an Amiberry must never take
    // FS-UAE away, and the other way round.
    let (amiberry, fs_uae): (Vec<_>, Vec<_>) = discover_executables_all(roots)
        .into_iter()
        .partition(|(_, executable)| executable_kind(executable) == AmigaEmulatorKind::Amiberry);
    // Compared by the path the choice was saved under (a chosen link keeps its
    // own name), while the program itself carries the real file.
    let mut executables =
        crate::emulator_install_choice::prefer_chosen("Amiberry", amiberry, |item| &item.0);
    executables.extend(crate::emulator_install_choice::prefer_chosen(
        "FS-UAE",
        fs_uae,
        |item| &item.0,
    ));
    executables
        .into_iter()
        .map(|(_, program)| program)
        .collect()
}

/// The reason given when the drive or folder holding a chosen program is not
/// connected: the choice is kept for when it returns (not "gone").
pub const PLACE_UNAVAILABLE: &str = "its drive or folder isn't available";

/// Why a program the player CHOSE cannot be started, or `None`. The one rule
/// the finder and the card's sentence both use, so they cannot disagree.
#[must_use]
pub fn chosen_program_problem(path: &Path) -> Option<&'static str> {
    use std::os::unix::fs::PermissionsExt;
    let away = |p: &Path| p.parent().is_some_and(|folder| !folder.is_dir());
    let Ok(link) = fs::symlink_metadata(path) else {
        return Some(if away(path) {
            PLACE_UNAVAILABLE
        } else {
            "it is not there any more"
        });
    };
    let real = if link.file_type().is_symlink() {
        match fs::canonicalize(path) {
            Ok(real) => real,
            Err(_) => {
                let target_away = fs::read_link(path)
                    .map(|target| away(&path.parent().unwrap_or(Path::new("/")).join(target)))
                    .unwrap_or(false);
                return Some(if target_away {
                    PLACE_UNAVAILABLE
                } else {
                    "the link it is leads nowhere"
                });
            }
        }
    } else {
        path.to_path_buf()
    };
    let Ok(meta) = fs::metadata(&real) else {
        return Some("it is not there any more");
    };
    if !meta.is_file() {
        return Some("it is not a program file");
    }
    (meta.permissions().mode() & 0o111 == 0).then_some("it is not allowed to run")
}

/// The real file a usable chosen program stands for (the program itself, or
/// what its link leads to).
fn chosen_real_path(path: &Path) -> Option<PathBuf> {
    if chosen_program_problem(path).is_some() {
        return None;
    }
    fs::canonicalize(path).ok()
}

/// The folders searched for the programs by name, set by a test of another
/// crate so that what the computer has on its own PATH does not change what
/// it proves. `None` = the PATH as it is.
static SEARCH_PATH_FOR_TEST: std::sync::Mutex<Option<Vec<PathBuf>>> = std::sync::Mutex::new(None);
/// Held while a test has the search set, so two such tests never overlap.
static SEARCH_PATH_ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Search only `directories` for the programs by name until the guard drops.
/// For tests only; the PATH of the process is not changed. Another test that
/// asks for it waits until the guard is dropped.
#[must_use]
pub fn search_path_for_test(directories: Vec<PathBuf>) -> SearchPathForTest {
    let turn = SEARCH_PATH_ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *SEARCH_PATH_FOR_TEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(directories);
    SearchPathForTest(turn)
}

/// Puts the search of the PATH back (see [`search_path_for_test`]).
pub struct SearchPathForTest(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Drop for SearchPathForTest {
    fn drop(&mut self) {
        *SEARCH_PATH_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// `(the path to compare with the saved choice, the program)`.
fn discover_executables_all(roots: &AmigaProfileDiscoveryRoots) -> Vec<(PathBuf, AmigaExecutable)> {
    let mut values = roots.explicit_executables.clone();
    // Tests never read the machine's own PATH: what they prove would differ on
    // every machine. They put what they need in `explicit_executables`.
    // (A test of another crate, which this crate is not built as a test for,
    // names the folders itself with `search_path_for_test`.)
    let directories: Option<Vec<PathBuf>> = SEARCH_PATH_FOR_TEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .or_else(|| {
            #[cfg(not(test))]
            {
                env::var_os("PATH").map(|path| env::split_paths(&path).take(128).collect())
            }
            #[cfg(test)]
            {
                None
            }
        });
    for directory in directories.into_iter().flatten() {
        values.extend([
            (AmigaEmulatorKind::Amiberry, directory.join("amiberry")),
            (AmigaEmulatorKind::FsUae, directory.join("fs-uae")),
        ]);
    }
    values.sort_by(|a, b| a.1.cmp(&b.1));
    values.dedup_by(|a, b| a.1 == b.1);
    // Doubles are removed by real path, but a program the player CHOSE is
    // never the one dropped: a chosen link stays, its target found elsewhere
    // (on PATH, say) goes.
    let chosen_paths: Vec<PathBuf> = ["Amiberry", "FS-UAE"]
        .into_iter()
        .flat_map(crate::emulator_install_choice::chosen_programs)
        .collect();
    let (chosen_values, mut values): (Vec<_>, Vec<_>) = values
        .into_iter()
        .partition(|(_, path)| chosen_paths.contains(path));
    crate::path_alias::dedup_by_real_path(&mut values, |entry| entry.1.as_path());
    let chosen_real: Vec<PathBuf> = chosen_values
        .iter()
        .filter_map(|(_, path)| fs::canonicalize(path).ok())
        .collect();
    values.retain(|(_, path)| {
        fs::canonicalize(path).map_or(true, |real| !chosen_real.contains(&real))
    });
    values.extend(chosen_values);
    values.sort_by(|a, b| a.1.cmp(&b.1));
    let mut found: Vec<(AmigaEmulatorKind, PathBuf, PathBuf)> = values
        .into_iter()
        .filter_map(|(kind, path)| {
            let chosen = chosen_paths.contains(&path);
            if chosen {
                // A program the player chose: the real file behind a link,
                // and only one that can really be started.
                chosen_real_path(&path).map(|real| (kind, path, real))
            } else {
                regular(&path).then(|| (kind, path.clone(), path))
            }
        })
        .collect();
    // Last resort, never second to anything: with no saved choice for an
    // emulator and nothing found for it elsewhere, look in the person's own
    // Applications folder. Two programs there are both offered (the person is
    // asked), never guessed between.
    for (kind, id, prefix, flatpak) in [
        (
            AmigaEmulatorKind::Amiberry,
            "Amiberry",
            "amiberry",
            AMIBERRY_FLATPAK_ID,
        ),
        (
            AmigaEmulatorKind::FsUae,
            "FS-UAE",
            "fs-uae",
            FS_UAE_FLATPAK_ID,
        ),
    ] {
        // Not while that emulator's Flatpak is installed: Play works with it
        // today, and an AppImage must never start with the Flatpak's settings.
        if found.iter().any(|(k, _, _)| *k == kind)
            || crate::emulator_install_choice::chosen_program(id).is_some()
            || flatpak_present(roots, flatpak)
        {
            continue;
        }
        for program in applications_finds(&roots.home, prefix) {
            found.push((kind, program.clone(), program));
        }
    }
    found
        .into_iter()
        .map(|(kind, compare, path)| {
            let program = AmigaExecutable {
                kind,
                // Only a program set by hand is `Explicit`; the chosen one keeps
                // its location's type (see `emulator_install_choice::set_by_hand`),
                // so a chosen FS-UAE still starts the ordinary FS-UAE settings.
                installation_type: if roots.explicit_executables.iter().any(|(kind, candidate)| {
                    candidate == &path
                        && crate::emulator_install_choice::set_by_hand(
                            match kind {
                                AmigaEmulatorKind::Amiberry => "Amiberry",
                                AmigaEmulatorKind::FsUae => "FS-UAE",
                            },
                            &path,
                            std::slice::from_ref(candidate),
                        )
                }) {
                    AmigaInstallationType::Explicit
                } else {
                    AmigaInstallationType::Native
                },
                version: roots
                    .known_version_outputs
                    .get(&compare)
                    .and_then(|value| parse_amiga_version(value)),
                path,
            };
            (compare, program)
        })
        .collect()
}

/// Whether the Flatpak `app_id` is installed for this person (or system-wide,
/// looked at only for the real home, never for a test's scratch home).
fn flatpak_present(roots: &AmigaProfileDiscoveryRoots, app_id: &str) -> bool {
    let metadata = |base: &Path| {
        base.join("flatpak/app")
            .join(app_id)
            .join("current/active/metadata")
    };
    regular(&metadata(&roots.xdg_data_home))
        || roots.home.join(".var/app").join(app_id).is_dir()
        || (env::var_os("HOME").map(PathBuf::from).as_deref() == Some(roots.home.as_path())
            && regular(&metadata(Path::new("/var/lib"))))
}

/// Programs in `<home>/Applications` whose name starts with `prefix` (any
/// case): regular, allowed to run, bounded; never started by the search.
fn applications_finds(home: &Path, prefix: &str) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let Ok(entries) = fs::read_dir(home.join("Applications")) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .take(500)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    // Only the program's exact name or an AppImage of it.
                    let lower = name.to_ascii_lowercase();
                    lower == prefix || (lower.starts_with(prefix) && lower.ends_with(".appimage"))
                })
                && regular(path)
                && fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        })
        .collect();
    out.sort();
    out.truncate(8);
    out
}

fn inspect_config(path: &Path) -> AmigaConfig {
    let exists = path.exists();
    let mut warnings = Vec::new();
    let Some(text) = read_text(path, &mut warnings) else {
        return AmigaConfig {
            path: path.into(),
            exists,
            readable: false,
            machine: AmigaMachineProfile::default(),
            warnings,
        };
    };
    let mut machine = parse_config(&text, path, &mut warnings);
    if let Some(kickstart) = &machine.kickstart_path
        && kickstart.is_relative()
    {
        machine.kickstart_path = path.parent().map(|parent| parent.join(kickstart));
    }
    AmigaConfig {
        path: path.into(),
        exists,
        readable: true,
        machine,
        warnings,
    }
}
fn absent_config(path: PathBuf) -> AmigaConfig {
    AmigaConfig {
        path,
        exists: false,
        readable: false,
        machine: AmigaMachineProfile::default(),
        warnings: Vec::new(),
    }
}
fn parse_config(text: &str, path: &Path, warnings: &mut Vec<AmigaWarning>) -> AmigaMachineProfile {
    let mut result = AmigaMachineProfile::default();
    for (index, raw) in text.lines().enumerate() {
        if index >= MAX_CONFIG_LINES {
            warnings.push(warning(
                AmigaWarningKind::LineCountLimitReached,
                path,
                "config line limit reached",
            ));
            break;
        }
        if raw.len() > MAX_CONFIG_LINE_BYTES {
            warnings.push(warning(
                AmigaWarningKind::LineTooLong,
                path,
                "config line too long",
            ));
            continue;
        }
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with('[')
        {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warnings.push(warning(
                AmigaWarningKind::MalformedConfig,
                path,
                "config line has no '='",
            ));
            continue;
        };
        apply_setting(&mut result, key.trim(), value.trim());
    }
    result
}
fn apply_setting(machine: &mut AmigaMachineProfile, key: &str, value: &str) {
    let lower = key.to_ascii_lowercase();
    let path = || (!value.is_empty()).then(|| PathBuf::from(value));
    match lower.as_str() {
        "amiga_model" | "model" | "config_hardware_model" => {
            machine.machine_model = Some(value.into())
        }
        "chipset" | "chipset_type" => machine.chipset = Some(value.into()),
        "cpu_model" | "cpu" => machine.cpu = Some(value.into()),
        "fpu_model" | "fpu" => machine.fpu = Some(value.into()),
        "chipmem_size" | "chip_ram" => machine.chip_ram = Some(value.into()),
        "fastmem_size" | "fast_ram" => machine.fast_ram = Some(value.into()),
        "z3mem_size" | "z3_ram" => machine.z3_ram = Some(value.into()),
        "ntsc" | "video_standard" => machine.video_standard = Some(value.into()),
        "kickstart_rom_file" | "kickstart_rom" | "kickstart_file" => {
            machine.kickstart_path = path()
        }
        "audio" | "audio_backend" => machine.audio = Some(value.into()),
        "graphics" | "gfx_api" | "gfx_filter" => machine.graphics = Some(value.into()),
        "whdload" | "whdload_boot" => machine.whdload_boot = boolean(value),
        _ if lower.contains("floppy") || lower.contains("diskimage") => {
            if let Some(path) = path() {
                machine.floppy_mounts.push(path);
            }
        }
        _ if lower.contains("hardfile")
            || lower.contains("hdf")
            || lower.contains("filesystem") =>
        {
            if let Some(path) = path() {
                machine.hdf_mounts.push(path);
            }
        }
        _ if lower.contains("joyport")
            || lower.contains("joystick")
            || lower.contains("controller")
            || lower.contains("input") =>
        {
            machine.controller_present = true
        }
        _ if machine.unknown.len() < MAX_UNKNOWN_SETTINGS => {
            machine.unknown.insert(key.into(), value.into());
        }
        _ => {}
    }
}
fn inspect_kickstart(path: Option<&Path>) -> AmigaKickstart {
    let Some(path) = path else {
        return AmigaKickstart {
            path: None,
            state: AmigaKickstartState::NotConfigured,
            hash_verified: false,
        };
    };
    let state = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AmigaKickstartState::Missing,
        Err(_) => AmigaKickstartState::Unreadable,
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            AmigaKickstartState::Unreadable
        }
        Ok(_) => File::open(path)
            .map(|_| AmigaKickstartState::PresentUnverified)
            .unwrap_or(AmigaKickstartState::Unreadable),
    };
    AmigaKickstart {
        path: Some(path.into()),
        state,
        hash_verified: false,
    }
}
fn inspect_save_states(root: &Path) -> (Vec<PathBuf>, bool) {
    let mut output = Vec::new();
    for directory in [
        root.join("savestates"),
        root.join("save-states"),
        root.join("states"),
    ] {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if output.len() >= AMIGA_MAX_SAVE_STATE_CANDIDATES {
                return (output, false);
            }
            let path = entry.path();
            if regular(&path) {
                output.push(path);
            }
        }
    }
    output.sort();
    output.dedup();
    (output, true)
}
fn read_text(path: &Path, warnings: &mut Vec<AmigaWarning>) -> Option<String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(error) => {
            warnings.push(warning(
                AmigaWarningKind::UnreadablePath,
                path,
                error.to_string(),
            ));
            return None;
        }
    };
    if metadata.file_type().is_symlink() {
        warnings.push(warning(
            AmigaWarningKind::SymlinkSkipped,
            path,
            "symlink skipped",
        ));
        return None;
    }
    if !metadata.is_file() {
        warnings.push(warning(
            AmigaWarningKind::SpecialFileSkipped,
            path,
            "not a regular file",
        ));
        return None;
    }
    if metadata.len() > AMIGA_MAX_CONFIG_BYTES {
        warnings.push(warning(
            AmigaWarningKind::FileTooLarge,
            path,
            "config exceeds byte limit",
        ));
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) => {
            warnings.push(warning(
                AmigaWarningKind::UnreadablePath,
                path,
                error.to_string(),
            ));
            return None;
        }
    };
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    if file.read_to_end(&mut bytes).is_err() {
        warnings.push(warning(
            AmigaWarningKind::UnreadablePath,
            path,
            "could not read config",
        ));
        return None;
    }
    match String::from_utf8(bytes) {
        Ok(value) => Some(value),
        Err(_) => {
            warnings.push(warning(
                AmigaWarningKind::InvalidUtf8,
                path,
                "config is not UTF-8",
            ));
            None
        }
    }
}
fn safe_regular(path: &Path, warnings: &mut Vec<AmigaWarning>) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            warnings.push(warning(
                AmigaWarningKind::SymlinkSkipped,
                path,
                "symlink skipped",
            ));
            false
        }
        Ok(metadata) if !metadata.is_file() => {
            warnings.push(warning(
                AmigaWarningKind::SpecialFileSkipped,
                path,
                "not a regular file",
            ));
            false
        }
        Ok(_) => true,
        Err(error) => {
            warnings.push(warning(
                AmigaWarningKind::UnreadablePath,
                path,
                error.to_string(),
            ));
            false
        }
    }
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
}
fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
}
fn nonempty(value: &str) -> bool {
    !value.trim().is_empty()
}
fn boolean(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
fn warning(kind: AmigaWarningKind, path: &Path, detail: impl Into<String>) -> AmigaWarning {
    AmigaWarning {
        kind,
        path: path.into(),
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_source::whdload::{ParsedWHDLoadSlave, SlaveHashes};
    use tempfile::tempdir;

    fn roots(temp: &tempfile::TempDir) -> AmigaProfileDiscoveryRoots {
        let home = temp.path().join("home");
        AmigaProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
        }
    }
    fn slave(name: &str, hash: &str) -> SlaveArtifact {
        SlaveArtifact {
            path: PathBuf::from(name),
            name: name.into(),
            size_bytes: 4,
            parsed: ParsedWHDLoadSlave {
                runtime_version: 17,
                struct_size: 52,
                flags: 0,
                base_mem_size: 512 * 1024,
                exec_install: 0,
                game_loader: 0,
                current_dir: None,
                dont_cache: None,
                key_debug: None,
                key_exit: None,
                exp_mem: None,
                name: Some("Display title only".into()),
                copyright: None,
                info: None,
                kick_name: None,
                kick_size: None,
                kick_crc: None,
                kick_hints: Vec::new(),
                config: Some("trainer=0".into()),
                extension_bytes: Vec::new(),
            },
            hashes: SlaveHashes {
                sha1: hash.into(),
                sha256: format!("sha256-{hash}"),
            },
        }
    }
    fn profile(roots: &AmigaProfileDiscoveryRoots, emulator: AmigaEmulatorKind) -> AmigaProfile {
        discover_amiga_profiles(roots)
            .profiles
            .into_iter()
            .find(|profile| profile.emulator == emulator && profile.eligible)
            .unwrap()
    }

    #[test]
    fn discovers_native_flatpak_and_portable_profiles() {
        let temp = tempdir().unwrap();
        let mut roots = roots(&temp);
        fs::create_dir_all(roots.xdg_config_home.join("amiberry")).unwrap();
        fs::write(
            roots.xdg_config_home.join("amiberry/amiberry.conf"),
            "amiga_model=A1200",
        )
        .unwrap();
        fs::create_dir_all(
            roots
                .home
                .join(".var/app")
                .join(FS_UAE_FLATPAK_ID)
                .join("config/fs-uae"),
        )
        .unwrap();
        fs::write(
            roots
                .home
                .join(".var/app")
                .join(FS_UAE_FLATPAK_ID)
                .join("config/fs-uae/Launcher.ini"),
            "amiga_model = CD32",
        )
        .unwrap();
        let portable = temp.path().join("portable");
        fs::create_dir_all(&portable).unwrap();
        fs::write(portable.join("amiberry.conf"), "").unwrap();
        roots
            .portable_configuration_roots
            .push((AmigaEmulatorKind::Amiberry, portable));
        let found = discover_amiga_profiles(&roots);
        assert!(
            found
                .profiles
                .iter()
                .any(|profile| profile.emulator == AmigaEmulatorKind::Amiberry
                    && profile.installation_type == AmigaInstallationType::Native)
        );
        assert!(
            found
                .profiles
                .iter()
                .any(|profile| profile.emulator == AmigaEmulatorKind::FsUae
                    && profile.installation_type == AmigaInstallationType::FlatpakUser)
        );
        assert!(
            found
                .profiles
                .iter()
                .any(|profile| profile.installation_type == AmigaInstallationType::Portable)
        );
    }

    #[test]
    fn a_profile_saved_from_amiberrys_own_window_is_found_once() {
        let temp = tempdir().unwrap();
        let roots = roots(&temp);
        // What a stock Amiberry 8.5 leaves after Configurations > Save.
        let settings = roots.xdg_config_home.join("amiberry");
        let data = roots.xdg_data_home.join("amiberry");
        let saved = roots.home.join("Amiberry/Configurations");
        for folder in [&settings, &data, &saved] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(settings.join("amiberry.conf"), "").unwrap();
        fs::write(saved.join("MyA500.uae"), "chipset=ocs\n").unwrap();
        fs::write(saved.join("configuration.backup"), "chipset=ocs\n").unwrap();
        fs::write(saved.join("retroarch.cfg"), "").unwrap();
        fs::create_dir_all(saved.join("Folder.uae")).unwrap();

        let found = discover_amiga_profiles(&roots);
        let paths = |root: &Path| {
            found
                .profiles
                .iter()
                .find(|profile| profile.configuration_root == root)
                .map(|profile| profile.profile_paths.clone())
                .unwrap()
        };
        assert_eq!(paths(&settings), vec![saved.join("MyA500.uae")]);
        // The data folder is the same installation: not offered a second time.
        assert_eq!(paths(&data), Vec::<PathBuf>::new());
    }

    #[test]
    fn amiberrys_data_folder_beside_its_settings_is_not_a_second_setup() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        fs::create_dir_all(config.join("amiberry")).unwrap();
        fs::create_dir_all(data.join("amiberry/WHDBoot")).unwrap();
        fs::write(config.join("amiberry/amiberry.conf"), "rom_path=/roms\n").unwrap();
        let found = discover_amiga_profiles(&AmigaProfileDiscoveryRoots {
            home: temp.path().join("home"),
            xdg_config_home: config.clone(),
            xdg_data_home: data,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
        });
        assert_eq!(found.profiles.len(), 2);
        let setups = found.setups(AmigaEmulatorKind::Amiberry);
        assert_eq!(setups.len(), 1);
        assert_eq!(setups[0].configuration_root, config.join("amiberry"));
    }

    #[test]
    fn reads_machine_kickstart_and_controller_without_filename_authority() {
        let temp = tempdir().unwrap();
        let roots = roots(&temp);
        let root = roots.xdg_config_home.join("amiberry");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("amiberry.conf"), "amiga_model=CD32\nchipset=AGA\nkickstart_rom_file=kick31.rom\njoyport0=mouse\nwhdload_boot=true\n").unwrap();
        fs::write(root.join("kick31.rom"), b"not a verified ROM").unwrap();
        let inspection = inspect_amiga_whdload_game(
            &profile(&roots, AmigaEmulatorKind::Amiberry),
            &AmigaGameRequest::default(),
        );
        assert_eq!(
            inspection.config.machine.machine_model.as_deref(),
            Some("CD32")
        );
        assert!(inspection.config.machine.controller_present);
        assert_eq!(
            inspection.health.kickstart.state,
            AmigaKickstartState::PresentUnverified
        );
        assert!(!inspection.health.kickstart.hash_verified);
        fs::remove_file(root.join("kick31.rom")).unwrap();
        let missing = inspect_amiga_whdload_game(
            &profile(&roots, AmigaEmulatorKind::Amiberry),
            &AmigaGameRequest::default(),
        );
        assert_eq!(missing.health.kickstart.state, AmigaKickstartState::Missing);
    }

    fn fsuae_config_for(files: &[(&str, &str)]) -> (tempfile::TempDir, AmigaProfile) {
        let temp = tempdir().unwrap();
        let mut roots = roots(&temp);
        let root = temp.path().join("fs-uae-root");
        fs::create_dir_all(&root).unwrap();
        for (name, body) in files {
            fs::write(root.join(name), body).unwrap();
        }
        roots
            .explicit_configuration_roots
            .push((AmigaEmulatorKind::FsUae, root.clone()));
        let profile = discover_amiga_profiles(&roots)
            .profiles
            .into_iter()
            .find(|p| p.emulator == AmigaEmulatorKind::FsUae && p.configuration_root == root)
            .unwrap();
        (temp, profile)
    }

    #[test]
    fn fsuae_selects_fs_uae_conf_and_never_launcher_ini() {
        let both = [
            ("Launcher.ini", "[fs-uae-launcher]\nconfig_name = x\n"),
            ("fs-uae.conf", "amiga_model = A1200\n"),
        ];
        let (_t, profile) = fsuae_config_for(&both);
        let selected = profile.global_config_path.unwrap();
        assert_eq!(selected.file_name().unwrap(), "fs-uae.conf");

        let (_t, profile) = fsuae_config_for(&[("fs-uae.conf", "amiga_model = A500\n")]);
        assert_eq!(
            profile.global_config_path.unwrap().file_name().unwrap(),
            "fs-uae.conf"
        );

        // Launcher preferences alone are no emulator configuration.
        let (_t, profile) = fsuae_config_for(&[("Launcher.ini", "amiga_model = CD32\n")]);
        assert_eq!(profile.global_config_path, None);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_fs_uae_conf_is_reported_not_replaced_by_launcher_ini() {
        use std::os::unix::fs::PermissionsExt;
        let (temp, _) = fsuae_config_for(&[]);
        let root = temp.path().join("fs-uae-root");
        fs::write(root.join("Launcher.ini"), "x = y\n").unwrap();
        let conf = root.join("fs-uae.conf");
        fs::write(&conf, "amiga_model = A500\n").unwrap();
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&conf).is_ok() {
            // Running as root: permissions cannot make the file unreadable.
            return;
        }
        let mut roots = roots(&temp);
        roots
            .explicit_configuration_roots
            .push((AmigaEmulatorKind::FsUae, root.clone()));
        let profile = discover_amiga_profiles(&roots)
            .profiles
            .into_iter()
            .find(|p| p.configuration_root == root)
            .unwrap();
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(profile.global_config_path, None);
        assert!(
            profile
                .warnings
                .iter()
                .any(|w| w.kind == AmigaWarningKind::UnreadablePath && w.path == conf)
        );
    }

    #[test]
    fn malformed_and_oversized_config_fail_soft() {
        let temp = tempdir().unwrap();
        let roots = roots(&temp);
        let root = roots.xdg_config_home.join("fs-uae");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("fs-uae.conf"), "broken line").unwrap();
        let bad = inspect_amiga_whdload_game(
            &profile(&roots, AmigaEmulatorKind::FsUae),
            &AmigaGameRequest::default(),
        );
        assert!(
            bad.config
                .warnings
                .iter()
                .any(|warning| warning.kind == AmigaWarningKind::MalformedConfig)
        );
        fs::write(
            root.join("fs-uae.conf"),
            vec![b'x'; AMIGA_MAX_CONFIG_BYTES as usize + 1],
        )
        .unwrap();
        let large = inspect_amiga_whdload_game(
            &profile(&roots, AmigaEmulatorKind::FsUae),
            &AmigaGameRequest::default(),
        );
        assert!(
            large
                .config
                .warnings
                .iter()
                .any(|warning| warning.kind == AmigaWarningKind::FileTooLarge)
        );
    }

    #[test]
    fn preservation_identity_wins_and_multiple_slaves_are_not_selected() {
        let temp = tempdir().unwrap();
        let roots = roots(&temp);
        let root = roots.xdg_config_home.join("amiberry");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("amiberry.conf"), "").unwrap();
        let request = AmigaGameRequest {
            verified_amiga_identity: Some("exact preservation identity".into()),
            emulator_metadata: Some("conflicting emulator title".into()),
            bare_slaves: vec![
                slave("name-is-not-authority.slave", "one"),
                slave("other.slave", "two"),
            ],
            ..Default::default()
        };
        let inspection =
            inspect_amiga_whdload_game(&profile(&roots, AmigaEmulatorKind::Amiberry), &request);
        assert_eq!(inspection.game_mapping, AmigaGameMapping::VerifiedIdentity);
        assert_eq!(inspection.slave_candidates.len(), 2);
        assert!(
            inspection
                .health
                .warnings
                .iter()
                .any(|warning| warning.contains("no slave was selected"))
        );
    }

    #[test]
    fn emulator_metadata_and_profile_filename_never_verify_identity() {
        let temp = tempdir().unwrap();
        let mut roots = roots(&temp);
        let root = temp.path().join("custom");
        fs::create_dir_all(root.join("configs")).unwrap();
        fs::write(root.join("amiberry.conf"), "").unwrap();
        fs::write(
            root.join("configs/Definitely A Game.uae"),
            "amiga_model=A500",
        )
        .unwrap();
        roots
            .explicit_configuration_roots
            .push((AmigaEmulatorKind::Amiberry, root));
        let profile = profile(&roots, AmigaEmulatorKind::Amiberry);
        let request = AmigaGameRequest {
            emulator_metadata: Some("title in emulator config".into()),
            selected_profile_path: profile.profile_paths.first().cloned(),
            ..Default::default()
        };
        let inspection = inspect_amiga_whdload_game(&profile, &request);
        assert_eq!(
            inspection.game_mapping,
            AmigaGameMapping::EmulatorMetadataOnly
        );
        assert!(inspection.verified_identity.is_none());
        assert!(inspection.per_game_config.is_some());
    }

    #[test]
    fn pfs_stays_detection_only_and_version_is_fail_soft() {
        assert_eq!(parse_amiga_version("Amiberry v6.0.2"), Some("6.0.2".into()));
        assert_eq!(parse_amiga_version("unknown build"), None);
        let partition = AmigaHdfPartitionInspection {
            filesystem: FileSystem::Pfs,
            discovered: None,
            warning: Some("filesystem is detection-only; traversal was not attempted".into()),
        };
        assert!(partition.discovered.is_none());
        assert!(partition.warning.unwrap().contains("detection-only"));
    }
}

#[cfg(test)]
mod chosen_installation_tests {
    use super::*;
    use std::fs;

    /// With two installations found, the one the player chose in Emulator
    /// Setup is the only executable the launch is built for.
    #[test]
    fn the_chosen_installation_alone_is_offered_for_launch() {
        let _guard = crate::emulator_install_choice::test_guard();
        let directory = tempfile::tempdir().unwrap();
        let mut programs = Vec::new();
        for name in ["first", "second"] {
            let folder = directory.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            let program = folder.join("amiberry");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = AmigaProfileDiscoveryRoots::from_environment().unwrap();
        roots.explicit_executables = programs
            .iter()
            .map(|program| (AmigaEmulatorKind::Amiberry, program.clone()))
            .collect();
        let paths = |roots: &AmigaProfileDiscoveryRoots| -> Vec<PathBuf> {
            discover_executables(roots)
                .into_iter()
                .map(|executable| executable.path)
                // An FS-UAE found on the system is not Amiberry's to remove.
                .filter(|path| path.ends_with("amiberry"))
                .collect()
        };
        let before = paths(&roots);
        assert!(programs.iter().all(|program| before.contains(program)));
        crate::emulator_install_choice::set_in_memory_for_test(
            "Amiberry",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = paths(&roots);
        // A chosen installation that has gone never lets another copy start.
        crate::emulator_install_choice::set_in_memory_for_test(
            "Amiberry",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = paths(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("Amiberry", None);
        assert_eq!(chosen, vec![programs[1].clone()]);
        assert!(fallback.is_empty(), "{fallback:?}");
    }
}

#[cfg(test)]
mod chosen_per_emulator_tests {
    use super::*;
    use std::fs;

    /// Choosing an Amiberry or an FS-UAE narrows only that emulator.
    #[test]
    fn a_choice_for_one_amiga_emulator_leaves_the_other_usable() {
        let _guard = crate::emulator_install_choice::test_guard();
        let directory = tempfile::tempdir().unwrap();
        let programs: Vec<PathBuf> = ["a/amiberry", "b/amiberry", "a/fs-uae", "b/fs-uae"]
            .iter()
            .map(|name| {
                let program = directory.path().join(name);
                fs::create_dir_all(program.parent().unwrap()).unwrap();
                fs::write(&program, b"x").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
                }
                program
            })
            .collect();
        let mut roots = AmigaProfileDiscoveryRoots::from_environment().unwrap();
        roots.explicit_executables = programs
            .iter()
            .enumerate()
            .map(|(index, program)| {
                let kind = if index < 2 {
                    AmigaEmulatorKind::Amiberry
                } else {
                    AmigaEmulatorKind::FsUae
                };
                (kind, program.clone())
            })
            .collect();
        let offered = |roots: &AmigaProfileDiscoveryRoots| -> Vec<PathBuf> {
            discover_executables(roots)
                .into_iter()
                .map(|executable| executable.path)
                .filter(|path| programs.contains(path))
                .collect()
        };
        let choose = |emulator: &str, program: Option<&PathBuf>| {
            crate::emulator_install_choice::set_in_memory_for_test(
                emulator,
                program.map(|path| crate::emulator_install_choice::Choice::Path {
                    path: path.clone(),
                }),
            );
        };
        choose("Amiberry", Some(&programs[1]));
        let amiberry_chosen = offered(&roots);
        choose("FS-UAE", Some(&programs[3]));
        let both_chosen = offered(&roots);
        choose("Amiberry", None);
        choose("FS-UAE", None);
        assert_eq!(
            amiberry_chosen,
            vec![
                programs[1].clone(),
                programs[2].clone(),
                programs[3].clone()
            ]
        );
        assert_eq!(both_chosen, vec![programs[1].clone(), programs[3].clone()]);
    }
}

#[cfg(test)]
#[path = "amiga_chosen_tests.rs"]
mod chosen_program_tests;
