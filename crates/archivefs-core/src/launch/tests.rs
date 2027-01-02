//! Fail-closed and projection-correctness tests for Unified Launch
//! Planning, Phase 1.
//!
//! Every input here is hand-constructed; nothing touches the filesystem,
//! network, or a process - matching [`build_launch_plan`]'s own purity
//! contract.

use std::path::PathBuf;

use super::planning::*;
use super::platform_map::retroarch_platform_candidate;
use super::readiness::*;
use crate::emulator_environment::retroarch::{
    ConfigFileFinding, ConfigReadOutcome, CoreFinding, CoreInfoFinding, DirectoryProbeFinding,
    Evidence, ProfileKind, ProfileScope, RetroArchEnvironmentReport, RetroArchPlaylistInventory,
    RetroArchProfile,
};
use crate::emulator_environment::{EncodedPath, FsProbe};

fn resolved_content() -> LaunchContentRef {
    LaunchContentRef {
        kind: Some(LaunchContentKind::OpticalDisc),
        container: Some(LaunchContainerKind::Chd),
        resolved_path: Some(PathBuf::from("/library/psx/Game.chd")),
        requires_mount: false,
        provenance: "already-resolved library path".to_string(),
    }
}

fn unresolved_mount_content() -> LaunchContentRef {
    LaunchContentRef {
        kind: Some(LaunchContentKind::OpticalDisc),
        container: Some(LaunchContainerKind::Archive),
        resolved_path: None,
        requires_mount: true,
        provenance: "content is inside an archive that has not been mounted".to_string(),
    }
}

fn resolved(platform_id: &str) -> CanonicalIdentityStatus {
    CanonicalIdentityStatus::Resolved(ResolvedIdentity {
        platform_id: platform_id.to_string(),
        game_key: "TEST-00001".to_string(),
    })
}

fn empty_retroarch_environment() -> RetroArchEnvironmentReport {
    RetroArchEnvironmentReport {
        format_version: 1,
        profiles: Vec::new(),
        diagnostics: Vec::new(),
    }
}

fn core_finding(stem: &str, system_name: Option<&str>, database: Option<&str>) -> CoreFinding {
    CoreFinding {
        file_name: EncodedPath::from_path(&PathBuf::from(format!("{stem}_libretro.so"))),
        full_path: EncodedPath::from_path(&PathBuf::from(format!(
            "/home/user/.config/retroarch/cores/{stem}_libretro.so"
        ))),
        core_stem: stem.to_string(),
        info: CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: system_name.map(str::to_string),
            supported_extensions: Vec::new(),
            core_name: Some(stem.to_string()),
            manufacturer: None,
            categories: None,
            database: database.map(str::to_string),
            firmware: Vec::new(),
        },
    }
}

fn retroarch_environment_with_cores(cores: Vec<CoreFinding>) -> RetroArchEnvironmentReport {
    let config_dir = EncodedPath::from_path(&PathBuf::from("/home/user/.config/retroarch"));
    RetroArchEnvironmentReport {
        format_version: 1,
        profiles: vec![RetroArchProfile {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
            evidence: Evidence {
                executables: Vec::new(),
                flatpak_metadata_found: false,
                flatpak_program: None,
                config_directory_found: true,
                config_file_found: false,
            },
            config_directory: DirectoryProbeFinding {
                path: config_dir.clone(),
                probe: FsProbe::PresentDirectory,
            },
            config_file: ConfigFileFinding {
                path: EncodedPath::from_path(&PathBuf::from(
                    "/home/user/.config/retroarch/retroarch.cfg",
                )),
                probe: FsProbe::Missing,
                read: ConfigReadOutcome::NotAttempted,
            },
            paths: Vec::new(),
            cores,
            playlists: RetroArchPlaylistInventory {
                directory: None,
                playlists: Vec::new(),
                diagnostics: Vec::new(),
                complete: true,
            },
            app_images: Vec::new(),
            save_directories: Vec::new(),
            diagnostics: Vec::new(),
        }],
        diagnostics: Vec::new(),
    }
}

fn eligible_standalone(
    adapter_id: &'static str,
    firmware: FirmwareReadiness,
) -> StandaloneProfileInput {
    StandaloneProfileInput {
        adapter_id,
        profile_id: format!("{adapter_id}-native"),
        profile_path: Some(PathBuf::from(format!("/home/user/.config/{adapter_id}"))),
        eligible: true,
        firmware,
    }
}

// ---------------------------------------------------------------------
// Identity fail-closed
// ---------------------------------------------------------------------

#[test]
fn unknown_identity_produces_no_runnable_candidate() {
    let plan = build_launch_plan(
        &CanonicalIdentityStatus::Unknown,
        &resolved_content(),
        &[eligible_standalone(
            "duckstation",
            FirmwareReadiness::NotRequired,
        )],
        &empty_retroarch_environment(),
        &[],
    );
    assert!(plan.platform_id.is_none());
    assert!(plan.candidates.is_empty());
    assert_eq!(plan.summary.ready, 0);
    assert_eq!(plan.summary.ready_with_warnings, 0);
}

#[test]
fn conflicting_identity_produces_no_runnable_candidate() {
    let plan = build_launch_plan(
        &CanonicalIdentityStatus::Conflicting,
        &resolved_content(),
        &[eligible_standalone(
            "duckstation",
            FirmwareReadiness::NotRequired,
        )],
        &empty_retroarch_environment(),
        &[],
    );
    assert!(plan.platform_id.is_none());
    assert!(plan.candidates.is_empty());
    assert_eq!(plan.summary.ready, 0);
    assert_eq!(plan.summary.ready_with_warnings, 0);
}

#[test]
fn identity_blocker_kinds_carry_the_right_reason() {
    assert_eq!(
        LaunchBlocker::new(LaunchBlockerKind::IdentityUnresolved, "x").kind,
        LaunchBlockerKind::IdentityUnresolved
    );
    assert_eq!(
        LaunchBlocker::new(LaunchBlockerKind::IdentityConflict, "x").kind,
        LaunchBlockerKind::IdentityConflict
    );
}

// ---------------------------------------------------------------------
// Filename/extension-only evidence never authorizes a target - proven at
// the platform_map level (candidate generation reads only systemname/
// database) and confirmed end-to-end for every named shared-extension
// family.
// ---------------------------------------------------------------------

#[test]
fn psx_ps2_saturn_dreamcast_shared_extensions_do_not_decide_platform() {
    // A core whose .info never resolves must never become a candidate for
    // any of these platforms, no matter what extension the content has.
    let core = core_finding("some_core", Some("Totally Unbranded Core"), None);
    assert_eq!(retroarch_platform_candidate(&core.info), None);
    for platform_id in ["PSX", "PS2", "Saturn", "Dreamcast"] {
        let plan = build_launch_plan(
            &resolved(platform_id),
            &resolved_content(),
            &[],
            &retroarch_environment_with_cores(vec![core_finding(
                "some_core",
                Some("Totally Unbranded Core"),
                None,
            )]),
            &[],
        );
        assert!(
            plan.candidates
                .iter()
                .all(|candidate| !matches!(candidate.target, LaunchTarget::RetroArchCore { .. })),
            "{platform_id} must not get a RetroArch candidate from unresolved .info metadata"
        );
    }
}

