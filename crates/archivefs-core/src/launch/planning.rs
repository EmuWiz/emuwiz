//! Content/target/candidate/plan data model, and the pure
//! [`build_launch_plan`] planner.
//!
//! # Purity contract
//!
//! [`build_launch_plan`] performs no I/O of any kind: no filesystem read,
//! no network call, no process spawn, no write. Every input is data the
//! caller has *already gathered* elsewhere (identity resolution, content/
//! mount inspection, [`crate::patch_manager`] profile discovery,
//! [`crate::emulator_environment::retroarch::RetroArchEnvironmentReport`]).
//! This function only combines and classifies what it is handed.
//!
//! # Why small input-projection structs instead of the real adapter types
//!
//! [`crate::patch_manager::DuckStationProfile`],
//! [`crate::patch_manager::Pcsx2Profile`], and friends each carry
//! adapter-specific shapes (different path fields, different blocker
//! enums) that would force this pure planner to special-case every
//! adapter by name. [`StandaloneProfileInput`] is the deliberately small,
//! adapter-agnostic shape this module actually needs: an adapter key
//! (matching [`crate::launch::platform_map::LaunchCompatibility::standalone_adapters`]),
//! a profile id, whether the adapter itself considers it eligible, and an
//! already-projected [`crate::launch::readiness::FirmwareReadiness`] (via
//! [`crate::launch::readiness`]'s projection functions - never recomputed
//! here). No existing adapter type is redesigned to produce this; a caller
//! builds one per discovered profile.

use std::path::PathBuf;

use crate::emulator_environment::retroarch::{
    CoreInfoFinding, ProfileKind, ProfileRef, RetroArchEnvironmentReport,
};
use crate::launch::amiga_whdload_command::{SelectedWHDLoadSlave, VerifiedWHDLoadTarget};
use crate::launch::platform_map::{launch_compatibility_for_platform, retroarch_platform_matches};
use crate::launch::readiness::{
    FirmwareReadiness, LaunchBlocker, LaunchBlockerKind, LaunchReadiness, LaunchWarning,
    LaunchWarningKind, retroarch_core_firmware_readiness,
};

/// The canonical identity this plan was built for, exactly as core's
/// identity layer already resolved it. This module never computes or
/// widens this value - it only ever branches on which variant it already
/// is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalIdentityStatus {
    /// A platform and an opaque game key (a verified serial/disc id/hash -
    /// this module never interprets it, only carries it through to
    /// [`LaunchPlan::game_key`]) were both resolved with confidence.
    Resolved(ResolvedIdentity),
    /// Identity could not be resolved at all.
    Unknown,
    /// More than one incompatible identity conclusion exists - never
    /// silently resolved to one winner.
    Conflicting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIdentity {
    /// A [`crate::platform::Platform::id`] value.
    pub platform_id: String,
    /// An opaque, already-verified identity key (e.g. a PS1 serial, a PS2
    /// executable CRC, a Dolphin Game ID) - carried through, never parsed
    /// or reinterpreted by this module.
    pub game_key: String,
}

/// What kind of content this candidate would actually run, when known.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "preserve the public typed launch content contract"
)]
pub enum LaunchContentKind {
    /// A verified WHDLoad package. The package/slave binding is carried by
    /// the typed Amiga launch context; this marker alone never authorizes a
    /// launch.
    Whdload(VerifiedWHDLoadContent),
    OpticalDisc,
    Cartridge,
    Executable,
    /// An extracted MAME-style arcade set directory (`ArchiveKind::ArcadeSetDirectory`).
    /// Standalone MAME resolves it through `-rompath`; libretro cores need an
    /// archived ROM set instead.
    ExtractedArcadeSet,
    Unknown,
}

/// The verified package/slave relationship required by the WHDLoad launch
/// backend. This cannot be constructed from an arbitrary path alone; callers
/// must obtain both values from the existing bounded WHDLoad inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWHDLoadContent {
    pub target: VerifiedWHDLoadTarget,
    pub selected_slave: SelectedWHDLoadSlave,
}

/// The container format the content is currently held in, when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchContainerKind {
    PlainFile,
    Chd,
    CueBin,
    Archive,
    Unknown,
}

/// The one piece of content a [`LaunchPlan`] is being built for. Built once
/// per plan and shared by every [`LaunchCandidate`] - content identity does
/// not vary per emulator target.
///
/// This never mounts or materializes anything: `resolved_path` is `Some`
/// only when a caller-supplied, already-available runnable path genuinely
/// exists (e.g. a plain file, or an archive member already mounted by
/// something else this module does not do). If the content lives inside a
/// container that would need mounting to become runnable,
/// `requires_mount` is `true` and `resolved_path` stays `None` unless that
/// mount has already happened elsewhere - see [`Self::has_runnable_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchContentRef {
    pub kind: Option<LaunchContentKind>,
    pub container: Option<LaunchContainerKind>,
    pub resolved_path: Option<PathBuf>,
    pub requires_mount: bool,
    /// What was actually observed, in a person's words - this module's own
    /// equivalent of provenance, matching the convention
    /// [`crate::content_evidence::ContentEvidence::detail`] already uses.
    pub provenance: String,
}

impl LaunchContentRef {
    pub fn has_runnable_path(&self) -> bool {
        self.resolved_path.is_some()
    }
}

/// What a [`LaunchCandidate`] would actually launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    /// A discovered standalone adapter profile
    /// (e.g. `duckstation`/`pcsx2`/`dolphin`).
    Standalone {
        /// Matches [`crate::launch::platform_map::LaunchCompatibility::standalone_adapters`]
        /// entries and [`crate::patch_manager::remember_emulator_profile_to`]'s
        /// own `adapter` key.
        adapter_id: &'static str,
        profile_id: String,
        profile_path: Option<PathBuf>,
    },
    /// An installed RetroArch core whose own `.info` metadata resolved to
    /// this plan's platform - see
    /// [`crate::launch::platform_map::retroarch_platform_candidate`].
    RetroArchCore {
        profile: ProfileRef,
        core_stem: String,
        platform_id: &'static str,
    },
}

/// How this candidate came to be the one worth calling out, if at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidatePreference {
    /// Matches a caller-supplied [`RememberedPreference`].
    Remembered,
    /// The only eligible candidate found for this platform.
    SoleEligible,
    /// More than one eligible candidate exists and nothing distinguishes
    /// them yet.
    Undetermined,
}

/// One way this game could potentially be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCandidate {
    pub target: LaunchTarget,
    pub content: LaunchContentRef,
    pub firmware: FirmwareReadiness,
    pub blockers: Vec<LaunchBlocker>,
    pub warnings: Vec<LaunchWarning>,
    pub readiness: LaunchReadiness,
    pub preference: CandidatePreference,
}

