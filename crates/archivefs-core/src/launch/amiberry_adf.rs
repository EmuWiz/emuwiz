//! Native Amiberry launch of one DAT-verified, single-disk Amiga ADF using the
//! person's own `.uae` profile.
//!
//! Identity comes only from the catalogue (`Database::amiga_adf_launch_identity`,
//! the same proof the FS-UAE ADF route uses); a filename, folder or local hash
//! never authorises this route. The profile is reviewed against a narrow
//! native UAE subset: an ordinary Amiga machine (`chipset_compatible`), an
//! absolute Kickstart file, and no media other than the selected disk. A
//! profile that names any other floppy, hard disk, CD or include is refused.
//!
//! Amiberry writes back to a floppy image the Amiga writes to, and its own
//! settings live in the person's home. So the emulator never sees either: the
//! existing safe-launch sandbox copies the disk into a private workspace,
//! EmuWiz writes a scratch configuration holding only the reviewed settings
//! (the profile itself is never rewritten), the drive is writable, and
//! `HOME`/`XDG_*` point into the workspace. The disk is attached explicitly
//! with Amiberry's documented `-0 <disk>` option and the GUI is skipped with
//! `-G`. The disk attached is the game's kept disk (see
//! `game_working_copy`): what the game saves is there next time and the
//! library original is never handed to Amiberry.
//!
//! Every click re-derives the DAT identity, re-reviews the profile, re-runs
//! the existing [`preflight_amiberry_launch`] gate (executable, profile, disk,
//! machine and Kickstart identities) and refuses anything that changed since
//! the offer, before and again after the private copy is made. The private
//! copy itself is then hashed with the catalogue's algorithm and must equal
//! the matched value: the library identity alone trusts its scan record
//! (size and time).
//!
//! An Amiberry installed as a Flatpak (`com.blitterstudio.amiberry`) is
//! started the same way through the shared installation wrapper
//! (`launch::installation`): `flatpak run [--filesystem=...] <id> <the same
//! arguments>`. Measured on Amiberry 8.5.0 from Flathub under Flatpak 1.14.6
//! (2026-12-05, scratch installation, the application's own host access
//! removed):
//!
//! * With `HOME` in the launch workspace the Flatpak keeps its own settings
//!   and data in `<workspace>/.var/app/<id>/`, not in the person's profile.
//! * Because the workspace also replaces `XDG_DATA_HOME`, `flatpak` no longer
//!   finds a per-user installation ("not installed") unless
//!   `FLATPAK_USER_DIR` names the person's Flatpak folder.
//! * Four narrow grants are enough to boot and to save: the scratch
//!   configuration file and the Kickstart file read-only, the kept disk's
//!   real file read-write, and the folder of the private link Amiberry is
//!   handed read-only. Without the link folder's grant no disk is inserted.
//! * The workspace may be under `/run/user/<uid>` or under `/tmp`.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::Database;
use crate::dat::amiga_adf_identity::{AmigaAdfIdentityRefusal, AmigaAdfLaunchIdentity};
use crate::dat::configured_catalogues::ConfiguredCatalogue;
use crate::launch::amiberry_cd_profile::{binding, exact_path, executable, settings_with};
use crate::launch::amiberry_command::{
    AmiberryKickstartEvidence, AmiberryLaunchRequest, AmiberryMediaFormat,
};
use crate::launch::amiberry_execution::preflight_amiberry_launch;
use crate::launch::amiga_display::{AmigaDisplaySettings, load_saved_amiga_display};
use crate::launch::installation::{LaunchInstallation, VisibilityPlan};
use crate::launch::installation_known::{
    FlatpakScope, KnownEmulator, KnownInstallRoots, discover_flatpaks, flatpak_binary,
};
use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use crate::launch::process_spawn::PreparedProcessCommand;
use crate::launch::safe_launch_sandbox::{
    ConfigIsolation, LaunchMediaSafety, LaunchMediaSafetyDeclaration, MediaKind, MediaMember,
    MediaRole, PersistentStatePolicy, ProfileSeed, SafeLaunchSandboxError, SandboxManager,
    SandboxedProcess, plan_sandbox,
};
use crate::patch_manager::{
    AmigaEmulatorKind, AmigaInstallationType, AmigaKickstartState, AmigaMachineProfile,
    AmigaProfile, AmigaProfileDiscoveryRoots, discover_amiga_profiles,
};

/// Planner adapter id. Shared with the Amiberry WHDLoad route, whose requests
/// exist only for WHDLoad content.
pub const AMIBERRY_ADF_ADAPTER: &str = "amiberry";
/// The canonical platform of every disk this route starts (as
/// `fsuae_adf::adf_canonical_identity` names it).
const AMIGA_PLATFORM: &str = "Amiga";
/// Amiberry's documented drive-0 insert option.
pub const AMIBERRY_DRIVE0_FLAG: &str = "-0";
/// Amiberry's documented "start emulation directly" option.
pub const AMIBERRY_NO_GUI_FLAG: &str = "-G";
const SCRATCH_CONFIG: &str = "amiberry.uae";
/// Amiberry's Flatpak, as published on Flathub by its own project.
pub const AMIBERRY_FLATPAK_APP_ID: &str = "com.blitterstudio.amiberry";
const AMIBERRY_FLATPAK: KnownEmulator = KnownEmulator {
    id: "Amiberry",
    appimage_stems: &[],
    flatpak_ids: &[AMIBERRY_FLATPAK_APP_ID],
    portable_markers: &[],
};
/// Tells `flatpak` where a person's own (per-user) Flatpaks are.
const FLATPAK_USER_DIR: &str = "FLATPAK_USER_DIR";

/// Shown wherever this route is offered as Play.
pub const AMIBERRY_ADF_DISPOSABLE_WARNING: &str = "Amiberry plays this game from a working disk EmuWiz keeps for it. Anything the game writes to the disk (saves, high scores) is there next time; your original disk and Amiberry settings are never changed.";
/// Shown wherever this route is offered as Play.
pub const AMIBERRY_ADF_LIMITATION: &str = "Your Kickstart ROM is present, but EmuWiz cannot verify its contents. Amiberry is only started; EmuWiz cannot confirm the game runs.";

/// Native `chipset_compatible` values for an ordinary floppy Amiga.
const ORDINARY_MODELS: [&str; 10] = [
    "A500", "A500+", "A600", "A1000", "A1200", "A2000", "A3000", "A3000T", "A4000", "A4000T",
];