#[test]
fn gamecube_and_wii_shared_formats_do_not_decide_platform() {
    // A GameCube-resolving core must never appear as a Wii candidate, and
    // vice versa, even though both platforms share .iso/.rvz/.gcz content.
    let gamecube_plan = build_launch_plan(
        &resolved("GameCube"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding("dolphin", Some("Wii"), None)]),
        &[],
    );
    assert!(
        gamecube_plan
            .candidates
            .iter()
            .all(|c| !matches!(c.target, LaunchTarget::RetroArchCore { .. })),
        "a core resolving to Wii must never become a GameCube candidate"
    );
}

#[test]
fn xbox_and_xbox360_shared_formats_do_not_decide_platform() {
    let xbox_plan = build_launch_plan(
        &resolved("Xbox"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding("xenia", Some("Xbox360"), None)]),
        &[],
    );
    assert!(
        xbox_plan
            .candidates
            .iter()
            .all(|c| !matches!(c.target, LaunchTarget::RetroArchCore { .. })),
        "a core resolving to Xbox360 must never become an Xbox candidate"
    );
}

// ---------------------------------------------------------------------
// Firmware readiness -> blocking behaviour
// ---------------------------------------------------------------------

#[test]
fn missing_required_firmware_blocks() {
    let plan = build_launch_plan(
        &resolved("PS2"),
        &resolved_content(),
        &[eligible_standalone("pcsx2", FirmwareReadiness::Missing)],
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    assert!(
        plan.candidates[0]
            .blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::RequiredFirmwareMissing)
    );
    assert_eq!(plan.summary.blocked, 1);
}

#[test]
fn present_unverified_firmware_is_ready_with_warnings() {
    let plan = build_launch_plan(
        &resolved("PS2"),
        &resolved_content(),
        &[eligible_standalone(
            "pcsx2",
            FirmwareReadiness::PresentUnverified,
        )],
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(
        plan.candidates[0].readiness,
        LaunchReadiness::ReadyWithWarnings
    );
    assert!(
        plan.candidates[0]
            .warnings
            .iter()
            .any(|w| w.kind == LaunchWarningKind::FirmwarePresentUnverified)
    );
    assert_eq!(plan.summary.ready_with_warnings, 1);
}

#[test]
fn ppsspp_never_requires_firmware_in_a_plan() {
    let plan = build_launch_plan(
        &resolved("PSP"),
        &resolved_content(),
        &[eligible_standalone("ppsspp", ppsspp_firmware_readiness())],
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].firmware, FirmwareReadiness::NotRequired);
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Ready);
}

#[test]
fn hatari_verified_tos_is_ready() {
    use crate::patch_manager::HatariTosHealth;
    let plan = build_launch_plan(
        &resolved("AtariST"),
        &resolved_content(),
        &[eligible_standalone(
            "hatari",
            hatari_firmware_readiness(HatariTosHealth::Verified),
        )],
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(plan.candidates[0].firmware, FirmwareReadiness::Verified);
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Ready);
}

// ---------------------------------------------------------------------
// Installation / content resolution
// ---------------------------------------------------------------------

#[test]
fn absent_installation_is_a_blocker() {
    let plan = build_launch_plan(
        &resolved("PS3"),
        &resolved_content(),
        &[], // nothing discovered
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    assert!(
        plan.candidates[0]
            .blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::NoInstallationCandidate)
    );
}

#[test]
fn mame_plays_an_unmounted_arcade_zip_in_place_but_other_emulators_still_need_the_mount() {
    let mame = build_launch_plan(
        &resolved("Arcade"),
        &unresolved_mount_content(),
        &[eligible_standalone("mame", FirmwareReadiness::NotRequired)],
        &empty_retroarch_environment(),
        &[],
    );
    let candidate = &mame.candidates[0];
    assert!(
        candidate
            .blockers
            .iter()
            .all(|b| b.kind != LaunchBlockerKind::ContentNotResolved),
        "{:?}",
        candidate.blockers
    );
    assert_ne!(candidate.readiness, LaunchReadiness::Blocked);
    // The exemption is MAME's alone: the same content still blocks PCSX2.
    let pcsx2 = build_launch_plan(
        &resolved("PS2"),
        &unresolved_mount_content(),
        &[eligible_standalone("pcsx2", FirmwareReadiness::NotRequired)],
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(pcsx2.candidates[0].readiness, LaunchReadiness::Blocked);
}

#[test]
fn unresolved_content_blocks_and_carries_requires_mount() {
    let plan = build_launch_plan(
        &resolved("PS2"),
        &unresolved_mount_content(),
        &[eligible_standalone("pcsx2", FirmwareReadiness::NotRequired)],
        &empty_retroarch_environment(),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    let candidate = &plan.candidates[0];
    assert_eq!(candidate.readiness, LaunchReadiness::Blocked);
    assert!(
        candidate
            .blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::ContentNotResolved)
    );
    assert!(candidate.content.requires_mount);
    assert!(!candidate.content.has_runnable_path());
}

// ---------------------------------------------------------------------
// RetroArch candidate generation
// ---------------------------------------------------------------------

#[test]
fn alias_resolvable_systemname_becomes_a_candidate() {
    let plan = build_launch_plan(
        &resolved("SNES"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "snes9x",
            Some("Nintendo - SNES / SFC"),
            None,
        )]),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert!(matches!(
        plan.candidates[0].target,
        LaunchTarget::RetroArchCore { .. }
    ));
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Ready);
}

#[test]
fn virtual_boy_retroarch_core_can_be_planned_from_verified_identity() {
    let plan = build_launch_plan(
        &resolved("Virtual Boy"),
        &LaunchContentRef {
            kind: Some(LaunchContentKind::Cartridge),
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some("/games/example.vb".into()),
            requires_mount: false,
            provenance: "direct Virtual Boy cartridge".to_string(),
        },
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "beetle_vb",
            Some("Nintendo - Virtual Boy"),
            None,
        )]),
        &[],
    );
    assert_eq!(plan.summary.ready, 1);
    assert!(matches!(
        plan.candidates[0].target,
        LaunchTarget::RetroArchCore { ref core_stem, .. } if core_stem == "beetle_vb"
    ));
}