impl LaunchCandidate {
    /// The single RetroArch Play-eligibility rule, shared by the GUI request
    /// builder and the click-time preflight.
    ///
    /// - no blockers, ever;
    /// - `Ready` with no warnings (unchanged), or
    /// - `ReadyWithWarnings` where there is at least one warning, EVERY
    ///   warning is allow-listed ([`LaunchWarningKind::permits_retroarch_play`])
    ///   and the candidate's firmware readiness is `PresentUnverified` (the
    ///   only state that produces that warning). `Blocked`, `Missing`,
    ///   `Unknown` or any other warning kind never qualify.
    pub fn retroarch_play_eligible(&self) -> bool {
        if !self.blockers.is_empty() {
            return false;
        }
        match self.readiness {
            LaunchReadiness::Ready => self.warnings.is_empty(),
            LaunchReadiness::ReadyWithWarnings => {
                // A save-folder warning alone never withdraws Play (owner
                // decision 2026-11-13): judge the rest exactly as if it were
                // absent, so it cannot hide or add any other condition.
                let others: Vec<&LaunchWarning> = self
                    .warnings
                    .iter()
                    .filter(|w| w.kind != LaunchWarningKind::RetroArchSaveDirectoryUnusable)
                    .collect();
                if others.is_empty() {
                    return !self.warnings.is_empty();
                }
                // The firmware warning needs unverified-but-present firmware
                // behind it. Without it (the identity warning on its own) the
                // firmware must already be fine: never missing or unknown.
                let firmware_warned = self
                    .warnings
                    .iter()
                    .any(|warning| warning.kind == LaunchWarningKind::FirmwarePresentUnverified);
                let firmware_ok = if firmware_warned {
                    self.firmware == FirmwareReadiness::PresentUnverified
                } else {
                    matches!(
                        self.firmware,
                        FirmwareReadiness::NotRequired | FirmwareReadiness::Verified
                    )
                };
                !self.warnings.is_empty()
                    && firmware_ok
                    && self
                        .warnings
                        .iter()
                        .all(|warning| warning.kind.permits_retroarch_play())
            }
            LaunchReadiness::Blocked => false,
        }
    }
}

/// Full description of every currently-knowable way to play one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// `None` when [`CanonicalIdentityStatus`] was `Unknown`/`Conflicting` -
    /// this plan never invents a platform to fill it in.
    pub platform_id: Option<String>,
    pub game_key: Option<String>,
    pub candidates: Vec<LaunchCandidate>,
    pub summary: LaunchPlanSummary,
    /// Optional read-only topology projection. `None` preserves the exact
    /// single-media plan contract for callers that have no media set.
    pub media_topology: Option<crate::launch::topology::MediaTopologyLaunchProjection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LaunchPlanSummary {
    pub candidates: usize,
    pub ready: usize,
    pub ready_with_warnings: usize,
    pub blocked: usize,
}

/// One caller-discovered standalone emulator profile, projected to the
/// small shape this planner needs. See the module doc comment for why this
/// exists instead of the real per-adapter profile types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneProfileInput {
    /// Matches [`crate::launch::platform_map::LaunchCompatibility::standalone_adapters`].
    pub adapter_id: &'static str,
    pub profile_id: String,
    pub profile_path: Option<PathBuf>,
    /// Whether the adapter itself already considers this profile usable
    /// (its own `eligible` field - never recomputed here).
    pub eligible: bool,
    /// Already projected via [`crate::launch::readiness`] - this planner
    /// never re-derives it from an adapter-specific enum.
    pub firmware: FirmwareReadiness,
}

/// A caller-supplied remembered profile choice, decoupled from
/// [`crate::patch_manager::RememberedEmulatorProfile`] so this module does
/// not need to import the profile-memory file format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RememberedPreference {
    pub adapter_id: String,
    pub profile_id: String,
}

fn identity_blocker(status: &CanonicalIdentityStatus) -> Option<LaunchBlocker> {
    match status {
        CanonicalIdentityStatus::Resolved(_) => None,
        CanonicalIdentityStatus::Unknown => Some(LaunchBlocker::new(
            LaunchBlockerKind::IdentityUnresolved,
            "canonical game identity could not be resolved",
        )),
        CanonicalIdentityStatus::Conflicting => Some(LaunchBlocker::new(
            LaunchBlockerKind::IdentityConflict,
            "canonical game identity evidence conflicts and was not resolved to one answer",
        )),
    }
}

pub(crate) fn content_blocker(content: &LaunchContentRef) -> Option<LaunchBlocker> {
    if content.has_runnable_path() {
        return None;
    }
    // A disc sheet that failed inspection carries the inspector's own reason
    // (which track is missing, shared or unsafe) as its provenance.
    if content.kind == Some(LaunchContentKind::OpticalDisc)
        && content.container.is_none()
        && content.provenance.starts_with("CUE/BIN disc")
    {
        return Some(LaunchBlocker::new(
            LaunchBlockerKind::ContentNotResolved,
            content.provenance.clone(),
        ));
    }
    // A record whose last inspection did not finish: say so and how to
    // recover, not the generic "no path".
    if let Some(reason) = content
        .provenance
        .strip_prefix(super::evidence_freshness::INSPECTION_INCOMPLETE_PROVENANCE)
    {
        return Some(LaunchBlocker::new(
            LaunchBlockerKind::InspectionIncomplete,
            reason.to_string(),
        ));
    }
    let detail = if content.requires_mount {
        "content is inside a container that has not been mounted, so no runnable path exists yet"
    } else {
        "no runnable content path was resolved"
    };
    Some(LaunchBlocker::new(
        LaunchBlockerKind::ContentNotResolved,
        detail,
    ))
}

/// Message shown when any RetroArch core (FBNeo, MAME libretro cores, ...) is offered an extracted arcade set.
pub(crate) const ARCADE_SET_NEEDS_ARCHIVE_MESSAGE: &str = "RetroArch needs this arcade set as a ZIP or other supported archive. Your game is stored as an extracted MAME set, so use MAME for this copy.";

/// Blocks RetroArch cores on an extracted arcade set directory. Applies only
/// to `LaunchContentKind::ExtractedArcadeSet`; other content is untouched.
pub(crate) fn retroarch_arcade_layout_blocker(
    content: &LaunchContentRef,
    _core_stem: &str,
) -> Option<LaunchBlocker> {
    (content.kind == Some(LaunchContentKind::ExtractedArcadeSet)).then(|| {
        LaunchBlocker::new(
            LaunchBlockerKind::RetroArchArcadeSetNeedsArchive,
            ARCADE_SET_NEEDS_ARCHIVE_MESSAGE,
        )
    })
}

fn firmware_condition(
    firmware: FirmwareReadiness,
) -> (Option<LaunchBlocker>, Option<LaunchWarning>) {
    match firmware {
        FirmwareReadiness::Verified | FirmwareReadiness::NotRequired => (None, None),
        FirmwareReadiness::PresentUnverified => (
            None,
            Some(LaunchWarning::new(
                LaunchWarningKind::FirmwarePresentUnverified,
                "required firmware is present but its contents were not verified",
            )),
        ),
        FirmwareReadiness::EmulatorChooses => (
            None,
            Some(LaunchWarning::new(
                LaunchWarningKind::Pcsx2ChoosesBios,
                crate::patch_manager::PCSX2_CHOOSES_WORDS,
            )),
        ),
        FirmwareReadiness::Missing => (
            Some(LaunchBlocker::new(
                LaunchBlockerKind::RequiredFirmwareMissing,
                "required firmware/BIOS is missing",
            )),
            None,
        ),
        // Honest uncertainty is not a proven failure: Phase 1 surfaces the
        // readiness value on the candidate itself (never hidden) but does
        // not block or warn on it - see `readiness.rs`'s own doc comment.
        FirmwareReadiness::Unknown => (None, None),
    }
}