const SAFETY: LaunchMediaSafetyDeclaration = LaunchMediaSafetyDeclaration {
    safety: LaunchMediaSafety::ScratchCopyWithIsolatedConfig,
    config_isolation: ConfigIsolation::Combined { flag: "--config" },
    persistent_state: PersistentStatePolicy::DisposableSession,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmiberryAdfRefusal {
    NotAdf,
    Database(String),
    Identity(AmigaAdfIdentityRefusal),
    /// The ADF now verifies as a different game than the one offered.
    IdentityChanged,
    ProfileNotFound,
    /// The profile cannot be reviewed or uses settings outside the subset.
    Profile(String),
    /// The profile names media other than the selected disk.
    OtherMedia(String),
    WrongMachine(String),
    KickstartNotReady(AmigaKickstartState),
    /// Executable, profile, disk or Kickstart changed since the offer.
    Changed,
    /// The disk's bytes do not hash to the catalogue entry it verified as.
    ContentMismatch,
    Preflight(String),
    Sandbox(String),
    /// "Try anyway" only: the disk is not one plausible single Amiga floppy
    /// (size, structure, or a possible multi-disk set), with the reason.
    NotSingleFloppy(String),
}

impl AmiberryAdfRefusal {
    /// Whether this is about the game file itself (not a floppy image, not
    /// one plausible single disk, changed, or not the disk it was identified
    /// as) rather than about the Amiberry installation, its profile or its
    /// Kickstart. Emulator Setup cannot fix a refusal of the file, so it is
    /// never shown as an emulator that still needs setting up.
    pub fn is_about_the_game_file(&self) -> bool {
        use crate::dat::amiga_adf_identity::AmigaAdfIdentityRefusal as Identity;
        match self {
            Self::NotAdf
            | Self::IdentityChanged
            | Self::ContentMismatch
            | Self::NotSingleFloppy(_)
            | Self::Identity(Identity::NotAdf | Identity::NotAmiga | Identity::FileChanged) => true,
            Self::Database(_)
            | Self::Identity(_)
            | Self::ProfileNotFound
            | Self::Profile(_)
            | Self::OtherMedia(_)
            | Self::WrongMachine(_)
            | Self::KickstartNotReady(_)
            | Self::Changed
            | Self::Preflight(_)
            | Self::Sandbox(_) => false,
        }
    }

    pub fn reason(&self) -> String {
        match self {
            Self::NotAdf => "Only ADF floppy images can be started this way.".into(),
            Self::Database(detail) => format!("The library catalogue could not be read: {detail}"),
            Self::Identity(refusal) => refusal.reason(),
            Self::IdentityChanged => {
                "The ADF no longer verifies as the game that was checked; check it again.".into()
            }
            Self::ProfileNotFound => {
                "The Amiberry setup that was checked is no longer there.".into()
            }
            Self::Profile(reason) => reason.clone(),
            Self::OtherMedia(reason) => reason.clone(),
            Self::WrongMachine(model) => format!(
                "Your Amiberry profile is set up as '{model}'; an Amiga floppy game needs an ordinary Amiga model (chipset_compatible=A500, A1200, ...)."
            ),
            Self::KickstartNotReady(state) => format!(
                "Your Amiberry profile has no usable Kickstart ROM ({state:?}). Set kickstart_rom_file to your own ROM; EmuWiz never supplies one."
            ),
            Self::ContentMismatch => "This disk's contents do not match the catalogue entry it was identified as, so it was not started. Check the game again.".into(),
            Self::Changed => "Amiberry, its profile, the disk or the Kickstart ROM changed after the check. Check again.".into(),
            Self::Preflight(detail) => format!("Amiberry launch was refused: {detail}"),
            Self::Sandbox(detail) => format!("Amiberry was not started: {detail}"),
            Self::NotSingleFloppy(reason) => reason.clone(),
        }
    }
}

impl From<SafeLaunchSandboxError> for AmiberryAdfRefusal {
    fn from(error: SafeLaunchSandboxError) -> Self {
        Self::Sandbox(error.to_string())
    }
}

/// The reviewed facts one launch is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewedAmiberryAdfProfile {
    /// The existing Amiberry request: executable, the person's profile, the
    /// original disk and Kickstart, each with its captured identity.
    pub request: AmiberryLaunchRequest,
    /// The machine the launch runs: the profile's own settings with the
    /// selected disk in drive 0 (attached explicitly by this route).
    pub machine: AmigaMachineProfile,
    /// Whether the profile itself already named the selected disk.
    pub profile_names_disk: bool,
    seed: BTreeMap<String, String>,
    /// How `request.executable` is started (directly, or as `flatpak run`).
    program: AmiberryProgram,
}

impl ReviewedAmiberryAdfProfile {
    /// The scratch configuration text: the reviewed settings the route
    /// carries (see `amiberry_adf_keys.rs`), without any media line, plus
    /// a writable drive (the disk in it is the game's kept working copy).
    pub fn scratch_config(&self) -> String {
        self.scratch_config_with(&AmigaDisplaySettings::default())
    }

    /// [`Self::scratch_config`] with the person's saved display choices
    /// replacing the profile's own value for each choice that is set.
    pub fn scratch_config_with(&self, display: &AmigaDisplaySettings) -> String {
        let mut settings = self.seed.clone();
        for (key, value) in display.amiberry_settings() {
            settings.insert(key.into(), value.into());
        }
        let mut text = String::new();
        for (key, value) in &settings {
            text.push_str(&format!("{key}={value}\n"));
        }
        // The disk Amiberry is given is the game's kept working copy, never
        // the library original, and the game must be able to save onto it.
        // (Measured, Amiberry 8.5.0: a disk attached with `-0` is written in
        // place whatever this line says; `false` states what is meant and
        // stays right if a later Amiberry honours it.)
        text.push_str("floppy0wp=false\n");
        text
    }
}

#[path = "amiberry_adf_keys.rs"]
mod keys;
use keys::{KeyClass, classify, plain_value, setting_allowed};

fn is_adf(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("adf"))
}

/// Amiberry's own folder for profiles saved from its window
/// (`~/Amiberry/Configurations`) and the ROMs folder beside it.
const SAVED_PROFILES_FOLDER: &str = "Configurations";
const SAVED_ROMS_FOLDER: &str = "ROMs";