#[test]
fn reviewed_classic_core_hints_prefer_one_of_two_matching_cores() {
    for (platform_id, preferred, alternative, system_name, database) in [
        (
            "NES",
            "nestopia",
            "fceumm",
            Some("Nintendo - Nintendo Entertainment System"),
            None,
        ),
        (
            "SNES",
            "snes9x",
            "bsnes",
            Some("Nintendo - SNES / SFC"),
            None,
        ),
        (
            "Game Boy Color",
            "gambatte",
            "sameboy",
            Some("Game Boy/Game Boy Color"),
            Some("Nintendo - Game Boy|Nintendo - Game Boy Color"),
        ),
        (
            "Game Boy Advance",
            "mgba",
            "vba_next",
            Some("Game Boy/Game Boy Color/Game Boy Advance"),
            Some("Nintendo - Game Boy|Nintendo - Game Boy Color|Nintendo - Game Boy Advance"),
        ),
        (
            "MegaDrive",
            "genesis_plus_gx",
            "picodrive",
            Some("Sega 8/16-bit (Various)"),
            Some("Sega - Game Gear|Sega - Master System - Mark III|Sega - Mega Drive - Genesis"),
        ),
        (
            "N64",
            "mupen64plus_next",
            "parallel_n64",
            Some("Nintendo - Nintendo 64"),
            None,
        ),
        (
            "Atari2600",
            "stella",
            "virtualjaguar",
            Some("Atari - 2600"),
            None,
        ),
        ("Atari5200", "a5200", "stella", Some("Atari - 5200"), None),
        (
            "Atari Lynx",
            "handy",
            "mednafen_lynx",
            Some("Atari - Lynx"),
            None,
        ),
    ] {
        let plan = build_launch_plan(
            &resolved(platform_id),
            &resolved_content(),
            &[],
            &retroarch_environment_with_cores(vec![
                core_finding(preferred, system_name, database),
                core_finding(alternative, system_name, database),
            ]),
            &[],
        );
        let preferred_candidate = plan
            .candidates
            .iter()
            .find(|candidate| {
                matches!(&candidate.target, LaunchTarget::RetroArchCore { core_stem, .. } if core_stem == preferred)
            })
            .expect("preferred core should be a candidate");
        assert_eq!(
            preferred_candidate.preference,
            CandidatePreference::SoleEligible,
            "{platform_id}"
        );
        assert_eq!(preferred_candidate.readiness, LaunchReadiness::Ready);
        let alternative_candidate = plan
            .candidates
            .iter()
            .find(|candidate| {
                matches!(&candidate.target, LaunchTarget::RetroArchCore { core_stem, .. } if core_stem == alternative)
            })
            .expect("alternative core should remain visible");
        assert_eq!(alternative_candidate.readiness, LaunchReadiness::Ready);
        assert_eq!(plan.summary.ready, 2);
    }
}

#[test]
fn two_matching_cores_without_a_reviewed_hint_remain_ambiguous() {
    let plan = build_launch_plan(
        &resolved("NES"),
        &resolved_content(),
        &[],
        // Neither core is named by the platform's reviewed hint list.
        &retroarch_environment_with_cores(vec![
            core_finding(
                "fixnes",
                Some("Nintendo - Nintendo Entertainment System"),
                None,
            ),
            core_finding(
                "quicknes",
                Some("Nintendo - Nintendo Entertainment System"),
                None,
            ),
        ]),
        &[],
    );
    let retroarch_candidates: Vec<_> = plan
        .candidates
        .iter()
        .filter(|candidate| matches!(candidate.target, LaunchTarget::RetroArchCore { .. }))
        .collect();
    assert_eq!(retroarch_candidates.len(), 2);
    assert!(retroarch_candidates.iter().all(|candidate| {
        candidate
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::AmbiguousCore)
    }));
}

#[test]
fn reviewed_core_hint_never_manufactures_identity_or_cross_selects_platform() {
    let unknown = build_launch_plan(
        &CanonicalIdentityStatus::Unknown,
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "nestopia",
            Some("Nintendo - Nintendo Entertainment System"),
            None,
        )]),
        &[],
    );
    assert!(unknown.candidates.is_empty());

    let wrong_platform = build_launch_plan(
        &resolved("SNES"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "nestopia",
            Some("Nintendo - Nintendo Entertainment System"),
            None,
        )]),
        &[],
    );
    assert!(
        wrong_platform
            .candidates
            .iter()
            .all(|candidate| !matches!(candidate.target, LaunchTarget::RetroArchCore { .. }))
    );
}

#[test]
fn genesis_plus_gx_can_plan_a_sega_cd_candidate_from_reviewed_metadata() {
    let plan = build_launch_plan(
        &resolved("Sega CD"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "genesis_plus_gx",
            Some("Sega - MS/GG/MD/CD"),
            Some(
                "Sega - Game Gear|Sega - Master System - Mark III|Sega - Mega-CD - Sega CD|Sega - Mega Drive - Genesis",
            ),
        )]),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert!(matches!(
        plan.candidates[0].target,
        LaunchTarget::RetroArchCore { .. }
    ));
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Ready);
}

#[test]
fn alias_resolvable_database_becomes_a_candidate_when_systemname_absent() {
    let plan = build_launch_plan(
        &resolved("NES"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "nestopia",
            None,
            Some("Nintendo - Nintendo Entertainment System"),
        )]),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert!(matches!(
        plan.candidates[0].target,
        LaunchTarget::RetroArchCore { .. }
    ));
}

#[test]
fn non_resolving_info_metadata_stays_unknown_no_candidate() {
    let plan = build_launch_plan(
        &resolved("NES"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core_finding(
            "mystery_core",
            Some("Not A Real Platform Name"),
            None,
        )]),
        &[],
    );
    assert!(
        plan.candidates
            .iter()
            .all(|c| !matches!(c.target, LaunchTarget::RetroArchCore { .. }))
    );
}

#[test]
fn corename_alone_never_creates_a_retroarch_candidate() {
    // core_finding never sets corename as authority; confirm end-to-end
    // that a core with a real-sounding corename but no resolvable
    // systemname/database produces zero candidates.
    let core = CoreFinding {
        file_name: EncodedPath::from_path(&PathBuf::from("nestopia_libretro.so")),
        full_path: EncodedPath::from_path(&PathBuf::from(
            "/home/user/.config/retroarch/cores/nestopia_libretro.so",
        )),
        core_stem: "nestopia".to_string(),
        info: CoreInfoFinding::Found {
            display_name: None,
            display_version: None,
            system_name: None,
            supported_extensions: Vec::new(),
            core_name: Some("Nestopia".to_string()),
            manufacturer: Some("Nintendo".to_string()),
            categories: None,
            database: None,
            firmware: Vec::new(),
        },
    };
    let plan = build_launch_plan(
        &resolved("NES"),
        &resolved_content(),
        &[],
        &retroarch_environment_with_cores(vec![core]),
        &[],
    );
    assert!(
        plan.candidates
            .iter()
            .all(|c| !matches!(c.target, LaunchTarget::RetroArchCore { .. }))
    );
}

// ---------------------------------------------------------------------
// Identity boundary: platform mapping never rewrites canonical identity
// ---------------------------------------------------------------------