const SYSTEM_FILES_NOT_CHECKED: &str = "Nothing needs doing: the system files are there. EmuWiz \
    has not checked their contents, so if a game does not start, one of them may be the wrong \
    version";

/// Visible text for a RetroArch candidate's unverified-firmware warning. A
/// small card shows its first two lines only: what it means comes first, the
/// files that were found last.
pub(crate) fn unverified_firmware_detail(
    info: &crate::emulator_environment::retroarch::CoreInfoFinding,
) -> String {
    use crate::emulator_environment::retroarch::{CoreInfoFinding, FirmwarePresence};
    let names: Vec<&str> = match info {
        CoreInfoFinding::Found { firmware, .. } => firmware
            .iter()
            .filter(|entry| {
                !entry.optional && entry.presence == FirmwarePresence::PresentUnverified
            })
            .filter_map(|entry| entry.path.as_deref())
            .collect(),
        _ => Vec::new(),
    };
    if names.is_empty() {
        format!("{SYSTEM_FILES_NOT_CHECKED}.")
    } else {
        format!("{SYSTEM_FILES_NOT_CHECKED}: {}.", names.join(", "))
    }
}

/// Blocker text naming the required files that are missing.
pub(crate) fn missing_firmware_detail(
    info: &crate::emulator_environment::retroarch::CoreInfoFinding,
) -> String {
    use crate::emulator_environment::retroarch::{CoreInfoFinding, FirmwarePresence};
    let names: Vec<&str> = match info {
        CoreInfoFinding::Found { firmware, .. } => {
            crate::launch::readiness::effective_required_firmware(firmware)
                .into_iter()
                .filter(|group| group.presence == FirmwarePresence::Missing)
                .flat_map(|group| group.members)
                .filter(|entry| entry.presence == FirmwarePresence::Missing)
                .filter_map(|entry| entry.path.as_deref())
                .collect()
        }
        _ => Vec::new(),
    };
    if names.is_empty() {
        "required firmware/BIOS is missing".into()
    } else {
        format!("required firmware/BIOS is missing: {}", names.join(", "))
    }
}

fn readiness_from(blockers: &[LaunchBlocker], warnings: &[LaunchWarning]) -> LaunchReadiness {
    if !blockers.is_empty() {
        LaunchReadiness::Blocked
    } else if !warnings.is_empty() {
        LaunchReadiness::ReadyWithWarnings
    } else {
        LaunchReadiness::Ready
    }
}

fn build_standalone_candidates(
    platform_id: &str,
    content: &LaunchContentRef,
    profiles: &[StandaloneProfileInput],
) -> Vec<LaunchCandidate> {
    let compat = launch_compatibility_for_platform(platform_id);
    profiles
        .iter()
        // A registered emulator names its own systems; every other adapter
        // must be in the platform's row.
        .filter(|profile| {
            profile.adapter_id == CUSTOM_STANDALONE_ADAPTER
                || compat.is_some_and(|row| row.standalone_adapters.contains(&profile.adapter_id))
        })
        // Native Atari800 is given `.atr` disks only; for any other Atari
        // 8-bit format it is not a route at all, ready or blocked.
        .filter(|profile| {
            profile.adapter_id != "atari800"
                || content.resolved_path.as_deref().is_some_and(|path| {
                    path.extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("atr"))
                })
        })
        // Native Caprice32 is given direct `.dsk`/`.cdt` images only. The
        // suffix only scopes the route; identity is checked separately.
        .filter(|profile| {
            profile.adapter_id != "caprice32"
                || content.resolved_path.as_deref().is_some_and(|path| {
                    path.extension().is_some_and(|extension| {
                        extension.eq_ignore_ascii_case("dsk")
                            || extension.eq_ignore_ascii_case("cdt")
                    })
                })
        })
        .map(|profile| {
            let mut blockers = Vec::new();
            let mut warnings = Vec::new();
            if !profile.eligible {
                blockers.push(LaunchBlocker::new(
                    LaunchBlockerKind::ProfileIneligible,
                    "the discovered profile is not eligible",
                ));
            }
            // MAME plays an arcade set from its ZIP in place, searching its
            // ROM path: nothing is mounted for it, so "not mounted" is not a
            // content blocker for MAME. MAME's own command plan still blocks
            // when the set cannot be resolved.
            let mame_plays_in_place = profile.adapter_id == "mame"
                && !content.has_runnable_path()
                && content.requires_mount;
            if !mame_plays_in_place && let Some(blocker) = content_blocker(content) {
                blockers.push(blocker);
            }
            let (firmware_blocker, firmware_warning) = firmware_condition(profile.firmware);
            blockers.extend(firmware_blocker);
            warnings.extend(firmware_warning);
            let readiness = readiness_from(&blockers, &warnings);
            LaunchCandidate {
                target: LaunchTarget::Standalone {
                    adapter_id: profile.adapter_id,
                    profile_id: profile.profile_id.clone(),
                    profile_path: profile.profile_path.clone(),
                },
                content: content.clone(),
                firmware: profile.firmware,
                blockers,
                warnings,
                readiness,
                preference: CandidatePreference::Undetermined,
            }
        })
        .collect()
}

struct RetroArchCoreMatch {
    profile: ProfileRef,
    core_stem: String,
    info: CoreInfoFinding,
}

/// Whether any installed RetroArch core in `environment` resolves to
/// `platform_id` - the route an unidentified game's one-time try or
/// remembered launch choice can use. Says nothing about firmware, content or
/// any other check, which the plan still performs.
pub fn retroarch_core_installed_for(
    platform_id: &str,
    environment: &RetroArchEnvironmentReport,
) -> bool {
    !matching_retroarch_cores(platform_id, environment).is_empty()
}

fn matching_retroarch_cores(
    platform_id: &str,
    environment: &RetroArchEnvironmentReport,
) -> Vec<RetroArchCoreMatch> {
    let mut matches = Vec::new();
    for profile in &environment.profiles {
        // Both Flatpak scopes read the same per-user settings and cores
        // folder, so each lists the same cores whether or not the app is
        // installed for that scope (or at all: the folder outlives an
        // uninstall). Only a scope whose app is installed is a way to play;
        // the other would be a second, identical-looking option that can
        // never start and would tie with the real one.
        if profile.profile_kind == ProfileKind::Flatpak && !profile.evidence.flatpak_metadata_found
        {
            continue;
        }
        for core in &profile.cores {
            if platform_id == crate::launch::msx_turbo_r::PLATFORM {
                if let Some(info) = turbo_r_core_info(core) {
                    matches.push(RetroArchCoreMatch {
                        profile: ProfileRef {
                            profile_kind: profile.profile_kind,
                            scope: profile.scope,
                        },
                        core_stem: core.core_stem.clone(),
                        info,
                    });
                }
                continue;
            }
            if retroarch_platform_matches(&core.info, platform_id) {
                matches.push(RetroArchCoreMatch {
                    profile: ProfileRef {
                        profile_kind: profile.profile_kind,
                        scope: profile.scope,
                    },
                    core_stem: core.core_stem.clone(),
                    info: core.info.clone(),
                });
            }
        }
    }
    matches
}

