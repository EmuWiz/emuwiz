//! Shared launch-readiness vocabulary, plus pure projections from each
//! adapter's own existing BIOS/firmware/TOS state enum onto
//! [`FirmwareReadiness`].
//!
//! Every adapter-specific enum this module projects from
//! ([`crate::patch_manager::DuckStationBiosState`],
//! [`crate::patch_manager::Pcsx2BiosVerification`],
//! [`crate::patch_manager::Rpcs3FirmwareStatus`],
//! [`crate::patch_manager::XemuSystemFileState`],
//! [`crate::patch_manager::FlycastSystemFileState`],
//! [`crate::patch_manager::HatariTosHealth`]) is left completely
//! unchanged - these functions only ever read one, never construct or
//! mutate one, and never become the enum an adapter's own inspection code
//! returns. PPSSPP has no BIOS/firmware requirement at all: real PSP
//! discs/PBP images need no separate firmware file the way PS1/PS2/Xbox/
//! Dreamcast/3DS do, so [`ppsspp_firmware_readiness`] is a constant, not a
//! projection, and always answers [`FirmwareReadiness::NotRequired`] -
//! inventing a PSP BIOS requirement here would be exactly the kind of
//! unreviewed assumption this module exists to avoid.

use crate::emulator_environment::retroarch::{CoreInfoFinding, FirmwarePresence};
use crate::patch_manager::{
    DuckStationBiosState, FlycastSystemFileState, HatariTosHealth, PceCdFirmwareReadiness,
    Pcsx2BiosVerification, Rpcs3FirmwareStatus, XemuSystemFileState,
};

/// Whether a platform's firmware/BIOS/TOS requirement is currently
/// satisfied, downstream-only - never fed back into canonical identity or
/// evidence. Deliberately coarser than any one adapter's own enum: this is
/// the common vocabulary every adapter's specific state projects onto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareReadiness {
    /// A trusted verifier confirmed the exact file. See each adapter's own
    /// `Verified`-equivalent variant doc comment for whether any such
    /// verifier is actually wired up yet - most are not.
    Verified,
    /// A file exists where firmware is expected, but nothing verified its
    /// contents - filename or mere presence alone is never verification.
    PresentUnverified,
    /// Firmware is required and confirmed absent.
    Missing,
    /// The emulator is set to a firmware file that is not there, but other
    /// firmware-sized files are, and it will choose one itself. Nothing is
    /// verified: Play stays available with a visible note (PCSX2 BIOS only).
    EmulatorChooses,
    /// Genuinely unknown - unreadable location, not configured, or the
    /// adapter's own state carries no evidence either way. Never treated as
    /// a proven failure and never treated as proven success.
    Unknown,
    /// This platform/target has no firmware requirement at all (PPSSPP is
    /// the only adapter this currently applies to).
    NotRequired,
}

/// Overall verdict for one [`crate::launch::planning::LaunchCandidate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchReadiness {
    /// No blocker and no warning.
    Ready,
    /// No blocker, but at least one [`LaunchWarning`] - still launchable,
    /// worth surfacing.
    ReadyWithWarnings,
    /// At least one [`LaunchBlocker`] - not currently launchable.
    Blocked,
}