#[test]
fn platform_mapping_does_not_alter_canonical_identity() {
    let identity = resolved("PSX");
    let plan = build_launch_plan(
        &identity,
        &resolved_content(),
        &[eligible_standalone(
            "duckstation",
            FirmwareReadiness::NotRequired,
        )],
        &empty_retroarch_environment(),
        &[],
    );
    // The identity value passed in is untouched by the call (moved by
    // reference only), and the plan's own platform/game key are exactly
    // what was supplied - never widened, narrowed, or replaced by a
    // RetroArch/adapter-derived guess.
    assert_eq!(identity, resolved("PSX"));
    assert_eq!(plan.platform_id.as_deref(), Some("PSX"));
    assert_eq!(plan.game_key.as_deref(), Some("TEST-00001"));
}

// ---------------------------------------------------------------------
// Standalone <-> RetroArch preference boundary
//
// The one decision `apply_preference` makes when a platform has both a
// discovered standalone profile *and* a matching installed RetroArch core:
// which (if either) becomes the single recommended launch. This is exactly
// the seam where the historical "fell back toward RetroArch when standalone
// trust was unresolved" behaviour lived, so these pin *when* a fallback
// happens and, just as importantly, when it does not. Nothing here weakens
// a readiness check - readiness is an input (`FirmwareReadiness` on the
// standalone profile), and the tests only assert how the planner ranks two
// already-classified candidates.
//
// PS2 is used because its reviewed row carries `retroarch_core_hints: &[]`
// (see `platform_map`), so a discovered PS2 core is never auto-preferred by
// the single-hint path - the tie is decided purely by the standalone-vs-
// core preference rule under test.
// ---------------------------------------------------------------------

/// A discovered RetroArch core whose `.info` `systemname` resolves to
/// `platform_id`. `firmware` in the `.info` is empty, so the core itself
/// contributes no blocker/warning.
fn retroarch_core_for(system_name: &str) -> CoreFinding {
    core_finding("some_libretro", Some(system_name), None)
}

fn ps2_standalone_and_retroarch_plan(
    standalone_firmware: FirmwareReadiness,
    retroarch: &RetroArchEnvironmentReport,
    remembered: &[RememberedPreference],
) -> LaunchPlan {
    build_launch_plan(
        &resolved("PS2"),
        &resolved_content(),
        &[eligible_standalone("pcsx2", standalone_firmware)],
        retroarch,
        remembered,
    )
}

fn standalone_candidate(plan: &LaunchPlan) -> &LaunchCandidate {
    plan.candidates
        .iter()
        .find(|candidate| matches!(candidate.target, LaunchTarget::Standalone { .. }))
        .expect("a standalone candidate must be present")
}

fn retroarch_candidate(plan: &LaunchPlan) -> &LaunchCandidate {
    plan.candidates
        .iter()
        .find(|candidate| matches!(candidate.target, LaunchTarget::RetroArchCore { .. }))
        .expect("a RetroArch candidate must be present")
}

#[test]
fn ready_standalone_beside_a_ready_unhinted_retroarch_core_is_ambiguous_never_a_silent_pick() {
    let plan = ps2_standalone_and_retroarch_plan(
        FirmwareReadiness::Verified,
        &retroarch_environment_with_cores(vec![retroarch_core_for("PlayStation 2")]),
        &[],
    );

    assert_eq!(
        plan.candidates.len(),
        2,
        "one standalone, one RetroArch core"
    );
    // Neither candidate is singled out: no `SoleEligible`, no `Remembered`.
    // A caller that only launches an unambiguous recommendation must
    // launch nothing here.
    assert!(
        plan.candidates
            .iter()
            .all(|candidate| candidate.preference == CandidatePreference::Undetermined),
        "an unresolved standalone/core tie stays Undetermined on both sides"
    );
    for candidate in &plan.candidates {
        assert!(
            candidate
                .warnings
                .iter()
                .any(|warning| warning.kind == LaunchWarningKind::MultipleEligibleProfiles),
            "each tied candidate carries the multiple-eligible warning"
        );
        assert_eq!(candidate.readiness, LaunchReadiness::ReadyWithWarnings);
    }
    assert_eq!(plan.summary.ready, 0);
    assert_eq!(plan.summary.ready_with_warnings, 2);
}

#[test]
fn a_blocked_standalone_falls_back_to_the_ready_retroarch_core_deterministically() {
    // The standalone is genuinely blocked (its required firmware is
    // *proven* missing - not merely unverified or unknown), so the only
    // non-blocked way to play is the RetroArch core. That, and only that,
    // is when the plan falls back to RetroArch.
    let plan = ps2_standalone_and_retroarch_plan(
        FirmwareReadiness::Missing,
        &retroarch_environment_with_cores(vec![retroarch_core_for("PlayStation 2")]),
        &[],
    );

    let standalone = standalone_candidate(&plan);
    assert_eq!(standalone.readiness, LaunchReadiness::Blocked);
    assert!(
        standalone
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::RequiredFirmwareMissing),
        "the standalone stays blocked for its own concrete reason"
    );

    let core = retroarch_candidate(&plan);
    assert_eq!(core.readiness, LaunchReadiness::Ready);
    assert_eq!(
        core.preference,
        CandidatePreference::SoleEligible,
        "with the standalone blocked, the RetroArch core is the sole eligible launch"
    );
    assert!(
        core.warnings.is_empty(),
        "the fallback core is offered cleanly, not as an ambiguous choice"
    );
    assert_eq!(plan.summary.ready, 1);
    assert_eq!(plan.summary.blocked, 1);
}

#[test]
fn an_unverified_standalone_firmware_does_not_trigger_a_retroarch_fallback() {
    // `PresentUnverified` is a warning, never a blocker: the standalone is
    // still a launch candidate, so this must NOT collapse to "RetroArch is
    // the sole eligible" the way a genuinely blocked standalone does. It is
    // instead an ordinary two-eligible tie.
    let plan = ps2_standalone_and_retroarch_plan(
        FirmwareReadiness::PresentUnverified,
        &retroarch_environment_with_cores(vec![retroarch_core_for("PlayStation 2")]),
        &[],
    );

    assert!(
        plan.candidates
            .iter()
            .all(|candidate| candidate.readiness != LaunchReadiness::Blocked),
        "an unverified (not missing) firmware never blocks the standalone"
    );
    assert!(
        plan.candidates
            .iter()
            .all(|candidate| candidate.preference == CandidatePreference::Undetermined),
        "two eligible candidates, nothing remembered - no silent RetroArch pick"
    );
}

#[test]
fn a_remembered_standalone_profile_wins_over_a_ready_retroarch_core() {
    let plan = ps2_standalone_and_retroarch_plan(
        FirmwareReadiness::Verified,
        &retroarch_environment_with_cores(vec![retroarch_core_for("PlayStation 2")]),
        &[RememberedPreference {
            adapter_id: "pcsx2".to_string(),
            profile_id: "pcsx2-native".to_string(),
        }],
    );

    let standalone = standalone_candidate(&plan);
    assert_eq!(
        standalone.preference,
        CandidatePreference::Remembered,
        "an explicit remembered choice is honoured over an equally-ready core"
    );
    assert!(
        standalone.warnings.is_empty(),
        "the remembered candidate is not also flagged as an ambiguous tie"
    );
    // The RetroArch core is still listed as an available alternative - a
    // remembered standalone preference narrows the recommendation, it does
    // not delete the other option.
    assert!(
        plan.candidates
            .iter()
            .any(|candidate| matches!(candidate.target, LaunchTarget::RetroArchCore { .. })),
        "RetroArch stays a listed alternative, never removed by a remembered pick"
    );
}