/// The Kickstart a profile names. A profile saved from Amiberry 8.5's own
/// window names it by file name alone (`kickstart_rom_file=kick34005.A500`),
/// which Amiberry looks up in its ROMs folder; that was refused as "not an
/// absolute path" (#753 acceptance at 151ae17a, amiberry-3). Only such a
/// profile, in `<folder>/Configurations`, has a bare name read as
/// `<folder>/ROMs/<name>`; anything else still needs an absolute path.
fn kickstart_path(
    settings: &BTreeMap<String, String>,
    profile: &Path,
) -> Result<PathBuf, AmiberryAdfRefusal> {
    let raw = settings
        .get("kickstart_rom_file")
        .map(String::as_str)
        .unwrap_or_default();
    let bare = !raw.is_empty()
        && !matches!(raw, "." | "..")
        && !raw.contains(['/', '"', '\\', ',', '$', '%', '~', ':', '\0'])
        && !raw.chars().any(char::is_control);
    let roms = profile
        .parent()
        .filter(|folder| {
            folder
                .file_name()
                .is_some_and(|name| name == SAVED_PROFILES_FOLDER)
        })
        .and_then(Path::parent)
        .map(|root| root.join(SAVED_ROMS_FOLDER));
    match roms {
        Some(roms) if bare => {
            let path = roms.join(raw);
            // The path goes into the scratch configuration as a literal.
            let mut literal = BTreeMap::new();
            literal.insert(
                "kickstart_rom_file".to_owned(),
                path.to_string_lossy().into_owned(),
            );
            exact_path(&literal, "kickstart_rom_file").map_err(AmiberryAdfRefusal::Profile)
        }
        _ => exact_path(settings, "kickstart_rom_file").map_err(AmiberryAdfRefusal::Profile),
    }
}

fn kickstart(
    settings: &BTreeMap<String, String>,
    profile: &Path,
) -> Result<AmiberryKickstartEvidence, AmiberryAdfRefusal> {
    if settings
        .get("kickstart_rom_file")
        .is_none_or(|value| value.is_empty())
    {
        return Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::NotConfigured,
        ));
    }
    let path = kickstart_path(settings, profile)?;
    let bound = match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(AmiberryAdfRefusal::KickstartNotReady(
                AmigaKickstartState::Missing,
            ));
        }
        _ => binding(&path)
            .map_err(|_| AmiberryAdfRefusal::KickstartNotReady(AmigaKickstartState::Unreadable))?,
    };
    Ok(AmiberryKickstartEvidence {
        path: Some(bound.path),
        state: AmigaKickstartState::PresentUnverified,
        hash_verified: false,
        identity: Some(bound.identity),
    })
}

/// The settings that reach the scratch configuration, by key class. Refuses
/// a value that would attach a file, and a carried value that is not a plain
/// setting word.
fn carried_settings(
    settings: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, AmiberryAdfRefusal> {
    let mut carried = BTreeMap::new();
    for (key, value) in settings {
        match classify(key) {
            None => {
                return Err(AmiberryAdfRefusal::Profile(format!(
                    "Profile setting '{key}' is not one Amiberry saves for a floppy setup."
                )));
            }
            Some(KeyClass::Media | KeyClass::Drop) => {}
            Some(KeyClass::MustBeEmpty) if value.is_empty() => {}
            Some(KeyClass::MustBeEmpty) => {
                return Err(AmiberryAdfRefusal::OtherMedia(format!(
                    "Your Amiberry profile sets {key}, which attaches another file. Clear it, or choose a simpler profile; EmuWiz does not change your profile."
                )));
            }
            Some(KeyClass::RomBoard) if value.is_empty() => {}
            Some(KeyClass::RomBoard) if value == ":ENABLED" => {
                carried.insert(key.clone(), value.clone());
            }
            Some(KeyClass::RomBoard) => {
                return Err(AmiberryAdfRefusal::OtherMedia(format!(
                    "Your Amiberry profile loads a ROM file for {key}. Choose a profile without extra board ROMs; EmuWiz does not change your profile."
                )));
            }
            Some(KeyClass::Kickstart) => {
                carried.insert(key.clone(), value.clone());
            }
            Some(KeyClass::Machine | KeyClass::Carry) if plain_value(value) => {
                carried.insert(key.clone(), value.clone());
            }
            Some(KeyClass::Machine | KeyClass::Carry) => {
                return Err(AmiberryAdfRefusal::Profile(format!(
                    "Profile setting '{key}' has a value EmuWiz cannot check ('{value}')."
                )));
            }
        }
    }
    Ok(carried)
}

/// Reviews one existing profile for one verified ADF. Reads only; never
/// writes the profile, the disk or the Kickstart.
pub fn review_amiberry_adf_profile(
    executable_path: &Path,
    profile: &Path,
    selected: &Path,
    identity: &AmigaAdfLaunchIdentity,
) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
    let program = AmiberryProgram {
        executable: executable_path.to_path_buf(),
        installation: LaunchInstallation::Native,
        flatpak_user_dir: None,
        flatpak_build: None,
    };
    review_for_key(&program, profile, selected, &identity.game_key)
}