/// Why one candidate cannot currently be launched. Structured, never
/// free-text-only - [`LaunchBlocker::detail`] carries the human-readable
/// explanation alongside this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchBlockerKind {
    /// Existing media topology is not safe to project into a launch.
    MediaTopologyBlocked,
    /// Topology needs explicit review before a launch start medium is chosen.
    MediaTopologyReviewRequired,
    /// A native Azahar launch was given a non-Nintendo 3DS identity.
    AzaharPlatformMismatch,
    /// Azahar Phase 1 accepts only a loose `.3dsx` homebrew file.
    AzaharContentFormatUnsupported,
    /// The selected Azahar configuration exists but cannot safely be read.
    AzaharProfileUnavailable,
    /// A command-plan request was given a non-RetroArch launch candidate.
    RetroArchCandidateRequired,
    /// A caller supplied a candidate marked blocked without supplying the
    /// candidate's own blocker detail.
    CandidateBlocked,
    /// The canonical game identity this plan was built for is
    /// [`crate::launch::planning::CanonicalIdentityStatus::Unknown`].
    IdentityUnresolved,
    /// The canonical game identity this plan was built for is
    /// [`crate::launch::planning::CanonicalIdentityStatus::Conflict`].
    IdentityConflict,
    /// The last scan could not finish inspecting this game's file, so what was
    /// saved about it may be stale. Not a finding about the file: a completed
    /// rescan clears it.
    InspectionIncomplete,
    /// No discovered standalone profile or RetroArch core is a candidate
    /// for this platform at all.
    NoInstallationCandidate,
    /// [`crate::launch::planning::LaunchContentRef`] carries no resolved,
    /// runnable path.
    ContentNotResolved,
    /// [`FirmwareReadiness::Missing`] for a target that requires firmware.
    RequiredFirmwareMissing,
    /// The discovered profile itself reports `eligible: false`.
    ProfileIneligible,
    /// A RetroArch profile is discovered but no core resolves to this
    /// platform.
    CoreMissing,
    /// More than one distinct RetroArch core resolves to this platform and
    /// nothing (a caller-supplied preferred core stem) disambiguates them -
    /// automatic selection would be unsafe.
    AmbiguousCore,
    /// The RetroArch profile selected by a candidate is absent from the
    /// environment report used to make its command plan.
    RetroArchProfileMissing,
    /// More than one environment profile has the candidate's profile
    /// reference, so selection is not safe.
    AmbiguousRetroArchProfile,
    /// The selected core is present but its current `.info` metadata no
    /// longer resolves to the candidate's canonical platform.
    RetroArchCoreMismatch,
    /// No exact RetroArch executable path is available for the selected
    /// profile in the inspected environment.
    RetroArchExecutableMissing,
    /// More than one exact executable path remains for the selected profile.
    AmbiguousRetroArchExecutable,
    /// An environment-report path was rendered lossily and therefore cannot
    /// be reconstructed as the exact path required for an argv plan.
    RetroArchPathNotExact,
    /// A Flatpak RetroArch launch needs a file or folder its sandbox cannot be
    /// shown safely with a narrow, one-launch grant (a broad host location,
    /// a path Flatpak would misparse, a private working copy, or a core kept
    /// outside the Flatpak's own data folder). Nothing wider is ever granted.
    RetroArchFlatpakVisibilityRefused,
    /// A Dolphin command-plan request was given a non-Dolphin-standalone
    /// launch candidate.
    DolphinCandidateRequired,
    /// The canonical identity this Dolphin plan was built for does not
    /// target `GameCube` - the only platform this native launch slice
    /// supports.
    DolphinPlatformMismatch,
    /// No verified Dolphin Game ID is available for the selected GameCube/Wii
    /// content.
    DolphinGameIdMissing,
    /// The content is not a direct, non-mounted `.iso`/`.gcm` file - no
    /// archive member, no RVZ/CISO/WBFS, no mount-input container.
    DolphinContentFormatUnsupported,
    /// [`crate::patch_manager::resolve_dolphin_native_launch_binding`]
    /// itself refused to produce a launch binding for the candidate's
    /// profile - see the blocker detail for the underlying
    /// [`crate::patch_manager::DolphinLaunchBlockerKind`].
    DolphinBindingUnavailable,
    /// A PCSX2 command-plan request was given a non-PCSX2-standalone launch
    /// candidate.
    Pcsx2CandidateRequired,
    /// The canonical identity this PCSX2 plan was built for does not target
    /// `PS2` - the only platform this native launch slice supports.
    Pcsx2PlatformMismatch,
    /// The content is not a direct, non-mounted `.iso` file - no archive
    /// member, no CHD, no mount-input container.
    Pcsx2ContentFormatUnsupported,
    /// No verified PS2 serial is available for this content - this native
    /// launch slice requires one even though a resolved identity could in
    /// principle rest on an executable CRC alone.
    Pcsx2SerialMissing,
    /// [`crate::patch_manager::resolve_pcsx2_native_launch_binding`] itself
    /// refused to produce a launch binding for the candidate's profile -
    /// see the blocker detail for the underlying
    /// [`crate::patch_manager::Pcsx2LaunchBlockerKind`].
    Pcsx2BindingUnavailable,
    /// A DuckStation command-plan request was given a non-DuckStation-
    /// standalone launch candidate.
    DuckStationCandidateRequired,
    /// The canonical identity this DuckStation plan was built for does not
    /// target `PSX` - the only platform this native launch slice supports.
    DuckStationPlatformMismatch,
    /// The content is not a direct, non-mounted `.iso`/`.chd` file - no
    /// archive member, no mount-input container, no `.cue`/`.bin` or other
    /// format the current archive-kind registry does not yet classify as
    /// direct content.
    DuckStationContentFormatUnsupported,
    /// No verified PS1 serial is available for this content - this native
    /// launch slice always requires one.
    DuckStationSerialMissing,
    /// [`crate::patch_manager::resolve_duckstation_native_launch_binding`]
    /// itself refused to produce a launch binding for the candidate's
    /// profile - see the blocker detail for the underlying
    /// [`crate::patch_manager::DuckStationLaunchBlockerKind`].
    DuckStationBindingUnavailable,
    /// A command-plan request was given a non-RPCS3-standalone launch
    /// candidate.
    Rpcs3CandidateRequired,
    /// The canonical identity this RPCS3 command plan was built for does not
    /// target `PS3`.
    Rpcs3PlatformMismatch,
    /// The content is not a direct, resolved PS3 path supported by the
    /// native RPCS3 command contract.
    Rpcs3ContentFormatUnsupported,
    /// No verified PS3 title ID is available for this content.
    Rpcs3TitleIdMissing,
    /// RPCS3 firmware location/readiness could not be established.
    Rpcs3FirmwareUnavailable,
    /// The RPCS3 profile/executable binding could not be safely resolved.
    Rpcs3BindingUnavailable,
    /// A command-plan request was given a non-PPSSPP-standalone launch
    /// candidate.
    PpssppCandidateRequired,
    /// The canonical identity does not target PSP.
    PpssppPlatformMismatch,
    /// The content is not a direct, non-mounted PSP ISO.
    PpssppContentFormatUnsupported,
    /// No verified PSP disc ID is available for this content.
    PpssppDiscIdMissing,
    /// The PPSSPP profile/executable binding could not be safely resolved.
    PpssppBindingUnavailable,
    /// A command-plan request was given a non-ScummVM launch target.
    ScummVmCandidateRequired,
    /// The canonical identity does not target ScummVM.
    ScummVmPlatformMismatch,
    /// The supplied content is not a safe extracted ScummVM game folder.
    ScummVmContentUnsupported,
    /// No verified ScummVM engine/game ID is available.
    ScummVmGameIdMissing,
    /// The ScummVM executable/profile binding could not be safely resolved.
    ScummVmBindingUnavailable,
    /// A Flycast command-plan request was given a non-Flycast-standalone
    /// launch candidate.
    FlycastCandidateRequired,
    /// The canonical identity this Flycast plan was built for does not
    /// target `Dreamcast` - the only platform this native launch slice
    /// supports.
    FlycastPlatformMismatch,
    /// The content is not a direct, non-mounted `.iso`/`.cue`/`.chd` file -
    /// no archive member, no mount-input container, no GDI/CDI/multi-track
    /// GD-ROM (deliberately out of scope for this native launch slice).
    FlycastContentFormatUnsupported,
    /// No verified Dreamcast product code is available for this content -
    /// this native launch slice always requires one.
    FlycastProductCodeMissing,
    /// [`crate::patch_manager::resolve_flycast_native_launch_binding`]
    /// itself refused to produce a launch binding for the candidate's
    /// profile - see the blocker detail for the underlying
    /// [`crate::patch_manager::FlycastLaunchBlockerKind`].
    FlycastBindingUnavailable,
    /// A melonDS command-plan request was given a non-melonDS candidate.
    MelonDsCandidateRequired,
    /// The canonical identity does not target Nintendo DS.
    MelonDsPlatformMismatch,
    /// The content is not a direct `.nds` file in the Phase 1 adapter.
    MelonDsContentFormatUnsupported,
    /// No verified upstream Nintendo DS identity key is available.
    MelonDsGameKeyMissing,
    /// The melonDS profile/executable binding could not be safely resolved.
    MelonDsBindingUnavailable,
    /// A command-plan request was given a non-DeSmuME candidate.
    DesmumeCandidateRequired,
    /// The canonical identity does not target Nintendo DS.
    DesmumePlatformMismatch,
    /// The content is not a direct `.nds` file.
    DesmumeContentFormatUnsupported,
    /// The exact DeSmuME executable binding is unavailable.
    DesmumeBindingUnavailable,
    /// A command-plan request was given a non-mGBA candidate.
    MgbaCandidateRequired,
    /// The canonical identity does not target a supported mGBA platform.
    MgbaPlatformMismatch,
    /// The content is not a direct extension matching the resolved platform.
    MgbaContentFormatUnsupported,
    /// A command-plan request was given a non-Mesen standalone candidate.
    MesenCandidateRequired,
    /// The canonical platform is outside the explicitly reviewed Mesen scope.
    MesenPlatformMismatch,
    /// The selected content is not one direct canonical Mesen cartridge form.
    MesenContentFormatUnsupported,
    /// Mesen discovery could not produce one safe executable binding.
    MesenBindingUnavailable,
    /// The mGBA profile/executable binding could not be safely resolved.
    MgbaBindingUnavailable,
    /// A command-plan request was given a non-Snes9x candidate.
    Snes9xCandidateRequired,
    /// The canonical identity does not target `SNES`, the only platform this
    /// native launch slice supports.
    Snes9xPlatformMismatch,
    /// The content is not a direct, non-mounted `.sfc`/`.smc` file.
    Snes9xContentFormatUnsupported,
    /// The Snes9x profile/executable binding could not be safely resolved.
    Snes9xBindingUnavailable,
    /// A Vita3K command-plan request was given a non-Vita3K candidate.
    Vita3kCandidateRequired,
    /// The canonical identity does not target PlayStation Vita.
    Vita3kPlatformMismatch,
    /// The selected content is not an installed Vita title.
    Vita3kContentUnsupported,
    /// No trusted Vita title ID is available.
    Vita3kTitleIdMissing,
    /// The Vita3K profile/executable binding is unavailable.
    Vita3kBindingUnavailable,
    /// The exact Vita title is not installed.
    Vita3kInstalledTitleMissing,
    /// Vita3K firmware evidence is insufficient.
    Vita3kFirmwareUnavailable,
    /// Vita license evidence is insufficient for a title that needs it.
    Vita3kLicenseUnavailable,
    /// A FS-UAE command-plan request was given a non-FS-UAE candidate.
    FsUaeCandidateRequired,
    /// The canonical identity does not target the ordinary Amiga platform.
    FsUaePlatformMismatch,
    /// The selected content is not a directly supported FS-UAE image.
    FsUaeContentFormatUnsupported,
    /// No verified Amiga identity is available.
    FsUaeIdentityMissing,
    /// FS-UAE requires a profile/configuration for this launch.
    FsUaeProfileRequired,
    /// The FS-UAE profile/executable binding could not be resolved.
    FsUaeBindingUnavailable,
    /// FS-UAE firmware/Kickstart evidence is not sufficient.
    FsUaeKickstartUnavailable,
    /// IPF/CAPS content has no explicitly available backend evidence.
    FsUaeIpfBackendUnavailable,
    /// A Xenia command-plan request was given a non-Xenia-standalone launch
    /// candidate.
    XeniaCandidateRequired,
    /// The canonical identity this Xenia plan was built for does not target
    /// `Xbox360` - the only platform this native launch slice supports.
    XeniaPlatformMismatch,
    /// The content is not a direct, non-mounted `.xex` file - no ZIP member
    /// (even though [`crate::game_identity::inspect_zip_xex`] can verify one),
    /// no other archive/mount-input container, and no ISO (Xbox 360 disc
    /// image parsing is not modeled by this build at all).
    XeniaContentFormatUnsupported,
    /// Neither a verified XEX title ID nor a verified XEX media ID is
    /// available for this content - this native launch slice always
    /// requires at least one, exactly matching what
    /// [`crate::launch::evidence_bridge`] itself requires to resolve Xbox
    /// 360 identity at all.
    XeniaTitleIdMissing,
    /// [`crate::patch_manager::resolve_xenia_launch_binding`] itself refused
    /// to produce a launch binding for the candidate's profile - see the
    /// blocker detail for the underlying
    /// [`crate::patch_manager::XeniaLaunchBlockerKind`].
    XeniaBindingUnavailable,
    /// A command-plan request was given a non-xemu-standalone launch
    /// candidate.
    XemuCandidateRequired,
    /// The canonical identity this xemu command plan was built for does not
    /// target `Xbox` - the only platform this native launch slice supports.
    /// Xbox 360/XEX identity must never reach this arm - see
    /// [`crate::launch::xemu_command`]'s own doc comment.
    XemuPlatformMismatch,
    /// The content is not a direct, non-mounted, non-archived `.iso`/`.xiso`
    /// disc image. A loose `.xbe` (even though xemu cannot boot one
    /// directly - see the module doc) and a ZIP-contained `.xbe` (even
    /// though it is genuinely verifiable identity) are both refused here.
    XemuContentFormatUnsupported,
    /// No verified original-Xbox XBE title ID is available for this
    /// content.
    XemuTitleIdMissing,
    /// [`crate::patch_manager::resolve_xemu_native_launch_binding`] itself
    /// refused to produce a launch binding for the candidate's profile -
    /// see the blocker detail for the underlying
    /// [`crate::patch_manager::XemuLaunchBlockerKind`].
    XemuBindingUnavailable,
    /// A DOSBox command-plan request was given a non-DOSBox launch target.
    DosBoxCandidateRequired,
    /// The canonical identity this DOSBox plan was built for does not target
    /// `DOS` - the only platform this native launch slice supports. A bare
    /// Weak MZ signature or an ambiguous/unknown platform never reaches a
    /// resolved `DOS` identity, so it fails closed here.
    DosBoxPlatformMismatch,
    /// The supplied launch input is not a safe absolute DOS game directory.
    DosBoxContentUnsupported,
    /// No `dosbox.conf` was found in the game directory where the DOS layout
    /// rule expects one.
    DosBoxConfigMissing,
    /// A `dosbox.conf` is present but its contents did not parse as a DOSBox
    /// configuration (empty / binary / malformed section / non-UTF-8 / too
    /// large - see [`crate::dosbox_config_evidence`]).
    DosBoxConfigMalformed,
    /// A structurally valid DOSBox config was found, but it carries no
    /// `[autoexec]` section, so there is no reviewed configuration to launch
    /// with. A file name alone is never sufficient.
    DosBoxConfigNoAutoexec,
    /// A compatible DOSBox executable could not be discovered on this
    /// machine (nothing on `PATH` or the standard locations, or the only
    /// match was a symlink / non-regular / non-executable file).
    DosBoxBindingUnavailable,
    /// A DOSBox variant was requested that this build does not support
    /// (only classic DOSBox and DOSBox Staging are modeled; DOSBox-X and
    /// anything else fail closed).
    DosBoxVariantUnsupported,
    /// A native Amiberry command was given a non-Amiga identity.
    AmiberryPlatformMismatch,
    /// The selected Amiberry launch candidate is not a standalone Amiberry target.
    AmiberryCandidateRequired,
    /// Amiberry was not discovered or its selected profile is ineligible.
    AmiberryBindingUnavailable,
    /// Amiberry requires explicit, readable machine configuration for this slice.
    AmiberryProfileRequired,
    /// The selected Amiga media format is outside this native Phase 1 slice.
    AmiberryContentFormatUnsupported,
    /// The selected media is not explicitly represented by the Amiberry profile.
    AmiberryMediaNotConfigured,
    /// Machine model evidence is absent or conflicting.
    AmiberryMachineAmbiguous,
    /// Kickstart evidence is absent, unusable, or only weakly known.
    AmiberryKickstartUnavailable,
    /// IPF requires CAPS/SPS support that was not proven available.
    AmiberryIpfBackendUnavailable,
    /// The verified WHDLoad package/archive was not supplied.
    WhdloadTargetMissing,
    /// A verified WHDLoad slave was not selected unambiguously.
    WhdloadSlaveMissing,
    /// More than one emulator profile could satisfy the WHDLoad launch.
    WhdloadProfileAmbiguous,
    /// The selected WHDLoad package format is outside the proven command slice.
    WhdloadTargetUnsupported,
    /// The selected WHDLoad slave is not bound to the verified package.
    WhdloadSlaveNotBound,
    /// The selected WHDLoad emulator executable is unavailable.
    WhdloadExecutableMissing,
    /// The selected WHDLoad profile/configuration is unavailable.
    WhdloadProfileMissing,
    /// WHDLoad's existing Amiga Kickstart readiness gate is not satisfied.
    WhdloadKickstartUnavailable,
    /// The emulator lacks an Amiga program WHDLoad games are started with
    /// (WHDLoad itself, a Kickstart table, SetPatch, uae-configuration).
    WhdloadHelperMissing,
    /// Saved WHDLoad trainer options are malformed, stale, conflicting or
    /// not bound to the selected game and slave.
    WhdloadTrainerOptionsRefused,
    /// A MAME launch requires a resolved Arcade platform.
    MamePlatformMismatch,
    /// No unique DAT-backed MAME set identity is available.
    MameSetIdentityUnavailable,
    /// More than one DAT-backed MAME set identity remains possible.
    MameSetIdentityAmbiguous,
    /// The selected MAME set is not storage-complete.
    MameSetIncomplete,
    /// The installed MAME has no machine of this name.
    MameSetUnknown,
    /// MAME was asked and gave no answer: the check ran out of time, was
    /// cancelled or could not be run. This says nothing about the game, so
    /// it is never worded as MAME refusing it, and it is never saved.
    MameCheckDidNotFinish,
    /// MAME itself could not be started to ask it about the set (missing,
    /// not executable, broken). The cure is Emulator Setup, not waiting.
    MameCouldNotRun,
    /// The set's folder name or place cannot be given to MAME (for example a
    /// ';' in the path). The cure is renaming or moving the folder.
    MameSetFolderNotUsable,
    /// The selected set's dependency resolver reports a blocking state.
    MameDependencyBlocked,
    /// Set/dependency evidence was not trustworthy enough to launch.
    MameSetVerdictUnavailable,
    /// No executable binding was discovered for MAME.
    MameEmulatorUnavailable,
    /// The configured MAME ROM/search-path arrangement is not explicit.
    MameSearchPathUnconfigured,
    /// The requested launch arrangement is outside this native MAME slice.
    MameLaunchArrangementUnsupported,
    /// A native FBNeo launch requires a resolved Arcade platform.
    FbneoPlatformMismatch,
    /// No explicit FBNeo DAT-backed driver identity is available.
    FbneoIdentityUnavailable,
    /// More than one FBNeo driver identity remains possible.
    FbneoIdentityAmbiguous,
    /// The selected FBNeo set is not storage-complete.
    FbneoSetIncomplete,
    /// The selected FBNeo set has a blocking dependency verdict.
    FbneoDependencyBlocked,
    /// FBNeo-specific compatibility evidence is absent or not trustworthy.
    FbneoCompatibilityUnavailable,
    /// No explicit standalone FBNeo executable binding is available.
    FbneoEmulatorUnavailable,
    /// The selected FBNeo archive/content is missing or has drifted.
    FbneoContentUnavailable,
    /// A RetroArch core was offered an extracted arcade set directory, which
    /// libretro cores cannot load; they need an archived ROM set. The file has
    /// not moved and nothing is missing.
    RetroArchArcadeSetNeedsArchive,
    /// Zipped content plays from a temporary extracted copy, and RetroArch's
    /// save setup would write saves beside it (lost at exit). The same check
    /// refuses the launch itself (`staged_launch_is_safe`).
    RetroArchZippedSaveLocationUnsafe,
    HatariCandidateRequired,
    HatariPlatformMismatch,
    HatariProfileUnavailable,
    HatariEmulatorUnavailable,
    HatariBindingAmbiguous,
    HatariMachineMismatch,
    HatariTosMissing,
    HatariTosUnavailable,
    HatariContentFormatUnsupported,
    HatariIpfBackendUnavailable,
    HatariDiskDriveInvalid,
    HatariContentUnavailable,
    /// A command-plan request was given a non-XRoar candidate.
    XRoarCandidateRequired,
    /// The canonical identity does not match the selected XRoar machine.
    XRoarPlatformMismatch,
    /// The selected content is outside XRoar V1's CAS-only slice.
    XRoarContentFormatUnsupported,
    /// The selected XRoar executable/profile is unavailable.
    XRoarBindingUnavailable,
    /// Required XRoar machine firmware is known to be absent.
    XRoarFirmwareMissing,
    /// XRoar machine firmware readiness could not be established.
    XRoarFirmwareUnavailable,
    /// A Cemu command-plan request found no eligible discovered profile, or
    /// [`crate::patch_manager::resolve_cemu_native_launch_binding`] itself
    /// refused to produce a binding - see the blocker detail for the
    /// underlying [`crate::patch_manager::CemuLaunchBlockerKind`].
    CemuBindingUnavailable,
    /// The selected content's shape is not [`crate::patch_manager::CemuContentForm::ExtractedTitle`]
    /// The only form this build launches; it is not recognised as a Wii U
    /// content shape at all (an arbitrary folder, an unrelated file).
    CemuContentFormatUnsupported,
    /// The selected extracted-title directory does not have the expected
    /// `code`/`content`/`meta` layout, or `code/` does not contain exactly
    /// one `.rpx` file - see the blocker detail for the underlying
    /// [`crate::patch_manager::CemuLayoutErrorKind`].
    CemuLayoutInvalid,
    /// The selected content's own `meta.xml` declares a title ID that does
    /// not classify as [`crate::patch_manager::CemuTitleKind::Base`] - this
    /// build only launches a selected base game, never an update or DLC
    /// title directly (see the module doc comment on
    /// [`crate::launch::cemu_command`]).
    CemuNotABaseTitle,
    /// This content form requires `keys.txt` and none was found configured
    /// for the selected profile.
    CemuKeysRequired,
    /// Cemu's configured MLC path (`<mlc_path>` in `settings.xml`) is
    /// unconfigured, missing, or not a directory.
    CemuMlcUnavailable,
    /// The content, executable, or configuration changed between planning
    /// and the final pre-spawn recheck.
    CemuDriftBeforeSpawn,
    SameBoyPlatformMismatch,
    SameBoyRomHeaderInvalid,
    SameBoyIdentityConflict,
    SameBoyBindingUnavailable,
    SameBoyDriftBeforeSpawn,
    /// A command-plan request was given a non-RMG candidate.
    RmgCandidateRequired,
    /// The canonical identity does not target `N64` - the only platform
    /// this native RMG launch slice supports.
    RmgPlatformMismatch,
    /// The content is not a direct `.z64`/`.n64`/`.v64` cartridge file.
    RmgContentFormatUnsupported,
    /// [`crate::patch_manager::resolve_rmg_native_launch_binding`] itself
    /// refused to produce a launch binding for the candidate's profile.
    RmgBindingUnavailable,
    /// A command-plan request was given a non-Stella candidate.
    StellaCandidateRequired,
    /// The canonical identity does not target `Atari2600` - the only
    /// platform this native Stella launch slice supports.
    StellaPlatformMismatch,
    /// The content is not a direct `.a26` cartridge file.
    StellaContentFormatUnsupported,
    /// [`crate::patch_manager::resolve_stella_native_launch_binding`] itself
    /// refused to produce a launch binding for the candidate's profile.
    StellaBindingUnavailable,
    OpenMsxCandidateRequired,
    OpenMsxPlatformMismatch,
    OpenMsxContentFormatUnsupported,
    OpenMsxBindingUnavailable,
    /// A command-plan request was given a non-Tsugaru candidate.
    TsugaruCandidateRequired,
    /// The canonical identity does not target FM Towns.
    TsugaruPlatformMismatch,
    /// The selected content is outside Tsugaru V1's documented CD-image slice.
    TsugaruContentFormatUnsupported,
    /// The selected Tsugaru profile or ROM directory is unavailable.
    TsugaruProfileUnavailable,
    /// Required Tsugaru ROM/firmware assets are known to be absent.
    TsugaruFirmwareMissing,
    /// Tsugaru ROM/firmware readiness could not be established.
    TsugaruFirmwareUnavailable,
    /// A command-plan request was given a non-VICE candidate.
    ViceCandidateRequired,
    /// The canonical identity does not target `Commodore 64` - the only
    /// platform this native VICE launch slice supports.
    VicePlatformMismatch,
    /// The content is not a direct C64 `.t64`/`.g64`/`.d64`/`.d71`/`.d81`/`.d81ns`/`.crt` file.
    ViceContentFormatUnsupported,
    /// [`crate::patch_manager::resolve_vice_native_launch_binding`] itself
    /// refused to produce a launch binding for the candidate's profile.
    ViceBindingUnavailable,
}