/// The core's information as an MSX turbo R game needs it: that computer's own
/// system files, which discovery lists as optional for the core's other
/// systems, are required. `None` when the core does not have the computer: no
/// core's `.info` names it, so it is discovery's finding in the core itself.
fn turbo_r_core_info(
    core: &crate::emulator_environment::retroarch::CoreFinding,
) -> Option<CoreInfoFinding> {
    use crate::launch::msx_turbo_r::SYSTEM_FILES;
    let mut info = core.info.clone();
    let CoreInfoFinding::Found { firmware, .. } = &mut info else {
        return None;
    };
    let mut found = false;
    for entry in firmware.iter_mut() {
        if (entry.path.as_deref()).is_some_and(|path| SYSTEM_FILES.contains(&path)) {
            entry.optional = false;
            found = true;
        }
    }
    found.then_some(info)
}

/// Whether a RetroArch core's CHD support is something this planner cannot
/// vouch for. Only PlayStation is covered: the Beetle PSX build installed by
/// some distributions predates CHD support while its `.info` still lists
/// `chd`, so the metadata proves nothing about the binary.
fn retroarch_chd_support_unconfirmed(
    platform_id: &str,
    core_stem: &str,
    content: &LaunchContentRef,
) -> bool {
    platform_id == "PSX"
        && psx_chd_content(content)
        && !PSX_CHD_BOOTED_RETROARCH_CORES.contains(&core_stem)
}

/// The RetroArch PlayStation core preferred for CHD over DuckStation and the
/// other cores (see `apply_preference`): SwanStation is built on DuckStation
/// and booted CHD discs in a sandboxed smoke test.
pub(crate) const PSX_CHD_CAPABLE_RETROARCH_CORES: &[&str] = &["swanstation"];

/// RetroArch PlayStation cores seen to boot a CHD disc, so Play is offered
/// for one. PCSX ReARMed and SwanStation each booted a CHD disc and a CHD
/// playlist in the stock Flatpak RetroArch with no BIOS installed (libretro
/// builds of 2026-12-04). Beetle PSX read the same CHD but stopped at its
/// missing BIOS, so a boot was not seen and it keeps the warning: some
/// distribution builds predate CHD support while their `.info` lists `chd`.
/// This list never changes which route is preferred.
pub(crate) const PSX_CHD_BOOTED_RETROARCH_CORES: &[&str] = &["swanstation", "pcsx_rearmed"];

fn psx_chd_content(content: &LaunchContentRef) -> bool {
    content.container == Some(LaunchContainerKind::Chd)
        || content.resolved_path.as_deref().is_some_and(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("chd"))
        })
}

/// Drops cores whose own `.info` does not list the content's file extension,
/// but only when at least one matching core does. A core that cannot open the
/// file is never a valid "second choice" (and made unrelated cores look like
/// an ambiguity: `.fds` on an install whose only FDS-capable core is Mesen),
/// while unusual containers nothing lists (for example ZIP) are untouched.
fn narrow_cores_by_extension(matches: &mut Vec<RetroArchCoreMatch>, content: &LaunchContentRef) {
    let Some(extension) = content
        .resolved_path
        .as_deref()
        .and_then(|path| path.extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return;
    };
    // RetroArch extracts archives for cores that never list them, so an
    // archive extension says nothing about which core can play the game.
    if matches!(extension.as_str(), "zip" | "7z") {
        return;
    }
    let supports = |info: &CoreInfoFinding| match info {
        CoreInfoFinding::Found {
            supported_extensions,
            ..
        } => {
            supported_extensions.is_empty()
                || supported_extensions
                    .iter()
                    .any(|listed| listed.eq_ignore_ascii_case(&extension))
        }
        _ => true,
    };
    if matches.iter().any(|m| supports(&m.info)) {
        matches.retain(|m| supports(&m.info));
    }
}

/// Readiness reflects the last RetroArch scan, so every save-folder finding
/// says how to re-check after a fix (owner decision 2026-11-13).
pub const RETROARCH_RECHECK_HINT: &str =
    "After fixing this folder or changing RetroArch settings, refresh RetroArch to check again.";

/// Visible warnings for the save-file/save-state folders a launch of
/// `found` would use: the core's per-core override value when it sets one,
/// otherwise `retroarch.cfg`'s. Folders that are usable, or that RetroArch
/// leaves at its own default, produce nothing.
fn retroarch_save_directory_warnings(
    environment: &RetroArchEnvironmentReport,
    found: &RetroArchCoreMatch,
) -> Vec<LaunchWarning> {
    use crate::emulator_environment::retroarch::{PathPurpose, SaveDirectoryStatus};
    let Some(profile) = environment.profiles.iter().find(|profile| {
        profile.profile_kind == found.profile.profile_kind && profile.scope == found.profile.scope
    }) else {
        return Vec::new();
    };
    let core_name = match &found.info {
        CoreInfoFinding::Found { core_name, .. } => core_name.as_deref(),
        _ => None,
    };
    let mut warnings = Vec::new();
    for purpose in [PathPurpose::Saves, PathPurpose::SaveStates] {
        let of = |name: Option<&str>| {
            profile
                .save_directories
                .iter()
                .find(|f| f.purpose == purpose && f.core_name.as_deref() == name)
        };
        let Some(finding) = core_name
            .and_then(|name| of(Some(name)))
            .or_else(|| of(None))
        else {
            continue;
        };
        let (what, menu, at_risk) = if purpose == PathPurpose::Saves {
            ("save-file folder", "Save Files", "In-game progress")
        } else {
            ("save-state folder", "Save States", "Save states")
        };
        let source = match &finding.core_name {
            Some(core) => format!("the {core} core override {}", finding.settings_file.display),
            None => format!("RetroArch's settings {}", finding.settings_file.display),
        };
        let key = finding.config_key;
        let folder = finding
            .directory
            .as_ref()
            .map_or_else(String::new, |dir| format!(" {}", dir.display));
        let fix =
            format!("choose an existing folder in RetroArch under Settings > Directory > {menu}");
        let detail = match finding.status {
            SaveDirectoryStatus::Usable => continue,
            SaveDirectoryStatus::Missing => format!(
                "RetroArch's {what}{folder} (`{key}` in {source}) does not exist. RetroArch ignores a missing folder and writes beside the game file instead, where saves may be lost or not found. Create the folder, or {fix}."
            ),
            SaveDirectoryStatus::NotADirectory => format!(
                "RetroArch's {what}{folder} (`{key}` in {source}) is not a folder, so RetroArch ignores it and writes beside the game file instead. Remove or rename what is there and create the folder, or {fix}."
            ),
            SaveDirectoryStatus::Symlink => format!(
                "RetroArch's {what}{folder} (`{key}` in {source}) is a symbolic link, which EmuWiz does not follow, so it cannot confirm saves will be kept. Point the setting at the real folder, or {fix}."
            ),
            SaveDirectoryStatus::NotWritable => format!(
                "RetroArch's {what}{folder} (`{key}` in {source}) cannot be written by your user account, so RetroArch cannot store saves there. Give your account write permission on the folder, or {fix}."
            ),
            SaveDirectoryStatus::Uncheckable => format!(
                "EmuWiz could not check RetroArch's {what}{folder} (`{key}` in {source}), so it cannot confirm saves will be kept. Make sure the setting names an existing folder you can write to, or {fix}."
            ),
        };
        warnings.push(LaunchWarning::new(
            LaunchWarningKind::RetroArchSaveDirectoryUnusable,
            format!("{at_risk} may fail to save. {detail} {RETROARCH_RECHECK_HINT}"),
        ));
    }
    warnings
}