/// [`review_amiberry_adf_profile`] for a launch key: a catalogue identity's
/// key, or the `unverified:` key of a "Try anyway" launch.
fn review_for_key(
    program: &AmiberryProgram,
    profile: &Path,
    selected: &Path,
    game_key: &str,
) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
    if !is_adf(selected) {
        return Err(AmiberryAdfRefusal::NotAdf);
    }
    let exe = executable(&program.executable).map_err(AmiberryAdfRefusal::Profile)?;
    let config = binding(profile).map_err(AmiberryAdfRefusal::Profile)?;
    // A disk reached through a library link is bound at its real file (the
    // canonical check is unchanged); the row stays the disk's path, so the
    // launch resolves it again and its kept disk goes by the library row.
    let mut content = super::linked_content::file_to_check(selected)
        .and_then(|real| binding(&real))
        .map_err(AmiberryAdfRefusal::Profile)?;
    content.path = selected.to_path_buf();
    let settings = settings_with(profile, setting_allowed, |key| {
        format!(
            "Profile setting '{key}' is outside Blue's reviewed Amiberry floppy subset (hard disks, CDs, includes, save states and scripts are refused). Use a simpler profile; EmuWiz will not rewrite it."
        )
    })
    .map_err(AmiberryAdfRefusal::Profile)?;
    let model = settings
        .get("chipset_compatible")
        .cloned()
        .ok_or_else(|| {
            AmiberryAdfRefusal::Profile(
                "Set chipset_compatible (for example A500) explicitly in your Amiberry profile, then check again.".into(),
            )
        })?;
    if !ORDINARY_MODELS.contains(&model.as_str()) {
        return Err(AmiberryAdfRefusal::WrongMachine(model));
    }
    let mut profile_names_disk = false;
    for slot in ["floppy0", "floppy1", "floppy2", "floppy3"] {
        if settings.get(slot).is_none_or(|value| value.is_empty()) {
            continue;
        }
        let named = (slot == "floppy0")
            .then(|| exact_path(&settings, slot).ok())
            .flatten();
        if named.as_deref() == Some(selected) {
            profile_names_disk = true;
            continue;
        }
        return Err(AmiberryAdfRefusal::OtherMedia(format!(
            "Your Amiberry profile already puts other media in {slot}. Choose a profile with no disks, or one whose floppy0 is this game; EmuWiz does not change media slots."
        )));
    }
    let mut seed = carried_settings(&settings)?;
    let kickstart = kickstart(&settings, profile)?;
    // The scratch session names the Kickstart by the path that was checked,
    // not by a name only Amiberry's own ROMs folder resolves.
    let named_by_file_name = settings
        .get("kickstart_rom_file")
        .is_some_and(|raw| !Path::new(raw).is_absolute());
    if named_by_file_name && let Some(path) = &kickstart.path {
        seed.insert(
            "kickstart_rom_file".to_owned(),
            path.to_string_lossy().into_owned(),
        );
    }
    let request = AmiberryLaunchRequest {
        executable: exe.path,
        profile: config.path,
        canonical_platform: "Amiga".into(),
        machine_model: model.clone(),
        selected_content: content.path.clone(),
        media_format: AmiberryMediaFormat::Adf,
        kickstart_evidence: kickstart.clone(),
        identity_evidence: game_key.to_owned(),
        content_identity: content.identity,
        profile_identity: config.identity,
        executable_identity: exe.identity,
        ipf_backend_available: false,
    };
    let machine = AmigaMachineProfile {
        machine_model: Some(model),
        kickstart_path: kickstart.path.clone(),
        floppy_mounts: vec![content.path],
        ..Default::default()
    };
    // The existing gate: identities captured above must still hold, and the
    // command planner must accept the identity, machine and Kickstart.
    let status = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: AMIGA_PLATFORM.into(),
        game_key: game_key.to_owned(),
    });
    preflight_amiberry_launch(&request, &status, &machine, &kickstart, false)
        .map_err(|error| AmiberryAdfRefusal::Preflight(error.detail))?;
    Ok(ReviewedAmiberryAdfProfile {
        request,
        machine,
        profile_names_disk,
        seed,
        program: program.clone(),
    })
}

/// Everything a click needs; `reviewed` was built from the same identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmiberryAdfLaunchRequest {
    pub reviewed: ReviewedAmiberryAdfProfile,
    pub profile_id: String,
    pub roots: AmigaProfileDiscoveryRoots,
    pub database_path: PathBuf,
    pub dat_sources_config: PathBuf,
    /// A "Try anyway" launch of a disk with no catalogue identity, after the
    /// person confirmed the system: bound to the disk's own bytes by the
    /// unverified lane's `unverified:` key, re-derived (with the single-floppy
    /// checks) at click time, offered only with the "game not identified"
    /// warning, and never recorded as identity. The catalogue is not read.
    pub unverified: bool,
}

/// Amiberry's own settings file. It holds Amiberry's preferences (window,
/// keys, folders), never an Amiga: it is not a profile to play a disk with.
const AMIBERRY_SETTINGS_FILE: &str = "amiberry.conf";

/// The profile files a launch may use: per-game `configs/*.uae`, the
/// profiles saved from Amiberry's own window, and a root `amiberry.uae`.
/// Not `amiberry.conf`: reviewed as a profile it was always refused, and its
/// refusal ("setting names must use their exact lowercase spelling") was shown
/// in place of the real profile's (#753 acceptance at 3e641d7c).
fn profile_configs(profile: &AmigaProfile) -> Vec<PathBuf> {
    let mut configs = profile.profile_paths.clone();
    configs.extend(profile.global_config_path.clone().filter(|path| {
        path.file_name()
            .is_none_or(|name| name != AMIBERRY_SETTINGS_FILE)
    }));
    configs.sort();
    configs.dedup();
    configs
}

fn native_executable(profile: &AmigaProfile) -> Result<PathBuf, AmiberryAdfRefusal> {
    let native: Vec<_> = profile
        .executable_candidates
        .iter()
        .filter(|exe| exe.installation_type != AmigaInstallationType::FlatpakUser)
        .collect();
    match native.as_slice() {
        [exe] => Ok(exe.path.clone()),
        [] => Err(AmiberryAdfRefusal::Profile(
            "No native Amiberry executable was found. EmuWiz does not install or download it."
                .into(),
        )),
        _ => Err(AmiberryAdfRefusal::Profile(
            "More than one Amiberry executable was found; Blue does not guess which one to use."
                .into(),
        )),
    }
}

/// The program one Amiberry installation is started with, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AmiberryProgram {
    /// `amiberry` itself, or the `flatpak` program for a Flatpak.
    executable: PathBuf,
    installation: LaunchInstallation,
    /// A per-user Flatpak only: the person's Flatpak folder, which the
    /// launch names to `flatpak` because its `HOME` and `XDG_DATA_HOME` are
    /// the private workspace.
    flatpak_user_dir: Option<PathBuf>,
    /// A Flatpak only: the installed build (what its `current/active` link
    /// names), so that an update between the check and the click is noticed.
    flatpak_build: Option<OsString>,
}

/// Where the `flatpak` program and system-wide Flatpaks are looked for:
/// `PATH` and `/var/lib`. Tests name their own folders.
fn flatpak_host() -> (Vec<PathBuf>, PathBuf) {
    #[cfg(test)]
    {
        if let Some(host) = TEST_FLATPAK_HOST.with(|host| host.borrow().clone()) {
            return host;
        }
    }
    (
        std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).take(64).collect())
            .unwrap_or_default(),
        PathBuf::from("/var/lib"),
    )
}