/// One blocking condition on a [`crate::launch::planning::LaunchCandidate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchBlocker {
    pub kind: LaunchBlockerKind,
    pub detail: String,
}

impl LaunchBlocker {
    pub fn new(kind: LaunchBlockerKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

/// A non-blocking condition worth surfacing on an otherwise-launchable
/// candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchWarningKind {
    /// Bound shadPS4 inputs do not verify compatibility, host capability,
    /// firmware authenticity or the complete game asset tree.
    ShadPs4PrerequisitesUnverified,
    /// Optional firmware ([`crate::emulator_environment::retroarch::FirmwareRequirement::optional`])
    /// is missing - the core/adapter itself declared it non-essential.
    OptionalFirmwareMissing,
    /// [`FirmwareReadiness::PresentUnverified`] for a target that requires
    /// firmware.
    FirmwarePresentUnverified,
    /// PCSX2 is set to a BIOS file that is not in its folder and will choose
    /// one of the BIOS files there itself. Never a verified BIOS; Play stays
    /// available for PCSX2's own start only.
    Pcsx2ChoosesBios,
    /// More than one eligible profile/core exists for this platform and
    /// none is remembered/preferred - still launchable, just ambiguous
    /// which one is "the" one.
    MultipleEligibleProfiles,
    /// The user's saved or one-time emulator choice for this game or system
    /// names a launch option that is missing, changed or blocked (or the
    /// saved choices cannot be read). No other option is used in its place
    /// until the user explicitly chooses again - see
    /// [`crate::launch::launch_choice`].
    PreferredLaunchChoiceUnavailable,
    /// The same emulator's program is named twice, differently: by a path the
    /// player set by hand and by the installation they chose in Emulator
    /// Setup. Nothing starts until they say which; the words name both.
    ProgramNamedTwice,
    /// The selected Cemu extracted title has no `meta.xml`, or `meta.xml`
    /// could not be read - the layout is still launched from its `.rpx`,
    /// but with no self-reported title identity to show.
    CemuTitleIdentityUnavailable,
    /// A `keys.txt` was found for this Cemu profile, but its contents were
    /// never inspected (and never will be) - see
    /// [`crate::patch_manager::CemuKeysState::PresentUnverified`].
    CemuKeysPresentUnverified,
    SameBoyRomHeaderChecksumInvalid,
    SameBoyCustomBootRomUnavailable,
    /// A RetroArch core was matched to CHD content, but whether the installed
    /// core build can actually read CHD cannot be proven without running it
    /// (its `.info` lists `chd` for every build, including builds without
    /// CHD support). Launch is not blocked; a route with known CHD support
    /// is preferred when one is ready.
    RetroArchChdSupportUnconfirmed,
    /// The file's system, format and structure were confirmed (so it can be
    /// launched safely), but EmuWiz could not establish WHICH game it is:
    /// no header identity exists for this system and optional DAT matching
    /// has not been done. Owner-approved 2026-11-07 for ZX Spectrum `.tap` /
    /// `.tzx` and shown to the user as a visible warning; never a verified
    /// identity.
    IdentityUnverified,
    /// MAME's own driver data flags this machine (imperfect or unemulated
    /// feature, special controls, gambling/fruit machine). Informational:
    /// never a launch gate.
    MameMachineFlagged,
    /// The save-file or save-state folder RetroArch would use for this core
    /// (from `retroarch.cfg` or the core's per-core override) is missing,
    /// not a folder, a link, not writable, or could not be checked. The
    /// detail names the folder, the setting, why, and what to do. Play stays
    /// available (owner decision 2026-11-13): saves or states may fail to be
    /// kept, which the detail says; it never makes the candidate `Ready`.
    RetroArchSaveDirectoryUnusable,
    /// EmuWiz could not find out whether Amiberry has the helper files a
    /// WHDLoad game needs. Said as "not checked"; Play stays available.
    WhdloadHelperNotChecked,
}

impl LaunchWarningKind {
    /// Owner-approved policy (option B, 2026-11-06): a readable, regular
    /// firmware file whose hash is not verified may stay launchable through
    /// RetroArch with a visible warning. This is the ALLOW-LIST of warning
    /// kinds that do not withdraw RetroArch Play; every other kind (present
    /// or future) still does. Add a kind here only with explicit owner
    /// approval (`IdentityUnverified`: ZX/X68000 decision, 2026-11-07;
    /// `RetroArchSaveDirectoryUnusable`: save-folder decision, 2026-11-13).
    pub fn permits_retroarch_play(self) -> bool {
        matches!(
            self,
            Self::FirmwarePresentUnverified
                | Self::IdentityUnverified
                | Self::RetroArchSaveDirectoryUnusable
        )
    }
}

/// One non-blocking condition on a [`crate::launch::planning::LaunchCandidate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchWarning {
    pub kind: LaunchWarningKind,
    pub detail: String,
}