/// RetroArch PlayStation cores that start a disc only with the BIOS of the
/// disc's own region. Measured in a stock Flatpak RetroArch with libretro's
/// builds of 2026-12-04: Beetle PSX and Beetle PSX HW opened a European disc
/// and stopped at "Firmware is missing: scph5502.bin". PCSX ReARMed and
/// SwanStation started the same disc with no BIOS at all.
pub(crate) const PSX_OWN_REGION_BIOS_CORES: &[&str] = &["mednafen_psx", "mednafen_psx_hw"];

/// (region as file names spell it, as shown, its BIOS file).
const PSX_REGION_BIOS: [(&str, &str, &str); 3] = [
    ("japan", "Japan", "scph5500.bin"),
    ("usa", "USA", "scph5501.bin"),
    ("europe", "Europe", "scph5502.bin"),
];

/// Index into [`PSX_REGION_BIOS`] of the region a PlayStation serial names.
fn psx_serial_region(text: &str) -> Option<usize> {
    let text = text.trim().as_bytes();
    if text.len() < 5
        || !text[..4].iter().all(u8::is_ascii_alphabetic)
        || !(text[4] == b'-' || text[4] == b'_' || text[4].is_ascii_digit())
    {
        return None;
    }
    match text[..4].to_ascii_uppercase().as_slice() {
        b"SLPS" | b"SLPM" | b"SCPS" | b"SCPM" | b"SIPS" | b"PAPX" => Some(0),
        b"SLUS" | b"SCUS" => Some(1),
        b"SLES" | b"SCES" | b"SLED" | b"SCED" => Some(2),
        _ => None,
    }
}

/// The game's region: from its serial when the identity is one, otherwise
/// from the region its own file name states. `None` when neither says.
fn psx_game_region(game_key: &str, content: &LaunchContentRef) -> Option<usize> {
    psx_serial_region(game_key).or_else(|| {
        let stem = content.resolved_path.as_deref()?.file_stem()?.to_str()?;
        let region = crate::media_set::filename_evidence(stem, None)
            .variant
            .region?;
        PSX_REGION_BIOS
            .iter()
            .position(|(spelled, ..)| *spelled == region)
    })
}

/// A Beetle PSX core is ready only with the BIOS of the game's own region:
/// another region's BIOS does not start the game. No blocker when every
/// regional BIOS is installed, when the core's information does not list
/// them, or when a file's presence could not be judged.
fn psx_region_bios_blocker(
    platform_id: &str,
    core_stem: &str,
    info: &crate::emulator_environment::retroarch::CoreInfoFinding,
    game_key: &str,
    content: &LaunchContentRef,
) -> Option<LaunchBlocker> {
    use crate::emulator_environment::retroarch::{CoreInfoFinding, FirmwarePresence};
    if platform_id != "PSX" || !PSX_OWN_REGION_BIOS_CORES.contains(&core_stem) {
        return None;
    }
    let CoreInfoFinding::Found { firmware, .. } = info else {
        return None;
    };
    let presence = |file: &str| {
        firmware
            .iter()
            .filter(|entry| !entry.optional)
            .find(|entry| {
                entry
                    .path
                    .as_deref()
                    .and_then(|path| path.rsplit('/').next())
                    .is_some_and(|name| name.eq_ignore_ascii_case(file))
            })
            .map(|entry| entry.presence)
    };
    let found: Vec<Option<FirmwarePresence>> = PSX_REGION_BIOS
        .iter()
        .map(|(_, _, file)| presence(file))
        .collect();
    if found
        .iter()
        .any(|presence| matches!(presence, None | Some(FirmwarePresence::Unknown)))
        || found
            .iter()
            .all(|presence| *presence == Some(FirmwarePresence::PresentUnverified))
    {
        return None;
    }
    let installed = PSX_REGION_BIOS
        .iter()
        .zip(&found)
        .filter(|(_, presence)| **presence == Some(FirmwarePresence::PresentUnverified))
        .map(|((_, shown, file), _)| format!("{file} ({shown})"))
        .collect::<Vec<_>>()
        .join(", ");
    let detail = match psx_game_region(game_key, content) {
        Some(region) if found[region] == Some(FirmwarePresence::PresentUnverified) => return None,
        Some(region) => {
            let (_, shown, file) = PSX_REGION_BIOS[region];
            format!(
                "this is a {shown} game and RetroArch core {core_stem} needs the {shown} BIOS for it: {file} is missing. Installed: {installed}, which this core does not use for a {shown} game. Add {file}, or use the PCSX ReARMed or SwanStation core, or DuckStation"
            )
        }
        None => format!(
            "EmuWiz cannot tell which region this game is from, and RetroArch core {core_stem} needs the BIOS of the game's own region. Installed: {installed}. To play it, add scph5500.bin if it is a Japanese game, scph5501.bin if it is a USA game or scph5502.bin if it is a European game (with all three, every game is ready), or use the PCSX ReARMed or SwanStation core, or DuckStation"
        ),
    };
    Some(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        detail,
    ))
}