#[cfg(test)]
thread_local! {
    /// `(PATH folders, system data folder)` for this test's thread.
    pub(crate) static TEST_FLATPAK_HOST: std::cell::RefCell<Option<(Vec<PathBuf>, PathBuf)>> =
        const { std::cell::RefCell::new(None) };
}

fn known_install_roots(roots: &AmigaProfileDiscoveryRoots) -> KnownInstallRoots {
    let (path_dirs, system_data) = flatpak_host();
    KnownInstallRoots {
        home: roots.home.clone(),
        user_data: roots.xdg_data_home.clone(),
        system_data,
        path_dirs,
    }
}

/// Whether Amiberry's Flatpak is installed, for this person or system-wide.
/// Names and `stat` only; nothing is started.
fn flatpak_installed(roots: &AmigaProfileDiscoveryRoots) -> bool {
    !discover_flatpaks(&AMIBERRY_FLATPAK, &known_install_roots(roots)).is_empty()
}

/// Amiberry's Flatpak as a program: the `flatpak` binary, the application id
/// and, for a per-user installation, the person's Flatpak folder.
fn flatpak_program(
    roots: &AmigaProfileDiscoveryRoots,
) -> Result<AmiberryProgram, AmiberryAdfRefusal> {
    let known = known_install_roots(roots);
    let found = discover_flatpaks(&AMIBERRY_FLATPAK, &known);
    if found.is_empty() {
        return Err(AmiberryAdfRefusal::Profile(
            "These Amiberry settings belong to its Flatpak, but the Amiberry Flatpak is not installed. Install Amiberry, then check again.".into(),
        ));
    }
    // `flatpak run` prefers a person's own installation to a system-wide one.
    let per_user = found
        .iter()
        .any(|flatpak| flatpak.scope == FlatpakScope::User);
    let executable = flatpak_binary(&known)
        .and_then(|binary| std::fs::canonicalize(binary).ok())
        .ok_or_else(|| {
            AmiberryAdfRefusal::Profile(
                "Amiberry is installed as a Flatpak, but the flatpak program itself was not found. Install Flatpak, then check again.".into(),
            )
        })?;
    let installation = LaunchInstallation::flatpak(AMIBERRY_FLATPAK_APP_ID)
        .map_err(|error| AmiberryAdfRefusal::Profile(error.to_string()))?;
    let flatpak_folder = if per_user {
        known.user_data.join("flatpak")
    } else {
        known.system_data.join("flatpak")
    };
    let flatpak_build = std::fs::read_link(
        flatpak_folder
            .join("app")
            .join(AMIBERRY_FLATPAK_APP_ID)
            .join("current/active"),
    )
    .ok()
    .map(PathBuf::into_os_string);
    Ok(AmiberryProgram {
        executable,
        installation,
        flatpak_user_dir: per_user.then_some(flatpak_folder),
        flatpak_build,
    })
}

/// The program `profile`'s installation is started with: the Flatpak for the
/// Flatpak's own settings folder, otherwise the one native executable.
fn amiberry_program(
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
) -> Result<AmiberryProgram, AmiberryAdfRefusal> {
    if profile.installation_type == AmigaInstallationType::FlatpakUser {
        // Another Amiberry chosen in Emulator Setup is never replaced by the
        // Flatpak.
        if !crate::emulator_install_choice::allows_flatpak("Amiberry", AMIBERRY_FLATPAK_APP_ID) {
            return Err(AmiberryAdfRefusal::Profile(
                "You chose another copy of Amiberry, so EmuWiz will not start its Flatpak.".into(),
            ));
        }
        return flatpak_program(roots);
    }
    Ok(AmiberryProgram {
        executable: native_executable(profile)?,
        installation: LaunchInstallation::Native,
        flatpak_user_dir: None,
        flatpak_build: None,
    })
}

/// Whether an Amiberry installation has a program this route could start: a
/// native executable, or for the Flatpak's own settings folder the installed
/// Flatpak. An installation without one is not listed for floppy games.
#[must_use]
pub fn amiberry_adf_program_present(
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
) -> bool {
    if profile.installation_type == AmigaInstallationType::FlatpakUser {
        flatpak_installed(roots)
            && crate::emulator_install_choice::allows_flatpak("Amiberry", AMIBERRY_FLATPAK_APP_ID)
    } else {
        !profile.executable_candidates.is_empty()
    }
}

fn usable_profile(profile: &AmigaProfile) -> Result<(), AmiberryAdfRefusal> {
    if profile.emulator != AmigaEmulatorKind::Amiberry || !profile.eligible {
        return Err(AmiberryAdfRefusal::ProfileNotFound);
    }
    Ok(())
}

/// Reviews every profile file of one discovered Amiberry installation and
/// picks the one this disk uses: the single profile naming this disk, else
/// the single reviewable profile. Several candidates are refused, never
/// guessed between.
pub fn select_amiberry_adf_profile(
    identity: &AmigaAdfLaunchIdentity,
    content: &Path,
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
    select_for_key(&identity.game_key, content, profile, roots)
}

fn select_for_key(
    game_key: &str,
    content: &Path,
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
    usable_profile(profile)?;
    let program = amiberry_program(profile, roots)?;
    let configs = profile_configs(profile);
    if configs.is_empty() {
        return Err(AmiberryAdfRefusal::Profile(
            "No Amiberry .uae profile was found. In Amiberry, set up an ordinary Amiga with your Kickstart and save it as a configuration, then check again.".into(),
        ));
    }
    let mut reviewed = Vec::new();
    let mut refusals = Vec::new();
    for config in &configs {
        match review_for_key(&program, config, content, game_key) {
            Ok(value) => reviewed.push(value),
            Err(refusal) => refusals.push(refusal),
        }
    }
    let naming: Vec<_> = reviewed.iter().filter(|r| r.profile_names_disk).collect();
    if let [one] = naming.as_slice() {
        return Ok((*one).clone());
    }
    if naming.is_empty() && reviewed.len() == 1 {
        return Ok(reviewed.remove(0));
    }
    if !reviewed.is_empty() {
        return Err(AmiberryAdfRefusal::Profile(
            "Several Amiberry profiles could run this disk; keep one, or set floppy0 to this game in the one to use, then check again.".into(),
        ));
    }
    // A Kickstart step is reported as such, so it shows as a firmware blocker.
    Err(refusals
        .iter()
        .find(|r| matches!(r, AmiberryAdfRefusal::KickstartNotReady(_)))
        .cloned()
        .unwrap_or_else(|| refusals.remove(0)))
}