impl LaunchWarning {
    pub fn new(kind: LaunchWarningKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

/// Projects [`DuckStationBiosState`] onto [`FirmwareReadiness`]. `Verified`
/// stays `Verified` (produced only by
/// `patch_manager::duckstation_firmware::resolve_duckstation_bios`'s real
/// Redump-backed hash verification, never by this projection); `Unknown`
/// is honest uncertainty, not a proven absence, so it never becomes
/// `Missing`.
pub fn duckstation_firmware_readiness(state: DuckStationBiosState) -> FirmwareReadiness {
    match state {
        DuckStationBiosState::Verified => FirmwareReadiness::Verified,
        DuckStationBiosState::PresentUnverified => FirmwareReadiness::PresentUnverified,
        DuckStationBiosState::Missing => FirmwareReadiness::Missing,
        DuckStationBiosState::Unknown => FirmwareReadiness::Unknown,
    }
}

/// Projects [`Pcsx2BiosVerification`] onto [`FirmwareReadiness`]. `Verified`
/// stays `Verified` (PCSX2's own enum reserves that variant for a real
/// future hash verifier - see its doc comment); `Unreadable` is honest
/// uncertainty, not a proven absence, so it becomes `Unknown` rather than
/// `Missing`.
pub fn pcsx2_firmware_readiness(state: Pcsx2BiosVerification) -> FirmwareReadiness {
    match state {
        Pcsx2BiosVerification::Verified => FirmwareReadiness::Verified,
        Pcsx2BiosVerification::PresentUnverified => FirmwareReadiness::PresentUnverified,
        Pcsx2BiosVerification::Missing => FirmwareReadiness::Missing,
        Pcsx2BiosVerification::Unreadable => FirmwareReadiness::Unknown,
        Pcsx2BiosVerification::EmulatorChooses => FirmwareReadiness::EmulatorChooses,
    }
}

/// Projects [`PceCdFirmwareReadiness`] onto [`FirmwareReadiness`].
///
/// `VerifiedSufficient` -> `Verified` (produced only by
/// `patch_manager::pcengine_cd_firmware`'s real MAME + Mednafen dual-sourced
/// hash match, never by this projection). `VerifiedButRequirementUnknown`
/// and `EmulatorRequirementUnknown` -> `Unknown`: honest uncertainty, never
/// a proven pass or a proven failure, because this build has no per-title
/// PC Engine CD compatibility table. `NoVerifiedFirmware` -> `Missing` only
/// when the selected emulator is known to load an external System Card.
pub fn pcengine_cd_firmware_readiness(status: PceCdFirmwareReadiness) -> FirmwareReadiness {
    match status {
        PceCdFirmwareReadiness::EmulatorProvidesFirmware => FirmwareReadiness::NotRequired,
        PceCdFirmwareReadiness::VerifiedSufficient { .. } => FirmwareReadiness::Verified,
        PceCdFirmwareReadiness::CandidatePresentHashUnknown => FirmwareReadiness::PresentUnverified,
        PceCdFirmwareReadiness::NoVerifiedFirmware => FirmwareReadiness::Missing,
        PceCdFirmwareReadiness::VerifiedButRequirementUnknown { .. }
        | PceCdFirmwareReadiness::EmulatorRequirementUnknown => FirmwareReadiness::Unknown,
    }
}

/// Projects [`Rpcs3FirmwareStatus`] onto [`FirmwareReadiness`]. RPCS3's own
/// inspector is a presence check only (a small set of files RPCS3 itself
/// writes once firmware is installed) - it never verifies firmware
/// authenticity, so `Present(_)` (even with a version string attached) can
/// only ever mean `PresentUnverified`, never `Verified`.
pub fn rpcs3_firmware_readiness(status: &Rpcs3FirmwareStatus) -> FirmwareReadiness {
    match status {
        Rpcs3FirmwareStatus::Present(_) => FirmwareReadiness::PresentUnverified,
        Rpcs3FirmwareStatus::Missing => FirmwareReadiness::Missing,
        Rpcs3FirmwareStatus::Unknown => FirmwareReadiness::Unknown,
    }
}

/// Projects [`XemuSystemFileState`] onto [`FirmwareReadiness`]. xemu never
/// verifies its MCPX boot ROM/flash BIOS contents - `Present` only proves a
/// file exists at the configured path, so it maps to `PresentUnverified`,
/// never `Verified`.
pub fn xemu_firmware_readiness(state: XemuSystemFileState) -> FirmwareReadiness {
    match state {
        XemuSystemFileState::Present => FirmwareReadiness::PresentUnverified,
        XemuSystemFileState::Missing => FirmwareReadiness::Missing,
        XemuSystemFileState::Unreadable
        | XemuSystemFileState::NotConfigured
        | XemuSystemFileState::Unknown => FirmwareReadiness::Unknown,
    }
}

/// Projects [`FlycastSystemFileState`] onto [`FirmwareReadiness`]. Unknown or
/// unreadable Flycast system files are deliberately treated like
/// `PresentUnverified`: neither state may be more launchable than a file whose
/// contents are known not to match the trusted firmware record. Only a real
/// hash match reaches strict `Verified`.
pub fn flycast_firmware_readiness(state: FlycastSystemFileState) -> FirmwareReadiness {
    match state {
        FlycastSystemFileState::Verified => FirmwareReadiness::Verified,
        FlycastSystemFileState::PresentUnverified => FirmwareReadiness::PresentUnverified,
        FlycastSystemFileState::Missing => FirmwareReadiness::Missing,
        FlycastSystemFileState::Unreadable
        | FlycastSystemFileState::NotConfigured
        | FlycastSystemFileState::Unknown => FirmwareReadiness::PresentUnverified,
    }
}

/// Projects [`HatariTosHealth`] onto [`FirmwareReadiness`]. Hatari's own
/// `Verified` variant means what it says - a real TOS ROM hash match - and
/// stays `Verified` through this projection, matching Phase 1's explicit
/// requirement that Hatari's verified TOS state is never downgraded.
pub fn hatari_firmware_readiness(state: HatariTosHealth) -> FirmwareReadiness {
    match state {
        HatariTosHealth::Verified => FirmwareReadiness::Verified,
        HatariTosHealth::PresentUnverified => FirmwareReadiness::PresentUnverified,
        HatariTosHealth::Missing => FirmwareReadiness::Missing,
        HatariTosHealth::NotConfigured | HatariTosHealth::Unreadable => FirmwareReadiness::Unknown,
    }
}

/// PPSSPP has no BIOS/firmware requirement - a real PSP UMD/PBP image needs
/// no separate firmware file the way PS1/PS2/Xbox/Dreamcast do. This is a
/// constant, not a projection from any PPSSPP adapter state, because no
/// such state exists to project from - inventing one here would itself be
/// exactly the mistake this function's existence prevents.
pub fn ppsspp_firmware_readiness() -> FirmwareReadiness {
    FirmwareReadiness::NotRequired
}

/// Xenia has no BIOS/firmware requirement - it emulates the Xbox 360 kernel
/// directly and needs no separate console firmware dump the way PS1/PS2/
/// (original) Xbox/Dreamcast do. A constant, not a projection from any
/// Xenia adapter state, for exactly the same reason [`ppsspp_firmware_readiness`]
/// is one: no such state exists to project from.
pub fn xenia_firmware_readiness() -> FirmwareReadiness {
    FirmwareReadiness::NotRequired
}

/// Required `.info` entries that are known regional ALTERNATIVES: the core
/// needs only one of them, although `.info` lists each as non-optional.
/// Deliberately a short, conservative table keyed by file name (verified
/// against libretro info files: Beetle/DuckStation PSX JP/US/EU BIOS and
/// Beetle Saturn JP vs US/EU BIOS). Everything else is not grouped, so a
/// missing required file there still blocks.
const ALTERNATIVE_FIRMWARE_GROUPS: &[&[&str]] = &[
    &["scph5500.bin", "scph5501.bin", "scph5502.bin"],
    &["sega_101.bin", "mpr-17933.bin"],
];

/// One effective requirement: a single required file, or a whole alternative
/// group collapsed to one judgement.
pub(crate) struct EffectiveRequirement<'a> {
    pub members: Vec<&'a crate::emulator_environment::retroarch::FirmwareRequirement>,
    pub presence: FirmwarePresence,
}

fn alternative_group_of(path: Option<&str>) -> Option<usize> {
    let name = path?.rsplit('/').next()?.to_ascii_lowercase();
    ALTERNATIVE_FIRMWARE_GROUPS
        .iter()
        .position(|group| group.contains(&name.as_str()))
}

/// Collapses required entries into effective requirements. A group only
/// forms when at least two of its files are listed as required; it is
/// satisfied by any present member, `Missing` only when every member is
/// missing, and otherwise `Unknown`.
pub(crate) fn effective_required_firmware(
    firmware: &[crate::emulator_environment::retroarch::FirmwareRequirement],
) -> Vec<EffectiveRequirement<'_>> {
    let required: Vec<_> = firmware.iter().filter(|entry| !entry.optional).collect();
    let mut out: Vec<EffectiveRequirement<'_>> = Vec::new();
    let mut seen_groups: Vec<usize> = Vec::new();
    for entry in &required {
        let group = alternative_group_of(entry.path.as_deref()).filter(|g| {
            required
                .iter()
                .filter(|e| alternative_group_of(e.path.as_deref()) == Some(*g))
                .count()
                >= 2
        });
        match group {
            None => out.push(EffectiveRequirement {
                members: vec![*entry],
                presence: entry.presence,
            }),
            Some(g) if seen_groups.contains(&g) => {}
            Some(g) => {
                seen_groups.push(g);
                let members: Vec<_> = required
                    .iter()
                    .copied()
                    .filter(|e| alternative_group_of(e.path.as_deref()) == Some(g))
                    .collect();
                let presence = if members
                    .iter()
                    .any(|m| m.presence == FirmwarePresence::PresentUnverified)
                {
                    FirmwarePresence::PresentUnverified
                } else if members
                    .iter()
                    .all(|m| m.presence == FirmwarePresence::Missing)
                {
                    FirmwarePresence::Missing
                } else {
                    FirmwarePresence::Unknown
                };
                out.push(EffectiveRequirement { members, presence });
            }
        }
    }
    out
}