fn build_retroarch_candidates(
    platform_id: &'static str,
    game_key: &str,
    content: &LaunchContentRef,
    environment: &RetroArchEnvironmentReport,
    core_hints: &[&'static str],
) -> Vec<LaunchCandidate> {
    let mut matches = matching_retroarch_cores(platform_id, environment);
    narrow_cores_by_extension(&mut matches, content);
    if matches.is_empty() {
        return Vec::new();
    }
    let distinct_stems: std::collections::BTreeSet<String> =
        matches.iter().map(|m| m.core_stem.clone()).collect();
    // More than one genuinely different core resolves to this platform.
    // If a reviewed hint names exactly one of them, that one is preferred
    // (ranking only - it never decided the platform, only which
    // already-valid core to prefer); otherwise automatic selection would
    // be unsafe and every tied candidate is blocked as ambiguous.
    // `core_hints` is an ordered, reviewed preference: the first named core
    // that is actually installed wins. (Every platform but NES names exactly
    // one core, so this is the same rule as before for them.)
    let hinted: Vec<String> = core_hints
        .iter()
        .find(|hint| distinct_stems.contains(**hint))
        .map(|hint| vec![(*hint).to_string()])
        .unwrap_or_default();
    let ambiguous = distinct_stems.len() > 1 && hinted.len() != 1;

    matches
        .into_iter()
        .map(|found| {
            let mut blockers = Vec::new();
            let mut warnings = Vec::new();
            if let Some(blocker) = content_blocker(content) {
                blockers.push(blocker);
            }
            if let Some(blocker) = retroarch_arcade_layout_blocker(content, &found.core_stem) {
                blockers.push(blocker);
            }
            let firmware = retroarch_core_firmware_readiness(&found.info);
            let (firmware_blocker, mut firmware_warning) = firmware_condition(firmware);
            if let Some(warning) = firmware_warning.as_mut() {
                warning.detail = unverified_firmware_detail(&found.info);
            }
            let firmware_blocker = firmware_blocker.map(|mut blocker| {
                blocker.detail = missing_firmware_detail(&found.info);
                blocker
            });
            if firmware_blocker.is_none() {
                blockers.extend(psx_region_bios_blocker(
                    platform_id,
                    &found.core_stem,
                    &found.info,
                    game_key,
                    content,
                ));
            }
            blockers.extend(firmware_blocker);
            warnings.extend(firmware_warning);
            if ambiguous {
                blockers.push(LaunchBlocker::new(
                    LaunchBlockerKind::AmbiguousCore,
                    format!(
                        "more than one installed RetroArch core resolves to {platform_id} and none is reviewed-preferred"
                    ),
                ));
            }
            warnings.extend(retroarch_save_directory_warnings(environment, &found));
            if retroarch_chd_support_unconfirmed(platform_id, &found.core_stem, content) {
                warnings.push(LaunchWarning::new(
                    LaunchWarningKind::RetroArchChdSupportUnconfirmed,
                    format!(
                        "RetroArch core {} lists CHD as supported, but this installed build may not be able to read CHD; this is not confirmed until it is run",
                        found.core_stem
                    ),
                ));
            }
            let readiness = readiness_from(&blockers, &warnings);
            let preference = if hinted.contains(&found.core_stem) {
                CandidatePreference::SoleEligible
            } else {
                CandidatePreference::Undetermined
            };
            LaunchCandidate {
                target: LaunchTarget::RetroArchCore {
                    profile: found.profile,
                    core_stem: found.core_stem,
                    platform_id,
                },
                content: content.clone(),
                firmware,
                blockers,
                warnings,
                readiness,
                preference,
            }
        })
        .collect()
}

/// Standalone adapters added beside an already working route for the same
/// platform. Becoming ready must never take over (or stall) the Play action
/// of a game that another emulator already starts: see `apply_preference`.
/// Native Mesen 2 and Caprice32 join Atari800 here: a game RetroArch already
/// plays keeps that route, and the native emulator is used only when chosen
/// or the sole route.
const OPT_IN_STANDALONE_ADAPTERS: &[&str] =
    &["atari800", "mesen", "caprice32", CUSTOM_STANDALONE_ADAPTER];

/// The adapter id of every emulator the player registered themselves
/// ([`crate::custom_emulator`]): the profile id says which one
/// (`custom:<id>`). It is a candidate like any other, but never the
/// automatic route, not even the only one: it starts when the player chose
/// it.
pub const CUSTOM_STANDALONE_ADAPTER: &str = "custom";

/// The reverse case: standalone adapters that were already the only Play
/// route for their games before a catalogue identity let RetroArch cores
/// join the plan. Native Hatari was the sole route for a loose `.st`/`.stx`
/// disk (the local Hatari lane), so when one native Hatari candidate can
/// start, a RetroArch core for the same game is an explicit choice, never
/// the automatic one: verification must not turn one-click native Play into
/// a question or a different emulator (#753 review S3).
const INCUMBENT_STANDALONE_ADAPTERS: &[&str] = &["hatari"];

/// Standalone adapters that are opt-in only for one content extension,
/// because the adapter id is shared with routes that keep automatic Play.
/// Native Amiberry for a verified single-disk ADF (#753) joined beside
/// FS-UAE and RetroArch PUAE, which already played those disks: it must never
/// take over or stall their Play. Amiberry's WHDLoad and CD32/CDTV routes
/// (never `.adf` content) are unchanged.
const OPT_IN_STANDALONE_ADAPTER_CONTENT: &[(&str, &str)] = &[("amiberry", "adf")];

/// Whether `candidate` is an opt-in native route (`OPT_IN_STANDALONE_ADAPTERS`,
/// or `OPT_IN_STANDALONE_ADAPTER_CONTENT` for its content): never the
/// automatic route while another route can start the game.
#[must_use]
pub fn opt_in_standalone(candidate: &LaunchCandidate) -> bool {
    let LaunchTarget::Standalone { adapter_id, .. } = &candidate.target else {
        return false;
    };
    OPT_IN_STANDALONE_ADAPTERS.contains(adapter_id)
        || OPT_IN_STANDALONE_ADAPTER_CONTENT
            .iter()
            .any(|(adapter, extension)| {
                adapter == adapter_id
                    && candidate
                        .content
                        .resolved_path
                        .as_deref()
                        .and_then(|path| path.extension())
                        .and_then(|found| found.to_str())
                        .is_some_and(|found| found.eq_ignore_ascii_case(extension))
            })
}

/// Applies remembered-profile preference to standalone candidates, and
/// surfaces [`LaunchWarningKind::MultipleEligibleProfiles`] when more than
/// one is eligible and nothing is remembered.
fn apply_preference(candidates: &mut [LaunchCandidate], remembered: &[RememberedPreference]) {
    // A blocked candidate can never be the preferred one: a reviewed core hint
    // on a candidate that cannot launch must not outrank (or hide) a ready
    // route.
    for candidate in candidates.iter_mut() {
        if candidate.readiness == LaunchReadiness::Blocked {
            candidate.preference = CandidatePreference::Undetermined;
        }
    }
    let eligible_indices: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.readiness != LaunchReadiness::Blocked)
        .map(|(index, _)| index)
        .collect();

    let mut remembered_index = None;
    for &index in &eligible_indices {
        if let LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } = &candidates[index].target
            && remembered.iter().any(|preference| {
                preference.adapter_id == *adapter_id && preference.profile_id == *profile_id
            })
        {
            remembered_index = Some(index);
            break;
        }
    }

    if let Some(index) = remembered_index {
        candidates[index].preference = CandidatePreference::Remembered;
        return;
    }

    // A registered emulator is never picked by itself, not even when it is the
    // only route: it is there to be chosen.
    let eligible_indices: Vec<usize> = eligible_indices
        .into_iter()
        .filter(|&index| {
            let custom = matches!(
                &candidates[index].target,
                LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == CUSTOM_STANDALONE_ADAPTER
            );
            if custom {
                candidates[index].preference = CandidatePreference::Undetermined;
            }
            !custom
        })
        .collect();

    // Opt-in native routes never compete for the automatic choice. A game
    // that already has another ready route keeps it for Play; the native
    // route stays an explicit choice ("Use once" / a saved default), and it
    // becomes the automatic route only when there is no other route.
    let opt_in = opt_in_standalone;
    // "Another route" is one that is ready, or one that only waits for the
    // person to pick between tied RetroArch cores. That tie is a question for
    // the person: a ready native route must not answer it by default.
    let waits_for_core_choice = |candidate: &LaunchCandidate| {
        !candidate.blockers.is_empty()
            && candidate
                .blockers
                .iter()
                .all(|blocker| blocker.kind == LaunchBlockerKind::AmbiguousCore)
    };
    let another_route = candidates.iter().any(|candidate| {
        !opt_in(candidate)
            && (candidate.readiness != LaunchReadiness::Blocked || waits_for_core_choice(candidate))
    });
    let eligible_indices: Vec<usize> = if another_route {
        eligible_indices
            .into_iter()
            .filter(|&index| {
                if opt_in(&candidates[index]) {
                    candidates[index].preference = CandidatePreference::Undetermined;
                    false
                } else {
                    true
                }
            })
            .collect()
    } else {
        eligible_indices
    };

    let incumbent = |candidate: &LaunchCandidate| {
        matches!(
            &candidate.target,
            LaunchTarget::Standalone { adapter_id, .. }
                if INCUMBENT_STANDALONE_ADAPTERS.contains(adapter_id)
        )
    };
    let eligible_indices: Vec<usize> = if eligible_indices
        .iter()
        .filter(|&&index| incumbent(&candidates[index]))
        .count()
        == 1
    {
        eligible_indices
            .into_iter()
            .filter(|&index| {
                if matches!(candidates[index].target, LaunchTarget::RetroArchCore { .. }) {
                    candidates[index].preference = CandidatePreference::Undetermined;
                    false
                } else {
                    true
                }
            })
            .collect()
    } else {
        eligible_indices
    };

    // PlayStation CHD content: prefer the route with the strongest CHD
    // evidence, but only when that route can really start. Tier 0 is a known
    // CHD-capable RetroArch core (SwanStation), tier 1 the standalone
    // DuckStation adapter, tier 2 every other RetroArch PSX core. The best
    // tier that has a clean candidate (Ready, no warning, not a Flatpak
    // profile) is kept for automatic selection and
    // every other PSX CHD candidate is demoted to an explicit choice. When no
    // candidate is clean nothing is demoted. Other candidates are untouched.
    let chd_tier = |candidate: &LaunchCandidate| -> Option<u8> {
        if !psx_chd_content(&candidate.content) {
            return None;
        }
        match &candidate.target {
            LaunchTarget::RetroArchCore {
                platform_id,
                core_stem,
                ..
            } if *platform_id == "PSX" => Some(
                if PSX_CHD_CAPABLE_RETROARCH_CORES.contains(&core_stem.as_str()) {
                    0
                } else {
                    2
                },
            ),
            LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "duckstation" => Some(1),
            _ => None,
        }
    };
    // A Flatpak RetroArch can be started for plain Play (since 2026-12-04),
    // but it is deliberately still not what decides this tier: the plan
    // cannot tell whether its sandbox can be shown this game's folder or
    // whether a `flatpak` program is present (the command planner decides
    // that), and it has no multi-disc playlist. It stays an explicit choice
    // and never demotes a route that is known to start.
    let clean = |candidate: &LaunchCandidate| {
        candidate.readiness == LaunchReadiness::Ready
            && candidate.warnings.is_empty()
            && !matches!(
                &candidate.target,
                LaunchTarget::RetroArchCore { profile, .. }
                    if profile.profile_kind == ProfileKind::Flatpak
            )
    };
    let best_clean_tier = eligible_indices
        .iter()
        .filter(|&&index| clean(&candidates[index]))
        .filter_map(|&index| chd_tier(&candidates[index]))
        .min();
    let eligible_indices = match best_clean_tier {
        Some(best) => {
            let mut kept = Vec::new();
            for &index in &eligible_indices {
                match chd_tier(&candidates[index]) {
                    None => kept.push(index),
                    Some(tier) if tier == best && clean(&candidates[index]) => kept.push(index),
                    Some(_) => candidates[index].preference = CandidatePreference::Undetermined,
                }
            }
            kept
        }
        None => eligible_indices,
    };

    // `build_retroarch_candidates` has already resolved the reviewed
    // single-hint case. Preserve that deterministic choice instead of
    // treating the other, non-preferred RetroArch cores as an ordinary
    // multi-profile tie below.
    let hinted_indices: Vec<usize> = eligible_indices
        .iter()
        .copied()
        .filter(|&index| candidates[index].preference == CandidatePreference::SoleEligible)
        .collect();
    if hinted_indices.len() == 1 {
        return;
    }

    if eligible_indices.len() == 1 {
        candidates[eligible_indices[0]].preference = CandidatePreference::SoleEligible;
        return;
    }

    if eligible_indices.len() > 1 {
        for &index in &eligible_indices {
            candidates[index].preference = CandidatePreference::Undetermined;
            candidates[index].warnings.push(LaunchWarning::new(
                LaunchWarningKind::MultipleEligibleProfiles,
                "more than one eligible profile exists for this platform and none is remembered",
            ));
            candidates[index].readiness =
                readiness_from(&candidates[index].blockers, &candidates[index].warnings);
        }
    }
}