/// Builds the offer for one discovered Amiberry installation.
pub fn build_amiberry_adf_request(
    identity: &AmigaAdfLaunchIdentity,
    content: &Path,
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
    database_path: PathBuf,
    dat_sources_config: PathBuf,
) -> Result<AmiberryAdfLaunchRequest, AmiberryAdfRefusal> {
    Ok(AmiberryAdfLaunchRequest {
        reviewed: select_amiberry_adf_profile(identity, content, profile, roots)?,
        profile_id: profile.profile_id.clone(),
        roots: roots.clone(),
        database_path,
        dat_sources_config,
        unverified: false,
    })
}

/// The offer for "Try anyway" on an ADF with no catalogue identity, once the
/// unverified lane has settled it as Amiga under `game_key` (the person
/// confirmed the system). The same profile review and launch as a verified
/// disk, bound to the disk's own bytes. Reads the disk and the profile only;
/// nothing is written and no identity is recorded.
pub fn build_unverified_amiberry_adf_request(
    content: &Path,
    game_key: &str,
    profile: &AmigaProfile,
    roots: &AmigaProfileDiscoveryRoots,
) -> Result<AmiberryAdfLaunchRequest, AmiberryAdfRefusal> {
    let key = unverified_adf_key(content)?;
    if key.game_key != game_key {
        return Err(AmiberryAdfRefusal::Changed);
    }
    Ok(AmiberryAdfLaunchRequest {
        reviewed: select_for_key(&key.game_key, content, profile, roots)?,
        profile_id: profile.profile_id.clone(),
        roots: roots.clone(),
        database_path: PathBuf::new(),
        dat_sources_config: PathBuf::new(),
        unverified: true,
    })
}

/// What a launch is bound to at click time: its key, and the digest the
/// private copy must hash to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdfLaunchKey {
    game_key: String,
    algorithm: String,
    value: String,
}

impl From<&AmigaAdfLaunchIdentity> for AdfLaunchKey {
    fn from(identity: &AmigaAdfLaunchIdentity) -> Self {
        Self {
            game_key: identity.game_key.clone(),
            algorithm: identity.matched_algorithm.clone(),
            value: identity.matched_value.clone(),
        }
    }
}

type Identify<'a> = dyn Fn(&Path) -> Result<AdfLaunchKey, AmiberryAdfRefusal> + 'a;

/// A "Try anyway" disk's key, read now: the unverified lane's `unverified:`
/// content key and the whole disk's SHA-256 from one handle, and the same
/// single-floppy facts FS-UAE's local-media route requires (standard size,
/// AmigaDOS structure, nothing suggesting a multi-disk set) agreeing on that
/// SHA-256. Never an identity; the catalogue is not read.
pub(crate) fn unverified_adf_key(path: &Path) -> Result<AdfLaunchKey, AmiberryAdfRefusal> {
    use std::io::{Read, Seek, SeekFrom};
    if !is_adf(path) {
        return Err(AmiberryAdfRefusal::NotAdf);
    }
    let unreadable = || {
        AmiberryAdfRefusal::NotSingleFloppy(
            "This disk could not be read as a single Amiga floppy image, so it was not started."
                .into(),
        )
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| unreadable())?;
    let game_key = crate::launch::unverified_media::platform_media_key_of_open_file(
        &mut file,
        path,
        AMIGA_PLATFORM,
    )
    .filter(|key| crate::launch::unverified_media::is_unverified_key(key))
    .ok_or_else(unreadable)?;
    file.seek(SeekFrom::Start(0)).map_err(|_| unreadable())?;
    let mut bytes = Vec::new();
    file.take(MAX_ADF_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ADF_BYTES {
        return Err(unreadable());
    }
    let sha256: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let media =
        crate::launch::fsuae_adf_local::local_adf_media(path).map_err(|error| match error {
            crate::launch::fsuae_adf::FsUaeAdfLaunchError::NotAdf => AmiberryAdfRefusal::NotAdf,
            other => AmiberryAdfRefusal::NotSingleFloppy(other.reason()),
        })?;
    if media.sha256 != sha256 {
        return Err(AmiberryAdfRefusal::Changed);
    }
    Ok(AdfLaunchKey {
        game_key,
        algorithm: "sha256".into(),
        value: sha256,
    })
}

/// Fresh click-time validation against an open catalogue database: the same
/// DAT identity, the same installation and an identical profile review.
pub fn preflight_amiberry_adf(
    request: &AmiberryAdfLaunchRequest,
    database: &Database,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
    preflight_with_identity(request, &click_identity(request, database, catalogues))
        .map(|(reviewed, _)| reviewed)
}

/// The click-time decision for `request`: the catalogue for a verified disk,
/// the disk's own bytes for a "Try anyway" one.
fn click_identity<'a>(
    request: &AmiberryAdfLaunchRequest,
    database: &'a Database,
    catalogues: &'a HashMap<String, ConfiguredCatalogue>,
) -> Box<Identify<'a>> {
    if request.unverified {
        Box::new(unverified_adf_key)
    } else {
        let catalogue = catalogue_identity(database, catalogues);
        Box::new(move |path| catalogue(path).map(|identity| AdfLaunchKey::from(&identity)))
    }
}

/// The production identity decision: the catalogue database, at click time.
fn catalogue_identity<'a>(
    database: &'a Database,
    catalogues: &'a HashMap<String, ConfiguredCatalogue>,
) -> impl Fn(&Path) -> Result<AmigaAdfLaunchIdentity, AmiberryAdfRefusal> + 'a {
    move |path| {
        database
            .amiga_adf_launch_identity(path, catalogues)
            .map_err(|error| AmiberryAdfRefusal::Database(error.to_string()))?
            .map_err(AmiberryAdfRefusal::Identity)
    }
}