#[test]
fn a_ready_standalone_with_no_matching_retroarch_core_is_the_sole_eligible_launch() {
    let plan = ps2_standalone_and_retroarch_plan(
        FirmwareReadiness::Verified,
        // A core that resolves to a *different* platform - never a PS2
        // candidate, so no fallback target exists.
        &retroarch_environment_with_cores(vec![retroarch_core_for("Nintendo 64")]),
        &[],
    );

    assert_eq!(plan.candidates.len(), 1);
    let standalone = standalone_candidate(&plan);
    assert_eq!(standalone.readiness, LaunchReadiness::Ready);
    assert_eq!(standalone.preference, CandidatePreference::SoleEligible);
}

#[test]
fn a_blocked_standalone_with_no_retroarch_core_never_invents_a_fallback() {
    let plan = ps2_standalone_and_retroarch_plan(
        FirmwareReadiness::Missing,
        &empty_retroarch_environment(),
        &[],
    );

    assert_eq!(plan.candidates.len(), 1);
    let standalone = standalone_candidate(&plan);
    assert_eq!(standalone.readiness, LaunchReadiness::Blocked);
    assert_eq!(
        plan.summary.ready, 0,
        "a blocked standalone with no core yields no runnable launch - fail closed"
    );
}

// ---------------------------------------------------------------------
// Snes9x standalone SNES adapter - shared registration and coexistence
// ---------------------------------------------------------------------

fn snes_cartridge_content() -> LaunchContentRef {
    LaunchContentRef {
        kind: Some(LaunchContentKind::Cartridge),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(PathBuf::from("/library/snes/Chrono Trigger.sfc")),
        requires_mount: false,
        provenance: "direct SNES cartridge image".to_string(),
    }
}

#[test]
fn snes9x_standalone_profile_is_registered_as_a_snes_candidate() {
    let plan = build_launch_plan(
        &resolved("SNES"),
        &snes_cartridge_content(),
        &[eligible_standalone(
            "snes9x",
            FirmwareReadiness::NotRequired,
        )],
        &empty_retroarch_environment(),
        &[],
    );
    let standalone = plan
        .candidates
        .iter()
        .find(|candidate| {
            matches!(
                &candidate.target,
                LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "snes9x"
            )
        })
        .expect("Snes9x standalone candidate is registered for SNES");
    assert_eq!(standalone.readiness, LaunchReadiness::Ready);
    // Normal Snes9x launch needs no BIOS/firmware - none is invented.
    assert_eq!(standalone.firmware, FirmwareReadiness::NotRequired);
    assert!(standalone.blockers.is_empty());
}

#[test]
fn snes9x_and_retroarch_coexist_as_separate_snes_candidates_with_no_auto_winner() {
    let plan = build_launch_plan(
        &resolved("SNES"),
        &snes_cartridge_content(),
        &[eligible_standalone(
            "snes9x",
            FirmwareReadiness::NotRequired,
        )],
        &retroarch_environment_with_cores(vec![core_finding(
            "snes9x",
            Some("Nintendo - SNES / SFC"),
            None,
        )]),
        &[],
    );

    let has_standalone = plan.candidates.iter().any(|candidate| {
        matches!(
            &candidate.target,
            LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "snes9x"
        )
    });
    let has_retroarch = plan
        .candidates
        .iter()
        .any(|candidate| matches!(candidate.target, LaunchTarget::RetroArchCore { .. }));
    assert!(has_standalone, "standalone Snes9x stays its own candidate");
    assert!(has_retroarch, "RetroArch stays its own separate candidate");
    assert_eq!(plan.candidates.len(), 2, "neither profile is collapsed");

    // No mechanism silently anoints one of them: nothing was remembered, so
    // no candidate is marked `Remembered`.
    assert!(
        plan.candidates
            .iter()
            .all(|candidate| candidate.preference != CandidatePreference::Remembered),
        "no automatic winner is selected between Snes9x and RetroArch"
    );
}

#[test]
fn remembering_snes9x_keeps_retroarch_listed_as_a_separate_choice() {
    let profiles = [eligible_standalone(
        "snes9x",
        FirmwareReadiness::NotRequired,
    )];
    let remembered = [RememberedPreference {
        adapter_id: "snes9x".to_string(),
        profile_id: profiles[0].profile_id.clone(),
    }];
    let plan = build_launch_plan(
        &resolved("SNES"),
        &snes_cartridge_content(),
        &profiles,
        &retroarch_environment_with_cores(vec![core_finding(
            "snes9x",
            Some("Nintendo - SNES / SFC"),
            None,
        )]),
        &remembered,
    );
    let standalone = plan
        .candidates
        .iter()
        .find(|candidate| {
            matches!(
                &candidate.target,
                LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "snes9x"
            )
        })
        .expect("standalone Snes9x candidate");
    assert_eq!(standalone.preference, CandidatePreference::Remembered);
    assert!(
        plan.candidates
            .iter()
            .any(|candidate| matches!(candidate.target, LaunchTarget::RetroArchCore { .. })),
        "RetroArch remains a separate, still-listed choice after remembering Snes9x"
    );
}

// ---------------------------------------------------------------------
// RetroArch-only cartridge family: Game Gear, Master System, 32X,
// ColecoVision, TurboGrafx-16 (HuCard)
// ---------------------------------------------------------------------

fn cartridge_content(file: &str) -> LaunchContentRef {
    LaunchContentRef {
        kind: Some(LaunchContentKind::Cartridge),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(format!("/games/{file}").into()),
        requires_mount: false,
        provenance: "direct cartridge ROM".to_string(),
    }
}