/// Builds the complete [`LaunchPlan`] for one game from already-gathered
/// data. Pure: no filesystem read, no network call, no process spawn, no
/// write, no mutation of `identity`/`content`/discovery inputs.
///
/// `identity` decides *whether* a platform is even considered - see
/// [`CanonicalIdentityStatus`]'s own doc comment. When it is
/// `Unknown`/`Conflicting`, this function deliberately returns an *empty*
/// candidate list rather than guessing which platform's adapters might be
/// relevant: enumerating "DuckStation is installed" for a game whose
/// platform is not even known would imply a relevance this module has no
/// evidence for. [`LaunchBlockerKind::IdentityUnresolved`]/
/// [`LaunchBlockerKind::IdentityConflict`] remain part of the shared
/// vocabulary for a future phase that attaches them to specific
/// candidates; Phase 1 keeps the simpler, equally fail-closed "no
/// candidate" answer.
pub fn build_launch_plan(
    identity: &CanonicalIdentityStatus,
    content: &LaunchContentRef,
    standalone_profiles: &[StandaloneProfileInput],
    retroarch: &RetroArchEnvironmentReport,
    remembered: &[RememberedPreference],
) -> LaunchPlan {
    // Preservation-only media (an RZX gameplay recording) is never a launch
    // input, whatever identity it carries: no verified replay workflow exists.
    if content
        .resolved_path
        .as_deref()
        .and_then(crate::archive_kind)
        .is_some_and(crate::ArchiveKind::is_preservation_only)
    {
        let mut candidate = no_candidate_placeholder(content);
        candidate.blockers = vec![LaunchBlocker::new(
            LaunchBlockerKind::CandidateBlocked,
            "preservation-only gameplay recording: EmuWiz has no verified replay workflow, so \
             Play is not offered",
        )];
        let candidates = vec![candidate];
        return LaunchPlan {
            platform_id: None,
            game_key: None,
            summary: summarize(&candidates),
            candidates,
            media_topology: None,
        };
    }
    let CanonicalIdentityStatus::Resolved(resolved) = identity else {
        // `identity_blocker` names the exact reason a future phase would
        // attach here; recorded once so the branch reads as intentional,
        // not merely unimplemented.
        let _ = identity_blocker(identity);
        return LaunchPlan {
            platform_id: None,
            game_key: None,
            candidates: Vec::new(),
            summary: LaunchPlanSummary::default(),
            media_topology: None,
        };
    };

    let mut candidates =
        build_standalone_candidates(&resolved.platform_id, content, standalone_profiles);

    if let Some(platform) = crate::platform::platform_by_id(&resolved.platform_id) {
        candidates.extend(build_retroarch_candidates(
            platform.id,
            &resolved.game_key,
            content,
            retroarch,
            crate::launch::platform_map::retroarch_launch_core_hints(&resolved.platform_id),
        ));
    }

    if candidates.is_empty() {
        candidates.push(no_candidate_placeholder(content));
    }

    apply_preference(&mut candidates, remembered);

    let summary = summarize(&candidates);
    LaunchPlan {
        platform_id: Some(resolved.platform_id.clone()),
        game_key: Some(resolved.game_key.clone()),
        candidates,
        summary,
        media_topology: None,
    }
}