/// [`preflight_amiberry_adf`], also returning the catalogue identity it
/// re-derived (whose digest the launched copy must match).
fn preflight_with_identity(
    request: &AmiberryAdfLaunchRequest,
    identify: &Identify<'_>,
) -> Result<(ReviewedAmiberryAdfProfile, AdfLaunchKey), AmiberryAdfRefusal> {
    let offered = &request.reviewed.request;
    if !is_adf(&offered.selected_content) {
        return Err(AmiberryAdfRefusal::NotAdf);
    }
    // A "Try anyway" offer only ever carries an `unverified:` key, and a
    // verified one never does: neither can stand in for the other.
    if request.unverified
        != crate::launch::unverified_media::is_unverified_key(&offered.identity_evidence)
    {
        return Err(AmiberryAdfRefusal::Changed);
    }
    let identity = identify(&offered.selected_content)?;
    if identity.game_key != offered.identity_evidence {
        return Err(if request.unverified {
            AmiberryAdfRefusal::Changed
        } else {
            AmiberryAdfRefusal::IdentityChanged
        });
    }
    let discovery = discover_amiga_profiles(&request.roots);
    let profile = discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == request.profile_id)
        .ok_or(AmiberryAdfRefusal::ProfileNotFound)?;
    usable_profile(profile)?;
    // The same program started the same way: for a Flatpak that includes
    // the installed build and whose installation it is.
    let program = amiberry_program(profile, &request.roots)?;
    if program != request.reviewed.program
        || program.executable != offered.executable
        || !profile_configs(profile).contains(&offered.profile)
    {
        return Err(AmiberryAdfRefusal::Changed);
    }
    let current = review_for_key(
        &program,
        &offered.profile,
        &offered.selected_content,
        &identity.game_key,
    )
    .map_err(|refusal| match refusal {
        AmiberryAdfRefusal::Preflight(_) => AmiberryAdfRefusal::Changed,
        other => other,
    })?;
    if current != request.reviewed {
        return Err(AmiberryAdfRefusal::Changed);
    }
    Ok((current, identity))
}

/// Largest ADF the digest check reads (an HD disk is 1,802,240 bytes).
const MAX_ADF_BYTES: u64 = 4 * 1024 * 1024;

/// Whether `bytes` hash to the catalogue value with the catalogue's own
/// algorithm (the pattern of Hatari's `dat_digest_matches`). An unknown
/// algorithm or an empty value never matches.
fn dat_digest_matches(bytes: &[u8], algorithm: &str, expected: &str) -> bool {
    fn hex(digest: &[u8]) -> String {
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
    let normalised = algorithm
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    let actual = match normalised.as_str() {
        "sha256" => hex(&Sha256::digest(bytes)),
        "sha1" => hex(&<sha1::Sha1 as sha1::Digest>::digest(bytes)),
        "md5" => hex(&<md5::Md5 as md5::Digest>::digest(bytes)),
        _ => return false,
    };
    !expected.trim().is_empty() && actual.eq_ignore_ascii_case(expected.trim())
}

/// The library's identity trusts its scan record (size and time); the bytes
/// Amiberry is about to start are hashed here and must equal the catalogue
/// entry the disk was verified as.
fn launched_copy_matches(copy: &Path, identity: &AdfLaunchKey) -> Result<(), AmiberryAdfRefusal> {
    use std::io::Read;
    let file = crate::launch::process_spawn::open_regular_file_nonblocking(copy)
        .map_err(|error| AmiberryAdfRefusal::Sandbox(error.to_string()))?;
    let mut bytes = Vec::new();
    file.take(MAX_ADF_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| AmiberryAdfRefusal::Sandbox(error.to_string()))?;
    if bytes.len() as u64 > MAX_ADF_BYTES
        || !dat_digest_matches(&bytes, &identity.algorithm, &identity.value)
    {
        return Err(AmiberryAdfRefusal::ContentMismatch);
    }
    Ok(())
}

/// The running session. The sandbox removes the private workspace after a
/// clean exit (a failed one is kept briefly for diagnosis).
pub struct LaunchedAmiberryAdf {
    pub process: SandboxedProcess,
    pub workspace: PathBuf,
}

fn write_seed(directory: &Path, text: &str) -> Result<PathBuf, AmiberryAdfRefusal> {
    let path = directory.join(SCRATCH_CONFIG);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| AmiberryAdfRefusal::Sandbox(error.to_string()))?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| AmiberryAdfRefusal::Sandbox(error.to_string()))?;
    Ok(path)
}

/// The whole click-time path with an explicit sandbox root (tests use a
/// private one). Nothing is trusted from the offer except as the expected
/// value every fresh check must equal.
pub fn launch_amiberry_adf_with(
    request: &AmiberryAdfLaunchRequest,
    database: &Database,
    catalogues: &HashMap<String, ConfiguredCatalogue>,
    display: &AmigaDisplaySettings,
    open_manager: impl FnOnce() -> Result<
        (
            SandboxManager,
            crate::launch::safe_launch_sandbox::CleanupReport,
        ),
        SafeLaunchSandboxError,
    >,
) -> Result<LaunchedAmiberryAdf, AmiberryAdfRefusal> {
    launch_for_key(
        request,
        &*click_identity(request, database, catalogues),
        display,
        open_manager,
    )
}

/// [`launch_amiberry_adf_with`] with the click-time identity decision as a
/// parameter. Production passes the catalogue recheck; tests can stand in
/// for saved evidence that could not see a swap (for example on a
/// filesystem that synthesizes ctime from mtime), to prove the digest of the
/// launched copy still refuses it.
#[cfg(test)]
pub(crate) fn launch_amiberry_adf_identified(
    request: &AmiberryAdfLaunchRequest,
    identify: &dyn Fn(&Path) -> Result<AmigaAdfLaunchIdentity, AmiberryAdfRefusal>,
    display: &AmigaDisplaySettings,
    open_manager: impl FnOnce() -> Result<
        (
            SandboxManager,
            crate::launch::safe_launch_sandbox::CleanupReport,
        ),
        SafeLaunchSandboxError,
    >,
) -> Result<LaunchedAmiberryAdf, AmiberryAdfRefusal> {
    launch_for_key(
        request,
        &|path: &Path| identify(path).map(|identity| AdfLaunchKey::from(&identity)),
        display,
        open_manager,
    )
}

/// What a Flatpak Amiberry must be able to see for one session (measured
/// 2026-12-05, see the module text): the scratch configuration and the
/// Kickstart read-only, the kept disk's real file read-write, and the folder
/// holding the private link it is handed read-only. Never the library
/// original, the person's profile or a whole home folder. Native launches
/// ignore the plan.
fn flatpak_visibility(
    scratch_config: &Path,
    kickstart: Option<&Path>,
    kept_disk: Option<&Path>,
    handed_disk: &Path,
) -> VisibilityPlan {
    let mut plan = VisibilityPlan::new();
    plan.read_only(scratch_config, "the launch's own Amiberry configuration");
    if let Some(kickstart) = kickstart {
        plan.read_only(kickstart, "the person's Kickstart ROM");
    }
    if let Some(kept_disk) = kept_disk {
        plan.read_write(kept_disk, "the game's kept disk, which the game saves onto");
    }
    if let Some(folder) = handed_disk.parent() {
        plan.read_only(folder, "the private link to the kept disk");
    }
    plan
}

