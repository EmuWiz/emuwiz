//! Pure argv planning for already-verified WHDLoad packages.
//!
//! The planner deliberately does not parse a slave, discover a package, infer
//! a machine, or manufacture memory/Kickstart settings. Those facts arrive
//! from the existing identity/profile/readiness stack.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::identity_source::whdload::ParsedWHDLoadSlave;
use crate::launch::planning::CanonicalIdentityStatus;
use crate::launch::readiness::{LaunchBlocker, LaunchBlockerKind, LaunchReadiness};
use crate::patch_manager::{AmigaEmulatorKind, AmigaKickstartState};

pub const AMIGA_PLATFORM_ID: &str = "Amiga";

/// EmuWiz currently launches plain emulator binaries, not FS-UAE Launcher.
/// No version string or accepted CLI key proves a WHDLoad bootstrap consumer.
pub const WHDLOAD_TRAINER_RUNTIME_UNSUPPORTED: &str = "WHDLoad trainer launch unsupported through direct emulator argv: FS-UAE requires the authorized EmuWiz boot sequence; Amiberry CUSTOM launch has not been verified.";

pub fn whdload_trainer_runtime_support(emulator: AmigaEmulatorKind) -> &'static str {
    match emulator {
        AmigaEmulatorKind::FsUae => {
            "FS-UAE: saved CUSTOM values are supported only through the authorized EmuWiz WHDLoad boot sequence; gameplay NOT CONFIRMED."
        }
        AmigaEmulatorKind::Amiberry => {
            "Amiberry: CUSTOM trainer launch unsupported; no verified option channel is integrated."
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhdloadPackageFormat {
    Lha,
    /// An installed (extracted) WHDLoad game folder holding the selected host
    /// slave directly. Saved choices can be inspected, but the authorized boot
    /// adapter currently supports only LHA/LZH packages, so activation is refused.
    InstalledDirectory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWHDLoadTarget {
    pub package_path: PathBuf,
    pub format: WhdloadPackageFormat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedWHDLoadSlave {
    /// Exact bytes from the identity-bound slave inspection.
    pub sha256: String,
    /// The exact selected artifact path for loose-install provenance.
    pub artifact_path: PathBuf,
    /// The exact slave basename passed to FS-UAE's WHDLoad bridge.
    pub name: String,
    pub parsed: ParsedWHDLoadSlave,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WHDLoadProfileInput {
    pub emulator: AmigaEmulatorKind,
    pub profile_id: String,
    pub executable: Option<PathBuf>,
    pub configuration: Option<PathBuf>,
    pub candidate_count: usize,
    pub eligible: bool,
    pub kickstart: AmigaKickstartState,
    pub verified_identity: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WHDLoadLaunchInput {
    #[cfg(target_os = "linux")]
    pub boot: Result<super::fsuae_whdload_boot::BootApproval, String>,
    pub identity: CanonicalIdentityStatus,
    pub target: Option<VerifiedWHDLoadTarget>,
    pub slave: Option<SelectedWHDLoadSlave>,
    pub profile: WHDLoadProfileInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WHDLoadRequirements {
    pub base_memory_bytes: u32,
    /// Raw ws_ExpMem bits, including the signed optional-size encoding.
    /// Historical field name retained; no allocation policy is inferred.
    pub expanded_memory_flag: Option<u32>,
    pub kickstart_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaWHDLoadCommand {
    pub emulator: AmigaEmulatorKind,
    /// FS-UAE requires private boot preparation, never a raw archive argv.
    pub boot_request: Option<Box<WHDLoadLaunchInput>>,
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub working_directory: Option<PathBuf>,
    pub preview: String,
    pub profile_id: String,
    pub profile_configuration: PathBuf,
    pub target: PathBuf,
    pub target_format: WhdloadPackageFormat,
    pub selected_slave: String,
    pub slave: ParsedWHDLoadSlave,
    pub requirements: WHDLoadRequirements,
    /// Saved trainer options this command carries. The canonical preflight
    /// re-proves them (slave and option-file hashes, exact argv) whenever
    /// present, so no launch path can spawn them unchecked.
    pub trainer: Option<WhdloadLaunchTrainer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmigaWHDLoadCommandPlan {
    pub command: Option<AmigaWHDLoadCommand>,
    pub blockers: Vec<LaunchBlocker>,
    pub readiness: LaunchReadiness,
}

fn blocker(kind: LaunchBlockerKind, detail: impl Into<String>) -> LaunchBlocker {
    LaunchBlocker::new(kind, detail)
}

/// Said for every check that fails because the game is not identified, so one
/// cause is one sentence.
pub(super) const NOT_IDENTIFIED: &str = "EmuWiz has not identified this game for certain, so it \
     cannot tell which start-up file belongs to it. Identify the game first, then press Play again.";

/// Said for every check that fails because no single emulator program is known.
pub(super) fn no_program(emulator: AmigaEmulatorKind) -> String {
    let name = emulator_name(emulator);
    format!(
        "EmuWiz could not settle on one {name} program: none was found, or more than one. Install \
         {name}, or keep only the one you use, then press Play again."
    )
}

/// Said for every check that fails because FS-UAE has no settings file.
pub(super) const NO_FSUAE_SETTINGS: &str = "FS-UAE has no readable fs-uae.conf to start with. \
     Launcher.ini holds the FS-UAE Launcher's own settings and is never used. Save an fs-uae.conf \
     from FS-UAE (with your Amiga model and Kickstart), then press Play again.";

pub(super) const NO_PACKAGE: &str = "EmuWiz has no checked game file to start. Check that the \
     drive the game is on is connected, then open the game again.";

fn emulator_name(emulator: AmigaEmulatorKind) -> &'static str {
    match emulator {
        AmigaEmulatorKind::FsUae => "FS-UAE",
        AmigaEmulatorKind::Amiberry => "Amiberry",
    }
}

/// Why a WHDLoad game does not start, for the player: each reason once, one
/// per line when there are several.
pub(super) fn blocked_message(blockers: &[LaunchBlocker]) -> String {
    let mut reasons: Vec<&str> = Vec::new();
    for blocker in blockers {
        let reason = blocker.detail.as_str();
        #[cfg(target_os = "linux")]
        let reason = reason
            .strip_prefix(super::fsuae_whdload_boot::REFUSED)
            .unwrap_or(reason);
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    match reasons.as_slice() {
        [] => "WHDLoad launch blocked: EmuWiz has no reason on record. Open the game again, then \
               press Play."
            .into(),
        [only] => format!("WHDLoad launch blocked: {only}"),
        several => format!("WHDLoad launch blocked:\n- {}", several.join("\n- ")),
    }
}

fn common_blockers(input: &WHDLoadLaunchInput, emulator: AmigaEmulatorKind) -> Vec<LaunchBlocker> {
    let mut blockers = Vec::new();
    match &input.identity {
        CanonicalIdentityStatus::Resolved(identity)
            if identity.platform_id == AMIGA_PLATFORM_ID => {}
        CanonicalIdentityStatus::Resolved(identity) => blockers.push(blocker(
            LaunchBlockerKind::AmiberryPlatformMismatch,
            format!(
                "This file was identified as a game for {}, not for the Amiga. Choose an emulator \
                 for that system.",
                identity.platform_id
            ),
        )),
        CanonicalIdentityStatus::Unknown => blockers.push(blocker(
            LaunchBlockerKind::IdentityUnresolved,
            NOT_IDENTIFIED,
        )),
        CanonicalIdentityStatus::Conflicting => blockers.push(blocker(
            LaunchBlockerKind::IdentityConflict,
            "This file matches more than one game, so EmuWiz cannot tell which one to start. Settle \
             which game it is first, then press Play again.",
        )),
    }
    if input.profile.emulator != emulator {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadProfileMissing,
            format!(
                "The settings found belong to another Amiga emulator, not to {}. Choose the \
                 emulator for this game again.",
                emulator_name(emulator)
            ),
        ));
    }
    if input.profile.candidate_count != 1 {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadProfileAmbiguous,
            format!(
                "EmuWiz found {} sets of {} settings and needs exactly one, so that it never \
                 guesses. Keep only the one you use, then press Play again.",
                input.profile.candidate_count,
                emulator_name(emulator)
            ),
        ));
    }
    if !input.profile.eligible {
        blockers.push(blocker(
            LaunchBlockerKind::ProfileIneligible,
            format!(
                "The {} settings folder is missing or cannot be used safely. Start {} once by \
                 itself so that it makes its folder, then press Play again.",
                emulator_name(emulator),
                emulator_name(emulator)
            ),
        ));
    }
    if input.profile.verified_identity.trim().is_empty() {
        blockers.push(blocker(
            LaunchBlockerKind::IdentityUnresolved,
            NOT_IDENTIFIED,
        ));
    }
    if input.profile.executable.is_none() {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadExecutableMissing,
            no_program(emulator),
        ));
    }
    // A configuration is passed positionally, so it must be an absolute
    // path that can never be read as an option.
    if input
        .profile
        .configuration
        .as_ref()
        .is_none_or(|configuration| !configuration.is_absolute())
    {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadProfileMissing,
            match input.profile.emulator {
                AmigaEmulatorKind::FsUae => NO_FSUAE_SETTINGS,
                AmigaEmulatorKind::Amiberry => {
                    "Amiberry has no settings file EmuWiz can start with. Start Amiberry once and \
                     save its settings, then press Play again."
                }
            },
        ));
    }
    // No Kickstart setting is asked for. FS-UAE is started with the one in the
    // player's start-up set, which has its own check; Amiberry finds its own
    // by content, which `amiberry_whdload_helpers` checks.
    let Some(target) = input.target.as_ref() else {
        blockers.push(blocker(LaunchBlockerKind::WhdloadTargetMissing, NO_PACKAGE));
        return blockers;
    };
    if !target.package_path.is_absolute() || target.package_path.as_os_str().is_empty() {
        blockers.push(blocker(LaunchBlockerKind::WhdloadTargetMissing, NO_PACKAGE));
    }
    match (target.format, emulator) {
        (WhdloadPackageFormat::Lha, _)
        | (WhdloadPackageFormat::InstalledDirectory, AmigaEmulatorKind::FsUae) => {}
        (WhdloadPackageFormat::InstalledDirectory, AmigaEmulatorKind::Amiberry) => {
            blockers.push(blocker(
                LaunchBlockerKind::WhdloadTargetUnsupported,
                "EmuWiz starts Amiberry with packed WHDLoad games (.lha or .lzh) only, and this one is \
                 an unpacked folder. Use the packed version of this game.",
            ))
        }
    }
    let Some(slave) = input.slave.as_ref() else {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadSlaveMissing,
            "EmuWiz found no start-up file (.slave) for this game, so it may be incomplete. Try another \
             copy of the game.",
        ));
        return blockers;
    };
    if slave.name.trim().is_empty()
        || slave.name.contains('/')
        || slave.name.contains('\\')
        || !slave.artifact_path.is_absolute()
    {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadSlaveNotBound,
            "The start-up file (.slave) EmuWiz knows for this game is not where it should be. Open the \
             game again, then press Play.",
        ));
    }
    if target.format == WhdloadPackageFormat::InstalledDirectory
        && (slave.artifact_path.parent() != Some(target.package_path.as_path())
            || slave.artifact_path.file_name() != Some(std::ffi::OsStr::new(&slave.name)))
    {
        blockers.push(blocker(
            LaunchBlockerKind::WhdloadSlaveNotBound,
            "The start-up file (.slave) EmuWiz knows for this game is not where it should be. Open the \
             game again, then press Play.",
        ));
    }
    blockers
}