/// A platform resolved cleanly but nothing installed targets it at all -
/// surfaced as one explicit [`LaunchBlockerKind::NoInstallationCandidate`]
/// entry rather than an empty list, so a caller can tell "we know the
/// platform, nothing can play it yet" apart from "identity itself failed".
fn no_candidate_placeholder(content: &LaunchContentRef) -> LaunchCandidate {
    let blockers = vec![LaunchBlocker::new(
        LaunchBlockerKind::NoInstallationCandidate,
        "no discovered standalone profile or installed RetroArch core targets this platform",
    )];
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: "none",
            profile_id: String::new(),
            profile_path: None,
        },
        content: content.clone(),
        firmware: FirmwareReadiness::Unknown,
        readiness: LaunchReadiness::Blocked,
        warnings: Vec::new(),
        blockers,
        preference: CandidatePreference::Undetermined,
    }
}

pub(crate) fn summarize(candidates: &[LaunchCandidate]) -> LaunchPlanSummary {
    let mut summary = LaunchPlanSummary {
        candidates: candidates.len(),
        ..Default::default()
    };
    for candidate in candidates {
        match candidate.readiness {
            LaunchReadiness::Ready => summary.ready += 1,
            LaunchReadiness::ReadyWithWarnings => summary.ready_with_warnings += 1,
            LaunchReadiness::Blocked => summary.blocked += 1,
        }
    }
    summary
}

#[cfg(test)]
mod missing_firmware_detail_tests {
    use super::missing_firmware_detail;
    use crate::emulator_environment::retroarch::{
        CoreInfoFinding, FirmwarePresence, FirmwareRequirement,
    };

    #[test]
    fn names_only_required_missing_files() {
        let entry = |i: u32, p: &str, optional, presence| FirmwareRequirement {
            index: i,
            path: Some(p.into()),
            description: None,
            optional,
            presence,
        };
        let info = CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: None,
            supported_extensions: Vec::new(),
            core_name: None,
            manufacturer: None,
            categories: None,
            database: None,
            firmware: vec![
                entry(0, "have.bin", false, FirmwarePresence::PresentUnverified),
                entry(1, "need.bin", false, FirmwarePresence::Missing),
                entry(2, "extra.bin", true, FirmwarePresence::Missing),
            ],
        };
        assert_eq!(
            missing_firmware_detail(&info),
            "required firmware/BIOS is missing: need.bin"
        );
    }

    #[test]
    fn all_missing_alternative_group_names_every_member() {
        let entry = |i: u32, p: &str| FirmwareRequirement {
            index: i,
            path: Some(p.into()),
            description: None,
            optional: false,
            presence: FirmwarePresence::Missing,
        };
        let info = CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: None,
            supported_extensions: Vec::new(),
            core_name: None,
            manufacturer: None,
            categories: None,
            database: None,
            firmware: vec![
                entry(0, "scph5500.bin"),
                entry(1, "scph5501.bin"),
                entry(2, "scph5502.bin"),
            ],
        };
        assert_eq!(
            missing_firmware_detail(&info),
            "required firmware/BIOS is missing: scph5500.bin, scph5501.bin, scph5502.bin"
        );
    }
}

#[cfg(test)]
mod identity_unverified_eligibility_tests {
    use super::*;
    use crate::launch::readiness::{LaunchWarning, LaunchWarningKind};

    fn candidate(
        firmware: FirmwareReadiness,
        readiness: LaunchReadiness,
        warnings: Vec<LaunchWarning>,
    ) -> LaunchCandidate {
        LaunchCandidate {
            target: LaunchTarget::Standalone {
                adapter_id: "fixture",
                profile_id: "fixture".into(),
                profile_path: None,
            },
            content: LaunchContentRef {
                kind: None,
                container: Some(LaunchContainerKind::PlainFile),
                resolved_path: Some("/g/game.tap".into()),
                requires_mount: false,
                provenance: "fixture".into(),
            },
            firmware,
            blockers: vec![],
            warnings,
            readiness,
            preference: CandidatePreference::SoleEligible,
        }
    }

    fn warn(kind: LaunchWarningKind) -> LaunchWarning {
        LaunchWarning::new(kind, "fixture")
    }

    #[test]
    fn pcsx2_choosing_a_bios_is_a_note_never_a_blocker_or_a_verified_state() {
        let (blocker, warning) = firmware_condition(FirmwareReadiness::EmulatorChooses);
        assert!(blocker.is_none());
        let warning = warning.expect("a visible note");
        assert_eq!(warning.kind, LaunchWarningKind::Pcsx2ChoosesBios);
        assert!(warning.detail.contains("PCSX2 will choose a BIOS itself"));
        // It never makes RetroArch Play available.
        let c = candidate(
            FirmwareReadiness::EmulatorChooses,
            LaunchReadiness::ReadyWithWarnings,
            vec![warn(LaunchWarningKind::Pcsx2ChoosesBios)],
        );
        assert!(!c.retroarch_play_eligible());
    }

    #[test]
    fn the_identity_warning_alone_permits_retroarch_play_without_firmware() {
        let identity = candidate(
            FirmwareReadiness::NotRequired,
            LaunchReadiness::ReadyWithWarnings,
            vec![warn(LaunchWarningKind::IdentityUnverified)],
        );
        assert!(identity.retroarch_play_eligible());
        // A blocker always wins.
        let mut blocked = identity.clone();
        blocked.blockers.push(LaunchBlocker::new(
            LaunchBlockerKind::ContentNotResolved,
            "fixture",
        ));
        assert!(!blocked.retroarch_play_eligible());
        // The identity warning never waives missing or unknown firmware.
        for firmware in [FirmwareReadiness::Missing, FirmwareReadiness::Unknown] {
            let c = candidate(
                firmware,
                LaunchReadiness::ReadyWithWarnings,
                vec![warn(LaunchWarningKind::IdentityUnverified)],
            );
            assert!(!c.retroarch_play_eligible(), "{firmware:?}");
        }
    }

    #[test]
    fn firmware_and_other_warnings_keep_their_existing_rules() {
        // Firmware warning still needs present-but-unverified firmware.
        let firmware = |fw| {
            candidate(
                fw,
                LaunchReadiness::ReadyWithWarnings,
                vec![warn(LaunchWarningKind::FirmwarePresentUnverified)],
            )
        };
        assert!(firmware(FirmwareReadiness::PresentUnverified).retroarch_play_eligible());
        assert!(!firmware(FirmwareReadiness::NotRequired).retroarch_play_eligible());
        // Identity warning combined with any non-allow-listed warning withdraws Play.
        let mixed = candidate(
            FirmwareReadiness::NotRequired,
            LaunchReadiness::ReadyWithWarnings,
            vec![
                warn(LaunchWarningKind::IdentityUnverified),
                warn(LaunchWarningKind::MultipleEligibleProfiles),
            ],
        );
        assert!(!mixed.retroarch_play_eligible());
    }
}