/// Projects a RetroArch core's declared, non-optional `firmwareN_*` entries
/// onto [`FirmwareReadiness`]. This performs no I/O: discovery already
/// probed each entry read-only and no-follow under the profile's system
/// directory and recorded a [`FirmwarePresence`].
///
/// `.info` metadata marks each entry only required or optional; it does not
/// say which required files are alternatives (e.g. Mednafen PSX lists the
/// JP, US and EU BIOS all as required, though the core uses the one matching
/// the disc). EmuWiz does not invent such groups, so:
/// - known regional alternatives (see `ALTERNATIVE_FIRMWARE_GROUPS`) count
///   as one requirement, satisfied by any present member;
/// - any other required entry `Missing` is `Missing`, even when other required
///   entries are present (owner policy: a missing required file is never a
///   Play-ready result; the user can install it or the core can be
///   reviewed - EmuWiz does not guess an unused regional alternative);
/// - all required entries present is `PresentUnverified`; any other
///   unjudgeable entry (with none missing), or an unreadable `.info`, is
///   `Unknown`.
///
/// Never `Verified`: file contents are not hashed.
pub fn retroarch_core_firmware_readiness(info: &CoreInfoFinding) -> FirmwareReadiness {
    let CoreInfoFinding::Found { firmware, .. } = info else {
        return FirmwareReadiness::Unknown;
    };
    let required: Vec<FirmwarePresence> = effective_required_firmware(firmware)
        .into_iter()
        .map(|group| group.presence)
        .collect();
    if required.is_empty() {
        FirmwareReadiness::NotRequired
    } else if required.contains(&FirmwarePresence::Missing) {
        FirmwareReadiness::Missing
    } else if required
        .iter()
        .all(|p| *p == FirmwarePresence::PresentUnverified)
    {
        FirmwareReadiness::PresentUnverified
    } else {
        FirmwareReadiness::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core_with(entries: &[(bool, FirmwarePresence)]) -> CoreInfoFinding {
        use crate::emulator_environment::retroarch::FirmwareRequirement;
        CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: None,
            supported_extensions: Vec::new(),
            core_name: None,
            manufacturer: None,
            categories: None,
            database: None,
            firmware: entries
                .iter()
                .enumerate()
                .map(|(i, (optional, presence))| FirmwareRequirement {
                    index: i as u32,
                    path: Some(format!("f{i}.bin")),
                    description: None,
                    optional: *optional,
                    presence: *presence,
                })
                .collect(),
        }
    }

    #[test]
    fn retroarch_core_firmware_projection() {
        use FirmwarePresence::*;
        let cases: [(&[(bool, FirmwarePresence)], FirmwareReadiness); 9] = [
            (&[], FirmwareReadiness::NotRequired),
            (&[(true, Missing)], FirmwareReadiness::NotRequired),
            (&[(false, Missing)], FirmwareReadiness::Missing),
            // Mednafen PSX-style: JP/US/EU all "required"; only one installed.
            // Alternatives are not invented, so a missing required file blocks.
            (
                &[(false, PresentUnverified), (false, Missing)],
                FirmwareReadiness::Missing,
            ),
            (
                &[(false, Unknown), (false, Missing)],
                FirmwareReadiness::Missing,
            ),
            (
                &[(false, Missing), (false, Missing), (false, Missing)],
                FirmwareReadiness::Missing,
            ),
            (
                &[(false, PresentUnverified), (false, Unknown)],
                FirmwareReadiness::Unknown,
            ),
            (
                &[(false, PresentUnverified), (true, Missing)],
                FirmwareReadiness::PresentUnverified,
            ),
            (&[(false, Unknown)], FirmwareReadiness::Unknown),
        ];
        for (entries, expected) in cases {
            assert_eq!(
                retroarch_core_firmware_readiness(&core_with(entries)),
                expected,
                "{entries:?}"
            );
        }
        assert_eq!(
            retroarch_core_firmware_readiness(&CoreInfoFinding::Missing),
            FirmwareReadiness::Unknown
        );
    }

    fn named_core(entries: &[(&str, FirmwarePresence)]) -> CoreInfoFinding {
        use crate::emulator_environment::retroarch::FirmwareRequirement;
        CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: None,
            supported_extensions: Vec::new(),
            core_name: None,
            manufacturer: None,
            categories: None,
            database: None,
            firmware: entries
                .iter()
                .enumerate()
                .map(|(i, (path, presence))| FirmwareRequirement {
                    index: i as u32,
                    path: Some((*path).into()),
                    description: None,
                    optional: false,
                    presence: *presence,
                })
                .collect(),
        }
    }

    #[test]
    fn beetle_psx_region_alternatives_need_only_one_present() {
        use FirmwarePresence::*;
        let psx = |a, b, c| {
            retroarch_core_firmware_readiness(&named_core(&[
                ("scph5500.bin", a),
                ("scph5501.bin", b),
                ("scph5502.bin", c),
            ]))
        };
        assert_eq!(
            psx(Missing, PresentUnverified, Missing),
            FirmwareReadiness::PresentUnverified
        );
        assert_eq!(psx(Missing, Missing, Missing), FirmwareReadiness::Missing);
        assert_eq!(psx(Missing, Unknown, Missing), FirmwareReadiness::Unknown);
    }

    #[test]
    fn saturn_alternatives_ok_but_puae_style_mixed_still_blocks() {
        use FirmwarePresence::*;
        assert_eq!(
            retroarch_core_firmware_readiness(&named_core(&[
                ("sega_101.bin", Missing),
                ("mpr-17933.bin", PresentUnverified),
            ])),
            FirmwareReadiness::PresentUnverified
        );
        // Not alternatives: a present Kickstart does not excuse another
        // required file that is missing.
        assert_eq!(
            retroarch_core_firmware_readiness(&named_core(&[
                ("kick34005.A500", PresentUnverified),
                ("kick40068.A1200", Missing),
            ])),
            FirmwareReadiness::Missing
        );
        // An alternative group does not excuse a different missing file.
        assert_eq!(
            retroarch_core_firmware_readiness(&named_core(&[
                ("scph5500.bin", PresentUnverified),
                ("scph5501.bin", Missing),
                ("other.bin", Missing),
            ])),
            FirmwareReadiness::Missing
        );
    }

    #[test]
    fn duckstation_projection_matches_every_state() {
        assert_eq!(
            duckstation_firmware_readiness(DuckStationBiosState::Verified),
            FirmwareReadiness::Verified
        );
        assert_eq!(
            duckstation_firmware_readiness(DuckStationBiosState::PresentUnverified),
            FirmwareReadiness::PresentUnverified
        );
        assert_eq!(
            duckstation_firmware_readiness(DuckStationBiosState::Missing),
            FirmwareReadiness::Missing
        );
        assert_eq!(
            duckstation_firmware_readiness(DuckStationBiosState::Unknown),
            FirmwareReadiness::Unknown
        );
    }

    #[test]
    fn pcsx2_verified_stays_verified() {
        assert_eq!(
            pcsx2_firmware_readiness(Pcsx2BiosVerification::Verified),
            FirmwareReadiness::Verified
        );
        assert_eq!(
            pcsx2_firmware_readiness(Pcsx2BiosVerification::Unreadable),
            FirmwareReadiness::Unknown
        );
    }

    #[test]
    fn rpcs3_present_is_never_verified() {
        assert_eq!(
            rpcs3_firmware_readiness(&Rpcs3FirmwareStatus::Present(Some("4.91".to_string()))),
            FirmwareReadiness::PresentUnverified
        );
        assert_eq!(
            rpcs3_firmware_readiness(&Rpcs3FirmwareStatus::Missing),
            FirmwareReadiness::Missing
        );
        assert_eq!(
            rpcs3_firmware_readiness(&Rpcs3FirmwareStatus::Unknown),
            FirmwareReadiness::Unknown
        );
    }

    #[test]
    fn xemu_projection_maps_uncertain_states_to_unknown() {
        assert_eq!(
            xemu_firmware_readiness(XemuSystemFileState::Present),
            FirmwareReadiness::PresentUnverified
        );
        assert_eq!(
            xemu_firmware_readiness(XemuSystemFileState::NotConfigured),
            FirmwareReadiness::Unknown
        );
        assert_eq!(
            xemu_firmware_readiness(XemuSystemFileState::Unreadable),
            FirmwareReadiness::Unknown
        );
    }

    #[test]
    fn flycast_verified_and_uncertain_states_are_distinct() {
        assert_eq!(
            flycast_firmware_readiness(FlycastSystemFileState::Verified),
            FirmwareReadiness::Verified
        );
        assert_eq!(
            flycast_firmware_readiness(FlycastSystemFileState::PresentUnverified),
            FirmwareReadiness::PresentUnverified
        );
        assert_eq!(
            flycast_firmware_readiness(FlycastSystemFileState::Unknown),
            FirmwareReadiness::PresentUnverified
        );
    }

    #[test]
    fn hatari_verified_tos_stays_verified() {
        assert_eq!(
            hatari_firmware_readiness(HatariTosHealth::Verified),
            FirmwareReadiness::Verified
        );
        assert_eq!(
            hatari_firmware_readiness(HatariTosHealth::PresentUnverified),
            FirmwareReadiness::PresentUnverified
        );
        assert_eq!(
            hatari_firmware_readiness(HatariTosHealth::NotConfigured),
            FirmwareReadiness::Unknown
        );
    }

    #[test]
    fn ppsspp_never_requires_firmware() {
        assert_eq!(ppsspp_firmware_readiness(), FirmwareReadiness::NotRequired);
    }

    #[test]
    fn only_unverified_firmware_warning_permits_retroarch_play() {
        assert!(LaunchWarningKind::FirmwarePresentUnverified.permits_retroarch_play());
        assert!(LaunchWarningKind::IdentityUnverified.permits_retroarch_play());
        assert!(LaunchWarningKind::RetroArchSaveDirectoryUnusable.permits_retroarch_play());
        for kind in [
            LaunchWarningKind::OptionalFirmwareMissing,
            LaunchWarningKind::MultipleEligibleProfiles,
            LaunchWarningKind::PreferredLaunchChoiceUnavailable,
            LaunchWarningKind::ShadPs4PrerequisitesUnverified,
            LaunchWarningKind::CemuKeysPresentUnverified,
            LaunchWarningKind::SameBoyRomHeaderChecksumInvalid,
        ] {
            assert!(!kind.permits_retroarch_play(), "{kind:?}");
        }
    }

    #[test]
    fn unverified_warning_names_the_required_files_only() {
        let info = core_with(&[
            (false, FirmwarePresence::PresentUnverified),
            (true, FirmwarePresence::PresentUnverified),
        ]);
        let text = crate::launch::planning::unverified_firmware_detail(&info);
        assert!(
            text.starts_with("Nothing needs doing: the system files are there."),
            "{text}"
        );
        assert!(
            text.contains("f0.bin") && !text.contains("f1.bin"),
            "{text}"
        );
    }
}