fn requirements(slave: &SelectedWHDLoadSlave) -> WHDLoadRequirements {
    WHDLoadRequirements {
        base_memory_bytes: slave.parsed.base_mem_size,
        expanded_memory_flag: slave.parsed.exp_mem,
        kickstart_name: slave.parsed.kick_name.clone(),
    }
}

fn quote_preview(value: &OsString) -> String {
    let value = value.to_string_lossy();
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._/:=".contains(c))
    {
        value.into_owned()
    } else {
        format!("{:?}", value)
    }
}

fn preview(executable: &Path, args: &[OsString]) -> String {
    std::iter::once(executable.as_os_str().to_os_string())
        .chain(args.iter().cloned())
        .map(|arg| quote_preview(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn build_amiberry_whdload_command_plan(input: &WHDLoadLaunchInput) -> AmigaWHDLoadCommandPlan {
    let blockers = common_blockers(input, AmigaEmulatorKind::Amiberry);
    if !blockers.is_empty() {
        return AmigaWHDLoadCommandPlan {
            command: None,
            blockers,
            readiness: LaunchReadiness::Blocked,
        };
    }
    let target = input.target.as_ref().expect("target checked");
    let slave = input.slave.as_ref().expect("slave checked");
    let executable = input
        .profile
        .executable
        .as_ref()
        .expect("executable checked")
        .clone();
    let configuration = input
        .profile
        .configuration
        .as_ref()
        .expect("configuration checked")
        .clone();
    let arguments = vec![
        OsString::from("--config"),
        configuration.clone().into_os_string(),
        OsString::from("--autoload"),
        target.package_path.clone().into_os_string(),
    ];
    let command = AmigaWHDLoadCommand {
        emulator: input.profile.emulator,
        boot_request: None,
        executable: executable.clone(),
        arguments: arguments.clone(),
        working_directory: target.package_path.parent().map(Path::to_path_buf),
        preview: preview(&executable, &arguments),
        profile_id: input.profile.profile_id.clone(),
        profile_configuration: input
            .profile
            .configuration
            .clone()
            .expect("configuration checked"),
        target: target.package_path.clone(),
        target_format: target.format,
        selected_slave: slave.name.clone(),
        slave: slave.parsed.clone(),
        requirements: requirements(slave),
        trainer: None,
    };
    AmigaWHDLoadCommandPlan {
        command: Some(command),
        blockers: Vec::new(),
        readiness: LaunchReadiness::Ready,
    }
}

/// Saved WHDLoad trainer options for one game, as `CUSTOMn=value` arguments.
/// Normally produced by
/// [`resolve_saved_whdload_launch_trainer`](crate::launch::resolve_saved_whdload_launch_trainer).
///
/// The selection is bound to the verified game identity, to the exact host
/// slave it was declared by and to the exact option-file bytes it was read
/// from, so a selection for another game, a replaced slave or an option file
/// edited since planning is refused. This is a saved-choice projection, not
/// evidence of gameplay activation. Only the authorized LHA boot route can
/// consume it, after revalidation. Nothing here edits a game or configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhdloadLaunchTrainer {
    pub verified_game_identity: String,
    pub slave_name: String,
    /// The host slave file the options were declared by.
    pub slave_path: PathBuf,
    /// SHA-256 of that slave (re-checked at preflight).
    pub slave_sha256: String,
    /// EmuWiz's per-game option file the values were read from.
    pub option_file: PathBuf,
    /// SHA-256 of the option-file bytes read (re-checked at preflight).
    pub option_file_sha256: String,
    pub arguments: Vec<String>,
}

const MAX_TRAINER_ARGUMENTS: usize = 32;

fn safe_trainer_argument(argument: &str) -> bool {
    let Some((slot, value)) = argument.split_once('=') else {
        return false;
    };
    matches!(
        slot,
        "CUSTOM1" | "CUSTOM2" | "CUSTOM3" | "CUSTOM4" | "CUSTOM5"
    ) && !value.is_empty()
        && value.len() <= 10
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u32>().is_ok()
}

impl WhdloadLaunchTrainer {
    pub fn is_empty(&self) -> bool {
        self.arguments.is_empty()
    }

    fn arguments_are_safe(&self) -> bool {
        let mut slots = std::collections::BTreeSet::new();
        self.arguments.len() <= MAX_TRAINER_ARGUMENTS
            && self.arguments.iter().all(|argument| {
                safe_trainer_argument(argument)
                    && slots.insert(argument.split('=').next().unwrap_or_default().to_string())
            })
    }
}

/// The exact value of FS-UAE's `--x-whdload-args`: the slave name, then the
/// selected options in order. With no trainer it is the slave name alone.
pub fn fsuae_whdload_args_value(
    slave_name: &str,
    trainer: Option<&WhdloadLaunchTrainer>,
) -> String {
    let mut value = slave_name.to_string();
    for argument in trainer.map(|t| t.arguments.as_slice()).unwrap_or_default() {
        value.push(' ');
        value.push_str(argument);
    }
    value
}

pub fn build_fsuae_whdload_command_plan(input: &WHDLoadLaunchInput) -> AmigaWHDLoadCommandPlan {
    build_fsuae_whdload_command_plan_with_trainer(input, None)
}

/// Validate exact-game trainer bindings for the EmuWiz-controlled boot sequence.
/// CUSTOM values never enter emulator argv. `None` or an empty selection produces
/// exactly the ordinary command; actual preparation revalidates all evidence.
pub fn build_fsuae_whdload_command_plan_with_trainer(
    input: &WHDLoadLaunchInput,
    trainer: Option<&WhdloadLaunchTrainer>,
) -> AmigaWHDLoadCommandPlan {
    let trainer = trainer.filter(|trainer| !trainer.is_empty());
    let mut blockers = common_blockers(input, AmigaEmulatorKind::FsUae);
    // The start-up set is only looked at once these are settled, so its own
    // refusal would repeat them.
    #[cfg(target_os = "linux")]
    let basics_settled = blockers.is_empty();
    if let Some(trainer) = trainer {
        if let (CanonicalIdentityStatus::Resolved(resolved), Some(slave)) =
            (&input.identity, input.slave.as_ref())
        {
            if trainer.verified_game_identity != resolved.game_key
                || trainer.verified_game_identity != input.profile.verified_identity
            {
                blockers.push(blocker(
                    LaunchBlockerKind::IdentityConflict,
                    "The saved trainer choices were made for another game. Choose them again for this \
                     one.",
                ));
            }
            if trainer.slave_name != slave.name
                || trainer.slave_path != slave.artifact_path
                || trainer.slave_sha256 != slave.sha256
                || trainer.option_file_sha256.trim().is_empty()
            {
                blockers.push(blocker(
                    LaunchBlockerKind::WhdloadTrainerOptionsRefused,
                    "The saved trainer choices belong to another start-up file (.slave). Choose them \
                     again for this game.",
                ));
            }
            // The options share one space-separated WHDLoad argument string
            // with the slave name, so the name must not be able to split or
            // smuggle extra arguments.
            if slave
                .name
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '=' | '"' | '\''))
            {
                blockers.push(blocker(
                    LaunchBlockerKind::WhdloadTrainerOptionsRefused,
                    "Trainers cannot be used with this game: the name of its start-up file (.slave) \
                     has spaces, quotes or '=' in it. Turn its trainers off to play.",
                ));
            }
        }
        // Only the boot adapter's verified package extraction has a proven
        // guest command consumer; installed-folder activation remains refused.
        if input
            .target
            .as_ref()
            .is_some_and(|target| target.format != WhdloadPackageFormat::Lha)
        {
            blockers.push(blocker(
                LaunchBlockerKind::WhdloadTrainerOptionsRefused,
                "Trainers work with packed WHDLoad games (.lha or .lzh) only. Use the packed \
                 version, or turn the trainers off to play.",
            ));
        }
        if !trainer.arguments_are_safe() {
            blockers.push(blocker(
                LaunchBlockerKind::WhdloadTrainerOptionsRefused,
                "The saved trainer choices are not valid. Choose them again for this game.",
            ));
        }
    }

    #[cfg(target_os = "linux")]
    if let (true, Err(detail)) = (basics_settled, &input.boot) {
        let kind = if super::fsuae_whdload_boot::is_helper_missing(detail) {
            LaunchBlockerKind::WhdloadHelperMissing
        } else {
            LaunchBlockerKind::WhdloadProfileMissing
        };
        blockers.push(blocker(kind, detail.clone()));
    }
    #[cfg(not(target_os = "linux"))]
    blockers.push(blocker(
        LaunchBlockerKind::WhdloadProfileMissing,
        "The isolated WHDLoad boot adapter requires Linux.",
    ));
    if !blockers.is_empty() {
        return AmigaWHDLoadCommandPlan {
            command: None,
            blockers,
            readiness: LaunchReadiness::Blocked,
        };
    }
    let target = input.target.as_ref().expect("target checked");
    let slave = input.slave.as_ref().expect("slave checked");
    let executable = input
        .profile
        .executable
        .as_ref()
        .expect("executable checked")
        .clone();
    // Final argv exists only after the authorized inputs have been freshly
    // revalidated and prepared in a private workspace. Never preview an LHA
    // mount as though it were a bootable disk.
    let arguments = Vec::new();
    let command = AmigaWHDLoadCommand {
        emulator: input.profile.emulator,
        boot_request: Some(Box::new(input.clone())),
        executable: executable.clone(),
        arguments: arguments.clone(),
        working_directory: None,
        preview: format!(
            "FS-UAE: prepare an authorized disposable WHDLoad session at Play; A1200, chip 2048 KiB, fast 8192 KiB; Startup-Sequence: C:WHDLoad \"{}\" PRELOAD{}; gameplay NOT CONFIRMED",
            slave.name,
            trainer
                .map(|t| format!(" {}", t.arguments.join(" ")))
                .unwrap_or_default()
        ),
        profile_id: input.profile.profile_id.clone(),
        profile_configuration: input
            .profile
            .configuration
            .clone()
            .expect("configuration checked"),
        target: target.package_path.clone(),
        target_format: target.format,
        selected_slave: slave.name.clone(),
        slave: slave.parsed.clone(),
        requirements: requirements(slave),
        trainer: trainer.cloned(),
    };
    AmigaWHDLoadCommandPlan {
        command: Some(command),
        blockers: Vec::new(),
        readiness: LaunchReadiness::Ready,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};

    pub(crate) fn input(emulator: AmigaEmulatorKind) -> WHDLoadLaunchInput {
        WHDLoadLaunchInput {
            #[cfg(target_os = "linux")]
            boot: Ok(super::super::fsuae_whdload_boot::preview_fixture()),
            identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: "Amiga".into(),
                game_key: "game".into(),
            }),
            target: Some(VerifiedWHDLoadTarget {
                package_path: "/games/My Game.lha".into(),
                format: WhdloadPackageFormat::Lha,
            }),
            slave: Some(SelectedWHDLoadSlave {
                sha256: "ab".repeat(32),
                artifact_path: "/games/My Game.slave".into(),
                name: "My Game.Slave".into(),
                parsed: ParsedWHDLoadSlave {
                    runtime_version: 18,
                    struct_size: 64,
                    flags: 0,
                    base_mem_size: 512 * 1024,
                    exec_install: 0,
                    game_loader: 0,
                    current_dir: None,
                    dont_cache: None,
                    key_debug: None,
                    key_exit: None,
                    exp_mem: None,
                    name: None,
                    copyright: None,
                    info: None,
                    kick_name: None,
                    kick_size: None,
                    kick_crc: None,
                    kick_hints: Vec::new(),
                    config: None,
                    extension_bytes: vec![],
                },
            }),
            profile: WHDLoadProfileInput {
                emulator,
                profile_id: "profile".into(),
                executable: Some("/bin/true".into()),
                configuration: Some("/games/profile.uae".into()),
                candidate_count: 1,
                eligible: true,
                kickstart: AmigaKickstartState::PresentUnverified,
                verified_identity: "game".into(),
            },
        }
    }
    #[test]
    fn amiberry_uses_documented_autoload_argv() {
        let plan = build_amiberry_whdload_command_plan(&input(AmigaEmulatorKind::Amiberry));
        assert_eq!(plan.readiness, LaunchReadiness::Ready);
        assert_eq!(
            plan.command.unwrap().arguments,
            vec![
                OsString::from("--config"),
                OsString::from("/games/profile.uae"),
                OsString::from("--autoload"),
                OsString::from("/games/My Game.lha")
            ]
        );
    }
    #[test]
    fn fsuae_defers_argv_until_private_boot_preparation() {
        let plan = build_fsuae_whdload_command_plan(&input(AmigaEmulatorKind::FsUae));
        let command = plan.command.unwrap();
        assert!(command.arguments.is_empty());
        assert!(command.boot_request.is_some());
        assert!(command.preview.contains("disposable WHDLoad"));
    }
    #[test]
    fn fsuae_without_an_emulator_configuration_explains_the_fix() {
        let mut value = input(AmigaEmulatorKind::FsUae);
        value.profile.configuration = None;
        let plan = build_fsuae_whdload_command_plan(&value);
        assert!(plan.command.is_none());
        let blocker = plan
            .blockers
            .iter()
            .find(|b| b.kind == LaunchBlockerKind::WhdloadProfileMissing)
            .expect("configuration blocker");
        assert!(blocker.detail.contains("fs-uae.conf"));
        assert!(blocker.detail.contains("Launcher.ini"));
    }

    #[test]
    fn a_blocked_start_says_each_reason_once_in_words_with_a_next_step() {
        let mut value = input(AmigaEmulatorKind::FsUae);
        value.identity = CanonicalIdentityStatus::Unknown;
        value.profile.verified_identity = String::new();
        value.profile.executable = None;
        value.profile.kickstart = AmigaKickstartState::Missing;
        #[cfg(target_os = "linux")]
        {
            value.boot = Err("a consequence of the reasons above".into());
        }
        let plan = build_fsuae_whdload_command_plan(&value);
        assert!(plan.command.is_none());
        #[cfg(target_os = "linux")]
        assert_eq!(
            blocked_message(&plan.blockers),
            format!(
                "WHDLoad launch blocked:\n- {NOT_IDENTIFIED}\n- {}",
                no_program(AmigaEmulatorKind::FsUae)
            )
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_start_up_set_alone_still_blocks_and_is_said_once() {
        let mut value = input(AmigaEmulatorKind::FsUae);
        value.boot = Err(format!(
            "{}there is no start-up set.",
            super::super::fsuae_whdload_boot::REFUSED
        ));
        let plan = build_fsuae_whdload_command_plan(&value);
        assert!(plan.command.is_none());
        assert_eq!(
            blocked_message(&plan.blockers),
            "WHDLoad launch blocked: there is no start-up set."
        );
    }

    #[test]
    fn a_relative_configuration_is_never_passed_positionally() {
        let mut value = input(AmigaEmulatorKind::FsUae);
        value.profile.configuration = Some("-profile.uae".into());
        let plan = build_fsuae_whdload_command_plan(&value);
        assert!(plan.command.is_none());
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::WhdloadProfileMissing)
        );
    }

    #[test]
    fn fsuae_whdload_never_emits_raw_package_mount_argv() {
        for value in [
            input(AmigaEmulatorKind::FsUae),
            installed(AmigaEmulatorKind::FsUae),
        ] {
            let command = build_fsuae_whdload_command_plan(&value).command.unwrap();
            assert!(command.arguments.is_empty());
            assert_eq!(
                command.boot_request.as_ref().unwrap().profile.configuration,
                value.profile.configuration
            );
        }
    }
    fn trainer(arguments: &[&str]) -> WhdloadLaunchTrainer {
        WhdloadLaunchTrainer {
            verified_game_identity: "game".into(),
            slave_name: "MyGame.Slave".into(),
            slave_path: "/games/My Game/MyGame.Slave".into(),
            slave_sha256: "ab".repeat(32),
            option_file: "/data/whdload-trainer-options/x.options".into(),
            option_file_sha256: "cd".repeat(32),
            arguments: arguments.iter().map(|a| a.to_string()).collect(),
        }
    }
    /// The same game installed as a folder: the only target trainers apply to.
    fn installed(emulator: AmigaEmulatorKind) -> WHDLoadLaunchInput {
        let mut value = input(emulator);
        value.target = Some(VerifiedWHDLoadTarget {
            package_path: "/games/My Game".into(),
            format: WhdloadPackageFormat::InstalledDirectory,
        });
        let slave = value.slave.as_mut().unwrap();
        slave.artifact_path = "/games/My Game/MyGame.Slave".into();
        slave.name = "MyGame.Slave".into();
        value
    }
    fn fsuae_args(value: &WHDLoadLaunchInput, t: Option<&WhdloadLaunchTrainer>) -> Vec<OsString> {
        build_fsuae_whdload_command_plan_with_trainer(value, t)
            .command
            .expect("plan should be ready")
            .arguments
    }
    #[test]
    fn selected_trainers_are_refused_without_a_verified_runtime_channel() {
        let value = installed(AmigaEmulatorKind::FsUae);
        let plan = build_fsuae_whdload_command_plan_with_trainer(
            &value,
            Some(&trainer(&["CUSTOM1=1", "CUSTOM2=5"])),
        );
        assert!(plan.command.is_none());
        assert_eq!(plan.readiness, LaunchReadiness::Blocked);
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.detail.contains("packed WHDLoad games"))
        );
    }
    #[test]
    fn no_or_empty_trainer_leaves_the_launch_unchanged() {
        let value = installed(AmigaEmulatorKind::FsUae);
        let baseline = build_fsuae_whdload_command_plan(&value);
        assert_eq!(
            fsuae_args(&value, None),
            baseline.command.clone().unwrap().arguments
        );
        assert_eq!(
            build_fsuae_whdload_command_plan_with_trainer(&value, Some(&trainer(&[]))),
            baseline
        );
    }
    #[test]
    fn a_selection_for_another_game_or_slave_is_refused() {
        let value = installed(AmigaEmulatorKind::FsUae);
        let mut other_game = trainer(&["CUSTOM1=1"]);
        other_game.verified_game_identity = "other".into();
        let plan = build_fsuae_whdload_command_plan_with_trainer(&value, Some(&other_game));
        assert!(plan.command.is_none());
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::IdentityConflict)
        );
        let mut other_slave = trainer(&["CUSTOM1=1"]);
        other_slave.slave_name = "Other.Slave".into();
        let plan = build_fsuae_whdload_command_plan_with_trainer(&value, Some(&other_slave));
        assert!(plan.command.is_none());
        assert!(
            plan.blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::WhdloadTrainerOptionsRefused)
        );
    }
    #[test]
    fn unsafe_or_duplicate_options_are_refused() {
        let value = installed(AmigaEmulatorKind::FsUae);
        for bad in [
            vec!["CUSTOM1=1 CUSTOM2=2"],
            vec!["CUSTOM1=$(x)"],
            vec!["CUSTOM1=4294967296"],
            vec!["custom1=1"],
            vec!["CUSTOM1="],
            vec!["CUSTOM1=1", "CUSTOM1=2"],
            vec!["NOEQUALS"],
            vec!["CUSTOM6=1"],
            vec!["SPLASHDELAY=1"],
        ] {
            let plan = build_fsuae_whdload_command_plan_with_trainer(&value, Some(&trainer(&bad)));
            assert!(plan.command.is_none(), "{bad:?} must be refused");
        }
    }
    #[test]
    fn a_slave_name_that_could_split_the_whdload_arguments_refuses_trainers() {
        for name in [
            "My Game.Slave",
            "Game.Slave CUSTOM2=99",
            "a=b.Slave",
            "q\"t.Slave",
        ] {
            let mut value = installed(AmigaEmulatorKind::FsUae);
            let slave = value.slave.as_mut().unwrap();
            slave.name = name.into();
            slave.artifact_path = PathBuf::from("/games/My Game").join(name);
            let mut selected = trainer(&["CUSTOM1=1"]);
            selected.slave_name = name.into();
            selected.slave_path = slave.artifact_path.clone();
            let plan = build_fsuae_whdload_command_plan_with_trainer(&value, Some(&selected));
            assert!(plan.command.is_none(), "{name}");
            // Without trainer options the existing launch is unchanged.
            assert!(build_fsuae_whdload_command_plan(&value).command.is_some());
        }
    }
    #[test]
    fn trainer_options_never_change_the_amiberry_command() {
        let value = input(AmigaEmulatorKind::Amiberry);
        assert_eq!(
            build_amiberry_whdload_command_plan(&value)
                .command
                .unwrap()
                .arguments
                .len(),
            4
        );
    }
    #[test]
    fn missing_slave_is_blocked() {
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.slave = None;
        assert!(
            build_amiberry_whdload_command_plan(&value)
                .blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::WhdloadSlaveMissing)
        );
    }
    #[test]
    fn amiberry_is_not_asked_for_a_kickstart_setting_it_does_not_have() {
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.profile.kickstart = AmigaKickstartState::NotConfigured;
        let plan = build_amiberry_whdload_command_plan(&value);
        assert!(plan.command.is_some(), "{:?}", plan.blockers);
    }
    #[test]
    fn ambiguous_profile_is_blocked() {
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.profile.candidate_count = 2;
        assert_eq!(
            build_amiberry_whdload_command_plan(&value).readiness,
            LaunchReadiness::Blocked
        );
    }
    #[test]
    fn unknown_memory_is_not_fabricated() {
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.slave.as_mut().unwrap().parsed.base_mem_size = 0;
        value.slave.as_mut().unwrap().parsed.exp_mem = None;
        assert_eq!(
            build_amiberry_whdload_command_plan(&value)
                .command
                .unwrap()
                .requirements
                .expanded_memory_flag,
            None
        );
    }
    #[test]
    fn optional_expansion_memory_preserves_raw_bits_without_changing_arguments() {
        let mut value = input(AmigaEmulatorKind::Amiberry);
        let baseline = build_amiberry_whdload_command_plan(&value).command.unwrap();
        value.slave.as_mut().unwrap().parsed.exp_mem = Some(0xfff8_0000);
        let planned = build_amiberry_whdload_command_plan(&value).command.unwrap();
        assert_eq!(planned.requirements.expanded_memory_flag, Some(0xfff8_0000));
        assert_eq!(planned.arguments, baseline.arguments);
    }
    #[test]
    fn wrong_platform_is_blocked() {
        let mut value = input(AmigaEmulatorKind::Amiberry);
        value.identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "DOS".into(),
            game_key: "game".into(),
        });
        assert_eq!(
            build_amiberry_whdload_command_plan(&value).readiness,
            LaunchReadiness::Blocked
        );
    }
}