/// The one launch path, verified or "Try anyway": the display choices reach
/// the scratch configuration here for both.
pub(crate) fn launch_for_key(
    request: &AmiberryAdfLaunchRequest,
    identify: &Identify<'_>,
    display: &AmigaDisplaySettings,
    open_manager: impl FnOnce() -> Result<
        (
            SandboxManager,
            crate::launch::safe_launch_sandbox::CleanupReport,
        ),
        SafeLaunchSandboxError,
    >,
) -> Result<LaunchedAmiberryAdf, AmiberryAdfRefusal> {
    let (reviewed, _) = preflight_with_identity(request, identify)?;
    // A private (0700) folder only this launch knows; the sandbox copies the
    // seed into the workspace and binds its hash before anything runs.
    let seed_directory = tempfile::Builder::new()
        .prefix("emuwiz-amiberry-seed-")
        .tempdir()
        .map_err(|error| AmiberryAdfRefusal::Sandbox(error.to_string()))?;
    let config = reviewed.scratch_config_with(display);
    let seed = write_seed(seed_directory.path(), &config)?;
    let plan = plan_sandbox(
        SAFETY,
        &[MediaMember {
            source: reviewed.request.selected_content.clone(),
            role: MediaRole::PrimaryMedia,
            kind: MediaKind::Floppy,
            suffix: "adf".into(),
        }],
        ProfileSeed::KnownProfile {
            source: seed,
            scratch_relative: SCRATCH_CONFIG.into(),
        },
    )?;
    let expected: [u8; 32] = Sha256::digest(config.as_bytes()).into();
    if plan.sources().last().map(|source| source.sha256) != Some(expected) {
        return Err(AmiberryAdfRefusal::Changed);
    }
    let (manager, _cleanup) = open_manager()?;
    let mut prepared = manager.prepare(&plan)?;
    // Recheck after the copy: the disk copied must be the disk reviewed.
    let (again, identity) = preflight_with_identity(request, identify)?;
    if again != reviewed {
        return Err(AmiberryAdfRefusal::Changed);
    }
    let disk = prepared
        .mappings()
        .iter()
        .find(|mapping| mapping.role == MediaRole::PrimaryMedia)
        .map(|mapping| mapping.scratch_path.clone())
        .ok_or_else(|| AmiberryAdfRefusal::Sandbox("the private disk copy is missing".into()))?;
    // The bytes that will run are the bytes the catalogue names.
    launched_copy_matches(&disk, &identity)?;
    // Amiberry is given the game's kept working copy, linked or not (owner
    // instructions 8 and 10, 2026-12-05): what the game saves is there next
    // time and the library original is never written. The check above ran
    // on the original's bytes.
    prepared.use_persistent_copies(&manager.disk_copies()?, "Amiberry")?;
    let disk = prepared
        .mappings()
        .iter()
        .find(|mapping| mapping.role == MediaRole::PrimaryMedia)
        .map(|mapping| mapping.scratch_path.clone())
        .ok_or_else(|| AmiberryAdfRefusal::Sandbox("the private disk copy is missing".into()))?;
    let mut arguments = prepared.config_arguments();
    arguments.push(OsString::from(AMIBERRY_DRIVE0_FLAG));
    arguments.push(disk.clone().into_os_string());
    arguments.push(OsString::from(AMIBERRY_NO_GUI_FLAG));
    let workspace = prepared.workspace_path().to_path_buf();
    // A Flatpak is shown exactly what this one session needs and nothing
    // else of the person's; a native Amiberry's arguments are unchanged.
    let kept_disk = prepared
        .mappings()
        .iter()
        .find(|mapping| mapping.role == MediaRole::PrimaryMedia)
        .and_then(|mapping| mapping.kept_disk.clone());
    let visibility = flatpak_visibility(
        &workspace.join("config").join(SCRATCH_CONFIG),
        reviewed.request.kickstart_evidence.path.as_deref(),
        kept_disk.as_deref(),
        &disk,
    );
    let arguments = reviewed
        .program
        .installation
        .wrap_arguments(&visibility, arguments)
        .map_err(|error| {
            AmiberryAdfRefusal::Sandbox(format!(
                "Amiberry's Flatpak cannot be given this game: {error}"
            ))
        })?;
    let environment: Vec<(OsString, OsString)> = reviewed
        .program
        .flatpak_user_dir
        .iter()
        .map(|folder| {
            (
                OsString::from(FLATPAK_USER_DIR),
                folder.clone().into_os_string(),
            )
        })
        .collect();
    let process = prepared.spawn_with_environment(
        PreparedProcessCommand {
            executable: reviewed.request.executable.clone(),
            arguments,
            working_directory: None,
        },
        &environment,
    )?;
    // The sandbox revalidates the seed source until spawn; only now is the
    // private seed folder no longer needed.
    drop(seed_directory);
    Ok(LaunchedAmiberryAdf { process, workspace })
}

/// Opens the catalogue read-only and the default sandbox root, reads the
/// saved Amiga display choices (Blue's settings), then runs
/// [`launch_amiberry_adf_with`].
pub fn preflight_and_launch_amiberry_adf(
    request: &AmiberryAdfLaunchRequest,
) -> Result<LaunchedAmiberryAdf, AmiberryAdfRefusal> {
    // "Try anyway" never opens the catalogue: there is nothing in it for
    // this disk, and nothing is recorded.
    if request.unverified {
        return launch_for_key(
            request,
            &unverified_adf_key,
            &load_saved_amiga_display(),
            SandboxManager::from_environment,
        );
    }
    let database = Database::open_read_only(&request.database_path)
        .map_err(|error| AmiberryAdfRefusal::Database(error.to_string()))?;
    let catalogues =
        crate::dat::configured_catalogues::load_configured_catalogues(&request.dat_sources_config);
    launch_amiberry_adf_with(
        request,
        &database,
        &catalogues,
        &load_saved_amiga_display(),
        SandboxManager::from_environment,
    )
}

#[cfg(test)]
#[path = "amiberry_adf_tests.rs"]
mod tests;