/// `(platform id, preferred core, other installed cores, systemname, database)`
/// with the real `.info` strings of the cores installed on the host.
#[allow(clippy::type_complexity)]
fn cartridge_family_rows() -> Vec<(
    &'static str,
    &'static str,
    Vec<(&'static str, &'static str, &'static str)>,
    &'static str,
)> {
    let gpgx = (
        "genesis_plus_gx",
        "Sega 8/16-bit (Various)",
        "Sega - Game Gear|Sega - Master System - Mark III|Sega - Mega-CD - Sega CD|Sega - Mega Drive - Genesis|Sega - PICO|Sega - SG-1000",
    );
    let pico = (
        "picodrive",
        "Sega 8/16-bit + 32X (Various)",
        "Sega - Master System - Mark III|Sega - Game Gear|Sega - Mega-CD - Sega CD|Sega - Mega Drive - Genesis|Sega - PICO|Sega - 32X",
    );
    let smsplus = (
        "smsplus",
        "Sega 8-bit",
        "Sega - Game Gear|Sega - Master System - Mark III",
    );
    let gpgx_wide = (
        "genesis_plus_gx_wide",
        "Sega 8/16-bit (Various)",
        "Sega - Game Gear|Sega - Master System - Mark III|Sega - Mega-CD - Sega CD|Sega - Mega Drive - Genesis|Sega - PICO|Sega - SG-1000",
    );
    let supergrafx = (
        "mednafen_supergrafx",
        "PC Engine SuperGrafx",
        "NEC - PC Engine SuperGrafx|NEC - PC Engine - TurboGrafx 16|NEC - PC Engine CD - TurboGrafx-CD",
    );
    let gearsystem = (
        "gearsystem",
        "Sega 8-bit (MS/GG/SG-1000)",
        "Sega - Game Gear|Sega - Master System - Mark III|Sega - SG-1000",
    );
    let pce_fast = (
        "mednafen_pce_fast",
        "PC Engine/PCE-CD",
        "NEC - PC Engine - TurboGrafx 16|NEC - PC Engine CD - TurboGrafx-CD",
    );
    let pce = (
        "mednafen_pce",
        "PC Engine/SuperGrafx/CD",
        "NEC - PC Engine SuperGrafx|NEC - PC Engine - TurboGrafx 16|NEC - PC Engine CD - TurboGrafx-CD",
    );
    let geargrafx = (
        "geargrafx",
        "PC Engine/SuperGrafx",
        "NEC - PC Engine SuperGrafx|NEC - PC Engine - TurboGrafx 16|NEC - PC Engine CD - TurboGrafx-CD",
    );
    let gearcoleco = ("gearcoleco", "ColecoVision", "Coleco - ColecoVision");
    let bluemsx = (
        "bluemsx",
        "MSX/SVI/ColecoVision/SG-1000",
        "Microsoft - MSX|Microsoft - MSX2|Coleco - ColecoVision|Sega - SG-1000|Spectravideo - SVI-318 - SVI-328",
    );
    vec![
        (
            "GameGear",
            "genesis_plus_gx",
            vec![pico, smsplus, gearsystem, gpgx_wide],
            "x.gg",
        ),
        (
            "MasterSystem",
            "genesis_plus_gx",
            vec![pico, smsplus, gearsystem, gpgx_wide],
            "x.sms",
        ),
        ("Sega 32X", "picodrive", vec![], "x.32x"),
        ("ColecoVision", "gearcoleco", vec![bluemsx], "x.col"),
        (
            "TurboGrafx-16",
            "mednafen_pce_fast",
            vec![pce, geargrafx, supergrafx],
            "x.pce",
        ),
    ]
    .into_iter()
    .map(|(id, preferred, others, file)| {
        let mut all = vec![match preferred {
            "genesis_plus_gx" => gpgx,
            "picodrive" => pico,
            "gearcoleco" => gearcoleco,
            _ => pce_fast,
        }];
        all.extend(others);
        (id, preferred, all, file)
    })
    .collect()
}

fn cartridge_family_cores(all: &[(&'static str, &'static str, &'static str)]) -> Vec<CoreFinding> {
    all.iter()
        .map(|(stem, system, database)| core_finding(stem, Some(system), Some(database)))
        .collect()
}

#[test]
fn cartridge_family_plans_one_ready_preferred_retroarch_core() {
    for (platform_id, preferred, all, file) in cartridge_family_rows() {
        let plan = build_launch_plan(
            &resolved(platform_id),
            &cartridge_content(file),
            &[],
            &retroarch_environment_with_cores(cartridge_family_cores(&all)),
            &[],
        );
        let ready: Vec<_> = plan
            .candidates
            .iter()
            .filter(|c| c.preference == CandidatePreference::SoleEligible)
            .collect();
        assert_eq!(ready.len(), 1, "{platform_id}");
        assert!(
            matches!(
                ready[0].target,
                LaunchTarget::RetroArchCore { ref core_stem, platform_id: id, .. }
                    if core_stem == preferred && id == platform_id
            ),
            "{platform_id}"
        );
        assert_eq!(ready[0].readiness, LaunchReadiness::Ready, "{platform_id}");
        assert!(
            !plan.candidates.iter().any(|c| c
                .blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::AmbiguousCore)),
            "{platform_id} must not be ambiguous"
        );
    }
}

#[test]
fn cartridge_family_without_any_matching_core_is_blocked() {
    for (platform_id, _, _, file) in cartridge_family_rows() {
        // Only an unrelated core is installed (Atari 2600).
        let plan = build_launch_plan(
            &resolved(platform_id),
            &cartridge_content(file),
            &[],
            &retroarch_environment_with_cores(vec![core_finding(
                "stella",
                Some("Atari - 2600"),
                None,
            )]),
            &[],
        );
        assert_eq!(plan.candidates.len(), 1, "{platform_id}");
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert!(
            plan.candidates[0]
                .blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::NoInstallationCandidate),
            "{platform_id}"
        );
    }
}

#[test]
fn colecovision_with_missing_required_bios_still_blocks() {
    use crate::emulator_environment::retroarch::{FirmwarePresence, FirmwareRequirement};
    let mut core = core_finding(
        "gearcoleco",
        Some("ColecoVision"),
        Some("Coleco - ColecoVision"),
    );
    if let CoreInfoFinding::Found { firmware, .. } = &mut core.info {
        firmware.push(FirmwareRequirement {
            index: 0,
            path: Some("colecovision.rom".to_string()),
            description: Some("ColecoVision BIOS".to_string()),
            optional: false,
            presence: FirmwarePresence::Missing,
        });
    }
    let plan = build_launch_plan(
        &resolved("ColecoVision"),
        &cartridge_content("x.col"),
        &[],
        &retroarch_environment_with_cores(vec![core]),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1);
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    assert!(
        plan.candidates[0]
            .blockers
            .iter()
            .any(|b| b.kind == LaunchBlockerKind::RequiredFirmwareMissing)
    );
}

#[test]
fn turbografx16_and_pc_engine_share_cores_but_pc_engine_cd_stays_separate() {
    use super::platform_map::{launch_compatibility_for_platform, retroarch_platform_matches};
    let info = core_finding(
        "mednafen_pce_fast",
        Some("PC Engine/PCE-CD"),
        Some("NEC - PC Engine - TurboGrafx 16|NEC - PC Engine CD - TurboGrafx-CD"),
    )
    .info;
    assert!(retroarch_platform_matches(&info, "TurboGrafx-16"));
    assert!(retroarch_platform_matches(&info, "PC Engine"));
    // The existing standalone Mesen route for "PC Engine" is untouched.
    let pce = launch_compatibility_for_platform("PC Engine").unwrap();
    assert_eq!(pce.standalone_adapters, &["mesen"]);
    assert!(pce.retroarch_core_hints.is_empty());
    let tg16 = launch_compatibility_for_platform("TurboGrafx-16").unwrap();
    assert!(tg16.standalone_adapters.is_empty());
    assert_eq!(tg16.retroarch_core_hints, &["mednafen_pce_fast"]);
    // A cartridge-only core is not a PC Engine CD core.
    let cd_only = core_finding("x", Some("NEC - PC Engine CD"), None).info;
    assert!(!retroarch_platform_matches(&cd_only, "TurboGrafx-16"));
    assert!(!retroarch_platform_matches(&cd_only, "PC Engine"));
}

#[test]
fn cartridge_family_platform_map_rows_resolve_installed_core_info() {
    use super::platform_map::{launch_compatibility_for_platform, retroarch_platform_matches};
    for (platform_id, preferred, all, _) in cartridge_family_rows() {
        let row = launch_compatibility_for_platform(platform_id).expect("reviewed row");
        assert_eq!(row.retroarch_core_hints, &[preferred], "{platform_id}");
        assert!(row.standalone_adapters.is_empty(), "{platform_id}");
        for (stem, system, database) in all {
            let info = core_finding(stem, Some(system), Some(database)).info;
            assert!(
                retroarch_platform_matches(&info, platform_id),
                "{stem} {platform_id}"
            );
        }
    }
}

fn with_extensions(mut core: CoreFinding, extensions: &[&str]) -> CoreFinding {
    if let CoreInfoFinding::Found {
        supported_extensions,
        ..
    } = &mut core.info
    {
        *supported_extensions = extensions.iter().map(|e| e.to_string()).collect();
    }
    core
}

fn nes_cores() -> Vec<CoreFinding> {
    let system = Some("Nintendo Entertainment System");
    vec![
        with_extensions(core_finding("fixnes", system, None), &["nes"]),
        with_extensions(core_finding("quicknes", system, None), &["nes"]),
        with_extensions(
            core_finding("mesen", system, None),
            &["nes", "fds", "unf", "unif"],
        ),
    ]
}

fn nes_content(name: &str) -> LaunchContentRef {
    LaunchContentRef {
        kind: Some(LaunchContentKind::Cartridge),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(PathBuf::from(name)),
        requires_mount: false,
        provenance: "plain file".into(),
    }
}

#[test]
fn a_disk_image_only_considers_cores_that_can_open_it() {
    // Distros alias nestopia/fceumm to mesen (not counted as separate cores), so
    // only fixnes, quicknes and mesen exist; only mesen lists .fds.
    let plan = build_launch_plan(
        &resolved("NES"),
        &nes_content("/g/Disk (Japan).fds"),
        &[],
        &retroarch_environment_with_cores(nes_cores()),
        &[],
    );
    assert_eq!(plan.candidates.len(), 1, "{:?}", plan.candidates);
    let candidate = &plan.candidates[0];
    assert!(matches!(
        candidate.target,
        LaunchTarget::RetroArchCore { ref core_stem, .. } if core_stem == "mesen"
    ));
    assert!(candidate.blockers.is_empty(), "{:?}", candidate.blockers);
    assert_eq!(candidate.preference, CandidatePreference::SoleEligible);
}

#[test]
fn nes_cartridges_prefer_a_reviewed_core_that_is_actually_installed() {
    let plan = build_launch_plan(
        &resolved("NES"),
        &nes_content("/g/Game (USA).nes"),
        &[],
        &retroarch_environment_with_cores(nes_cores()),
        &[],
    );
    assert_eq!(plan.candidates.len(), 3);
    assert!(
        plan.candidates.iter().all(|c| c
            .blockers
            .iter()
            .all(|b| b.kind != LaunchBlockerKind::AmbiguousCore)),
        "{:?}",
        plan.candidates
    );
    let preferred: Vec<_> = plan
        .candidates
        .iter()
        .filter(|c| c.preference == CandidatePreference::SoleEligible)
        .collect();
    assert_eq!(preferred.len(), 1);
    assert!(matches!(
        preferred[0].target,
        LaunchTarget::RetroArchCore { ref core_stem, .. } if core_stem == "mesen"
    ));
}

#[test]
fn an_extension_nothing_lists_does_not_narrow_the_cores() {
    let plan = build_launch_plan(
        &resolved("NES"),
        &nes_content("/g/archive.zip"),
        &[],
        &retroarch_environment_with_cores(nes_cores()),
        &[],
    );
    assert_eq!(plan.candidates.len(), 3);
}

#[test]
fn a_ranked_core_hint_list_picks_the_first_installed_name() {
    // With both Nestopia and FCEUmm (and Mesen) installed, Nestopia wins; the
    // lower-ranked names are not "ties".
    let system = Some("Nintendo Entertainment System");
    let cores = vec![
        with_extensions(core_finding("mesen", system, None), &["nes", "fds"]),
        with_extensions(core_finding("fceumm", system, None), &["nes", "fds"]),
        with_extensions(core_finding("nestopia", system, None), &["nes", "fds"]),
    ];
    let plan = build_launch_plan(
        &resolved("NES"),
        &nes_content("/g/Game.nes"),
        &[],
        &retroarch_environment_with_cores(cores),
        &[],
    );
    let preferred: Vec<_> = plan
        .candidates
        .iter()
        .filter(|c| c.preference == CandidatePreference::SoleEligible)
        .collect();
    assert_eq!(preferred.len(), 1);
    assert!(matches!(
        preferred[0].target,
        LaunchTarget::RetroArchCore { ref core_stem, .. } if core_stem == "nestopia"
    ));
}

// ---------------------------------------------------------------------
// RetroArch save-folder readiness (owner decision 2026-11-13: warn, keep Play)
// ---------------------------------------------------------------------

fn save_dir_finding(
    purpose: crate::emulator_environment::retroarch::PathPurpose,
    core_name: Option<&str>,
    directory: &str,
    status: crate::emulator_environment::retroarch::SaveDirectoryStatus,
) -> crate::emulator_environment::retroarch::SaveDirectoryFinding {
    use crate::emulator_environment::retroarch::PathPurpose;
    crate::emulator_environment::retroarch::SaveDirectoryFinding {
        purpose,
        config_key: if purpose == PathPurpose::Saves {
            "savefile_directory"
        } else {
            "savestate_directory"
        },
        core_name: core_name.map(str::to_string),
        settings_file: EncodedPath::from_path(&PathBuf::from(match core_name {
            Some(core) => format!("/home/user/.config/retroarch/config/{core}/{core}.cfg"),
            None => "/home/user/.config/retroarch/retroarch.cfg".into(),
        })),
        directory: Some(EncodedPath::from_path(&PathBuf::from(directory))),
        status,
    }
}

fn snes_plan_with_save_dirs(
    findings: Vec<crate::emulator_environment::retroarch::SaveDirectoryFinding>,
    firmware: Vec<crate::emulator_environment::retroarch::FirmwareRequirement>,
) -> LaunchPlan {
    let mut core = core_finding("snes9x", Some("Nintendo - SNES / SFC"), None);
    if let CoreInfoFinding::Found { firmware: f, .. } = &mut core.info {
        *f = firmware;
    }
    let mut environment = retroarch_environment_with_cores(vec![core]);
    environment.profiles[0].save_directories = findings;
    build_launch_plan(
        &resolved("SNES"),
        &resolved_content(),
        &[],
        &environment,
        &[],
    )
}

#[test]
fn unusable_save_folders_warn_with_path_and_remedy_but_keep_play() {
    use crate::emulator_environment::retroarch::{PathPurpose, SaveDirectoryStatus};
    for (status, reason) in [
        (SaveDirectoryStatus::Missing, "does not exist"),
        (SaveDirectoryStatus::NotWritable, "cannot be written"),
        (SaveDirectoryStatus::Symlink, "symbolic link"),
        (SaveDirectoryStatus::Uncheckable, "could not check"),
        (SaveDirectoryStatus::NotADirectory, "is not a folder"),
    ] {
        let plan = snes_plan_with_save_dirs(
            vec![save_dir_finding(
                PathPurpose::Saves,
                None,
                "/gone/saves",
                status,
            )],
            Vec::new(),
        );
        let candidate = &plan.candidates[0];
        assert_eq!(
            candidate.readiness,
            LaunchReadiness::ReadyWithWarnings,
            "{status:?}"
        );
        assert!(candidate.blockers.is_empty(), "{status:?}");
        assert!(
            candidate.retroarch_play_eligible(),
            "{status:?}: Play stays available"
        );
        let warning = candidate
            .warnings
            .iter()
            .find(|w| w.kind == LaunchWarningKind::RetroArchSaveDirectoryUnusable)
            .expect("save-folder warning");
        let text = &warning.detail;
        assert!(
            text.starts_with("In-game progress may fail to save."),
            "{text}"
        );
        assert!(
            text.contains("/gone/saves") && text.contains("savefile_directory"),
            "{text}"
        );
        assert!(text.contains(reason), "{text}");
        assert!(text.contains("Settings > Directory > Save Files"), "{text}");
    }
}

#[test]
fn per_core_override_wins_over_retroarch_cfg_and_usable_folders_are_silent() {
    use crate::emulator_environment::retroarch::{PathPurpose, SaveDirectoryStatus};
    // retroarch.cfg's state folder is fine, but snes9x's override points at a
    // missing one: the override is what the launch would use.
    let plan = snes_plan_with_save_dirs(
        vec![
            save_dir_finding(
                PathPurpose::Saves,
                None,
                "/ok/saves",
                SaveDirectoryStatus::Usable,
            ),
            save_dir_finding(
                PathPurpose::SaveStates,
                None,
                "/ok/states",
                SaveDirectoryStatus::Usable,
            ),
            save_dir_finding(
                PathPurpose::SaveStates,
                Some("snes9x"),
                "/gone/states",
                SaveDirectoryStatus::Missing,
            ),
            // Another core's broken override never affects snes9x.
            save_dir_finding(
                PathPurpose::Saves,
                Some("mgba"),
                "/x",
                SaveDirectoryStatus::Missing,
            ),
        ],
        Vec::new(),
    );
    let warnings: Vec<_> = plan.candidates[0]
        .warnings
        .iter()
        .filter(|w| w.kind == LaunchWarningKind::RetroArchSaveDirectoryUnusable)
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let text = &warnings[0].detail;
    assert!(text.starts_with("Save states may fail to save."), "{text}");
    assert!(
        text.contains("/gone/states") && text.contains("snes9x core override"),
        "{text}"
    );

    let fine = snes_plan_with_save_dirs(
        vec![save_dir_finding(
            PathPurpose::Saves,
            None,
            "/ok",
            SaveDirectoryStatus::Usable,
        )],
        Vec::new(),
    );
    assert_eq!(fine.candidates[0].readiness, LaunchReadiness::Ready);
}

#[test]
fn save_folder_warning_never_hides_a_real_blocker_or_firmware_rule() {
    use crate::emulator_environment::retroarch::{
        FirmwarePresence, FirmwareRequirement, PathPurpose, SaveDirectoryStatus,
    };
    let broken = || {
        vec![save_dir_finding(
            PathPurpose::Saves,
            None,
            "/gone",
            SaveDirectoryStatus::Missing,
        )]
    };
    let required = |presence| {
        vec![FirmwareRequirement {
            index: 0,
            path: Some("bios.bin".into()),
            description: None,
            optional: false,
            presence,
        }]
    };
    // Missing firmware still blocks.
    let plan = snes_plan_with_save_dirs(broken(), required(FirmwarePresence::Missing));
    assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
    assert!(!plan.candidates[0].retroarch_play_eligible());
    // Unverified firmware keeps its own rule alongside the save warning.
    let plan = snes_plan_with_save_dirs(broken(), required(FirmwarePresence::PresentUnverified));
    assert!(plan.candidates[0].retroarch_play_eligible());
    // A non-allow-listed warning still withdraws Play even with a save warning.
    let mut candidate = snes_plan_with_save_dirs(broken(), Vec::new()).candidates[0].clone();
    candidate.warnings.push(LaunchWarning::new(
        LaunchWarningKind::MultipleEligibleProfiles,
        "fixture",
    ));
    assert!(!candidate.retroarch_play_eligible());
}

#[test]
fn mame_machines_systems_get_a_route_that_is_blocked_until_their_rom_zip_exists() {
    for platform in [
        "Acorn Archimedes",
        "Acorn Electron",
        "CasioLoopy",
        "VC 4000",
        "Apple IIGS",
        "Sega Beena",
    ] {
        let identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: platform.to_string(),
            game_key: "game".to_string(),
        });
        let plan = |firmware| {
            build_launch_plan(
                &identity,
                &resolved_content(),
                &[eligible_standalone("mame_software", firmware)],
                &empty_retroarch_environment(),
                &[],
            )
        };
        let missing = plan(FirmwareReadiness::Missing);
        assert_eq!(missing.candidates.len(), 1, "{platform}");
        assert!(
            missing.candidates[0]
                .blockers
                .iter()
                .any(|b| b.kind == LaunchBlockerKind::RequiredFirmwareMissing),
            "{platform}: Play must be blocked without the ROM zip"
        );
        let ready = plan(FirmwareReadiness::NotRequired);
        assert_eq!(
            ready.candidates[0].readiness,
            LaunchReadiness::Ready,
            "{platform}"
        );
        assert!(ready.candidates[0].blockers.is_empty(), "{platform}");
    }
    // Not offered for a system MAME does not play this way.
    let other = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Sony PlayStation".to_string(),
            game_key: "game".to_string(),
        }),
        &resolved_content(),
        &[eligible_standalone(
            "mame_software",
            FirmwareReadiness::NotRequired,
        )],
        &empty_retroarch_environment(),
        &[],
    );
    assert!(!other.candidates.iter().any(|c| matches!(
        c.target,
        LaunchTarget::Standalone {
            adapter_id: "mame_software",
            ..
        }
    )));
}
