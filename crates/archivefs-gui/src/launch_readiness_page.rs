//! The Launch Readiness panel on the Selected page.
//!
//! Read-only rendering of an [`archivefs_core::launch::LaunchPlan`] the
//! caller has already built from existing, already-verified evidence via
//! [`archivefs_core::launch::canonical_identity_from_game_report`]/
//! [`archivefs_core::launch::launch_content_ref_from_archive_record`] and
//! [`archivefs_core::launch::build_launch_plan`]. This module never calls
//! any of those itself - see `main.rs`'s `MainView::Selected` branch for
//! where the plan is assembled and handed in as [`LaunchReadinessInput`].
//!
//! # Typed launches
//!
//! Gamer View and the Selected page expose only typed launch requests for
//! candidates whose existing adapter and preflight path can execute them.
//! RetroArch, Dolphin, PCSX2, and the supported standalone adapters each
//! retain their own typed request/state/executor path. The click itself is
//! the user's authorization; preflight and spawn happen on background
//! threads and are polled non-blockingly. This module never builds a shell
//! command or trusts cached readiness as execution authority; each adapter
//! re-validates everything fresh.
//!
//! # What this module is not
//!
//! - It never calls any ES-DE export/write function. For RetroArch and PCSX2,
//!   the read-only recipe uses the same typed command builders as preflight;
//!   final launch still performs fresh revalidation and rebuilds the command.
//! - It never resolves identity, mounts an archive, or guesses an inner
//!   archive member - see the module doc comment on
//!   [`archivefs_core::launch::evidence_bridge`] for where those honest
//!   fail-closed rules actually live; this module only renders whatever
//!   that bridge already decided.
//! - It never launches a Flatpak candidate, archive/mounted
//!   content, or a `Blocked` candidate. shadPS4 alone accepts its sealed
//!   `ReadyWithWarnings` plan with explicit unverified-compatibility warnings. Standalone
//!   candidates are limited to adapters with an existing typed GUI executor.
//! - Dolphin exposes an explicitly confirmed normal-stop request for the owned
//!   launcher only. No forced kill, process-tree stop or automatic relaunch exists.

mod amiberry_cd;
/// Test programs written without this process holding them open.
#[cfg(test)]
pub(crate) mod script_for_tests {
    use std::io::Write;
    use std::path::Path;

    /// Writes an executable script through a short-lived `sh`, so this process
    /// never holds the file open for writing. A child that another test forks
    /// while a descriptor is open keeps a copy until it execs, and starting
    /// the script meanwhile fails with "Text file busy", which a test of
    /// emulator discovery reads as "this emulator cannot be used".
    pub(crate) fn write_executable(path: &Path, body: impl AsRef<[u8]>) {
        let mut writer = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_ref())
            .unwrap();
        assert!(writer.wait().unwrap().success());
    }
}
pub(crate) mod disc_zip;
mod dolphin_profile_guidance;
mod dolphin_stop;
pub(crate) mod ended_words;
mod failure_notice;
mod fbneo;
mod mame_software;
mod native_cd_feedback;
mod native_cd_identity;
mod tsugaru;

#[path = "launch_readiness_page/cemu.rs"]
pub(crate) mod cemu;
mod cemu_stop;
mod classic_pokes;
pub(crate) mod controller_readiness;
mod custom;
pub(crate) mod desmume;
pub(crate) mod dosbox;
#[path = "launch_readiness_page/flycast.rs"]
pub(crate) mod flycast;
pub(crate) mod installed_cheats;
pub(crate) mod library_cheats;
mod melonds_cheats;
mod mgba;
pub(crate) use mgba::CHECKING_BLOCKER as MGBA_CHECKING_BLOCKER;
#[cfg(target_os = "linux")]
mod pcsx2_cheats;
mod retroarch_cheat_sets;
mod retroarch_cheats;
mod retroarch_setup;
mod retroarch_stop;
#[cfg(all(test, target_os = "linux"))]
#[path = "launch_readiness_page/save_check_tests.rs"]
mod save_check_tests;
#[cfg(test)]
pub(crate) use retroarch_stop::retroarch_test_request;
#[cfg(target_os = "linux")]
pub(crate) mod atari800;
pub(crate) mod azahar;
pub(crate) mod beebjit;
#[cfg(target_os = "linux")]
pub(crate) mod caprice32;
pub(crate) mod hatari;
pub(crate) mod kept_disk;
pub(crate) mod launch_choice;
pub(crate) mod mesen;
pub(crate) mod openrct2;
pub(crate) mod pocket;
pub(crate) mod ps3_package;
mod rmg;
pub(crate) mod row_link;
pub(crate) mod ryujinx;
mod sameboy;
pub(crate) mod saturn_core;
mod scummvm_profile;
pub(crate) mod snes9x;
mod stella;
pub(crate) mod vice;
pub(crate) mod vita3k;
pub(crate) mod xroar;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use crate::gui_v2::launch_readiness_summary::CHEAT_FILE_CHANGED;
use archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord;
use archivefs_core::emulator_environment::HostReadOnlyFilesystem;
use archivefs_core::emulator_environment::retroarch::{
    AppImageIdentificationConfidence, DiscoveryEnvironment, ExecutableState, ProfileKind,
    ProfileRef, RetroArchEnvironmentReport,
};
use archivefs_core::launch::planning::{CanonicalIdentityStatus, ResolvedIdentity};
use archivefs_core::launch::{
    AmigaWHDLoadLaunchError, DuckStationLaunchExecutionError, DuckStationLaunchRequest,
    LaunchedAmigaWHDLoadProcess, LaunchedDuckStationProcess, LaunchedPpssppProcess,
    LaunchedRpcs3Process, LaunchedXemuProcess, LaunchedXeniaProcess, PpssppLaunchExecutionError,
    PpssppLaunchRequest, Rpcs3LaunchExecutionError, Rpcs3LaunchRequest, WHDLoadLaunchInput,
    XemuLaunchExecutionError, XemuLaunchRequest, XeniaLaunchExecutionError, XeniaLaunchRequest,
    build_amiberry_whdload_command_plan, build_dolphin_command_plan,
    build_duckstation_command_plan, build_pcsx2_command_plan, build_retroarch_command_plan,
    build_rpcs3_command_plan, build_xenia_command_plan, preflight_and_launch_amiga_whdload,
    preflight_and_launch_openmsx, preflight_and_launch_ppsspp, preflight_and_launch_rpcs3,
    preflight_and_launch_xemu, preflight_and_launch_xenia,
};
use archivefs_core::launch::{
    CandidatePreference, DOLPHIN_SUPPORTED_PLATFORM_ID, DolphinLaunchExecutionError,
    DolphinLaunchExitReport, DolphinLaunchPreflightErrorKind, DolphinLaunchRequest,
    DolphinLaunchSpawnError, FirmwareReadiness, LaunchBlocker, LaunchBlockerKind, LaunchCandidate,
    LaunchCommandSpec, LaunchContainerKind, LaunchExecutionError, LaunchExitReport, LaunchPlan,
    LaunchPreflightErrorKind, LaunchReadiness, LaunchSpawnError, LaunchTarget, LaunchWarning,
    LaunchWarningKind, LaunchedDolphinProcess, LaunchedPcsx2Process, LaunchedRetroArchProcess,
    MameCommandPlan, MameLaunchRequest, PCSX2_SUPPORTED_PLATFORM_ID, Pcsx2ExpectedFirmware,
    Pcsx2LaunchExecutionError, Pcsx2LaunchExitReport, Pcsx2LaunchPreflightErrorKind,
    Pcsx2LaunchRequest, Pcsx2LaunchSpawnError, RetroArchLaunchRequest,
    preflight_and_launch_dolphin, preflight_and_launch_pcsx2, preflight_mame_launch,
};
use archivefs_core::patch_manager::{
    DolphinLocalDiscoveryRoots, DolphinLocalProfileDiscovery, Pcsx2ProfileDiscovery,
    Pcsx2ProfileDiscoveryRoots, resolve_dolphin_native_launch_binding,
    resolve_pcsx2_native_launch_binding,
};
use archivefs_core::ready_to_play::{
    EmulatorEvidenceState, IdentityEvidenceState, MediaEvidenceState, ModEvidenceState,
    ReadinessEvidenceState, ReadyToPlayEvidence, ReadyToPlayResult, project_ready_to_play,
};
use eframe::egui;

use crate::emulator_setup::media_checks;
use crate::ui::{components as widgets, theme};

/// Why launch identity is unknown, derived only from evidence already on
/// record (never guessed). It selects wording and the next action; optional
/// catalogue (DAT) verification is never the blocker in any of these.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IdentityUnknownReason {
    /// No trusted platform is on record and nothing identified one.
    SystemNotChosen,
    /// An archive container EmuWiz has no identity route for.
    UnsupportedArchive,
    /// The system is known (or hinted) but the file's own evidence did not
    /// confirm which game this is.
    NotConfirmed,
    /// The system is known but EmuWiz has no identity check for it at all
    /// (the payload is the system's display name). Nothing is wrong with the
    /// file and no screen can change that.
    NoIdentityCheck(&'static str),
    /// The system has an identity check, but it does not read this file's
    /// format (the payload is the system's display name).
    UnsupportedFormat(&'static str),
    /// A bare Amiga hard-disk image (HDF): not an identity-checked game file.
    AmigaHardDisk,
    /// An Amiga IPF preservation image: not an identity-checked game file.
    AmigaIpf,
    /// Only the folder (or another automatic hint) says which system this is,
    /// and the file's format is shared with other systems (payload: the
    /// system's display name). The person must confirm the system first;
    /// a folder guess never becomes trusted platform identity by itself.
    FolderOnly(&'static str),
    /// [`Self::FolderOnly`], and no emulator installed here can try a game
    /// that is not identified as one for that system (payload: its display
    /// name): a native emulator that starts catalogue-verified files only,
    /// and no RetroArch core for the system. No try is offered, so none is
    /// promised (#753 acceptance at 3e641d7c: an uncatalogued Amstrad CPC
    /// disk with Caprice32 alone); changing the system stays open.
    FolderOnlyNoRoute(&'static str),
    /// The file was verified as a game for this system (payload: its display
    /// name) and has been changed since, so it is no longer that verified
    /// file and nothing else says what it is. Refused exactly as
    /// [`Self::FolderOnly`] would be; this only says what happened. No try is
    /// offered: the file is restored, or scanned again as what it now is.
    ChangedSinceVerified(&'static str),
    /// The file was verified as a game for this system (`system`: its display
    /// name), but whether it is still that file could not be looked at in
    /// time, or its saved match was not confirmed in time (`by_match`).
    /// Treated as a game that is not verified; `tryable` says whether
    /// something installed can try it once.
    NotLookedAt {
        system: &'static str,
        tryable: bool,
        by_match: bool,
    },
    /// No system is recorded for this game at all, but its format is one that
    /// at least one system with an installed launch route lists, and its own
    /// bytes rule none of those out. The person may try it once as one of
    /// them, or remember that choice; nothing is ever saved as the game's
    /// system (owner decision 2026-11-10).
    SystemUnknown,
    /// The file's own header names a system EmuWiz has no launch route for
    /// (payload: that system's name, e.g. Sega Pico). Every other system is
    /// contradicted by that header, so nothing is offered to try.
    NoLaunchRoute(&'static str),
    /// The file's own header names a different system from the one recorded
    /// for it (payloads: recorded system, the file's own system).
    MediaConflict {
        recorded: &'static str,
        content: &'static str,
    },
    /// The file could not be read to check it (why). Nothing is known about
    /// it, so nothing is started; a recheck tries again.
    FileNotChecked(&'static str),
}

/// For a system one emulator can try these games for, what is missing for it.
fn what_would_try(system: &str) -> Option<String> {
    (system == archivefs_core::launch::beebjit::PLATFORM_ID)
        .then(crate::emulator_setup::beebjit::what_is_missing)
        .flatten()
}

impl IdentityUnknownReason {
    /// True when the Review identity screen could show something actionable.
    /// For the other reasons only a plain "Recheck readiness" is offered.
    /// The other reasons have no identity route, so no "Verify identity" or
    /// "Review identity" action is offered for them.
    pub(crate) fn has_identity_screen(self) -> bool {
        matches!(
            self,
            Self::SystemNotChosen
                | Self::NotConfirmed
                | Self::FolderOnly(_)
                | Self::FolderOnlyNoRoute(_)
                | Self::NotLookedAt { .. }
                | Self::SystemUnknown
                | Self::MediaConflict { .. }
        )
    }

    /// Plain sentence under the page for reasons that have no identity
    /// screen and no action (`None` for the others).
    pub(crate) fn no_action_note(self) -> Option<String> {
        match self {
            Self::NoIdentityCheck(_)
            | Self::UnsupportedFormat(_)
            | Self::AmigaHardDisk
            | Self::AmigaIpf
            | Self::NoLaunchRoute(_)
            | Self::FileNotChecked(_) => Some(self.banner_body()),
            _ => None,
        }
    }

    pub(crate) fn blocker_text(self) -> String {
        match self {
            Self::SystemNotChosen => {
                "No system is chosen for this game yet. Choose the system on the identity screen.".into()
            }
            Self::UnsupportedArchive => {
                "This archive format is not supported for launch identity. Extract the game or use a supported format, then recheck.".into()
            }
            Self::NotConfirmed => {
                "The game's own file evidence did not confirm which game this is. Verify identity shows what was found.".into()
            }
            Self::NoIdentityCheck(system) => format!(
                "EmuWiz has no identity check for {system} yet, so it cannot start this game. This is not caused by missing DAT verification."
            ),
            Self::UnsupportedFormat(system) => format!(
                "EmuWiz's {system} identity check does not read this file format yet, so it cannot start this game."
            ),
            Self::AmigaHardDisk => format!("Amiga hard-disk image. {AMIGA_HDF_NOTE}"),
            Self::AmigaIpf => format!("Amiga IPF image. {AMIGA_IPF_NOTE}"),
            Self::FolderOnly(system) => format!(
                "Only the folder name says this is {a_system} game, and this file format is used by other systems too. Review identity shows what EmuWiz knows and lets you choose the system yourself.", a_system = archivefs_core::platform::with_article(system)),
            Self::FolderOnlyNoRoute(system) => format!(
                "Only the folder name says this is {a_system} game, and no emulator installed here can try a game it cannot identify. Review identity shows what EmuWiz knows and lets you choose the system yourself.",
                a_system = archivefs_core::platform::with_article(system)
            ),
            Self::ChangedSinceVerified(system) => format!(
                "This file has changed since EmuWiz verified it as {a_system} game. It is no longer that verified file and may not be a valid {system} game file, so EmuWiz will not start it. Put the original file back, or rescan its folder so it is checked again.", a_system = archivefs_core::platform::with_article(system)),
            Self::NotLookedAt { system, by_match: true, .. } => format!(
                "EmuWiz has not finished checking this game against your catalogues, so it cannot say yet whether this is a verified {system} game. The page changes by itself when the check has finished."),
            Self::NotLookedAt { system, .. } => format!(
                "EmuWiz could not look at this file just now, so it cannot say whether it is still the file it verified as {a_system} game. Press Retry readiness check to look again.", a_system = archivefs_core::platform::with_article(system)),
            Self::SystemUnknown => {
                "No system is recorded for this game. Try it once as a compatible system, or choose the system on the identity screen.".into()
            }
            Self::NoLaunchRoute(system) => format!(
                "The file's own header says this is {a_system} game. No emulator installed here starts {system} games, and EmuWiz will not start it as another system. Install one that does (for {system}, the PicoDrive core in RetroArch), then press Retry readiness check.", a_system = archivefs_core::platform::with_article(system)),
            Self::MediaConflict { recorded, content } => format!(
                "This game is recorded as {recorded}, but the file's own header says {content}. EmuWiz will not start it as {recorded}. Change the system on the identity screen."
            ),
            Self::FileNotChecked(why) => format!(
                "EmuWiz could not check this game's file: {why}. Press Retry readiness check to try again."
            ),
        }
    }

    pub(crate) fn banner_title(self) -> &'static str {
        match self {
            Self::SystemNotChosen => "System not chosen",
            Self::UnsupportedArchive => "Archive format not supported",
            Self::NotConfirmed => "Identity unresolved",
            Self::NoIdentityCheck(_) => "No identity check for this system yet",
            Self::UnsupportedFormat(_) => "File format not supported yet",
            Self::AmigaHardDisk => "Amiga hard-disk image",
            Self::AmigaIpf => "Amiga IPF image",
            Self::FolderOnly(_) => "System taken from the folder name",
            Self::FolderOnlyNoRoute(_) => "Nothing installed here can try this game",
            Self::ChangedSinceVerified(_) => "This file has changed since it was verified",
            Self::NotLookedAt { by_match: true, .. } => "The check has not finished yet",
            Self::NotLookedAt { .. } => "Could not look at this file just now",
            Self::SystemUnknown => "System not known",
            Self::NoLaunchRoute(_) => "No emulator installed for this system",
            Self::MediaConflict { .. } => "The file says it is for another system",
            Self::FileNotChecked(_) => "Could not check this game's file",
        }
    }

    pub(crate) fn banner_body(self) -> String {
        match self {
            Self::SystemNotChosen => {
                "EmuWiz has no trusted system for this game, so it cannot pick an emulator. \
                 Choose the system, then check readiness again. This is not about DAT verification.".into()
            }
            Self::UnsupportedArchive => {
                "EmuWiz cannot read a game identity from this kind of archive and will not guess one. \
                 Extract the game from the archive or use a supported format, then recheck. \
                 This is not about DAT verification.".into()
            }
            Self::NotConfirmed => {
                "This game's identity could not be verified by the standard scan from its own file evidence. \
                 Native CD review, when available, checks separate catalogue evidence before offering launch.".into()
            }
            Self::NoIdentityCheck(system) => format!(
                "EmuWiz has no identity check for {system} yet, so it cannot start this game. \
                 This is not caused by missing DAT verification. Support for {system} is not \
                 available yet. Recheck readiness after any change."
            ),
            Self::UnsupportedFormat(system) => format!(
                "EmuWiz's {system} identity check does not read this file format yet, so it \
                 cannot confirm which game this is or start it. This is not caused by missing \
                 DAT verification. Support for this format is not available yet."
            ),
            Self::AmigaHardDisk => format!(
                "{AMIGA_HDF_NOTE} EmuWiz does not check a bare hard-disk image's identity, so it \
                 cannot start it from here. This is not caused by missing DAT verification."
            ),
            Self::AmigaIpf => format!(
                "{AMIGA_IPF_NOTE} EmuWiz does not check an IPF image's identity, so it \
                 cannot start it from here. This is not caused by missing DAT verification."
            ),
            Self::FolderOnly(system) => format!(
                "EmuWiz only knows this is {a_system} game from the folder it is in, and this \
                 file format is shared with other systems, so it will not trust the folder on its \
                 own. Where an emulator installed here can try it as {a_system} game, that \
                 choice is listed below and starts it once with a \"game not identified\" \
                 warning; when nothing is listed, no installed emulator can try it. Your choice \
                 does not identify the game or count as catalogue (DAT) verification.", a_system = archivefs_core::platform::with_article(system)),
            Self::FolderOnlyNoRoute(system) => what_would_try(system).unwrap_or_else(|| format!(
                "EmuWiz only knows this is {a_system} game from the folder it is in: no \
                 catalogue confirms this file, and files of this type are also used by other \
                 systems. The emulators installed here start only {system} games a catalogue \
                 confirms, so nothing was started. A RetroArch core for {system} can try games \
                 that are not confirmed. If the file is damaged or is not {a_system} game, no \
                 emulator will start it. If you know which game this is, use Review identity.",
                a_system = archivefs_core::platform::with_article(system)
            )),
            Self::ChangedSinceVerified(system) => format!(
                "EmuWiz verified this file as {a_system} game, and the file has been changed \
                 since then. It is no longer that verified file, and it may not be a valid \
                 {system} game file at all, so EmuWiz will not start it. If you did not mean \
                 to change it, put the original file back. Otherwise rescan its folder so \
                 EmuWiz checks the file as it is now. Nothing was started, and EmuWiz did \
                 not change the file.", a_system = archivefs_core::platform::with_article(system)),
            Self::NotLookedAt { tryable, .. } => format!(
                "{} Until then it is treated like a game that is not verified{}.",
                self.blocker_text(),
                if tryable {
                    ": you can try it once below, with a warning"
                } else {
                    ""
                }
            ),
            Self::SystemUnknown => {
                "EmuWiz has no system recorded for this game and the file does not say which \
                 system it is for. You can try it once as one of the compatible systems listed \
                 below (only systems that use this file format and have an installed emulator), \
                 with a warning, or tick \"Remember this launch choice\" to keep that choice for \
                 this unchanged file. Neither sets the game's system or identifies the game; \
                 choose the system permanently on the identity screen for that.".into()
            }
            Self::FileNotChecked(_) => self.blocker_text(),
            Self::NoLaunchRoute(system) => format!(
                "The file's own header says this is {a_system} game. No installed emulator \
                 starts {system} games, and the header rules out every other system, so nothing \
                 is offered to try and nothing is remembered. Nothing is wrong with the file. \
                 This is not caused by missing DAT verification.", a_system = archivefs_core::platform::with_article(system)),
            Self::MediaConflict { recorded, content } => format!(
                "This game is recorded as {recorded}, but the file's own header says it is \
                 {a_content} game. EmuWiz will not start it with {a_recorded} emulator. Change the \
                 system to match the file, or check whether the file was put in the wrong folder.",
                a_content = archivefs_core::platform::with_article(content),
                a_recorded = archivefs_core::platform::with_article(recorded)
            ),
        }
    }
}

const AMIGA_HDF_NOTE: &str = archivefs_core::amiga_game_readiness::HARD_DISK_NOTE;
const AMIGA_IPF_NOTE: &str = archivefs_core::amiga_game_readiness::IPF_NOTE;

/// Everything [`show_launch_readiness_panel`] needs, gathered by the caller
/// from existing App/MainView state before this module ever runs. Every
/// non-[`Self::Plan`] variant is a prerequisite the caller checked *without*
/// calling the planner - see each variant's own doc comment for exactly
/// which check it stands for.
// Built once per frame, borrowed immediately by the panel renderer, then
// dropped; the `Plan` payload is the real launch plan it must carry. The
// size gap vs the marker variants has no bearing on a per-frame temporary.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub(crate) enum LaunchReadinessInput {
    AtariSt(crate::emulator_setup::hatari::Snapshot),
    Bbc(crate::emulator_setup::beebjit::Snapshot),
    /// A Java phone game or a Palm OS program, named by its own content.
    Pocket(crate::emulator_setup::pocket::Snapshot),
    /// A Nintendo Switch game file for Ryujinx. Its content is never read, so
    /// no planner identity exists; the snapshot carries the whole answer.
    Switch(crate::emulator_setup::ryujinx::Snapshot),
    /// `SelectedEvidenceState` is not `Ready` for the focused archive yet.
    /// The planner is never called in this state.
    EvidenceNotLoaded,
    /// `RetroArchProfilesState` is not `Ready` - RetroArch profiles/cores
    /// have never been scanned. The planner is never called in this state,
    /// and this panel never triggers a scan itself.
    #[allow(dead_code)]
    RetroArchNotScanned,
    /// `CanonicalIdentityStatus::Unknown` - identity could not be resolved
    /// at all. The reason is derived only from evidence already on record
    /// and decides the wording and next action; it never changes whether
    /// launch is allowed.
    IdentityUnknown(IdentityUnknownReason),
    /// A folder with a DOSBox config is only a candidate for explicit approval.
    DosBoxReview,
    /// A CUE/BIN disc whose files could not be resolved. The text is the
    /// selected-evidence worker's own diagnostic (which track is missing,
    /// unsafe or ambiguous), never a guess.
    DiscFilesUnresolved(String),
    /// The last scan could not finish reading this game's file, so the saved
    /// identity and platform may be stale. Not a finding about the file; a
    /// rescan can restore readiness.
    InspectionIncomplete,
    /// `CanonicalIdentityStatus::Conflicting` - identity evidence conflicts.
    IdentityConflicting,
    /// Identity was resolved and a real [`LaunchPlan`] was built.
    Plan {
        plan: LaunchPlan,
        retroarch: Option<RetroArchLaunchContext>,
        /// Whether the RetroArch environment was actually discovered. An
        /// unscanned RetroArch lane must not hide a ready standalone lane.
        retroarch_scanned: bool,
        /// Whether the standalone lane relevant to this platform has
        /// completed its existing discovery check.
        standalone_scans_complete: bool,
        /// This system's own emulator (Dolphin for GameCube and Wii, PCSX2
        /// for PS2) is being looked for right now, so `plan` does not hold
        /// it: what is left may not be started as if it were the only one.
        /// A search that failed is not running.
        own_search_running: bool,
        /// The already-discovered Dolphin profile data (and the roots that
        /// discovery ran against) `plan`'s Dolphin standalone candidate, if
        /// any, was built from - `None` while that discovery has not
        /// completed yet, which simply means no Dolphin candidate exists
        /// in `plan` (never blocks the whole panel the way an unscanned
        /// RetroArch environment does; see `main.rs`'s
        /// `build_launch_readiness_input`). Needed here, not fabricated in
        /// this module, to look up the exact profile a Dolphin candidate
        /// names and compute its real launch binding for the "Launch
        /// Dolphin" button - see [`dolphin_launch_request`].
        dolphin: Option<DolphinLaunchContext>,
        /// The already-discovered PCSX2 profile data (roots included) and
        /// the already-resolved PS2 firmware evidence `plan`'s PCSX2
        /// standalone candidate, if any, was built from - `None` while
        /// discovery has not completed yet, the same additive-not-blocking
        /// shape as `dolphin` above. Needed here, not fabricated in this
        /// module, to look up the exact profile a PCSX2 candidate names,
        /// compute its real launch binding, and pass real firmware
        /// evidence through to core's own fresh BIOS verification - see
        /// [`pcsx2_launch_request`].
        pcsx2: Option<Pcsx2LaunchContext>,
        duckstation: Option<DuckStationLaunchContext>,
        ppsspp: Option<PpssppLaunchContext>,
        rpcs3: Option<Rpcs3LaunchContext>,
        xemu: Option<XemuLaunchContext>,
        xenia: Option<XeniaLaunchContext>,
        melonds: Option<MelonDsLaunchContext>,
        cemu: Option<cemu::Context>,
        flycast: Option<flycast::Context>,
        xroar: Option<xroar::Context>,
        azahar: Option<azahar::Context>,
        vita3k: Option<vita3k::Context>,
        vice: Option<vice::Context>,
        amiga_whdload: Option<AmigaWHDLoadLaunchContext>,
        #[cfg(target_os = "linux")]
        shadps4: Option<crate::emulator_setup::shadps4::Snapshot>,
    },
}

/// Projects the already-built launch-readiness input into the shared
/// Ready-to-Play view.  This is deliberately a pure adapter: it performs no
/// discovery and never calls the launch planner.
pub(crate) fn ready_to_play_result(
    input: &LaunchReadinessInput,
    item_identity: impl Into<String>,
) -> ReadyToPlayResult {
    let item_identity = item_identity.into();
    let evidence = match input {
        LaunchReadinessInput::AtariSt(snapshot) => {
            let plan = snapshot.plan();
            let mut evidence = ReadyToPlayEvidence::from_launch_plan(item_identity, &plan);
            evidence.identity = IdentityEvidenceState::Unknown;
            return project_ready_to_play(&evidence);
        }
        LaunchReadinessInput::Bbc(snapshot) => {
            let plan = snapshot.plan();
            let mut evidence = ReadyToPlayEvidence::from_launch_plan(item_identity, &plan);
            if !snapshot.is_verified() {
                evidence.identity = IdentityEvidenceState::Unknown;
            }
            return project_ready_to_play(&evidence);
        }
        LaunchReadinessInput::Pocket(snapshot) => {
            let plan = snapshot.plan();
            let mut evidence = ReadyToPlayEvidence::from_launch_plan(item_identity, &plan);
            evidence.identity = IdentityEvidenceState::Unknown;
            return project_ready_to_play(&evidence);
        }
        LaunchReadinessInput::Switch(snapshot) => {
            let plan = snapshot.plan();
            let mut evidence = ReadyToPlayEvidence::from_launch_plan(item_identity, &plan);
            if !snapshot.is_verified() {
                evidence.identity = IdentityEvidenceState::Unknown;
            }
            return project_ready_to_play(&evidence);
        }
        LaunchReadinessInput::Plan { plan, .. } => {
            return project_ready_to_play(&ReadyToPlayEvidence::from_launch_plan(
                item_identity,
                plan,
            ));
        }
        LaunchReadinessInput::EvidenceNotLoaded => ReadyToPlayEvidence {
            item_identity,
            launch_plan: None,
            launch_plan_state: ReadinessEvidenceState::NotGathered,
            identity: IdentityEvidenceState::Unknown,
            emulator: EmulatorEvidenceState::Unknown,
            firmware: ReadinessEvidenceState::NotGathered,
            media: MediaEvidenceState::Unknown,
            mod_state: ModEvidenceState::Unknown,
            arcade_dependency_blocked: false,
            save_state_version_sensitive: false,
        },
        LaunchReadinessInput::RetroArchNotScanned => ReadyToPlayEvidence {
            item_identity,
            launch_plan: None,
            launch_plan_state: ReadinessEvidenceState::NotGathered,
            identity: IdentityEvidenceState::Unknown,
            emulator: EmulatorEvidenceState::Unknown,
            firmware: ReadinessEvidenceState::Gathered,
            media: MediaEvidenceState::NotApplicable,
            mod_state: ModEvidenceState::None,
            arcade_dependency_blocked: false,
            save_state_version_sensitive: false,
        },
        LaunchReadinessInput::DosBoxReview
        | LaunchReadinessInput::IdentityUnknown(_)
        | LaunchReadinessInput::DiscFilesUnresolved(_)
        | LaunchReadinessInput::InspectionIncomplete => ReadyToPlayEvidence {
            item_identity,
            launch_plan: None,
            launch_plan_state: ReadinessEvidenceState::Gathered,
            identity: IdentityEvidenceState::Unknown,
            emulator: EmulatorEvidenceState::Unknown,
            firmware: ReadinessEvidenceState::Gathered,
            media: MediaEvidenceState::NotApplicable,
            mod_state: ModEvidenceState::None,
            arcade_dependency_blocked: false,
            save_state_version_sensitive: false,
        },
        LaunchReadinessInput::IdentityConflicting => ReadyToPlayEvidence {
            item_identity,
            launch_plan: None,
            launch_plan_state: ReadinessEvidenceState::Gathered,
            identity: IdentityEvidenceState::Conflicting,
            emulator: EmulatorEvidenceState::Unknown,
            firmware: ReadinessEvidenceState::Gathered,
            media: MediaEvidenceState::NotApplicable,
            mod_state: ModEvidenceState::None,
            arcade_dependency_blocked: false,
            save_state_version_sensitive: false,
        },
    };
    project_ready_to_play(&evidence)
}

/// A navigation request from the read-only launch-readiness presentation.
///
/// The panel does not run a firmware check or a Doctor scan itself. It can
/// only direct a person to the existing diagnostics workflow when already
/// computed firmware evidence needs attention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LaunchReadinessPageAction {
    OpenDoctor,
    Navigate(crate::navigation::NavClick),
    ReviewDetails,
    /// An explicit emulator choice for the shown game or its system.
    LaunchChoice(launch_choice::LaunchChoiceAction),
}

/// Exact AppImage paths selected from the same RetroArch discovery report as
/// the launch plan. This binds an AppImage request to one reviewed executable;
/// it is not a generic AppImage launcher.
#[derive(Clone)]
pub(crate) struct RetroArchLaunchContext {
    appimage_executables: Vec<(ProfileRef, PathBuf)>,
    environment: RetroArchEnvironmentReport,
    /// Verified media set(s) of the focused game, for playlist handoff.
    pub(crate) multidisc: Option<crate::multidisc_launch_view::MultiDiscLaunchContext>,
    /// What Play shows a Flatpak RetroArch for the focused game because of
    /// where its settings keep saves, found off the GUI thread.
    pub(crate) flatpak_save_grants: crate::emulator_setup::flatpak_save_grants::Snapshot,
}

impl RetroArchLaunchContext {
    /// The program Play starts for `profile` when several different native
    /// copies are installed and none is chosen ([`archivefs_core::launch::unchosen_native_copy`]).
    pub(crate) fn unchosen_native_copy(&self, profile: ProfileRef) -> Option<PathBuf> {
        self.environment
            .profiles
            .iter()
            .find(|found| {
                found.profile_kind == profile.profile_kind && found.scope == profile.scope
            })
            .and_then(archivefs_core::launch::unchosen_native_copy)
    }
}

pub(crate) fn retroarch_launch_context(
    environment: &RetroArchEnvironmentReport,
) -> RetroArchLaunchContext {
    let mut appimage_executables = Vec::new();
    for profile in &environment.profiles {
        if profile.profile_kind != ProfileKind::AppImage {
            continue;
        }
        let profile_ref = ProfileRef {
            profile_kind: profile.profile_kind,
            scope: profile.scope,
        };
        for candidate in &profile.app_images {
            if candidate.confidence == AppImageIdentificationConfidence::Exact
                && candidate.executable == Some(ExecutableState::Executable)
                && !candidate.path.lossy
            {
                appimage_executables.push((profile_ref, PathBuf::from(&candidate.path.display)));
            }
        }
    }
    RetroArchLaunchContext {
        appimage_executables,
        environment: environment.clone(),
        multidisc: None,
        flatpak_save_grants: Default::default(),
    }
}

/// The focused game's Flatpak save grants (see
/// [`crate::emulator_setup::flatpak_save_grants`]) for every Flatpak
/// RetroArch candidate in `plan`. Never reads anything itself.
pub(crate) fn flatpak_save_grants(
    controller: &std::sync::Arc<
        std::sync::Mutex<crate::emulator_setup::flatpak_save_grants::Controller>,
    >,
    plan: &LaunchPlan,
    environment: &RetroArchEnvironmentReport,
    focused: Option<&Path>,
) -> crate::emulator_setup::flatpak_save_grants::Snapshot {
    use crate::emulator_setup::flatpak_save_grants::{Controller, Selection, Snapshot};
    let (Some(path), Some(platform_id)) = (focused, plan.platform_id.as_ref()) else {
        return Snapshot::default();
    };
    let mut core_stems: Vec<String> = Vec::new();
    let mut flatpak = None;
    for candidate in &plan.candidates {
        if let LaunchTarget::RetroArchCore {
            profile, core_stem, ..
        } = &candidate.target
            && profile.profile_kind == ProfileKind::Flatpak
        {
            flatpak.get_or_insert(*profile);
            if !core_stems.contains(core_stem) {
                core_stems.push(core_stem.clone());
            }
        }
    }
    let Some(profile) = flatpak.and_then(|wanted| {
        environment
            .profiles
            .iter()
            .find(|p| p.profile_kind == wanted.profile_kind && p.scope == wanted.scope)
    }) else {
        return Snapshot::default();
    };
    Controller::snapshot(
        controller,
        Selection {
            path: path.to_path_buf(),
            platform_id: platform_id.clone(),
            core_stems,
            settings: profile.config_file.path.display.clone(),
        },
        profile,
    )
}

impl RetroArchLaunchContext {
    pub(crate) fn with_multidisc(
        mut self,
        multidisc: Option<crate::multidisc_launch_view::MultiDiscLaunchContext>,
    ) -> Self {
        self.multidisc = multidisc;
        self
    }

    pub(crate) fn with_flatpak_save_grants(
        mut self,
        grants: crate::emulator_setup::flatpak_save_grants::Snapshot,
    ) -> Self {
        self.flatpak_save_grants = grants;
        self
    }

    /// The installed core's own `.info` `supported_extensions`, if found.
    fn core_extensions(&self, profile: ProfileRef, core_stem: &str) -> Option<&[String]> {
        use archivefs_core::emulator_environment::retroarch::CoreInfoFinding;
        self.environment
            .profiles
            .iter()
            .filter(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)
            .flat_map(|p| p.cores.iter())
            .find(|core| core.core_stem == core_stem)
            .and_then(|core| match &core.info {
                CoreInfoFinding::Found {
                    supported_extensions,
                    ..
                } => Some(supported_extensions.as_slice()),
                _ => None,
            })
    }

    fn exact_appimage_executable(&self, profile: ProfileRef) -> Option<PathBuf> {
        let matches: Vec<_> = self
            .appimage_executables
            .iter()
            .filter(|(candidate_profile, _)| *candidate_profile == profile)
            .map(|(_, executable)| executable.clone())
            .collect();
        match matches.as_slice() {
            [executable] => Some(executable.clone()),
            [] | [_, _, ..] => None,
        }
    }
}

/// One exact adapter request selected by the shared launch plan. Gamer View
/// carries this typed value to the existing executor; it never constructs a
/// shell command or re-selects an emulator at click time.
impl TypedLaunchRequest {
    /// The game file and verified key whose save EmuWiz keeps for this
    /// launch, when Play may have to ask which save to use first.
    pub(crate) fn kept_save(&self) -> Option<(PathBuf, String)> {
        match self {
            Self::Standalone(StandaloneLaunchRequest::Snes9x(request)) => request.kept_save(),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) enum TypedLaunchRequest {
    RetroArch(
        RetroArchLaunchRequest,
        Option<crate::multidisc_launch_view::PlaylistHandoff>,
    ),
    Dolphin(DolphinLaunchRequest),
    Pcsx2(Pcsx2LaunchRequest, Vec<FirmwareIdentityRecord>),
    Standalone(StandaloneLaunchRequest),
    AmigaWHDLoad(WHDLoadLaunchInput),
}

impl TypedLaunchRequest {
    /// Caveats that must be shown wherever this request is offered as Play:
    /// compatibility or prerequisites the adapter cannot verify. Only the
    /// shadPS4 plan launches while ReadyWithWarnings today.
    pub(crate) fn unverified_warnings(&self) -> Vec<&'static str> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Standalone(StandaloneLaunchRequest::ShadPs4(request)) => {
                request.plan.warnings().to_vec()
            }
            Self::Standalone(StandaloneLaunchRequest::Vice(_)) => vec![vice::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Desmume(_)) => vec![desmume::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::SameBoy(_)) => vec![sameboy::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Mgba(_)) => vec![mgba::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Custom(_)) => vec![custom::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Rmg(_)) => vec![rmg::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Stella(_)) => vec![stella::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Hatari(request)) => request.caveats(),
            Self::Standalone(StandaloneLaunchRequest::Beebjit(_)) => vec![beebjit::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Pocket(request)) => request.limitations(),
            Self::Standalone(StandaloneLaunchRequest::Ryujinx(_)) => vec![ryujinx::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Snes9x(_)) => vec![snes9x::LIMITATION],
            Self::Standalone(StandaloneLaunchRequest::Mesen(_)) => vec![mesen::LIMITATION],
            #[cfg(target_os = "linux")]
            Self::Standalone(StandaloneLaunchRequest::Atari800(_)) => vec![
                atari800::LIMITATION,
                atari800::FIRMWARE_CAVEAT,
                archivefs_core::launch::atari800::DISPOSABLE_SESSION_WARNING,
            ],
            #[cfg(target_os = "linux")]
            Self::Standalone(StandaloneLaunchRequest::AmiberryAdf(_)) => vec![
                archivefs_core::launch::AMIBERRY_ADF_LIMITATION,
                archivefs_core::launch::AMIBERRY_ADF_DISPOSABLE_WARNING,
            ],
            #[cfg(target_os = "linux")]
            Self::Standalone(StandaloneLaunchRequest::Caprice32(_)) => vec![
                caprice32::LIMITATION,
                caprice32::FIRMWARE_CAVEAT,
                caprice32::START_CAVEAT,
                caprice32::SAVE_CAVEAT,
                archivefs_core::launch::caprice32::DISPOSABLE_SESSION_WARNING,
            ],
            _ => Vec::new(),
        }
    }

    /// Short status for a request that carries caveats: DeSmuME's caveat is
    /// about identity, not compatibility, so it must not read as a
    /// compatibility warning.
    pub(crate) fn unverified_status_label(&self) -> &'static str {
        match self {
            Self::Standalone(StandaloneLaunchRequest::Hatari(request)) => request.status_label(),
            Self::Standalone(
                StandaloneLaunchRequest::Desmume(_) | StandaloneLaunchRequest::SameBoy(_),
            ) => "Ready, identity not DAT-verified",
            Self::Standalone(StandaloneLaunchRequest::Beebjit(request)) => request.status_label(),
            Self::Standalone(StandaloneLaunchRequest::Pocket(_)) => "Ready",
            Self::Standalone(StandaloneLaunchRequest::Ryujinx(request)) => request.status_label(),
            Self::Standalone(
                StandaloneLaunchRequest::Mgba(_)
                | StandaloneLaunchRequest::Custom(_)
                | StandaloneLaunchRequest::Rmg(_)
                | StandaloneLaunchRequest::Stella(_)
                | StandaloneLaunchRequest::Snes9x(_),
            ) => "Ready, local launch identity",
            #[cfg(target_os = "linux")]
            Self::Standalone(StandaloneLaunchRequest::Atari800(_)) => {
                "Ready, temporary session, firmware unverified"
            }
            #[cfg(target_os = "linux")]
            Self::Standalone(
                StandaloneLaunchRequest::AmiberryAdf(_) | StandaloneLaunchRequest::Caprice32(_),
            ) => "Ready, temporary session, firmware unverified",
            _ => "Ready, compatibility unverified",
        }
    }

    pub(crate) fn adapter_name(&self) -> &'static str {
        match self {
            Self::RetroArch(..) => "RetroArch",
            Self::Dolphin(_) => "Dolphin",
            Self::Pcsx2(_, _) => "PCSX2",
            Self::Standalone(request) => request.adapter_name(),
            Self::AmigaWHDLoad(request) => match request.profile.emulator {
                archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry => "Amiberry",
                archivefs_core::patch_manager::AmigaEmulatorKind::FsUae => "FS-UAE",
            },
        }
    }

    pub(crate) fn start(
        self,
        retroarch: &mut RetroArchLaunchState,
        dolphin: &mut DolphinLaunchState,
        pcsx2: &mut Pcsx2LaunchState,
        standalone: &mut StandaloneLaunchState,
        amiga_whdload: &mut AmigaWHDLoadLaunchState,
        claim: Option<launch_choice::UseClaim>,
    ) {
        use launch_choice::ClaimedStart;
        // The claim is offered for this one start only and withdrawn after.
        retroarch.offer_claim(None);
        dolphin.offer_claim(None);
        pcsx2.offer_claim(None);
        amiga_whdload.offer_claim(None);
        match self {
            Self::RetroArch(request, playlist) => {
                retroarch.offer_claim(claim);
                retroarch.start(request, playlist);
                retroarch.offer_claim(None);
            }
            Self::Dolphin(request) => {
                dolphin.offer_claim(claim);
                dolphin.start(request);
                dolphin.offer_claim(None);
            }
            Self::Pcsx2(request, evidence) => {
                pcsx2.offer_claim(claim);
                pcsx2.start(request, evidence);
                pcsx2.offer_claim(None);
            }
            Self::Standalone(request) => standalone.start_with_claim(request, claim),
            Self::AmigaWHDLoad(request) => {
                amiga_whdload.offer_claim(claim);
                amiga_whdload.start(request);
                amiga_whdload.offer_claim(None);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GamerBlockerKind {
    CheckingGame,
    UnknownSystem,
    ConflictingIdentity,
    ContentNeedsPreparation,
    EmulatorNotInstalled,
    EmulatorSetupIncomplete,
    EmulatorNotChecked,
    NoSafeEmulator,
    MultipleChoices,
    LaunchPlanInvalid,
    InspectionIncomplete,
}

/// Structured Gamer View blocker presentation. `detail` is the planner's
/// technical reason; `kind` and `emulator` determine the novice heading and
/// next action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GamerBlocker {
    pub(crate) kind: GamerBlockerKind,
    pub(crate) emulator: Option<String>,
    pub(crate) detail: String,
}

impl GamerBlocker {
    fn new(kind: GamerBlockerKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            emulator: None,
            detail: detail.into(),
        }
    }

    fn for_emulator(kind: GamerBlockerKind, emulator: &str, detail: impl Into<String>) -> Self {
        Self {
            kind,
            emulator: Some(emulator.to_string()),
            detail: detail.into(),
        }
    }

    pub(crate) fn heading(&self) -> String {
        match (&self.kind, self.emulator.as_deref()) {
            (GamerBlockerKind::CheckingGame, _) => "Checking this game".into(),
            (GamerBlockerKind::UnknownSystem, _) => "Identify game system".into(),
            (GamerBlockerKind::InspectionIncomplete, _) => "Rescan to finish checking".into(),
            (GamerBlockerKind::ConflictingIdentity, _) => "Resolve conflicting identity".into(),
            (GamerBlockerKind::ContentNeedsPreparation, _) => "Prepare game".into(),
            (GamerBlockerKind::EmulatorNotInstalled, Some(name)) => {
                format!("{name} is not installed")
            }
            (GamerBlockerKind::EmulatorSetupIncomplete, Some(name)) => {
                format!("{name} needs setup")
            }
            (GamerBlockerKind::EmulatorNotChecked, _) => "Check emulators".into(),
            (GamerBlockerKind::NoSafeEmulator, _) => "No safe emulator available".into(),
            (GamerBlockerKind::MultipleChoices, _) => "Choose how to play".into(),
            (GamerBlockerKind::LaunchPlanInvalid, _) => "Launch plan invalid".into(),
            (_, None) => "Can’t play yet".into(),
        }
    }
}

pub(crate) enum GamerPlayAction {
    Launch(Box<TypedLaunchRequest>),
    BlockedTyped(GamerBlocker),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GamerResolverNoticeKind {
    /// The resolver refused: the pinned (or only) choice is unavailable and
    /// nothing else is substituted.
    Blocked,
    /// The selection is what was asked for, but the resolver raised a warning.
    Warning,
}

/// What the shared DuckStation resolver decided, in terms Gamer must show
/// beside Play. `lines` is the resolver's own text (selected installation and
/// profile, why, that the preference was bypassed, and its warnings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GamerResolverNotice {
    pub(crate) kind: GamerResolverNoticeKind,
    /// Compact one-row-each lines shown beside Play: the bypass and the chosen
    /// installation by its last path components, or the refusal.
    pub(crate) summary: Vec<String>,
    /// The resolver's full text (complete paths and reason), reached through
    /// the notice's "Full paths and reason" disclosure.
    pub(crate) lines: Vec<String>,
}

impl GamerResolverNotice {
    pub(crate) fn heading(&self) -> &'static str {
        match self.kind {
            GamerResolverNoticeKind::Blocked => {
                "DuckStation is blocked: your choice is unavailable"
            }
            GamerResolverNoticeKind::Warning => "About this DuckStation choice",
        }
    }
}

fn plan_targets_duckstation(plan: &LaunchPlan) -> bool {
    plan.candidates.iter().any(|candidate| {
        matches!(
            &candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "duckstation",
                ..
            }
        )
    })
}

/// The resolver's refusal or warning for the game on screen, or `None` when
/// the selection was exactly what the user chose (or AUTO found), when the
/// plan has no DuckStation candidate, or when a different emulator is what
/// Play would actually start.
pub(crate) fn gamer_resolver_notice(
    input: &LaunchReadinessInput,
    play_action: &GamerPlayAction,
) -> Option<GamerResolverNotice> {
    use crate::emulator_setup::profile_resolution::DuckStationLaunchAuthority as Authority;
    let LaunchReadinessInput::Plan {
        plan, duckstation, ..
    } = input
    else {
        return None;
    };
    let context = duckstation.as_ref()?;
    if !plan_targets_duckstation(plan) {
        return None;
    }
    if let GamerPlayAction::Launch(request) = play_action
        && request.adapter_name() != "DuckStation"
    {
        return None;
    }
    // Gamer's own wording; the facts are the resolver's, untranslated: the
    // selected installation and profile, why, that the preference was
    // bypassed, and the resolver's warnings.
    let notice = match &context.authority {
        Authority::Refused { reason } => GamerResolverNotice {
            kind: GamerResolverNoticeKind::Blocked,
            summary: vec![
                reason.clone(),
                "EmuWiz will not use any other DuckStation installation.".into(),
            ],
            lines: vec![
                reason.clone(),
                "EmuWiz will not use any other DuckStation installation.".into(),
            ],
        },
        Authority::Authorised { notes, .. } => {
            let mut lines = Vec::new();
            let mut summary = Vec::new();
            let notes: Vec<String> = notes
                .iter()
                .filter(|note| note.contains("preferred") || note.contains("could not be read"))
                .cloned()
                .collect();
            lines.extend(notes.iter().cloned());
            summary.extend(notes);
            if lines.is_empty() {
                return None;
            }
            GamerResolverNotice {
                summary,
                kind: GamerResolverNoticeKind::Warning,
                lines,
            }
        }
    };
    Some(notice)
}

/// Whether Play could choose `adapter` ("pcsx2" or "flycast") for this plan,
/// whatever its firmware answer turns out to be: it is the remembered choice,
/// or nothing is remembered and the game is for its system.
pub(crate) fn play_may_use(plan: &LaunchPlan, adapter: &str) -> bool {
    let remembered: Vec<_> = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.preference == CandidatePreference::Remembered)
        .collect();
    if !remembered.is_empty() {
        return remembered.iter().any(|candidate| {
            matches!(&candidate.target, LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == adapter)
        });
    }
    let system = match adapter {
        "pcsx2" => PCSX2_SUPPORTED_PLATFORM_ID,
        _ => archivefs_core::launch::flycast_command::FLYCAST_SUPPORTED_PLATFORM_ID,
    };
    plan.platform_id.as_deref() == Some(system)
}

/// Projects the same shared launch plan used by Advanced View into Gamer
/// View's single primary action. This is presentation only: a Ready result
/// carries the exact typed request that the selected adapter preflights again
/// before spawning anything.
pub(crate) fn gamer_play_action(input: &LaunchReadinessInput) -> GamerPlayAction {
    let action = gamer_play_action_now(input);
    // A route whose request waits for the row's link answer (worked out off
    // the drawing thread) is still being checked, not refused.
    if matches!(action, GamerPlayAction::BlockedTyped(_))
        && let LaunchReadinessInput::Plan { plan, .. } = input
        && plan.candidates.iter().any(|candidate| {
            candidate
                .content
                .resolved_path
                .as_deref()
                .is_some_and(row_link::pending)
        })
    {
        return GamerPlayAction::BlockedTyped(GamerBlocker::new(
            GamerBlockerKind::CheckingGame,
            row_link::CHECKING.to_owned(),
        ));
    }
    action
}

/// The BIOS answer a PlayStation 2 game played from its ZIP carries: exactly the
/// one an ordinary Play of the same game would (verified, or PCSX2 choosing a BIOS
/// itself with its note), read from the same PCSX2 route. Anything else is a
/// refusal in plain words: no start is made on a BIOS nobody has checked.
pub(crate) fn zip_pcsx2_firmware(
    input: &LaunchReadinessInput,
) -> Result<Pcsx2ExpectedFirmware, String> {
    let LaunchReadinessInput::Plan { plan, .. } = input else {
        return Err("The game is still being checked. Press Play again in a moment.".into());
    };
    let candidate = plan.candidates.iter().find(|candidate| {
        matches!(
            &candidate.target,
            LaunchTarget::Standalone { adapter_id, .. } if *adapter_id == "pcsx2"
        )
    });
    match candidate.map(|candidate| candidate.firmware) {
        Some(FirmwareReadiness::Verified) => Ok(Pcsx2ExpectedFirmware::Verified),
        Some(FirmwareReadiness::EmulatorChooses) => Ok(Pcsx2ExpectedFirmware::EmulatorChooses),
        _ => Err("The PS2 BIOS has not been checked, so PCSX2 is not started on this game. Open Emulator Setup, check the PS2 BIOS, then press Play again. Nothing was unpacked.".into()),
    }
}

/// The serial the library knows for the game on screen, from the same card
/// the ordinary Play reads (PlayStation 2 when `ps2`, else PlayStation).
pub(crate) fn known_zip_serial(input: &LaunchReadinessInput, system: &str) -> Option<String> {
    let LaunchReadinessInput::Plan {
        pcsx2,
        duckstation,
        ppsspp,
        ..
    } = input
    else {
        return None;
    };
    if system.eq_ignore_ascii_case("PS2") {
        pcsx2.as_ref()?.verified_ps2_serial.clone()
    } else if system.eq_ignore_ascii_case("PSP") {
        ppsspp.as_ref()?.verified_psp_disc_id.clone()
    } else {
        duckstation.as_ref()?.verified_ps1_serial.clone()
    }
}

/// What the PS2 card showed about the BIOS when Play was pressed: `Some` only
/// when it offered a PCSX2 start. A start built after the press must not turn
/// a verified BIOS into "PCSX2 chooses" without the person being asked.
pub(crate) fn pcsx2_firmware_shown(input: &LaunchReadinessInput) -> Option<Pcsx2ExpectedFirmware> {
    match gamer_play_action(input) {
        GamerPlayAction::Launch(request) => match &*request {
            TypedLaunchRequest::Pcsx2(request, _) => Some(request.expected_firmware),
            _ => None,
        },
        _ => None,
    }
}

/// Keeps what the card showed: a verified BIOS stays "verified" in the request.
pub(crate) fn keep_shown_firmware(
    request: &mut TypedLaunchRequest,
    shown: Option<Pcsx2ExpectedFirmware>,
) {
    if let (TypedLaunchRequest::Pcsx2(request, _), Some(Pcsx2ExpectedFirmware::Verified)) =
        (request, shown)
    {
        request.expected_firmware = Pcsx2ExpectedFirmware::Verified;
    }
}

fn gamer_play_action_now(input: &LaunchReadinessInput) -> GamerPlayAction {
    // Atari ST: a single, fully preflighted Hatari profile launches through
    // the isolated disposable session (see `hatari`).
    if let LaunchReadinessInput::AtariSt(snapshot) = input
        && let Some(request) = snapshot.launch_request()
    {
        return GamerPlayAction::Launch(Box::new(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Hatari(request),
        )));
    }
    if let LaunchReadinessInput::Bbc(snapshot) = input
        && let Some(request) = snapshot.launch_request()
    {
        return GamerPlayAction::Launch(Box::new(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Beebjit(request),
        )));
    }
    if let LaunchReadinessInput::Pocket(snapshot) = input
        && let Some(request) = snapshot.launch_request()
    {
        return GamerPlayAction::Launch(Box::new(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Pocket(request),
        )));
    }
    if let LaunchReadinessInput::Switch(snapshot) = input
        && let Some(request) = snapshot.launch_request()
    {
        return GamerPlayAction::Launch(Box::new(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Ryujinx(request),
        )));
    }
    let LaunchReadinessInput::Plan {
        plan,
        retroarch,
        retroarch_scanned,
        standalone_scans_complete,
        own_search_running,
        duckstation,
        ..
    } = input
    else {
        return GamerPlayAction::BlockedTyped(match input {
            LaunchReadinessInput::Switch(snapshot) => {
                use crate::emulator_setup::ryujinx::Blocked;
                GamerBlocker {
                    kind: match snapshot.blocked() {
                        Blocked::Checking => GamerBlockerKind::CheckingGame,
                        Blocked::NotInstalled => GamerBlockerKind::EmulatorNotInstalled,
                        Blocked::KeysMissing => GamerBlockerKind::EmulatorSetupIncomplete,
                        Blocked::No | Blocked::Game => GamerBlockerKind::NoSafeEmulator,
                    },
                    emulator: Some("Ryujinx".into()),
                    detail: snapshot.reason(),
                }
            }
            LaunchReadinessInput::AtariSt(snapshot) => {
                GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, snapshot.reason())
            }
            LaunchReadinessInput::Pocket(snapshot) => GamerBlocker {
                kind: if snapshot.is_checking() {
                    GamerBlockerKind::CheckingGame
                } else if snapshot.emulator_missing() {
                    GamerBlockerKind::EmulatorSetupIncomplete
                } else {
                    GamerBlockerKind::NoSafeEmulator
                },
                emulator: Some(snapshot.system().emulator().into()),
                detail: snapshot.reason(),
            },
            LaunchReadinessInput::Bbc(snapshot) => GamerBlocker::new(
                if snapshot.is_checking() {
                    GamerBlockerKind::CheckingGame
                } else {
                    GamerBlockerKind::NoSafeEmulator
                },
                snapshot.reason(),
            ),
            LaunchReadinessInput::EvidenceNotLoaded => GamerBlocker::new(
                GamerBlockerKind::CheckingGame,
                "Identity evidence is still loading.",
            ),
            LaunchReadinessInput::RetroArchNotScanned => GamerBlocker::new(
                GamerBlockerKind::EmulatorNotChecked,
                "RetroArch has not been checked yet.",
            ),
            LaunchReadinessInput::DosBoxReview => GamerBlocker::new(
                GamerBlockerKind::UnknownSystem,
                "Review and approve the DOSBox folder and start target on the Launch page.",
            ),
            LaunchReadinessInput::IdentityUnknown(reason) => {
                GamerBlocker::new(GamerBlockerKind::UnknownSystem, reason.blocker_text())
            }
            LaunchReadinessInput::DiscFilesUnresolved(detail) => {
                GamerBlocker::new(GamerBlockerKind::ContentNeedsPreparation, detail.clone())
            }
            LaunchReadinessInput::InspectionIncomplete => GamerBlocker::new(
                GamerBlockerKind::InspectionIncomplete,
                archivefs_core::launch::INSPECTION_INCOMPLETE_REASON,
            ),
            LaunchReadinessInput::IdentityConflicting => GamerBlocker::new(
                GamerBlockerKind::ConflictingIdentity,
                "Game identity evidence conflicts.",
            ),
            LaunchReadinessInput::Plan { .. } => unreachable!(),
        });
    };

    let preferred = preferred_filter(plan);
    // A multi-disc game whose playlist cannot be prepared safely is blocked
    // with its reason; Gamer never falls through to another emulator that
    // would silently start one disc.
    if let Some(reason) = plan
        .candidates
        .iter()
        .filter(preferred)
        .find_map(|candidate| {
            match multidisc_decision(candidate, retroarch.as_ref(), duckstation.as_ref()) {
                archivefs_core::launch::MultiDiscLaunch::Refused { reason } => Some(reason),
                _ => None,
            }
        })
    {
        return GamerPlayAction::BlockedTyped(GamerBlocker::new(
            GamerBlockerKind::NoSafeEmulator,
            format!("This multi-disc game cannot be launched safely: {reason}."),
        ));
    }
    let build_requests = || -> Vec<TypedLaunchRequest> {
        plan.candidates
            .iter()
            .filter(preferred)
            .filter_map(|candidate| candidate_launch_request(input, plan, candidate))
            .collect()
    };
    let mut requests = build_requests();
    // Never another emulator in place of one still being looked for: the
    // search ends by itself, and a waiting Play goes on then.
    if *own_search_running && requests.len() <= 1 {
        return GamerPlayAction::BlockedTyped(GamerBlocker::new(
            GamerBlockerKind::EmulatorNotChecked,
            "EmuWiz is still looking for this system's emulator.",
        ));
    }
    // mGBA's offer waits on a one-time Bubblewrap capability check; say so
    // (and keep repainting) rather than showing a generic blocker.
    if requests.is_empty()
        && let Some(blocker) = flycast_blocker(plan, plan.candidates.iter().filter(preferred))
    {
        return GamerPlayAction::BlockedTyped(blocker);
    }
    // Set when an adapter asked again below now answers "ready": its one-time
    // check finished after the requests were built (see the rebuild below).
    let mut answered_ready = false;
    if requests.is_empty() {
        for candidate in plan.candidates.iter().filter(preferred) {
            answered_ready |= matches!(flycast::direct_offer_for(plan, candidate), Some(Ok(_)));
            #[cfg(target_os = "linux")]
            {
                answered_ready |= matches!(atari800::offer_for(plan, candidate), Some(Ok(_)))
                    || matches!(caprice32::offer_for(plan, candidate), Some(Ok(_)));
            }
            match mgba::offer_for(plan, candidate) {
                Some(Err(reason)) if mgba::is_checking(&reason) => {
                    return GamerPlayAction::BlockedTyped(GamerBlocker::new(
                        GamerBlockerKind::CheckingGame,
                        mgba::CHECKING_BLOCKER,
                    ));
                }
                // The specific, actionable reason (missing or unsupported
                // Bubblewrap), as the Gold panel shows it.
                Some(Err(reason)) if mgba::is_bubblewrap_refusal(&reason) => {
                    return GamerPlayAction::BlockedTyped(GamerBlocker::new(
                        GamerBlockerKind::NoSafeEmulator,
                        reason,
                    ));
                }
                Some(Ok(_)) => answered_ready = true,
                _ => {}
            }
        }
    }
    // Atari800 is the only way to play this game and its setup is incomplete:
    // say exactly what is missing instead of a generic "not eligible".
    #[cfg(target_os = "linux")]
    if requests.is_empty()
        && let mut preferred_candidates = plan.candidates.iter().filter(preferred)
        && let (Some(only), None) = (preferred_candidates.next(), preferred_candidates.next())
        && let Some(Err(reason)) = atari800::offer_for(plan, only)
    {
        // The background setup check has not answered yet: keep repainting.
        if atari800::is_checking(&reason) {
            return GamerPlayAction::BlockedTyped(GamerBlocker::new(
                GamerBlockerKind::CheckingGame,
                reason,
            ));
        }
        // A blocked candidate is a setup problem; anything else (a format
        // Atari800 is not given, a held emulator choice) is not.
        return GamerPlayAction::BlockedTyped(if only.readiness == LaunchReadiness::Blocked {
            GamerBlocker::for_emulator(
                GamerBlockerKind::EmulatorSetupIncomplete,
                "Atari800",
                reason,
            )
        } else {
            GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, reason)
        });
    }
    // Native Caprice32 is the only way to play this game and cannot start:
    // say exactly why (setup, or no catalogue-verified identity).
    #[cfg(target_os = "linux")]
    if requests.is_empty()
        && let mut preferred_candidates = plan.candidates.iter().filter(preferred)
        && let (Some(only), None) = (preferred_candidates.next(), preferred_candidates.next())
        && let Some(Err(reason)) = caprice32::offer_for(plan, only)
    {
        if caprice32::is_checking(&reason) {
            return GamerPlayAction::BlockedTyped(GamerBlocker::new(
                GamerBlockerKind::CheckingGame,
                reason,
            ));
        }
        return GamerPlayAction::BlockedTyped(if only.readiness == LaunchReadiness::Blocked {
            GamerBlocker::for_emulator(
                GamerBlockerKind::EmulatorSetupIncomplete,
                "Caprice32",
                reason,
            )
        } else {
            GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, reason)
        });
    }
    // Each reason branch above asks its adapter again. A one-time check (such
    // as mGBA's Bubblewrap check) can finish between the first ask and that
    // one, so a second answer of "ready" matches no branch: ask once more
    // instead of dropping Play as blocked. Only then: Play is worked out every
    // frame, so a game with no route is not built twice per frame.
    if requests.is_empty() && answered_ready {
        requests = build_requests();
    }
    // The builder's own reason, for the standalone emulators whose builder
    // says why it declined (the card must never guess "held back by a
    // warning" when the real reason is something else, such as no
    // catalogue-verified identity).
    if requests.is_empty()
        && let mut preferred_candidates = plan.candidates.iter().filter(preferred)
        && let (Some(only), None) = (preferred_candidates.next(), preferred_candidates.next())
        // A blocked candidate has its own blocker (above); a file inside an
        // archive or a disc image is "media this route cannot take", which
        // the card words itself.
        && only.readiness != LaunchReadiness::Blocked
        && only.content.container == Some(LaunchContainerKind::PlainFile)
    {
        match builder_verdict(plan, only) {
            Some(Err(reason)) => {
                // The game's own file is still being checked off this thread:
                // that is "checking", never a refusal.
                return GamerPlayAction::BlockedTyped(if reason == row_link::CHECKING {
                    GamerBlocker::new(GamerBlockerKind::CheckingGame, reason)
                } else {
                    GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, reason)
                });
            }
            // Declined a moment ago (no request) and accepted now: the file's
            // answer arrived between the two asks. Build once more, right
            // here: the answer's wake-up is already over, so nothing would
            // draw the card again. One extra attempt, no loop.
            Some(Ok(())) => {
                if let Some(request) = candidate_launch_request(input, plan, only) {
                    return GamerPlayAction::Launch(Box::new(request));
                }
            }
            None => {}
        }
    }
    if requests.len() == 1 {
        return GamerPlayAction::Launch(Box::new(
            requests.into_iter().next().expect("one request"),
        ));
    }
    if requests.len() > 1 {
        return GamerPlayAction::BlockedTyped(GamerBlocker::new(
            GamerBlockerKind::MultipleChoices,
            "More than one safe emulator choice is available; choose one explicitly.",
        ));
    }
    // A RetroArch route that is ready but whose launch request was refused:
    // the player is told RetroArch's own reason, never that some other
    // emulator is not installed.
    if let Some(refusal) = plan
        .candidates
        .iter()
        .filter(preferred)
        .filter(|candidate| {
            matches!(candidate.target, LaunchTarget::RetroArchCore { .. })
                && candidate.retroarch_play_eligible()
        })
        .find_map(|candidate| {
            retroarch_launch_request_checked(plan, candidate, retroarch.as_ref()).err()
        })
    {
        return GamerPlayAction::BlockedTyped(if refusal.installation_problem() {
            GamerBlocker::for_emulator(
                GamerBlockerKind::EmulatorSetupIncomplete,
                "RetroArch",
                refusal.message(),
            )
        } else {
            GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, refusal.message())
        });
    }
    let mut blocker = gamer_blocker_for_plan(plan, *retroarch_scanned, *standalone_scans_complete);
    // The generic plan blocker only says "ineligible". When the shared
    // resolver refused DuckStation, Gamer shows the resolver's own reason and
    // keeps the Emulator Setup handoff, whichever generic kind the plan chose.
    if let Some(DuckStationLaunchContext {
        authority:
            crate::emulator_setup::profile_resolution::DuckStationLaunchAuthority::Refused { reason },
        ..
    }) = duckstation.as_ref()
        && plan_targets_duckstation(plan)
        && matches!(
            blocker.kind,
            GamerBlockerKind::EmulatorNotInstalled
                | GamerBlockerKind::EmulatorSetupIncomplete
                | GamerBlockerKind::NoSafeEmulator
                | GamerBlockerKind::LaunchPlanInvalid
        )
    {
        blocker.kind = GamerBlockerKind::EmulatorSetupIncomplete;
        blocker.emulator = Some("DuckStation".into());
        blocker.detail = reason.clone();
    }
    GamerPlayAction::BlockedTyped(blocker)
}

/// The launch request one candidate of `plan` gives, through each adapter's
/// own request or offer. It is the one per-candidate dispatch: Play
/// (`gamer_play_action_now`) asks it of the plan on screen, and the "Use
/// once" / "Choose" / "Play once using …" gate (`launchable_if_chosen`) asks
/// it of the plan as it would be once that candidate is chosen, so the two
/// never disagree. `input` supplies only the discovered emulator contexts;
/// its own plan is not read here.
fn candidate_launch_request(
    input: &LaunchReadinessInput,
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<TypedLaunchRequest> {
    let LaunchReadinessInput::Plan {
        retroarch,
        dolphin,
        pcsx2,
        duckstation,
        ppsspp,
        rpcs3,
        xemu,
        xenia,
        melonds,
        cemu,
        flycast,
        xroar,
        azahar,
        vita3k,
        vice,
        amiga_whdload,
        #[cfg(target_os = "linux")]
        shadps4,
        ..
    } = input
    else {
        return None;
    };
    if let Some(request) = flycast.as_ref().and_then(|c| c.request(plan, candidate)) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Flycast(request),
        ));
    }
    // Direct Dreamcast CHD/CDI: click-time re-verification in
    // `flycast::DirectRequest::execute`.
    if let Some(Ok(request)) = flycast::direct_offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Flycast(request),
        ));
    }
    if let Some(request) = mame_software::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::MameSoftware(request),
        ));
    }
    if let Some(request) = vice.as_ref().and_then(|c| c.request(plan, candidate)) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Vice(request),
        ));
    }
    if let Some(request) = xroar
        .as_ref()
        .and_then(|context| context.request(plan, candidate))
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::XRoar(request),
        ));
    }
    // Same request, preflight and spawn as the Gold panel's DeSmuME
    // offer; an unready or refused offer simply falls through to the
    // ordinary blocker below.
    if let Some(Ok(request)) = desmume::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Desmume(request),
        ));
    }
    // Same request, fresh content-hash recheck, preflight and spawn
    // as the Gold panel's SameBoy offer.
    if let Some(Ok(request)) = sameboy::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::SameBoy(request),
        ));
    }
    // mGBA, RMG and Stella: the same Gold-panel requests (click-time
    // rediscovery, content and identity recheck, Core preflight and spawn).
    if let Some(Ok(request)) = mgba::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Mgba(request),
        ));
    }
    if let Some(Ok(request)) = custom::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Custom(request),
        ));
    }
    if let Some(Ok(request)) = rmg::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Rmg(request),
        ));
    }
    if let Some(Ok(request)) = stella::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Stella(request),
        ));
    }
    // Hatari for a catalogue-verified Atari ST disk: click-time
    // identity re-derivation, profile/TOS rediscovery, Core preflight
    // and the isolated session (see `hatari`).
    if let Some(Ok(request)) = hatari::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Hatari(request),
        ));
    }
    // Atari800: click-time setup, firmware and disk recheck, then
    // Core's sandboxed disposable session.
    // Play starts it only as the chosen route or the sole ready one.
    // When the other routes are merely tied, nothing is preferred and
    // every candidate reaches this point: native Atari800 must then
    // wait for the person's choice like the rest, never win by default.
    #[cfg(target_os = "linux")]
    if matches!(
        candidate.preference,
        CandidatePreference::Remembered | CandidatePreference::SoleEligible
    ) && let Some(Ok(request)) = atari800::offer_for(plan, candidate)
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Atari800(request),
        ));
    }
    // Native Caprice32: the same opt-in rule. RetroArch's cap32 route
    // keeps Play; native starts only when chosen or the sole route.
    #[cfg(target_os = "linux")]
    if matches!(
        candidate.preference,
        CandidatePreference::Remembered | CandidatePreference::SoleEligible
    ) && let Some(Ok(request)) = caprice32::offer_for(plan, candidate)
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Caprice32(request),
        ));
    }
    // Snes9x: the same click-time rediscovery, content and identity
    // recheck, Core preflight and spawn as the Gold panel's offer.
    if let Some(Ok(request)) = snes9x::offer_for(plan, candidate) {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Snes9x(request),
        ));
    }
    // Native Mesen 2 (NES/FDS): opt-in like Atari800. Play starts it
    // only as the chosen route or the sole ready one, never in place
    // of another working route. Click time rediscovers the profile,
    // re-reads the recorded version check and hashes the program.
    if matches!(
        candidate.preference,
        CandidatePreference::Remembered | CandidatePreference::SoleEligible
    ) && let Some(Ok(request)) = mesen::offer_for(plan, candidate)
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Mesen(request),
        ));
    }
    if let Some(request) = azahar
        .as_ref()
        .and_then(|context| context.request(plan, candidate))
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Azahar(request),
        ));
    }
    if let Some(request) = vita3k
        .as_ref()
        .and_then(|context| context.request(plan, candidate))
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Vita3k(request),
        ));
    }
    if let Some(request) = cemu
        .as_ref()
        .and_then(|context| context.request(plan, candidate))
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::Cemu(request),
        ));
    }
    #[cfg(target_os = "linux")]
    if let Some(request) = shadps4
        .as_ref()
        .and_then(|snapshot| snapshot.request(candidate))
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::ShadPs4(request),
        ));
    }
    typed_launch_request(
        plan,
        candidate,
        retroarch.as_ref(),
        dolphin.as_ref(),
        pcsx2.as_ref(),
        duckstation.as_ref(),
        ppsspp.as_ref(),
        rpcs3.as_ref(),
        xemu.as_ref(),
        xenia.as_ref(),
        melonds.as_ref(),
        amiga_whdload.as_ref(),
    )
}

#[derive(Clone)]
pub(crate) struct DuckStationLaunchContext {
    pub(crate) discovery: archivefs_core::patch_manager::DuckStationProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::DuckStationProfileDiscoveryRoots,
    pub(crate) firmware_evidence: Vec<FirmwareIdentityRecord>,
    pub(crate) verified_ps1_serial: Option<String>,
    /// The shared resolver's decision that `discovery` was narrowed to.
    pub(crate) authority: crate::emulator_setup::profile_resolution::DuckStationLaunchAuthority,
    /// Verified media set(s) of the focused game, for playlist handoff.
    pub(crate) multidisc: Option<crate::multidisc_launch_view::MultiDiscLaunchContext>,
}

impl DuckStationLaunchContext {
    /// Fallback / refusal text Launch must show beside DuckStation.
    pub(crate) fn notices(&self) -> Vec<String> {
        self.authority.launch_notices()
    }
}
#[derive(Clone)]
pub(crate) struct PpssppLaunchContext {
    pub(crate) discovery: archivefs_core::patch_manager::PpssppProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::PpssppProfileDiscoveryRoots,
    pub(crate) verified_psp_disc_id: Option<String>,
    pub(crate) verified_standalone_pbp_sha256: Option<String>,
}
#[derive(Clone)]
pub(crate) struct MelonDsLaunchContext {
    pub(crate) discovery: archivefs_core::patch_manager::MelonDsProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::MelonDsProfileDiscoveryRoots,
    /// The independently verified Nintendo DS game key, if any.
    pub(crate) verified_game_key: Option<String>,
}
#[derive(Clone)]
pub(crate) struct Rpcs3LaunchContext {
    pub(crate) discovery: archivefs_core::patch_manager::Rpcs3ProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::Rpcs3ProfileDiscoveryRoots,
    pub(crate) verified_ps3_title_id: Option<String>,
}
#[derive(Clone)]
pub(crate) struct XemuLaunchContext {
    pub(crate) discovery: archivefs_core::patch_manager::XemuProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    pub(crate) verified_xbox_title_id: Option<String>,
    /// Other xemus that could be chosen for this game, each with the
    /// settings and roots that start exactly it.
    pub(crate) alternatives: Vec<crate::emulator_setup::program_facts::XemuAlternative>,
    /// The player pressed "Play once" with this xemu: the start is not
    /// checked against the stored choice again.
    pub(crate) once_by_player: bool,
}
#[derive(Clone)]
pub(crate) struct XeniaLaunchContext {
    pub(crate) discovery: archivefs_core::patch_manager::XeniaProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::XeniaProfileDiscoveryRoots,
    pub(crate) verified_xex_title_id: Option<String>,
    pub(crate) verified_xex_media_id: Option<String>,
}

/// FS-UAE plays a WHDLoad game from a private copy that is deleted when it
/// closes, and everything the game saved with it. Said before the start.
pub(crate) const WHDLOAD_SAVES_NOT_KEPT: &str =
    "Saves made inside this game aren't kept after you close it yet.";

impl AmigaWHDLoadLaunchContext {
    /// Whether `target` starts a WHDLoad game that way. Disk games have
    /// starts of their own and are not meant.
    pub(crate) fn loses_saves(&self, target: &LaunchTarget) -> bool {
        let LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } = target
        else {
            return false;
        };
        self.requests.iter().any(|(adapter, profile, request)| {
            adapter == adapter_id
                && profile == profile_id
                && request.profile.emulator
                    == archivefs_core::patch_manager::AmigaEmulatorKind::FsUae
        })
    }
}

#[derive(Clone)]
pub(crate) struct AmigaWHDLoadLaunchContext {
    pub(crate) requests: Vec<(String, String, WHDLoadLaunchInput)>,
    /// FS-UAE requests for a verified single-disk ADF, keyed like `requests`.
    pub(crate) adf: Vec<(
        String,
        String,
        archivefs_core::launch::FsUaeAdfLaunchRequest,
    )>,
    /// FS-UAE requests for a zipped Amiga IPF disk set (the per-game
    /// alternative to RetroArch PUAE), keyed like `requests`.
    pub(crate) ipf_zip: Vec<(
        String,
        String,
        archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest,
    )>,
    /// Native Amiberry requests for a DAT-verified single-disk ADF, keyed
    /// like `requests` (adapter `amiberry`, which WHDLoad also uses: its
    /// requests exist only for WHDLoad content).
    #[cfg(target_os = "linux")]
    pub(crate) amiberry_adf: Vec<(
        String,
        String,
        archivefs_core::launch::AmiberryAdfLaunchRequest,
    )>,
}

enum AmigaWHDLoadProcess {
    Running(LaunchedAmigaWHDLoadProcess),
}

#[derive(Default)]
pub(crate) struct AmigaWHDLoadLaunchState {
    tracked: Option<(PathBuf, String, AmigaWHDLoadStage)>,
    /// The one-time choice this start was made with, if any.
    claim: Option<launch_choice::UseClaim>,
    /// What a button offers its start (see [`launch_choice::ClaimedStart`]).
    offer: Option<launch_choice::UseClaim>,
}

enum AmigaWHDLoadStage {
    Starting(Receiver<Result<AmigaWHDLoadProcess, String>>),
    Running(AmigaWHDLoadProcess),
    Exited(AmigaWHDLoadProcess),
    Failed(String),
}

impl AmigaWHDLoadLaunchState {
    pub(crate) fn poll(&mut self) -> bool {
        let Some((path, adapter, stage)) = self.tracked.take() else {
            return false;
        };
        let (stage, changed) = match stage {
            AmigaWHDLoadStage::Starting(receiver) => match receiver.try_recv() {
                Ok(Ok(process)) => (AmigaWHDLoadStage::Running(process), true),
                Ok(Err(error)) => (AmigaWHDLoadStage::Failed(error), true),
                Err(TryRecvError::Disconnected) => (
                    AmigaWHDLoadStage::Failed("launch worker stopped unexpectedly".into()),
                    true,
                ),
                Err(TryRecvError::Empty) => (AmigaWHDLoadStage::Starting(receiver), false),
            },
            AmigaWHDLoadStage::Running(mut process) => {
                let exited = match &mut process {
                    AmigaWHDLoadProcess::Running(process) => process.poll().is_some(),
                };
                (
                    if exited {
                        AmigaWHDLoadStage::Exited(process)
                    } else {
                        AmigaWHDLoadStage::Running(process)
                    },
                    exited,
                )
            }
            other @ (AmigaWHDLoadStage::Exited(_) | AmigaWHDLoadStage::Failed(_)) => (other, false),
        };
        self.tracked = Some((path, adapter, stage));
        changed
    }

    pub(crate) fn is_active(&self) -> bool {
        matches!(
            self.tracked,
            Some((
                _,
                _,
                AmigaWHDLoadStage::Starting(_) | AmigaWHDLoadStage::Running(_)
            ))
        )
    }

    pub(crate) fn failure_detail(&self) -> Option<String> {
        match &self.tracked {
            Some((_, _, AmigaWHDLoadStage::Failed(error))) => Some(error.clone()),
            _ => None,
        }
    }

    fn start(&mut self, request: WHDLoadLaunchInput) {
        // Shared by Game Details and the Launch panel: a selection change
        // must not replace the process watcher while it is still active.
        if self.is_active() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        let path = request
            .target
            .as_ref()
            .map(|target| target.package_path.clone())
            .unwrap_or_default();
        let adapter = match request.profile.emulator {
            archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry => "amiberry",
            archivefs_core::patch_manager::AmigaEmulatorKind::FsUae => "fsuae",
        }
        .to_string();
        let promise = media_checks::promise(&path);
        let (sender, receiver) = mpsc::channel();
        let storage = path.clone();
        thread::spawn(move || {
            if let Err(changed) = still_as_checked(promise.as_ref())
                .and_then(|()| crate::storage_gate::before_launch(&storage))
            {
                let _ = sender.send(Err(changed));
                return;
            }
            let plan = match request.profile.emulator {
                archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry => {
                    build_amiberry_whdload_command_plan(&request)
                }
                archivefs_core::patch_manager::AmigaEmulatorKind::FsUae => {
                    amiga_boot::saved_plan(&request)
                }
            };
            let result = preflight_and_launch_amiga_whdload(&plan)
                .map(AmigaWHDLoadProcess::Running)
                .map_err(|error: AmigaWHDLoadLaunchError| error.detail);
            let _ = sender.send(result);
        });
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((path, adapter, AmigaWHDLoadStage::Starting(receiver)));
    }
}

pub(crate) enum StandaloneProcess {
    #[cfg(target_os = "linux")]
    ShadPs4(archivefs_core::launch::process_spawn::WatchedProcess),
    Mame(archivefs_core::launch::process_spawn::WatchedProcess),
    Tsugaru(archivefs_core::launch::process_spawn::WatchedProcess),
    Mgba(archivefs_core::launch::process_spawn::WatchedProcess),
    Custom(archivefs_core::launch::process_spawn::WatchedProcess),
    Desmume(archivefs_core::launch::process_spawn::WatchedProcess),
    Stella(archivefs_core::launch::process_spawn::WatchedProcess),
    /// Atari800 in its private scratch workspace; the sandbox owns cleanup.
    #[cfg(target_os = "linux")]
    Atari800(Box<archivefs_core::launch::atari800_setup::LaunchedAtari800>),
    /// Native Caprice32 in its private scratch workspace; the sandbox owns
    /// cleanup.
    #[cfg(target_os = "linux")]
    Caprice32(Box<archivefs_core::launch::caprice32_setup::LaunchedCaprice32>),
    Hatari(archivefs_core::launch::process_spawn::WatchedProcess),
    Beebjit(archivefs_core::launch::process_spawn::WatchedProcess),
    Pocket(
        archivefs_core::launch::pocket::PocketSystem,
        archivefs_core::launch::process_spawn::WatchedProcess,
    ),
    Ryujinx(archivefs_core::launch::process_spawn::WatchedProcess),
    Snes9x(archivefs_core::launch::process_spawn::WatchedProcess),
    /// Mesen, with a zipped NES game's private extracted copy, if any.
    Mesen(archivefs_core::launch::LaunchedMesenProcess),
    SameBoy(archivefs_core::launch::LaunchedSameBoyProcess),
    Rmg(archivefs_core::launch::process_spawn::WatchedProcess),
    AmiberryCd(archivefs_core::launch::LaunchedAmiberryCdProcess),
    /// Amiberry in its private scratch workspace; the sandbox owns cleanup.
    #[cfg(target_os = "linux")]
    AmiberryAdf(Box<archivefs_core::launch::LaunchedAmiberryAdf>),
    /// MAME started through the canonical per-launch cheat runtime; the session
    /// owns the temporary cheat workspace and removes it after MAME exits.
    MameCheats(
        Box<
            archivefs_core::launch::cheat_runtime::CheatRuntimeSession<
                archivefs_core::launch::process_spawn::WatchedProcess,
            >,
        >,
    ),
    DuckStation(LaunchedDuckStationProcess),
    /// PCSX2 on a disc unpacked from a ZIP.
    Pcsx2(LaunchedPcsx2Process),
    /// Dolphin on a disc unpacked from an archive.
    Dolphin(archivefs_core::launch::LaunchedDolphinProcess),
    Ppsspp(LaunchedPpssppProcess),
    FsUae(archivefs_core::launch::process_spawn::WatchedProcess),
    FsUaeIpfZip(archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipSession),
    MelonDs(archivefs_core::launch::process_spawn::WatchedProcess),
    /// melonDS started through the per-launch cheat runtime; the session owns
    /// the temporary cheat workspace and removes it after melonDS exits.
    MelonDsCheats(
        Box<
            archivefs_core::launch::cheat_runtime::CheatRuntimeSession<
                archivefs_core::launch::process_spawn::WatchedProcess,
            >,
        >,
    ),
    Rpcs3(LaunchedRpcs3Process),
    Xemu(LaunchedXemuProcess),
    Xenia(LaunchedXeniaProcess),
    Cemu(cemu_stop::Session),
    Flycast(archivefs_core::launch::LaunchedFlycastProcess),
    XRoar(archivefs_core::launch::process_spawn::WatchedProcess),
    Azahar(archivefs_core::launch::LaunchedAzaharProcess),
    Vita3k(archivefs_core::launch::process_spawn::WatchedProcess),
    OpenRct2(archivefs_core::launch::process_spawn::WatchedProcess),
    Vice(archivefs_core::launch::process_spawn::WatchedProcess),
    ViceTrainers(
        Box<
            archivefs_core::launch::cheat_runtime::CheatRuntimeSession<
                archivefs_core::launch::process_spawn::WatchedProcess,
            >,
        >,
    ),
    ScummVm(archivefs_core::launch::LaunchedScummVmProcess),
    OpenMsx(archivefs_core::launch::process_spawn::WatchedProcess),
    /// DOSBox running inside the bubblewrap sandbox.
    DosBox(archivefs_core::launch::LaunchedDosBoxProcess),
    /// ScummVM started on a private copy of a saved trainer profile the user
    /// chose for this launch; the copy is removed once it has exited.
    ScummVmTrainer(Box<archivefs_core::launch::LaunchedTrainerScummVm>),
}

/// An emulator that ended with an error this soon after its start did not give
/// the player a game. Later, a failing status alone proves nothing: some
/// emulators end a normal session with one.
const EARLY_ERROR: std::time::Duration = std::time::Duration::from_secs(60);

/// What to say when an emulator without words of its own ended with an error
/// soon after it started, so that Play is never silent about it. `None` for a
/// normal end, a stop that was asked for, and a later end.
fn early_error_text(process: &mut StandaloneProcess, ran: std::time::Duration) -> Option<String> {
    if ran >= EARLY_ERROR {
        return None;
    }
    let (name, report) = match process {
        #[cfg(target_os = "linux")]
        StandaloneProcess::ShadPs4(p) => ("shadPS4", p.poll()),
        StandaloneProcess::Mame(p) => ("MAME", p.poll()),
        StandaloneProcess::Tsugaru(p) => ("Tsugaru", p.poll()),
        StandaloneProcess::DuckStation(p) => ("DuckStation", p.poll()),
        StandaloneProcess::Pcsx2(p) => ("PCSX2", p.poll()),
        StandaloneProcess::Dolphin(p) => ("Dolphin", p.poll()),
        StandaloneProcess::Ppsspp(p) => ("PPSSPP", p.poll()),
        StandaloneProcess::FsUae(p) => ("FS-UAE", p.poll()),
        StandaloneProcess::FsUaeIpfZip(p) => ("FS-UAE", p.poll()),
        StandaloneProcess::MelonDs(p) => ("melonDS", p.poll()),
        StandaloneProcess::Rpcs3(p) => ("RPCS3", p.poll()),
        StandaloneProcess::Cemu(p) => ("Cemu", p.poll()),
        StandaloneProcess::Flycast(p) => ("Flycast", p.poll()),
        StandaloneProcess::XRoar(p) => ("XRoar", p.poll()),
        StandaloneProcess::Azahar(p) => ("Azahar", p.poll()),
        StandaloneProcess::Vita3k(p) => ("Vita3K", p.poll()),
        StandaloneProcess::OpenRct2(p) => ("OpenRCT2", p.poll()),
        StandaloneProcess::Vice(p) => ("VICE", p.poll()),
        StandaloneProcess::OpenMsx(p) => ("openMSX", p.poll()),
        // These say it themselves, or their session keeps its own report.
        _ => return None,
    };
    let report = report?;
    // A launcher (Flatpak, a sandbox) hands on "asked to close" as a code.
    if let Ok(status) = &report.status
        && matches!(status.code(), Some(130 | 143))
    {
        return None;
    }
    ended_words::failure_text(name, report)
        .or_else(|| ended_words::hidden_failure_text(name, report))
}

enum StandaloneLaunchStage {
    Starting(Receiver<Result<StandaloneProcess, String>>),
    Running(StandaloneProcess),
    // Retain the process wrapper until the terminal state is replaced so its
    // normal drop/reaping behavior remains unchanged.
    #[allow(dead_code)]
    Exited(StandaloneProcess),
    Failed(String),
}

/// What a refused start says about the one-time choice in force.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnceNote {
    /// Nothing: no one-time choice was involved.
    None,
    /// Only a successful start uses it up: it stands.
    Stands,
}

/// A refused start's reason, with what happened to the one-time choice.
pub(crate) fn said_once_is_over(reason: String, note: OnceNote) -> String {
    let said = reason.trim_end().trim_end_matches('.').to_owned();
    match note {
        OnceNote::None => reason,
        OnceNote::Stands => format!(
            "{said}. Nothing was started, and your one-time choice still stands; press Play to try again."
        ),
    }
}

fn phase_of<S>(
    stage: Option<&S>,
    classify: impl Fn(&S) -> launch_choice::StartPhase,
) -> launch_choice::StartPhase {
    stage.map_or(launch_choice::StartPhase::Idle, classify)
}

impl launch_choice::ClaimedStart for RetroArchLaunchState {
    fn claim_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.claim
    }
    fn offer_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.offer
    }
    fn start_phase(&self) -> launch_choice::StartPhase {
        use launch_choice::StartPhase::{Failed, Started, Starting};
        phase_of(
            self.tracked.as_ref().map(|(_, stage)| stage),
            |stage| match stage {
                RetroArchLaunchStage::Starting { .. }
                | RetroArchLaunchStage::StartingCheats { .. } => Starting,
                RetroArchLaunchStage::Failed { .. } | RetroArchLaunchStage::FailedCheats { .. } => {
                    Failed
                }
                _ => Started,
            },
        )
    }
}

impl launch_choice::ClaimedStart for DolphinLaunchState {
    fn claim_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.claim
    }
    fn offer_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.offer
    }
    fn start_phase(&self) -> launch_choice::StartPhase {
        use launch_choice::StartPhase::{Failed, Started, Starting};
        phase_of(
            self.tracked.as_ref().map(|(_, stage)| stage),
            |stage| match stage {
                DolphinLaunchStage::Starting { .. } => Starting,
                DolphinLaunchStage::Failed { .. } => Failed,
                _ => Started,
            },
        )
    }
}

impl launch_choice::ClaimedStart for Pcsx2LaunchState {
    fn claim_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.claim
    }
    fn offer_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.offer
    }
    fn start_phase(&self) -> launch_choice::StartPhase {
        use launch_choice::StartPhase::{Failed, Started, Starting};
        // A start with cheats runs through its own state; the last start made
        // (plain or with cheats) is the one that counts.
        #[cfg(target_os = "linux")]
        if self.tracked.is_none()
            && let Some(phase) = self.cheats.start_phase()
        {
            return phase;
        }
        phase_of(
            self.tracked.as_ref().map(|(_, stage)| stage),
            |stage| match stage {
                Pcsx2LaunchStage::Starting { .. } => Starting,
                Pcsx2LaunchStage::Failed { .. } => Failed,
                _ => Started,
            },
        )
    }
}

impl launch_choice::ClaimedStart for AmigaWHDLoadLaunchState {
    fn claim_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.claim
    }
    fn offer_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.offer
    }
    fn start_phase(&self) -> launch_choice::StartPhase {
        use launch_choice::StartPhase::{Failed, Started, Starting};
        phase_of(
            self.tracked.as_ref().map(|(_, _, stage)| stage),
            |stage| match stage {
                AmigaWHDLoadStage::Starting(_) => Starting,
                AmigaWHDLoadStage::Failed(_) => Failed,
                _ => Started,
            },
        )
    }
}

impl launch_choice::ClaimedStart for StandaloneLaunchState {
    fn claim_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.claim
    }
    fn offer_slot(&mut self) -> &mut Option<launch_choice::UseClaim> {
        &mut self.offer
    }
    fn start_phase(&self) -> launch_choice::StartPhase {
        use launch_choice::StartPhase::{Failed, Started, Starting};
        phase_of(
            self.tracked.as_ref().map(|(_, _, stage)| stage),
            |stage| match stage {
                StandaloneLaunchStage::Starting(_) => Starting,
                StandaloneLaunchStage::Failed(_) => Failed,
                _ => Started,
            },
        )
    }
    /// A standalone start reports its own success (the poll takes the claim
    /// from the start itself); a failed one drops it.
    fn take_success(&mut self) -> Option<launch_choice::UseClaim> {
        if self.start_phase() == launch_choice::StartPhase::Failed {
            self.claim = None;
        }
        self.succeeded.take()
    }
}

/// The claim for a start of `candidate` of `plan`: only when the plan is the
/// game the one-time choice belongs to AND this candidate is the very program
/// the choice names.
pub(crate) fn card_claim(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    once: Option<&archivefs_core::launch::launch_choice::LaunchOnceChoice>,
) -> Option<launch_choice::UseClaim> {
    let once = once?;
    (plan.platform_id.as_deref() == Some(once.platform_id.as_str())
        && plan.game_key.as_deref() == Some(once.game_key.as_str())
        && archivefs_core::launch::launch_choice::launch_option_id(&candidate.target)
            == once.option_id)
        .then(|| launch_choice::UseClaim {
            game_key: once.game_key.clone(),
            option_id: once.option_id.clone(),
        })
}

/// The one candidate a Play starts, as `gamer_play_action` picks it: the
/// preferred candidates that give a request, when exactly one does.
/// Which candidates of `plan` Play may start: the remembered ones, else the
/// sole eligible one, else all. ONE definition, used by `gamer_play_action_now`
/// and by the claim of a Play, so they cannot drift apart.
fn preferred_filter(plan: &LaunchPlan) -> impl Fn(&&LaunchCandidate) -> bool + Copy + use<> {
    let has_remembered = plan
        .candidates
        .iter()
        .any(|candidate| candidate.preference == CandidatePreference::Remembered);
    let has_sole_eligible = plan
        .candidates
        .iter()
        .any(|candidate| candidate.preference == CandidatePreference::SoleEligible);
    move |candidate: &&LaunchCandidate| {
        (!has_remembered && !has_sole_eligible)
            || (has_remembered && candidate.preference == CandidatePreference::Remembered)
            || (!has_remembered
                && has_sole_eligible
                && candidate.preference == CandidatePreference::SoleEligible)
    }
}

fn the_started_candidate(
    plan: &LaunchPlan,
    has_request: impl Fn(&LaunchCandidate) -> bool,
) -> Option<&LaunchCandidate> {
    let preferred = preferred_filter(plan);
    let mut found = plan
        .candidates
        .iter()
        .filter(preferred)
        .filter(|candidate| has_request(candidate));
    let only = found.next()?;
    found.next().is_none().then_some(only)
}

/// The one-time choice a Play is made with, from the candidate that Play
/// actually starts (never from some other candidate of the plan): a route
/// without a plan, or whose start cannot be traced to one candidate, takes
/// no claim and never uses the choice up.
pub(crate) fn use_claim(
    input: &LaunchReadinessInput,
    once: Option<&archivefs_core::launch::launch_choice::LaunchOnceChoice>,
) -> Option<launch_choice::UseClaim> {
    let LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    let candidate = the_started_candidate(plan, |candidate| {
        candidate_launch_request(input, plan, candidate).is_some()
    })?;
    card_claim(plan, candidate, once)
}

/// The longest a start waits for the held-answer check (it reads the set, its
/// parent and BIOS sets and the program, which may be on a drive that hangs).
const HELD_ANSWER_CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Runs `work` on a helper thread and waits at most `limit` for its result.
/// A hung `work` is left behind on its own thread; the caller gets `None`.
fn within<T: Send + 'static>(
    limit: std::time::Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        // A background worker like the one that starts the launch: anything on
        // this path that asks the storage gate gets a bounded answer, never the
        // window thread's "not known yet".
        let _ = sender.send(crate::storage_gate::waiting(work));
    });
    receiver.recv_timeout(limit).ok()
}

/// On a launch's own worker: the file readiness knew is still that file.
fn still_as_checked(promise: Option<&media_checks::Promise>) -> Result<(), String> {
    match promise {
        Some(promise) if !promise.kept() => Err(media_checks::CHANGED_SINCE_CHECKED.into()),
        _ => Ok(()),
    }
}

#[derive(Default)]
pub(crate) struct StandaloneLaunchState {
    /// Frozen when a CUE preview is first offered, not silently renewed on
    /// redraw or at Play. Explicit recheck is needed after a member changes.
    cue_review: Option<(
        PathBuf,
        Vec<archivefs_core::identity_source::hashing::FileFingerprint>,
    )>,
    tracked: Option<(PathBuf, String, StandaloneLaunchStage)>,
    /// When the emulator on screen was seen to have started.
    running_since: Option<std::time::Instant>,
    /// What to say when it ended with an error soon after (see
    /// [`early_error_text`]); worked out once, when its end is seen.
    ended_early: Option<String>,
    /// The one-time choice the start in flight was made with, if any.
    claim: Option<launch_choice::UseClaim>,
    /// What a button offers its start (see [`launch_choice::ClaimedStart`]).
    offer: Option<launch_choice::UseClaim>,
    /// The game the one-time choice in force belongs to, and whether it is an
    /// xemu choice (set each frame): only for what a refusal says.
    once_for: Option<(String, bool)>,
    /// A start that succeeded and has not been taken yet (set by the poll).
    succeeded: Option<launch_choice::UseClaim>,
    disc_progress: Option<std::sync::Arc<disc_zip::DiscProgress>>,
    /// The user's optional melonDS cheat choice for the game on screen.
    melonds_cheats: Option<melonds_cheats::Choice>,
    melonds_message: Option<String>,
    /// Where temporary cheat workspaces go; `None` is the runtime's default.
    cheat_roots: Option<archivefs_core::launch::cheat_runtime::CheatRuntimeRoots>,
    scummvm_profile: scummvm_profile::Choice,
    /// The DOSBox check and the user's approval for the game on screen.
    dosbox: dosbox::Panel,
    /// The kept working disk of the disk game on screen.
    kept_disk: kept_disk::Panel,
    /// RetroArch is starting, running or putting its files away, as of this
    /// frame: it plays the same kept disks, so none is moved.
    retroarch_busy: bool,
    tsugaru: tsugaru::Panel,
    amiberry_cd: amiberry_cd::Panel,
    vice_trainers: vice::trainers::Chooser,
    #[cfg(target_os = "linux")]
    atari800: atari800::Panel,
    #[cfg(target_os = "linux")]
    caprice32: caprice32::Panel,
}

impl StandaloneLaunchState {
    /// Shows why a disc from a ZIP was not started, where a refused launch is
    /// shown, without unpacking anything.
    pub(crate) fn refuse_disc_zip(&mut self, zip: PathBuf, adapter: &str, why: String) {
        if self.is_active() {
            return;
        }
        self.tracked = Some((zip, adapter.into(), StandaloneLaunchStage::Failed(why)));
    }

    /// Starts a disc from its ZIP, unless something is already running.
    pub(crate) fn start_disc_zip(
        &mut self,
        request: disc_zip::DiscZipRequest,
        claim: Option<launch_choice::UseClaim>,
    ) {
        if self.is_active() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        self.disc_progress = Some(request.progress.clone());
        // The one-time choice the start was made with (an Xbox ZIP's game is
        // known only after unpacking, so the choice itself names it): it is
        // used up when this start has started, and left when it is refused.
        launch_choice::ClaimedStart::offer_claim(self, claim);
        self.start(StandaloneLaunchRequest::DiscZip(request));
    }

    /// The box showing the disc being got ready, with its Cancel.
    pub(crate) fn show_disc_progress(&self, context: &egui::Context) {
        if let Some(progress) = &self.disc_progress
            && matches!(
                self.tracked,
                Some((_, _, StandaloneLaunchStage::Starting(_)))
            )
        {
            disc_zip::show(context, progress);
        }
    }

    pub(crate) fn clear_cue_review(&mut self) {
        self.cue_review = None;
    }

    /// The game the Launch page shows, for the DOSBox check.
    pub(crate) fn focus_dosbox_game(&mut self, path: Option<&Path>) {
        self.dosbox.focus(path);
        self.tsugaru.focus(path);
        self.amiberry_cd.focus(path);
    }

    pub(crate) fn focus_vice_trainer_game(&mut self, path: Option<&Path>) {
        self.vice_trainers.focus(path);
    }

    fn bind_cue_review(&mut self, request: &mut StandaloneLaunchRequest) -> Result<(), String> {
        let StandaloneLaunchRequest::DuckStation(request, ..) = request else {
            return Ok(());
        };
        let path = &request.selected_content_path;
        if !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"))
        {
            return Ok(());
        }
        if self
            .cue_review
            .as_ref()
            .is_none_or(|(reviewed, _)| reviewed != path)
        {
            let members =
                archivefs_core::launch::duckstation_execution::capture_duckstation_cue_release(
                    path,
                )
                .map_err(|error| {
                    format!("The CUE/BIN files cannot be reviewed: {}", error.detail)
                })?;
            self.cue_review = Some((path.clone(), members));
        }
        request.expected_cue_members = self.cue_review.as_ref().map(|(_, members)| members.clone());
        Ok(())
    }

    /// The reviewed files that are no longer what the preview recorded, named
    /// from what is observed now: missing or no longer a regular file, or
    /// present with a different fingerprint. Empty when nothing was reviewed.
    fn cue_review_changes(&self) -> Vec<String> {
        let Some((_, members)) = self.cue_review.as_ref() else {
            return Vec::new();
        };
        members
            .iter()
            .filter_map(|expected| {
                let name = expected.path.file_name().map_or_else(
                    || expected.path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                match std::fs::symlink_metadata(&expected.path) {
                    Err(_) => Some(format!("{name} (missing)")),
                    Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
                        Some(format!("{name} (no longer a regular file)"))
                    }
                    Ok(_) => (archivefs_core::identity_source::hashing::FileFingerprint::observe(
                        &expected.path,
                    )
                    .as_ref()
                        != Some(expected))
                    .then(|| format!("{name} (changed)")),
                }
            })
            .collect()
    }

    /// The Playing Library supplies fresh, catalogue-bound verification in
    /// the same worker that invokes the existing native MAME executor.
    pub(crate) fn start_mame_revalidated(
        &mut self,
        content: PathBuf,
        prepare: impl FnOnce() -> Result<MameLaunchRequest, String> + Send + 'static,
    ) {
        if self.is_active() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        // The page that starts this offers the claim of its own start (or
        // none, which clears the one of an earlier start).
        launch_choice::ClaimedStart::adopt_offer(self);
        let (sender, receiver) = mpsc::channel();
        let storage = content.clone();
        thread::spawn(move || {
            let result = crate::storage_gate::before_launch(&storage)
                .and_then(|()| prepare())
                // The panel has just checked the set for itself, so the held
                // answer is not consulted here (`StandaloneLaunchState::start`
                // does that for an ordinary Play).
                .and_then(|request| StandaloneLaunchRequest::Mame(request).execute());
            let _ = sender.send(result);
        });
        self.tracked = Some((
            content,
            "mame".into(),
            StandaloneLaunchStage::Starting(receiver),
        ));
    }

    /// (Only the Playing Library panel starts this, and it checks the set for
    /// itself just before, so no held answer is consulted here either.)
    /// As [`Self::start_mame_revalidated`], but starts MAME through the core's
    /// per-launch cheat runtime with the user's explicit selection. The core
    /// re-reads and re-validates the native cheat file; any refusal stops the
    /// launch before MAME starts.
    pub(crate) fn start_mame_revalidated_with_cheats(
        &mut self,
        content: PathBuf,
        cheat: archivefs_core::launch::cheat_runtime_mame::MameCheatSelection,
        roots: archivefs_core::launch::cheat_runtime::CheatRuntimeRoots,
        prepare: impl FnOnce() -> Result<MameLaunchRequest, String> + Send + 'static,
    ) {
        if self.is_active() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        // The page that starts this offers the claim of its own start (or
        // none, which clears the one of an earlier start).
        launch_choice::ClaimedStart::adopt_offer(self);
        let (sender, receiver) = mpsc::channel();
        let storage = content.clone();
        thread::spawn(move || {
            let result = crate::storage_gate::before_launch(&storage)
                .and_then(|()| prepare())
                .and_then(|request| launch_mame_with_cheats(&request, &cheat, &roots));
            let _ = sender.send(result);
        });
        self.tracked = Some((
            content,
            "mame".into(),
            StandaloneLaunchStage::Starting(receiver),
        ));
    }

    pub(crate) fn show_mame_feedback(&mut self, ui: &mut egui::Ui) {
        match self.tracked.as_mut().map(|(_, _, stage)| stage) {
            Some(StandaloneLaunchStage::Starting(_)) => {
                ui.label("Revalidating collection and launching…");
            }
            Some(StandaloneLaunchStage::Running(StandaloneProcess::MameCheats(_))) => {
                ui.label("MAME process running with this launch's cheat file · boot/playability not verified");
                ui.label(archivefs_core::launch::cheat_runtime_mame::MameCheatActivation::CheatSystemEnabledMaterialAvailableActivationNotProven.label());
            }
            Some(StandaloneLaunchStage::Running(_)) => {
                ui.label("MAME process running · boot/playability not verified");
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::MameCheats(session))) => {
                let receipt = session.receipt();
                let exit = match receipt.process.as_ref().and_then(|p| p.exit.as_ref()) {
                    Some(exit) if exit.success => "exited normally".to_string(),
                    Some(exit) => format!("failed (exit code {:?})", exit.code),
                    None => "exited (status unknown)".to_string(),
                };
                ui.label(format!(
                    "MAME {exit}; temporary cheat files: {:?}. EmuWiz did not see the cheats work.",
                    receipt.cleanup
                ));
                for error in &receipt.errors {
                    ui.label(error.as_str());
                }
            }
            Some(StandaloneLaunchStage::Failed(error)) => {
                ui.label(format!("Launch refused or failed: {error}"));
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Mame(process))) => {
                if let Some(report) = process.poll() {
                    match &report.status {
                        Ok(status) if status.success() => {
                            ui.label("MAME process exited normally; this does not prove the machine booted.");
                        }
                        status => {
                            ui.label(format!("MAME process failed: {status:?}"));
                            ui.label(String::from_utf8_lossy(&report.stderr).as_ref());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn poll(&mut self) -> bool {
        let Some((path, adapter, stage)) = self.tracked.take() else {
            return false;
        };
        let (next, changed) = match stage {
            StandaloneLaunchStage::Starting(receiver) => match receiver.try_recv() {
                Ok(Ok(process)) => {
                    // The xemu process names its own game and program (also
                    // for a ZIP, known only after unpacking); any other
                    // start succeeds with the claim taken from its plan.
                    let claim = self.claim.take();
                    self.running_since = Some(std::time::Instant::now());
                    self.ended_early = None;
                    self.succeeded = match &process {
                        StandaloneProcess::Xemu(xemu) => Some(launch_choice::UseClaim::xemu(
                            &xemu.game_key,
                            &xemu.command_facts.profile_id,
                        )),
                        _ => claim,
                    };
                    (StandaloneLaunchStage::Running(process), true)
                }
                Ok(Err(error)) => {
                    self.claim = None;
                    self.succeeded = None;
                    (StandaloneLaunchStage::Failed(error), true)
                }
                Err(TryRecvError::Empty) => (StandaloneLaunchStage::Starting(receiver), false),
                Err(TryRecvError::Disconnected) => {
                    self.claim = None;
                    self.succeeded = None;
                    (
                        StandaloneLaunchStage::Failed("launch worker stopped unexpectedly".into()),
                        true,
                    )
                }
            },
            StandaloneLaunchStage::Running(mut process) => {
                let exited = match &mut process {
                    #[cfg(target_os = "linux")]
                    StandaloneProcess::ShadPs4(p) => p.poll().is_some(),
                    StandaloneProcess::Mame(p) => p.poll().is_some(),
                    StandaloneProcess::Tsugaru(p) => p.poll().is_some(),
                    StandaloneProcess::Mgba(p) | StandaloneProcess::Custom(p) => p.poll().is_some(),
                    StandaloneProcess::Desmume(p) => p.poll().is_some(),
                    StandaloneProcess::Stella(p) => p.poll().is_some(),
                    #[cfg(target_os = "linux")]
                    StandaloneProcess::Atari800(p) => p.process.process.poll().is_some(),
                    #[cfg(target_os = "linux")]
                    StandaloneProcess::Caprice32(p) => p.process.process.poll().is_some(),
                    StandaloneProcess::Hatari(p) => p.poll().is_some(),
                    StandaloneProcess::Beebjit(p) => p.poll().is_some(),
                    StandaloneProcess::Pocket(_, p) => p.poll().is_some(),
                    StandaloneProcess::Ryujinx(p) => p.poll().is_some(),
                    StandaloneProcess::Snes9x(p) => p.poll().is_some(),
                    StandaloneProcess::Mesen(p) => p.poll().is_some(),
                    StandaloneProcess::SameBoy(p) => p.poll().is_some(),
                    StandaloneProcess::Rmg(p) => p.poll().is_some(),
                    StandaloneProcess::AmiberryCd(p) => p.poll().is_some(),
                    #[cfg(target_os = "linux")]
                    StandaloneProcess::AmiberryAdf(p) => p.process.process.poll().is_some(),
                    StandaloneProcess::MameCheats(session) => {
                        session.poll();
                        session.is_finished()
                    }
                    StandaloneProcess::DuckStation(p) => p.poll().is_some(),
                    StandaloneProcess::Pcsx2(p) => p.poll().is_some(),
                    StandaloneProcess::Dolphin(p) => p.poll().is_some(),
                    StandaloneProcess::Ppsspp(p) => p.poll().is_some(),
                    StandaloneProcess::MelonDs(p) => p.poll().is_some(),
                    StandaloneProcess::MelonDsCheats(session) => {
                        session.poll();
                        session.is_finished()
                    }
                    StandaloneProcess::Rpcs3(p) => p.poll().is_some(),
                    StandaloneProcess::Xemu(p) => p.poll().is_some(),
                    StandaloneProcess::Xenia(p) => p.poll().is_some(),
                    StandaloneProcess::FsUae(p) => p.poll().is_some(),
                    StandaloneProcess::FsUaeIpfZip(p) => p.poll().is_some(),
                    StandaloneProcess::Cemu(p) => p.poll().is_some(),
                    StandaloneProcess::Flycast(p) => {
                        let finished = p.poll().is_some();
                        if finished {
                            // The game closed: stop listening for its VMU.
                            crate::vmu_link::clear();
                        }
                        finished
                    }
                    StandaloneProcess::XRoar(p) => p.poll().is_some(),
                    StandaloneProcess::Azahar(p) => p.poll().is_some(),
                    StandaloneProcess::Vita3k(p) => p.poll().is_some(),
                    StandaloneProcess::OpenRct2(p) => p.poll().is_some(),
                    StandaloneProcess::Vice(p) => p.poll().is_some(),
                    StandaloneProcess::ViceTrainers(session) => {
                        let _ = session.poll();
                        session.is_finished()
                    }
                    StandaloneProcess::ScummVm(p) => p.poll().is_some(),
                    StandaloneProcess::OpenMsx(p) => p.poll().is_some(),
                    StandaloneProcess::DosBox(p) => p.poll().is_some(),
                    StandaloneProcess::ScummVmTrainer(p) => p.poll().is_some(),
                };
                if exited {
                    let ran = self.running_since.take().map(|since| since.elapsed());
                    self.ended_early = ran.and_then(|ran| early_error_text(&mut process, ran));
                }
                (
                    if exited {
                        StandaloneLaunchStage::Exited(process)
                    } else {
                        StandaloneLaunchStage::Running(process)
                    },
                    exited,
                )
            }
            other @ (StandaloneLaunchStage::Exited(_) | StandaloneLaunchStage::Failed(_)) => {
                (other, false)
            }
        };
        self.tracked = Some((path, adapter, next));
        changed
    }

    pub(crate) fn is_active(&self) -> bool {
        matches!(
            self.tracked,
            Some((
                _,
                _,
                StandaloneLaunchStage::Starting(_) | StandaloneLaunchStage::Running(_)
            ))
        )
    }

    pub(crate) fn failure_detail(&self) -> Option<String> {
        self.specific_failure_detail()
            .or_else(|| {
                // Whatever the emulator, a crash is never "finished".
                self.crash_words()
                    .map(|what| format!("The emulator stopped unexpectedly: {what}."))
            })
            .or_else(|| self.early_error().map(str::to_owned))
    }

    /// The start that just ended did so with an error, soon after it began.
    fn early_error(&self) -> Option<&str> {
        matches!(
            &self.tracked,
            Some((_, _, StandaloneLaunchStage::Exited(_)))
        )
        .then_some(self.ended_early.as_deref())
        .flatten()
    }

    /// For Activity: it did start, so "could not be launched" is not true.
    pub(crate) fn stopped_early(&self) -> bool {
        self.early_error().is_some()
    }

    /// The launch that just ended, ended by crashing, in words (see
    /// [`archivefs_core::launch::process_spawn::crash_words`]).
    fn crash_words(&self) -> Option<String> {
        let Some((_, _, StandaloneLaunchStage::Exited(process))) = &self.tracked else {
            return None;
        };
        let report = match process {
            StandaloneProcess::Mgba(p)
            | StandaloneProcess::Custom(p)
            | StandaloneProcess::Tsugaru(p) => p.exit_report(),
            StandaloneProcess::Desmume(p) => p.exit_report(),
            StandaloneProcess::Stella(p) => p.exit_report(),
            StandaloneProcess::Hatari(p) => p.exit_report(),
            StandaloneProcess::Beebjit(p) => p.exit_report(),
            StandaloneProcess::Pocket(_, p) => p.exit_report(),
            StandaloneProcess::Ryujinx(p) => p.exit_report(),
            StandaloneProcess::Snes9x(p) => p.exit_report(),
            StandaloneProcess::SameBoy(p) => p.exit_report(),
            StandaloneProcess::Rmg(p) => p.exit_report(),
            _ => None,
        }?;
        archivefs_core::launch::process_spawn::crash_words(report.status.as_ref().ok()?)
    }

    fn specific_failure_detail(&self) -> Option<String> {
        match &self.tracked {
            Some((_, _, StandaloneLaunchStage::Failed(error))) => {
                (!self.was_cancelled()).then(|| error.clone())
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Xemu(process)))) => {
                process
                    .stopped_early_report()
                    .and_then(|report| exit_failure_text("xemu", report))
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Xenia(process)))) => {
                process
                    .stopped_early_report()
                    .and_then(|report| exit_failure_text("Xenia", report))
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Custom(process)))) => {
                process.exit_report().and_then(custom::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Mgba(process)))) => {
                process.exit_report().and_then(mgba::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Desmume(process)))) => {
                process.exit_report().and_then(desmume::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Stella(process)))) => {
                process.exit_report().and_then(stella::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Hatari(process)))) => {
                process.exit_report().and_then(hatari::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Beebjit(process)))) => {
                process.exit_report().and_then(beebjit::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Pocket(system, p)))) => p
                .exit_report()
                .and_then(|report| pocket::exit_failure(*system, report)),
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Ryujinx(process)))) => {
                process.exit_report().and_then(ryujinx::exit_failure)
            }
            #[cfg(target_os = "linux")]
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Atari800(launched)))) => {
                atari800::exit_failure(launched)
            }
            #[cfg(target_os = "linux")]
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Caprice32(launched)))) => {
                caprice32::exit_failure(launched)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Snes9x(process)))) => {
                process.exit_report().and_then(snes9x::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Mesen(process)))) => {
                mesen::exit_failure(process)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::SameBoy(process)))) => {
                process.exit_report().and_then(sameboy::exit_failure)
            }
            Some((_, _, StandaloneLaunchStage::Exited(StandaloneProcess::Rmg(process)))) => {
                process.exit_report().and_then(rmg::exit_failure)
            }
            Some((
                _,
                _,
                StandaloneLaunchStage::Running(StandaloneProcess::ViceTrainers(session))
                | StandaloneLaunchStage::Exited(StandaloneProcess::ViceTrainers(session)),
            )) => vice::trainers::failure_detail(session),
            _ => None,
        }
    }

    /// The player pressed Cancel while a disc was being got ready.
    pub(crate) fn was_cancelled(&self) -> bool {
        matches!(&self.tracked, Some((_, _, StandaloneLaunchStage::Failed(error))) if error == "cancelled")
    }

    /// What went wrong in words, where the particulars are long.
    pub(crate) fn failure_message(&self) -> Option<&'static str> {
        // An early end of xemu or Xenia is worded by `ended_words` itself: its
        // sentence comes with the failure text.
        self.crash_words()
            .map(|_| "The emulator stopped unexpectedly.")
    }

    /// The game the one-time choice in force belongs to; set each frame so a
    /// refused start can say the choice still stands.
    pub(crate) fn set_once_for(&mut self, once: Option<(String, bool)>) {
        self.once_for = once;
    }

    /// Records how the start in flight ended (tests that stand for a poll):
    /// only a start that succeeded counts for the one-time choice.
    #[cfg(test)]
    pub(crate) fn note_start_result(&mut self, started: Option<(String, String)>) {
        self.succeeded =
            started.map(|(game, program)| launch_choice::UseClaim::xemu(&game, &program));
    }

    #[cfg(test)]
    pub(crate) fn refused_at_once_for_test(&mut self, path: &Path, why: &str) {
        let (sender, receiver) = mpsc::channel();
        let _ = sender.send(Err(why.to_owned()));
        self.tracked = Some((
            path.into(),
            "sameboy".into(),
            StandaloneLaunchStage::Starting(receiver),
        ));
    }

    pub(crate) fn start(&mut self, request: StandaloneLaunchRequest) {
        let offered = self.offer.take();
        self.start_with_claim(request, offered);
    }

    /// Starts `request`, which was made with the one-time choice `claim`
    /// names (if any). A start always takes the claim of its own press: a
    /// second press replaces the first start, and the first one's result is
    /// never heard again.
    pub(crate) fn start_with_claim(
        &mut self,
        request: StandaloneLaunchRequest,
        claim: Option<launch_choice::UseClaim>,
    ) {
        self.succeeded = None;
        let xemu_game = match &request {
            StandaloneLaunchRequest::Xemu(xemu, ..) => Some(xemu.expected_game_key.as_str()),
            _ => None,
        };
        let xbox_zip = matches!(
            &request,
            StandaloneLaunchRequest::DiscZip(zip) if zip.is_xemu()
        );
        // A refusal says the one-time choice stands when one is involved:
        // this start's own claim, an xemu choice of the same game, or a
        // ZIP's (its game is known only after unpacking).
        let once_over = match &self.once_for {
            _ if claim.is_some() => OnceNote::Stands,
            Some((game, true)) if Some(game.as_str()) == xemu_game => OnceNote::Stands,
            Some((_, true)) if xbox_zip => OnceNote::Stands,
            _ => OnceNote::None,
        };
        self.claim = claim;
        self.vice_trainers.cancel_approval();
        let (path, adapter) = request.key();
        // Whichever page's button this was: a disk that is being moved or
        // brought back is not given to an emulator.
        if request.plays_kept_disk() && !self.is_active() && self.kept_disk.is_acting() {
            self.tracked = Some((
                path,
                adapter,
                StandaloneLaunchStage::Failed(kept_disk::PLAY_REFUSED.into()),
            ));
            return;
        }
        let promise = media_checks::promise(&path);
        if let Some(receiver) = scummvm_profile::start_with_profile(self, &request) {
            self.tracked = Some((path, adapter, StandaloneLaunchStage::Starting(receiver)));
            return;
        }
        let (sender, receiver) = mpsc::channel();
        if let StandaloneLaunchRequest::MelonDs(melonds, roots) = &request
            && let Some(choice) = self
                .melonds_cheats
                .clone()
                .filter(|choice| choice.rom == melonds.selected_content_path)
            && melonds_cheats::unsupported_reason(melonds).is_none()
        {
            let (melonds, roots) = (melonds.clone(), roots.clone());
            let runtime_roots = self.cheat_roots.clone().unwrap_or_default();
            let storage = path.clone();
            thread::spawn(move || {
                let result = still_as_checked(promise.as_ref())
                    .and_then(|()| crate::storage_gate::before_launch(&storage))
                    .and_then(|()| {
                        melonds_cheats::launch(&melonds, &roots, &choice, &runtime_roots)
                    });
                let _ = sender.send(result.map_err(|reason| said_once_is_over(reason, once_over)));
            });
            self.tracked = Some((path, adapter, StandaloneLaunchStage::Starting(receiver)));
            return;
        }
        let storage = path.clone();
        thread::spawn(move || {
            // Each already says what went wrong: Debug-formatting that would
            // wrap it in quotes and escape them.
            let result = still_as_checked(promise.as_ref())
                .and_then(|()| crate::storage_gate::before_launch(&storage))
                // On this worker, right before MAME starts: the answer the
                // window held must still describe the set, the parent and
                // BIOS sets and the MAME program as they are now.
                .and_then(|()| match &request {
                    StandaloneLaunchRequest::Mame(mame) => {
                        let (executable, set) =
                            (mame.expected_executable.clone(), mame.selected_content.clone());
                        // A drive that stopped answering must not hold every
                        // launch: the check gets a limited time.
                        within(HELD_ANSWER_CHECK_LIMIT, move || {
                            crate::arcade_mame_probe::still_holds(&executable, &set)
                        })
                        .unwrap_or_else(|| {
                            Err("The drive with this game's files isn't answering. Nothing was started.".into())
                        })
                    }
                    _ => Ok(()),
                })
                .and_then(|()| request.execute());
            let _ = sender.send(result.map_err(|reason| said_once_is_over(reason, once_over)));
        });
        self.tracked = Some((path, adapter, StandaloneLaunchStage::Starting(receiver)));
    }
}

/// DuckStation refusal in words: the preflight's own explanation, not the
/// Rust debug rendering of its error type.
fn duckstation_refusal_text(error: &DuckStationLaunchExecutionError) -> String {
    match error {
        DuckStationLaunchExecutionError::Preflight(preflight) => format!(
            "DuckStation was not started: {}.",
            preflight.detail.trim_end_matches('.')
        ),
        DuckStationLaunchExecutionError::Spawn(spawn) => {
            format!("DuckStation could not be started: {spawn:?}")
        }
    }
}

fn openmsx_refusal_text(error: &archivefs_core::launch::OpenMsxLaunchPreflightError) -> String {
    use archivefs_core::launch::OpenMsxLaunchPreflightErrorKind as K;
    match error.kind {
        K::ContentNotFound | K::ContentIsSymlink | K::ContentNotRegularFile => {
            "The cartridge is no longer a regular file at its checked location. Restore the file and retry readiness.".into()
        }
        K::ContentChangedBeforeSpawn => {
            "The cartridge changed after it was checked. Recheck identity and readiness before playing.".into()
        }
        K::ContentFormatUnsupported => {
            "openMSX starts .mx1 / .mx2 or plain .rom cartridges, and a ZIP that holds exactly one cartridge ROM. Tape and disk images, and ZIPs with several files, stay blocked.".into()
        }
        K::IdentityUnresolved | K::IdentityMismatch => {
            "The current file no longer verifies as the same MSX game. Recheck its identity before playing.".into()
        }
        K::MachineMismatch => {
            "The checked C-BIOS machine no longer matches the verified MSX system. Recheck launch readiness.".into()
        }
        K::ProfileNotFound | K::ProfileIneligible | K::BindingUnavailable | K::BindingDrift => {
            "The checked openMSX installation changed or is unavailable. Check its installation and retry readiness.".into()
        }
        K::ContentPathNotAbsolute => "The cartridge path is invalid. Recheck the library location.".into(),
    }
}

#[cfg(test)]
mod duckstation_refusal_text_tests {
    use super::*;
    use archivefs_core::launch::duckstation_execution::{
        DuckStationLaunchPreflightError, DuckStationLaunchPreflightErrorKind,
    };

    #[test]
    fn a_preflight_refusal_reads_as_a_sentence_without_debug_syntax() {
        let text = duckstation_refusal_text(&DuckStationLaunchExecutionError::Preflight(
            DuckStationLaunchPreflightError {
                kind: DuckStationLaunchPreflightErrorKind::IdentityUnresolved,
                detail: "fresh identity re-inspection produced Unknown".into(),
            },
        ));
        assert_eq!(
            text,
            "DuckStation was not started: fresh identity re-inspection produced Unknown."
        );
    }
}

/// Native melonDS launch: the core's fresh preflight (content, profile, binding,
/// configuration and firmware) and its own spawn. The identity handed to the
/// preflight is the one authorised at readiness time (the verified game key
/// the request was built from), so it detects file swaps through
/// `content_identity`, `executable_identity` and `config_identity`, not later
/// changes to the key's evidence without the file changing.
fn launch_melonds(
    request: &archivefs_core::launch::MelonDsLaunchRequest,
    roots: &archivefs_core::patch_manager::MelonDsProfileDiscoveryRoots,
) -> Result<archivefs_core::launch::process_spawn::WatchedProcess, String> {
    let identity = archivefs_core::launch::CanonicalIdentityStatus::Resolved(
        archivefs_core::launch::ResolvedIdentity {
            platform_id: request.expected_platform_id.clone(),
            game_key: request.expected_game_key.clone(),
        },
    );
    let command = archivefs_core::launch::preflight_melonds_launch(
        request,
        roots,
        &identity,
        Some(&request.expected_game_key),
    )
    .map_err(|e| format!("melonDS was not started: {:?}: {}", e.kind, e.detail))?;
    archivefs_core::launch::spawn_melonds(&command)
        .map_err(|e| format!("melonDS was not started: {e}"))
}

/// Starts MAME with the user's chosen cheats. Anything the core refuses stops
/// the launch before MAME starts.
fn launch_mame_with_cheats(
    request: &MameLaunchRequest,
    cheat: &archivefs_core::launch::cheat_runtime_mame::MameCheatSelection,
    roots: &archivefs_core::launch::cheat_runtime::CheatRuntimeRoots,
) -> Result<StandaloneProcess, String> {
    use archivefs_core::launch::cheat_runtime_mame::{
        MameCheatLaunch, preflight_and_launch_mame_with_cheats,
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let launch_id = format!("mame-{}-{nanos}", std::process::id());
    match preflight_and_launch_mame_with_cheats(request, Some(cheat), &launch_id, roots) {
        Ok(MameCheatLaunch::WithCheats { session, .. }) => {
            Ok(StandaloneProcess::MameCheats(session))
        }
        Ok(MameCheatLaunch::Plain(process)) => Ok(StandaloneProcess::Mame(process)),
        Err(error) => Err(format!("MAME was not started: {error:?}")),
    }
}

#[derive(Clone)]
pub(crate) enum StandaloneLaunchRequest {
    DiscZip(disc_zip::DiscZipRequest),
    Cemu(cemu::Request),
    Flycast(flycast::Request),
    XRoar(xroar::Request),
    Azahar(azahar::Request),
    Vita3k(vita3k::Request),
    OpenRct2(openrct2::Request),
    Vice(vice::Request),
    #[cfg(target_os = "linux")]
    ShadPs4(crate::emulator_setup::shadps4::Request),
    Mame(MameLaunchRequest),
    MameSoftware(mame_software::Request),
    Tsugaru(tsugaru::Request),
    Mgba(mgba::Request),
    Custom(custom::Request),
    Desmume(desmume::Request),
    Stella(stella::Request),
    #[cfg(target_os = "linux")]
    Atari800(atari800::Request),
    #[cfg(target_os = "linux")]
    Caprice32(caprice32::Request),
    Hatari(hatari::Request),
    Beebjit(beebjit::Request),
    Pocket(pocket::Request),
    Ryujinx(ryujinx::Request),
    Snes9x(snes9x::Request),
    Mesen(mesen::Request),
    SameBoy(sameboy::Request),
    Rmg(rmg::Request),
    AmiberryCd(amiberry_cd::Request),
    /// One DAT-verified single-disk ADF in native Amiberry; core re-derives
    /// the identity, re-reviews the profile and plays a private copy.
    #[cfg(target_os = "linux")]
    AmiberryAdf(Box<archivefs_core::launch::AmiberryAdfLaunchRequest>),
    DuckStation(
        DuckStationLaunchRequest,
        archivefs_core::patch_manager::DuckStationProfileDiscoveryRoots,
        Vec<FirmwareIdentityRecord>,
        Option<crate::multidisc_launch_view::PlaylistHandoff>,
    ),
    Ppsspp(
        PpssppLaunchRequest,
        archivefs_core::patch_manager::PpssppProfileDiscoveryRoots,
    ),
    MelonDs(
        archivefs_core::launch::MelonDsLaunchRequest,
        archivefs_core::patch_manager::MelonDsProfileDiscoveryRoots,
    ),
    Rpcs3(
        Rpcs3LaunchRequest,
        archivefs_core::patch_manager::Rpcs3ProfileDiscoveryRoots,
    ),
    /// The request, its roots, and whether the player pressed "Play once"
    /// with this very xemu (otherwise the stored choice is checked again
    /// directly before the start).
    Xemu(
        XemuLaunchRequest,
        archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
        bool,
    ),
    Xenia(
        XeniaLaunchRequest,
        archivefs_core::patch_manager::XeniaProfileDiscoveryRoots,
    ),
    /// Plain native ScummVM launch of an extracted game folder; core re-runs
    /// detection and checks the executable at execute time.
    ScummVm(archivefs_core::launch::ScummVmLaunchRequest),
    /// One verified single-disk ADF; core re-derives its DAT identity and
    /// re-runs the FS-UAE preflight at click time.
    FsUaeAdf(Box<archivefs_core::launch::FsUaeAdfLaunchRequest>),
    /// A zipped Amiga IPF disk set in FS-UAE; core re-derives the ZIP's
    /// content key, re-checks the IPF plugin and re-runs the FS-UAE preflight.
    FsUaeIpfZip(Box<archivefs_core::launch::fsuae_ipf_zip::FsUaeIpfZipLaunchRequest>),
    OpenMsx(
        archivefs_core::launch::OpenMsxLaunchRequest,
        archivefs_core::patch_manager::OpenMsxProfileDiscoveryRoots,
    ),
    /// A DOS game folder and start command the user approved; core
    /// re-reviews it and only runs DOSBox inside the sandbox.
    DosBox(Box<archivefs_core::launch::DosBoxLaunchRequest>),
}

impl StandaloneLaunchRequest {
    /// Whether the game is played from the saved disk of [`kept_disk`].
    fn plays_kept_disk(&self) -> bool {
        match self {
            Self::Beebjit(_) => true,
            #[cfg(target_os = "linux")]
            Self::Atari800(_) | Self::AmiberryAdf(_) => true,
            #[cfg(target_os = "linux")]
            Self::Caprice32(r) => caprice32::is_disk(&r.key().0),
            _ => false,
        }
    }

    fn adapter_name(&self) -> &'static str {
        match self {
            #[cfg(target_os = "linux")]
            Self::ShadPs4(_) => "shadPS4",
            Self::Mame(_) | Self::MameSoftware(_) => "MAME",
            Self::Tsugaru(_) => "Tsugaru",
            Self::Mgba(_) => "mGBA",
            Self::Custom(_) => "Your emulator",
            Self::Desmume(_) => "DeSmuME",
            Self::Stella(_) => "Stella",
            #[cfg(target_os = "linux")]
            Self::Atari800(_) => "Atari800",
            #[cfg(target_os = "linux")]
            Self::Caprice32(_) => "Caprice32",
            Self::Hatari(_) => "Hatari",
            Self::Beebjit(_) => "beebjit",
            Self::Pocket(r) => r.label(),
            Self::Ryujinx(_) => "Ryujinx",
            Self::Snes9x(_) => "Snes9x",
            Self::Mesen(_) => "Mesen",
            Self::SameBoy(_) => "SameBoy",
            Self::Rmg(_) => "RMG",
            Self::AmiberryCd(_) => "Amiberry CD",
            #[cfg(target_os = "linux")]
            Self::AmiberryAdf(_) => "Amiberry",
            Self::DuckStation(..) => "DuckStation",
            Self::Ppsspp(_, _) => "PPSSPP",
            Self::MelonDs(_, _) => "melonDS",
            Self::Rpcs3(_, _) => "RPCS3",
            Self::Xemu(..) => "xemu",
            Self::Xenia(_, _) => "Xenia",
            Self::DiscZip(request) => match request.adapter() {
                "xemu" => "xemu",
                "duckstation" => "DuckStation",
                "pcsx2" => "PCSX2",
                "ppsspp" => "PPSSPP",
                _ => "Xenia",
            },
            Self::FsUaeAdf(_) | Self::FsUaeIpfZip(_) => "FS-UAE",
            Self::Cemu(_) => "Cemu",
            Self::Flycast(_) => "Flycast",
            Self::XRoar(_) => "XRoar",
            Self::Azahar(_) => "Azahar",
            Self::Vita3k(_) => "Vita3K",
            Self::OpenRct2(_) => "OpenRCT2",
            Self::Vice(_) => "VICE",
            Self::ScummVm(_) => "ScummVM",
            Self::OpenMsx(..) => "openMSX",
            Self::DosBox(_) => "DOSBox",
        }
    }

    fn key(&self) -> (PathBuf, String) {
        match self {
            #[cfg(target_os = "linux")]
            Self::ShadPs4(r) => (r.plan.game().executable().into(), "shadps4".into()),
            Self::Mame(r) => (r.selected_content.clone(), "mame".into()),
            Self::MameSoftware(r) => r.key(),
            Self::Tsugaru(r) => r.key(),
            Self::Mgba(r) => r.key(),
            Self::Custom(r) => r.key(),
            Self::Desmume(r) => r.key(),
            Self::Stella(r) => r.key(),
            #[cfg(target_os = "linux")]
            Self::Atari800(r) => r.key(),
            #[cfg(target_os = "linux")]
            Self::Caprice32(r) => r.key(),
            Self::Hatari(r) => r.key(),
            Self::Beebjit(r) => r.key(),
            Self::Pocket(r) => r.key(),
            Self::Ryujinx(r) => r.key(),
            Self::Snes9x(r) => r.key(),
            Self::Mesen(r) => r.key(),
            Self::SameBoy(r) => r.key(),
            Self::Rmg(r) => r.key(),
            Self::AmiberryCd(r) => r.key(),
            #[cfg(target_os = "linux")]
            Self::AmiberryAdf(r) => (
                r.reviewed.request.selected_content.clone(),
                "amiberry".into(),
            ),
            Self::DuckStation(r, ..) => (r.selected_content_path.clone(), "duckstation".into()),
            Self::Ppsspp(r, _) => (r.selected_content_path.clone(), "ppsspp".into()),
            Self::MelonDs(r, _) => (r.selected_content_path.clone(), "melonds".into()),
            Self::Rpcs3(r, _) => (r.selected_content_path.clone(), "rpcs3".into()),
            Self::Xemu(r, ..) => (r.selected_content_path.clone(), "xemu".into()),
            Self::Xenia(r, _) => (r.selected_content_path.clone(), "xenia".into()),
            Self::DiscZip(r) => (r.zip.clone(), r.adapter().into()),
            Self::FsUaeAdf(r) => (r.fsuae.selected_content_path.clone(), "fsuae".into()),
            Self::FsUaeIpfZip(r) => (r.fsuae.selected_content_path.clone(), "fsuae".into()),
            Self::Cemu(r) => r.key(),
            Self::Flycast(r) => r.key(),
            Self::XRoar(r) => r.key(),
            Self::Azahar(r) => r.key(),
            Self::Vita3k(r) => r.key(),
            Self::OpenRct2(r) => r.key(),
            Self::Vice(r) => r.key(),
            Self::ScummVm(r) => (r.selected_game_folder.clone(), "scummvm".into()),
            Self::OpenMsx(r, _) => (r.selected_content_path.clone(), "openmsx".into()),
            Self::DosBox(r) => (r.game_directory.clone(), dosbox::ADAPTER_KEY.into()),
        }
    }
    pub(crate) fn execute(self) -> Result<StandaloneProcess, String> {
        match self {
            Self::Cemu(r) => r
                .execute()
                .map(cemu_stop::Session::new)
                .map(StandaloneProcess::Cemu),
            Self::Flycast(r) => r.execute().map(StandaloneProcess::Flycast),
            Self::XRoar(r) => r.execute().map(StandaloneProcess::XRoar),
            Self::Azahar(r) => r.execute().map(StandaloneProcess::Azahar),
            Self::Vita3k(r) => r.execute().map(StandaloneProcess::Vita3k),
            Self::OpenRct2(r) => r.execute().map(StandaloneProcess::OpenRct2),
            Self::Vice(r) => r.execute().map(StandaloneProcess::Vice),
            #[cfg(target_os = "linux")]
            Self::ShadPs4(r) => r
                .execute()
                .map(StandaloneProcess::ShadPs4)
                .map_err(|e| format!("{:?}: {}", e.kind, e.detail)),
            Self::Tsugaru(r) => r.execute().map(StandaloneProcess::Tsugaru),
            Self::Mgba(r) => r.execute().map(StandaloneProcess::Mgba),
            Self::Custom(r) => r.execute().map(StandaloneProcess::Custom),
            Self::Desmume(r) => r.execute().map(StandaloneProcess::Desmume),
            Self::Stella(r) => r.execute().map(StandaloneProcess::Stella),
            #[cfg(target_os = "linux")]
            Self::Atari800(r) => r.execute().map(StandaloneProcess::Atari800),
            #[cfg(target_os = "linux")]
            Self::Caprice32(r) => r.execute().map(StandaloneProcess::Caprice32),
            Self::Hatari(r) => r.execute().map(StandaloneProcess::Hatari),
            Self::Beebjit(r) => r.execute().map(StandaloneProcess::Beebjit),
            Self::Pocket(r) => r
                .execute()
                .map(|(system, process)| StandaloneProcess::Pocket(system, process)),
            Self::Ryujinx(r) => r.execute().map(StandaloneProcess::Ryujinx),
            Self::Snes9x(r) => r.execute().map(StandaloneProcess::Snes9x),
            Self::Mesen(r) => r.execute().map(StandaloneProcess::Mesen),
            Self::SameBoy(r) => r.execute().map(StandaloneProcess::SameBoy),
            Self::Rmg(r) => r.execute().map(StandaloneProcess::Rmg),
            Self::AmiberryCd(r) => r.execute().map(StandaloneProcess::AmiberryCd),
            #[cfg(target_os = "linux")]
            Self::AmiberryAdf(r) => archivefs_core::launch::preflight_and_launch_amiberry_adf(&r)
                .map(|launched| StandaloneProcess::AmiberryAdf(Box::new(launched)))
                .map_err(|error| error.reason()),
            Self::MameSoftware(r) => r.execute().map(StandaloneProcess::Mame),
            Self::Mame(r) => archivefs_core::launch::preflight_and_launch_mame(&r)
                .map(StandaloneProcess::Mame)
                .map_err(|error| format!("{error:?}")),
            Self::DuckStation(r, roots, firmware, playlist) => {
                archivefs_core::launch::preflight_and_launch_duckstation_with_playlist(
                    &r,
                    &roots,
                    &firmware,
                    playlist
                        .as_ref()
                        .map(|(sets, list)| (sets.as_slice(), list)),
                )
                .map(StandaloneProcess::DuckStation)
                .map_err(|e: DuckStationLaunchExecutionError| duckstation_refusal_text(&e))
            }
            Self::MelonDs(r, roots) => launch_melonds(&r, &roots).map(StandaloneProcess::MelonDs),
            Self::Ppsspp(r, roots) => preflight_and_launch_ppsspp(&r, &roots)
                .map(StandaloneProcess::Ppsspp)
                .map_err(|e: PpssppLaunchExecutionError| format!("{e:?}")),
            Self::Rpcs3(r, roots) => preflight_and_launch_rpcs3(&r, &roots)
                .map(StandaloneProcess::Rpcs3)
                .map_err(|e: Rpcs3LaunchExecutionError| format!("{e:?}")),
            Self::Xemu(r, roots, by_player) => {
                // Directly before the start, once more: the choice stored now
                // must still decide the xemu this card was drawn for. A
                // one-time xemu the player pressed is its own decision.
                crate::emulator_setup::readiness_input::xemu_still_decided(&r, by_player)?;
                preflight_and_launch_xemu(&r, &roots)
                    .map(StandaloneProcess::Xemu)
                    .map_err(|e: XemuLaunchExecutionError| format!("{e:?}"))
            }
            Self::ScummVm(r) => archivefs_core::launch::preflight_and_launch_scummvm(&r)
                .map(StandaloneProcess::ScummVm)
                .map_err(|error| scummvm_launch_error_message(&error)),
            Self::DosBox(r) => archivefs_core::launch::preflight_and_launch_dosbox(&r)
                .map(StandaloneProcess::DosBox)
                .map_err(|error| dosbox::dosbox_refusal_text(&error)),
            Self::FsUaeAdf(r) => archivefs_core::launch::preflight_and_launch_fsuae_adf(&r)
                .map(StandaloneProcess::FsUae)
                .map_err(|error| error.reason()),
            Self::FsUaeIpfZip(r) => {
                archivefs_core::launch::fsuae_ipf_zip::preflight_and_launch_fsuae_ipf_zip(&r)
                    .map(StandaloneProcess::FsUaeIpfZip)
            }
            Self::OpenMsx(r, roots) => {
                // A launch-only (unverified) key is re-derived from the file
                // itself; a verified one is re-checked against the catalogue.
                let identity = if archivefs_core::launch::unverified_media::is_unverified_key(
                    &r.expected_game_key,
                ) {
                    archivefs_core::launch::unverified_media::platform_media_identity_fresh(
                        &r.selected_content_path,
                        &r.expected_platform_id,
                    )
                    .map_or(
                        CanonicalIdentityStatus::Unknown,
                        CanonicalIdentityStatus::Resolved,
                    )
                } else {
                    let report = crate::selected_evidence_page::gather_selected_evidence_fast(
                        &r.selected_content_path,
                        Some(&r.expected_platform_id),
                    )
                    .map_err(|error| format!("openMSX identity could not be rechecked: {error}"))?;
                    archivefs_core::launch::canonical_identity_from_game_report(
                        &report.game_identity_report,
                    )
                    .0
                };
                preflight_and_launch_openmsx(&r, &roots, &identity)
                    .map(StandaloneProcess::OpenMsx)
                    .map_err(|error| match error {
                        archivefs_core::launch::OpenMsxLaunchExecutionError::Preflight(e) => {
                            format!("{} ({:?}: {})", openmsx_refusal_text(&e), e.kind, e.detail)
                        }
                        archivefs_core::launch::OpenMsxLaunchExecutionError::Spawn(e) => {
                            format!("openMSX could not be started: {e}")
                        }
                    })
            }
            Self::DiscZip(request) => request.execute(),
            Self::Xenia(r, roots) => preflight_and_launch_xenia(&r, &roots)
                .map(StandaloneProcess::Xenia)
                .map_err(|e: XeniaLaunchExecutionError| format!("{e:?}")),
        }
    }
}

/// The real, already-gathered Dolphin discovery this panel needs to compute
/// a launch binding - never (re)discovered by this module itself. See
/// `main.rs`'s `DolphinLocalProfilesState`.
#[derive(Clone)]
pub(crate) struct DolphinLaunchContext {
    pub(crate) discovery: DolphinLocalProfileDiscovery,
    pub(crate) roots: DolphinLocalDiscoveryRoots,
}

/// The real, already-gathered PCSX2 profile discovery and PS2 firmware
/// evidence this panel needs to compute a launch binding and pass to core's
/// own fresh BIOS verification - never (re)discovered or (re)parsed by this
/// module itself. See `main.rs`'s `Pcsx2LaunchProfilesState` and
/// `Pcsx2FirmwareEvidenceState`.
#[derive(Clone)]
pub(crate) struct Pcsx2LaunchContext {
    pub(crate) discovery: Pcsx2ProfileDiscovery,
    pub(crate) roots: Pcsx2ProfileDiscoveryRoots,
    /// PS2 BIOS evidence resolved from the user's registered DAT sources -
    /// this module never downloads, parses, or invents any of it; see
    /// `main.rs`'s `pcsx2_firmware_evidence_from_registry`. An empty slice
    /// is an honest "no evidence available" state, never `Verified`.
    pub(crate) firmware_evidence: Vec<FirmwareIdentityRecord>,
    /// The verified PS2 serial for the currently focused game, when one
    /// exists - taken from `VerifiedIdentityFact::Ps2Serial`, never
    /// derived from `plan.game_key` alone (which may instead be a verified
    /// executable CRC when no serial was verified) - see
    /// [`pcsx2_launch_request`].
    pub(crate) verified_ps2_serial: Option<String>,
    /// Per profile id, when PCSX2 will choose a BIOS itself: the short note
    /// for Game Details and the details behind "Readiness details".
    pub(crate) choice_notes: std::collections::HashMap<String, (String, String)>,
}

// ---------------------------------------------------------------------------
// Launch RetroArch state
// ---------------------------------------------------------------------------

/// Identifies exactly which candidate a tracked launch belongs to - the
/// selected content path (the archive itself, for the direct-loose-file
/// slice this supports) plus the exact requested RetroArch profile/core.
/// Compared against the candidate currently being rendered so a result for
/// one selection is never displayed as belonging to a different one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RetroArchLaunchKey {
    content_path: PathBuf,
    profile: ProfileRef,
    core_stem: String,
    saturn_core_selection:
        Option<archivefs_core::launch::saturn_core_selection::SaturnCoreSelection>,
    expected_snapshot_evidence:
        Option<archivefs_core::classic_trainer_evidence::snapshot::SnapshotEvidence>,
    expected_appimage_executable: Option<PathBuf>,
    expected_executable_binding:
        Option<archivefs_core::launch::execution::RetroArchExecutableBinding>,
    expected_configuration_file: Option<PathBuf>,
}

impl RetroArchLaunchKey {
    fn from_request(request: &RetroArchLaunchRequest) -> Self {
        Self {
            content_path: request.selected_content_path.clone(),
            profile: request.profile,
            core_stem: request.core_stem.clone(),
            saturn_core_selection: request.saturn_core_selection.clone(),
            expected_snapshot_evidence: request.expected_snapshot_evidence.clone(),
            expected_appimage_executable: request.expected_appimage_executable.clone(),
            expected_executable_binding: request.expected_executable_binding.clone(),
            expected_configuration_file: request.expected_configuration_file.clone(),
        }
    }
}

enum RetroArchLaunchStage {
    Starting {
        receiver: Receiver<Result<LaunchedRetroArchProcess, LaunchExecutionError>>,
    },
    Running {
        process: LaunchedRetroArchProcess,
        stop: retroarch_stop::StopControl,
    },
    Exited {
        process: LaunchedRetroArchProcess,
        stop: retroarch_stop::StopControl,
        /// Taken from the captured output the moment the exit was seen,
        /// before anything is let go of.
        saves: SaveCheck,
        /// Why Daedalus says the launch failed, when it does. Read-only.
        failure: Option<failure_notice::FailureNotice>,
    },
    Failed {
        error: LaunchExecutionError,
    },
    /// A launch with cheats: the worker probes the core, checks overrides and
    /// prepares the temporary profile before RetroArch starts.
    StartingCheats {
        receiver: Receiver<
            Result<archivefs_core::launch::cheat_runtime_retroarch::RetroArchCheatLaunch, String>,
        >,
    },
    RunningCheats {
        session: Box<
            archivefs_core::launch::cheat_runtime::CheatRuntimeSession<LaunchedRetroArchProcess>,
        >,
        stop: retroarch_stop::StopControl,
        /// The cheats that can be switched while the game runs.
        live: Option<archivefs_core::launch::cheat_runtime_retroarch::live::LiveControls>,
    },
    ExitedCheats {
        session: Box<
            archivefs_core::launch::cheat_runtime::CheatRuntimeSession<LaunchedRetroArchProcess>,
        >,
        stop: retroarch_stop::StopControl,
        saves: SaveCheck,
        /// Why Daedalus says the launch failed, when it does. Read-only.
        failure: Option<failure_notice::FailureNotice>,
        /// Whether a cheat was on at any time.
        used: bool,
    },
    FailedCheats {
        message: String,
    },
}

impl RetroArchLaunchStage {
    fn running(process: LaunchedRetroArchProcess) -> Self {
        Self::Running {
            process,
            stop: Default::default(),
        }
    }

    /// The stage for a launch seen to have ended. The save check is taken
    /// here, from the output as captured, before anything can let go of it.
    fn exited(mut process: LaunchedRetroArchProcess, stop: retroarch_stop::StopControl) -> Self {
        let report = process.poll();
        let saves = SaveCheck::of_exit(report);
        let failure = failure_notice::FailureNotice::of_exit(report);
        Self::Exited {
            failure,
            process,
            stop,
            saves,
        }
    }
}

/// The end of what RetroArch printed, for the technical-details box of a
/// failed launch. RetroArch launches capture detailed output for diagnosis;
/// that capture is not shown whole. This is its last lines only, with the
/// private details EmuWiz recognises removed and every character visible.
fn shown_output_tail(stderr: &[u8]) -> String {
    use archivefs_core::daedalus::redact::{Redactor, output_tail_for_display};
    const SHOWN_OUTPUT_LINES: usize = 40;
    output_tail_for_display(stderr, &Redactor::for_current_user(), SHOWN_OUTPUT_LINES)
}

/// What Blue can say about saves once a RetroArch launch has ended, decided
/// from the captured output before it is let go of. A clean exit is never
/// read as saves having been written: RetroArch prints a failed save and
/// still exits with status 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SaveCheck {
    /// RetroArch said a save could not be written.
    WriteFailed {
        headline: String,
        explanation: String,
        next_step: String,
    },
    /// Nothing was reported, but the save folder was found unusable.
    AtRisk {
        headline: String,
        explanation: String,
        next_step: String,
    },
    /// The check that was possible saw no failed write; `coverage` says
    /// what it covered and what it did not.
    NoFailureDetected { coverage: String },
    /// No check was possible for this launch; `coverage` says so.
    Unavailable { coverage: String },
}

impl SaveCheck {
    fn from_assessment(assessment: &archivefs_core::daedalus::saves::SaveWriteAssessment) -> Self {
        use archivefs_core::daedalus::saves::SaveWriteStatus;
        let coverage = || {
            assessment
                .coverage_line()
                .unwrap_or_else(|| "Save check: not available for this launch.".to_string())
        };
        let words = |problem: &archivefs_core::daedalus::saves::SaveWriteProblem| {
            (
                problem.headline().to_string(),
                problem.explanation("RetroArch"),
                problem.next_step().to_string(),
            )
        };
        match &assessment.status {
            SaveWriteStatus::WriteFailed(problem) => {
                let (headline, explanation, next_step) = words(problem);
                Self::WriteFailed {
                    headline,
                    explanation,
                    next_step,
                }
            }
            SaveWriteStatus::AtRisk(problem) => {
                let (headline, explanation, next_step) = words(problem);
                Self::AtRisk {
                    headline,
                    explanation,
                    next_step,
                }
            }
            SaveWriteStatus::NoFailureDetected => Self::NoFailureDetected {
                coverage: coverage(),
            },
            SaveWriteStatus::MonitoringUnavailable(_) => Self::Unavailable {
                coverage: coverage(),
            },
        }
    }

    /// The check for one ended launch, from its exit report (`None` when
    /// no report is available). Reads no file.
    fn of_exit(report: Option<&LaunchExitReport>) -> Self {
        use archivefs_core::daedalus::{evidence::ExitOutcome, process, session};
        let (exit, output) = match report {
            Some(report) => (
                process::exit_outcome(&report.status),
                Some(report.stderr.as_slice()),
            ),
            None => (ExitOutcome::StatusUnavailable, None),
        };
        Self::from_assessment(&session::assess_saves_from_output(
            archivefs_core::daedalus::retroarch::EMULATOR,
            exit,
            output,
        ))
    }

    /// Whether this is a save problem to show prominently.
    pub(crate) fn is_problem(&self) -> bool {
        matches!(self, Self::WriteFailed { .. } | Self::AtRisk { .. })
    }
}

/// Owned presentation snapshot for the launch currently associated with one
/// exact request. Both Advanced View and Gamer View render this same state,
/// so a preflight/spawn failure cannot disappear merely because the launch
/// was initiated from the simpler front door.
pub(crate) enum RetroArchLaunchDisplay {
    Idle,
    Starting,
    Running {
        pid: u32,
    },
    Exited {
        success: bool,
        status_detail: String,
        stderr_tail: Option<String>,
        /// What the player's Stop request, if any, returned.
        stop_outcome: Option<archivefs_core::launch::process_spawn::GracefulStopOutcome>,
        /// Whether the player's confirmed second request reached RetroArch.
        forced_stop: bool,
        /// What is known about this launch's saves.
        saves: SaveCheck,
        /// Why Daedalus says the launch failed, when it does. Read-only.
        failure: Option<failure_notice::FailureNotice>,
    },
    Failed {
        message: &'static str,
        detail: String,
    },
}

/// Phase 1 tracks at most one launch at a time, regardless of which
/// candidate/selection is currently rendered - see the module doc comment.
/// [`Self::poll`] always advances whatever is tracked so a running process
/// is reaped even after the user selects a different game; rendering only
/// ever shows it when the currently displayed candidate's key matches.
/// What a Play with cheats session says about tracking its saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheatTrackingNote {
    pub(crate) text: String,
    /// Owner 2026-12-03: `true` only for tracking that applies and could not
    /// be verified (a warning, "needs attention"); unsupported tracking is
    /// neutral information.
    pub(crate) attention: bool,
}

impl CheatTrackingNote {
    pub(crate) fn show(&self, ui: &mut egui::Ui) {
        if self.attention {
            ui.colored_label(ui.visuals().warn_fg_color, &self.text);
        } else {
            ui.label(&self.text);
        }
    }
}

/// The words for a cheat session's tracking result: nothing when it is
/// verified; otherwise why, and while it runs that the game is fine.
pub(crate) fn cheat_tracking_warning(
    tracking: &archivefs_core::sram_provenance::CheatTracking,
    running: bool,
) -> Option<CheatTrackingNote> {
    use archivefs_core::sram_provenance::CheatTracking;
    let (why, attention) = match tracking {
        CheatTracking::Verified => return None,
        CheatTracking::Unsupported(why) => (why, false),
        // A save made before EmuWiz tracked it is information, like an
        // unsupported emulator: nothing went wrong and nothing needs doing.
        CheatTracking::Failed(why) if tracking.is_made_before_tracking() => (why, false),
        CheatTracking::Failed(why) => (why, true),
    };
    Some(CheatTrackingNote {
        text: if running && attention {
            format!("{why} The game is running normally.")
        } else {
            why.clone()
        },
        attention,
    })
}

/// A check a cheat launch repeats in its worker just before RetroArch starts.
type StartCheck = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// What the worker said about turned-on cheats it left out.
enum CheatsLeftOut {
    Waiting(mpsc::Receiver<String>),
    Known(String),
}

#[derive(Default)]
pub(crate) struct RetroArchLaunchState {
    classic_pokes: classic_pokes::Chooser,
    tracked: Option<(RetroArchLaunchKey, RetroArchLaunchStage)>,
    /// The one-time choice this start was made with, if any.
    claim: Option<launch_choice::UseClaim>,
    /// What a button offers its start (see [`launch_choice::ClaimedStart`]).
    offer: Option<launch_choice::UseClaim>,
    /// The user's optional cheat file and choices for the game on screen.
    cheats: Option<retroarch_cheats::Choice>,
    /// The egui pass in which the card `cheats` belongs to was last drawn.
    /// A game shows one card per RetroArch core in the same pass, so another
    /// card drops the choice only once its own card has gone (CHRONOS, zelda.gb).
    cheats_owner_pass: u64,
    /// Stage B: which turned-on library cheats the last Play with cheats left
    /// out and why, for that launch only (Codex P2, #626: never silently).
    cheats_left_out: Option<(RetroArchLaunchKey, CheatsLeftOut)>,
    cheats_message: Option<String>,
    /// The chosen file as it is now, when a launch found it changed: offered
    /// for a fresh look, nothing ticked and no review carried over.
    /// With the choice that launch used: a newer one is never replaced.
    cheats_read_again: Option<(
        retroarch_cheats::Choice,
        mpsc::Receiver<Result<retroarch_cheats::Choice, String>>,
    )>,
    /// An action is moving a kept disk (see [`kept_disk`]), as of this frame.
    kept_disk_moving: bool,
    /// Asked for and waiting for RetroArch to close normally.
    restart: Option<(RetroArchLaunchRequest, library_cheats::RestartWithout)>,
    /// The read-only lookup of cheat sets already on this computer.
    cheat_sets: retroarch_cheat_sets::Lookup,
    /// The cheat cache the lookup reads; `None` is EmuWiz's default cache.
    cheat_cache_root: Option<PathBuf>,
    /// The player asked to continue in Cheats & Mods.
    open_cheats_mods: bool,
    /// How the core-name probe is run; `None` is the production launcher.
    probe: Option<
        std::sync::Arc<dyn archivefs_core::launch::libretro_probe::ProbeLauncher + Send + Sync>,
    >,
    /// The environment the cheat launch discovers RetroArch in; `None` is the
    /// real process environment.
    environment: Option<DiscoveryEnvironment>,
    /// Test seam: a cheat file "picked" without the native file dialog. It is
    /// consumed at the same point, by the same `Choice::load` call, as a
    /// dialog result.
    #[cfg(test)]
    pub(crate) pending_cheat_file: Option<PathBuf>,
    /// The game key and start time of the run being tracked, so the save
    /// states it writes can be recorded when it ends.
    run_note: Option<(String, u64)>,
    /// Records an ended run's save states; `None` is EmuWiz's own record
    /// folder (and, in tests, nothing).
    state_recorder: Option<StateRecorder>,
}

/// Hands an ended run to the one worker that records its save states
/// (review of #780: never a new thread per run). Runs are recorded one at a
/// time, in order; at most [`MAX_WAITING_RUNS`] wait, and a run that does not
/// fit is left unrecorded (its states are then simply Unknown, as when
/// nothing was recorded). The worker ends with the program. It never reads
/// the game: the SHA-1 added afterwards is read by at most one other thread
/// at a time, and a run that finds that thread busy reads nothing.
#[cfg(not(test))]
fn record_states_of(
    run: archivefs_core::save_library::state_origin::RetroArchRun,
    profile: archivefs_core::emulator_environment::retroarch::ProfileRef,
) {
    use archivefs_core::emulator_environment::retroarch::ProfileRef;
    use archivefs_core::save_library::state_origin::{self, RetroArchRun};
    use std::sync::{OnceLock, mpsc};
    const MAX_WAITING_RUNS: usize = 8;
    /// At most one game read for a SHA-1 at a time, outside this worker.
    static GAME_SHA1_READ: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static WORKER: OnceLock<Option<mpsc::SyncSender<(RetroArchRun, ProfileRef)>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (send, receive) = mpsc::sync_channel::<(RetroArchRun, ProfileRef)>(MAX_WAITING_RUNS);
        std::thread::Builder::new()
            .name("state-origin-recorder".into())
            .spawn(move || {
                for (run, profile) in receive {
                    if let (Ok(root), Ok(folder)) = (
                        state_origin::default_record_root(),
                        state_origin::retroarch_state_folder(profile),
                    ) {
                        // Recorded first, without reading the game; its
                        // SHA-1 is read afterwards in a thread of its own,
                        // so a slow or hung game drive never holds this one.
                        let _ = state_origin::record_then_link(
                            &root,
                            &run,
                            &folder,
                            unix_now(),
                            &GAME_SHA1_READ,
                        );
                    }
                }
            })
            .ok()
            .map(|_| send)
    });
    if let Some(worker) = worker {
        let _ = worker.try_send((run, profile));
    }
}

/// Called once with each ended RetroArch run EmuWiz launched.
pub(crate) type StateRecorder =
    std::sync::Arc<dyn Fn(archivefs_core::save_library::state_origin::RetroArchRun) + Send + Sync>;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl RetroArchLaunchState {
    /// The run that just ended: the build, core and game that made any save
    /// state it wrote are recorded (off this thread), so those states can be
    /// restored as Verified later. Never fails the launch; with nothing
    /// recorded a state is simply Unknown.
    fn record_run(
        &mut self,
        facts: &archivefs_core::launch::execution::LaunchCommandFacts,
        cheats: bool,
    ) {
        let Some((game_key, launched)) = self.run_note.take() else {
            return;
        };
        // For a Flatpak launch the program EmuWiz started is `flatpak`; what
        // made the states is the RetroArch inside it. Not found: nothing is
        // recorded and they stay Unknown.
        let Ok(executable) =
            archivefs_core::cheat_finder::retroarch_stdin::flatpak::own_program(&facts.executable)
        else {
            return;
        };
        let run = archivefs_core::save_library::state_origin::RetroArchRun {
            executable,
            arguments: facts.arguments.clone(),
            content: facts.content_path.clone(),
            game_key: Some(game_key),
            made_with_cheats: cheats,
            launched_unix_seconds: launched,
        };
        match &self.state_recorder {
            Some(record) => record(run),
            #[cfg(not(test))]
            None => record_states_of(run, facts.profile),
            #[cfg(test)]
            None => {}
        }
    }
}

impl RetroArchLaunchState {
    /// The launch that just ended, ended by crashing (a fault signal, or the
    /// exit code a sandbox gives for one), in words. A normal close, a plain
    /// failing exit code and the player or EmuWiz stopping it are not.
    pub(crate) fn crash_words(&self) -> Option<String> {
        let report = match self.tracked.as_ref().map(|(_, stage)| stage) {
            Some(RetroArchLaunchStage::Exited { process, .. }) => process.exit_report(),
            Some(RetroArchLaunchStage::ExitedCheats { session, .. }) => {
                session.process().and_then(|process| process.exit_report())
            }
            _ => None,
        }?;
        let status = report.status.as_ref().ok()?;
        archivefs_core::launch::process_spawn::crash_words(status)
    }
}

#[cfg(test)]
impl RetroArchLaunchState {
    /// Hands each ended run to `recorder` instead of recording nothing.
    pub(crate) fn record_states_with(&mut self, recorder: StateRecorder) {
        self.state_recorder = Some(recorder);
    }

    /// Run the core-name probe through `probe` instead of re-executing the
    /// current binary (a test binary cannot serve the production probe).
    /// Read cheat sets from `root` instead of EmuWiz's default cheat cache.
    pub(crate) fn use_cheat_cache(&mut self, root: PathBuf) {
        self.cheat_cache_root = Some(root);
    }

    pub(crate) fn smoke_receipt(
        &self,
    ) -> Option<archivefs_core::launch::cheat_runtime::CheatRuntimeReceipt> {
        match self.tracked.as_ref().map(|(_, stage)| stage) {
            Some(
                RetroArchLaunchStage::RunningCheats { session, .. }
                | RetroArchLaunchStage::ExitedCheats { session, .. },
            ) => Some(session.receipt().clone()),
            _ => None,
        }
    }

    /// Tracks `request` as an in-flight launch whose worker never reports, so
    /// other views can be tested against a deterministic "already starting"
    /// state without racing a real preflight thread. Returns the sender so
    /// the caller keeps the channel open.
    pub(crate) fn track_starting_for_test(
        &mut self,
        request: &RetroArchLaunchRequest,
    ) -> mpsc::Sender<Result<LaunchedRetroArchProcess, LaunchExecutionError>> {
        let (sender, receiver) = mpsc::channel();
        self.tracked = Some((
            RetroArchLaunchKey::from_request(request),
            RetroArchLaunchStage::Starting { receiver },
        ));
        sender
    }

    pub(crate) fn use_probe(
        &mut self,
        probe: std::sync::Arc<
            dyn archivefs_core::launch::libretro_probe::ProbeLauncher + Send + Sync,
        >,
    ) {
        self.probe = Some(probe);
    }
}

impl RetroArchLaunchState {
    /// Non-blocking. Returns whether anything changed (a repaint hint).
    pub(crate) fn poll(&mut self) -> bool {
        let Some((key, stage)) = self.tracked.take() else {
            return false;
        };
        match stage {
            RetroArchLaunchStage::Starting { receiver } => match receiver.try_recv() {
                Ok(Ok(process)) => {
                    self.tracked = Some((key, RetroArchLaunchStage::running(process)));
                    true
                }
                Ok(Err(error)) => {
                    self.tracked = Some((key, RetroArchLaunchStage::Failed { error }));
                    true
                }
                Err(TryRecvError::Empty) => {
        self.tracked = Some((key, RetroArchLaunchStage::Starting { receiver }));
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.tracked = Some((
                        key,
                        RetroArchLaunchStage::Failed {
                            error: LaunchExecutionError::Spawn(LaunchSpawnError::Spawn(
                                std::io::Error::other(
                                    "the launch worker stopped without reporting a result",
                                ),
                            )),
                        },
                    ));
                    true
                }
            },
            RetroArchLaunchStage::Running { mut process, stop } => {
                if process.poll().is_some() {
                    self.record_run(&process.command_facts, false);
                    self.tracked = Some((key, RetroArchLaunchStage::exited(process, stop)));
                    true
                } else {
                    self.tracked = Some((key, RetroArchLaunchStage::Running { process, stop }));
                    false
                }
            }
            RetroArchLaunchStage::StartingCheats { receiver } => match receiver.try_recv() {
                Ok(Ok(archivefs_core::launch::cheat_runtime_retroarch::RetroArchCheatLaunch::Plain(
                    process,
                ))) => {
                    self.tracked = Some((key, RetroArchLaunchStage::running(process)));
                    true
                }
                Ok(Ok(
                    archivefs_core::launch::cheat_runtime_retroarch::RetroArchCheatLaunch::WithCheats {
                        session,
                        live,
                        ..
                    },
                )) => {
                    self.tracked = Some((
                        key,
                        RetroArchLaunchStage::RunningCheats {
                            session,
                            stop: Default::default(),
                            live,
                        },
                    ));
                    true
                }
                Ok(Err(message)) => {
                    let again = self.cheats_read_again.take().filter(|(launched, _)| {
                        (self.cheats.as_ref()).is_some_and(|now| now.same_file_as(launched))
                    });
                    match again.and_then(|(_, again)| again.try_recv().ok()) {
                        Some(Ok(choice)) => {
                            self.cheats = Some(choice);
                            self.cheats_message = Some(retroarch_cheats::READ_AGAIN.into());
                        }
                        Some(Err(why)) => {
                            self.cheats = None;
                            self.cheats_message = Some(why);
                        }
                        None => {}
                    }
                    self.tracked = Some((key, RetroArchLaunchStage::FailedCheats { message }));
                    true
                }
                Err(TryRecvError::Empty) => {
        self.tracked = Some((key, RetroArchLaunchStage::StartingCheats { receiver }));
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.tracked = Some((
                        key,
                        RetroArchLaunchStage::FailedCheats {
                            message: "RetroArch was not started: the launch worker stopped without reporting a result.".into(),
                        },
                    ));
                    true
                }
            },
            RetroArchLaunchStage::RunningCheats {
                mut session,
                stop,
                live,
            } => {
                session.poll();
                // Also once RetroArch's close cannot be proven: the launch
                // keeps waiting in the background (polled below until it
                // finishes), so only another RetroArch game waits for it.
                if session.is_finished() || session.closing_unproven() {
                    // A restart without a cheat is never started later on
                    // top of another game: dropped, and the player told.
                    if !session.is_finished() && self.restart.take().is_some() {
                        session.note(RESTART_DROPPED);
                    }
                    // Ready but never switched on is a run without cheats.
                    let used = live.as_ref().is_none_or(|live| live.used());
                    let report = session.process_mut().and_then(|p| p.poll());
                    let saves = SaveCheck::of_exit(report);
                    let failure = failure_notice::FailureNotice::of_exit(report);
                    if let Some(facts) = session.process_mut().map(|p| p.command_facts.clone()) {
                        self.record_run(&facts, used);
                    }
                    self.tracked = Some((
                        key,
                        RetroArchLaunchStage::ExitedCheats {
                            session,
                            stop,
                            saves,
                            failure,
                            used,
                        },
                    ));
                    self.finish_restart();
                    true
                } else {
                    self.tracked =
                        Some((key, RetroArchLaunchStage::RunningCheats { session, stop, live }));
                    false
                }
            }
            RetroArchLaunchStage::ExitedCheats {
                mut session,
                stop,
                saves,
                failure,
                used,
            } => {
                // A launch still waiting for its RetroArch to close: the
                // write-back and clean-up run here once the close is proven
                // (the run was recorded once, when it ended).
                let finished_now = !session.is_finished() && {
                    session.poll();
                    session.is_finished()
                };
                self.tracked = Some((
                    key,
                    RetroArchLaunchStage::ExitedCheats {
                        session,
                        stop,
                        saves,
                        failure,
                        used,
                    },
                ));
                finished_now
            }
            other @ (RetroArchLaunchStage::Exited { .. }
            | RetroArchLaunchStage::Failed { .. }
            | RetroArchLaunchStage::FailedCheats { .. }) => {
                self.tracked = Some((key, other));
                false
            }
        }
    }

    /// Whether the caller should keep repainting - a `Starting` preflight
    /// or a `Running` process can change state without any user input.
    pub(crate) fn is_active(&self) -> bool {
        matches!(
            self.tracked,
            Some((
                _,
                RetroArchLaunchStage::Starting { .. }
                    | RetroArchLaunchStage::Running { .. }
                    | RetroArchLaunchStage::StartingCheats { .. }
                    | RetroArchLaunchStage::RunningCheats { .. }
            ))
        )
    }

    /// The game whose launch is still waiting for its RetroArch to close
    /// (the player was told EmuWiz cannot tell yet), while it is: no other
    /// RetroArch game is started until then; other emulators are not held up.
    pub(crate) fn waiting_for_close(&self) -> Option<String> {
        match &self.tracked {
            // Also after the close is proven while the write-back, clean-up
            // or the copy of a kept folder is still going: a new start then
            // would drop this launch and the note of where its files are.
            Some((key, RetroArchLaunchStage::ExitedCheats { session, .. }))
                if !session.is_finished() =>
            {
                Some(key.content_path.file_stem().map_or_else(
                    || "a game".into(),
                    |name| name.to_string_lossy().into_owned(),
                ))
            }
            _ => None,
        }
    }

    /// What the Play buttons say while they are held: the waiting launch
    /// and what helps, else that RetroArch is running for another game.
    pub(crate) fn busy_hint(&self) -> String {
        let unproven = matches!(
            &self.tracked,
            Some((_, RetroArchLaunchStage::ExitedCheats { session, .. })) if session.closing_unproven()
        );
        match self.waiting_for_close() {
            Some(game) if unproven => waiting_for_close_sentence(&game),
            Some(game) => finishing_sentence(&game),
            None => RETROARCH_BUSY_HINT.into(),
        }
    }

    /// Whether another game's launch is still starting or running, so this
    /// request must not start. Phase 1 tracks one launch at a time; a second
    /// `start` would drop the first handle (never killing it) and leave an
    /// untracked RetroArch process.
    pub(crate) fn blocked_by_other_launch(&self, request: &RetroArchLaunchRequest) -> bool {
        self.waiting_for_close().is_some()
            || self.is_active()
                && self
                    .tracked
                    .as_ref()
                    .is_none_or(|(key, _)| *key != RetroArchLaunchKey::from_request(request))
    }

    /// What went wrong in words, without the particulars.
    pub(crate) fn failure_message(&self) -> Option<&'static str> {
        match &self.tracked {
            Some((_, RetroArchLaunchStage::Failed { error })) => {
                Some(launch_error_message(error).0)
            }
            _ => None,
        }
    }

    /// What this page knows about how the launch that just ended went, for
    /// the play-session record: whether the person's confirmed force-close
    /// request reached RetroArch, and the failed write RetroArch's own
    /// output proved, if any. `None` while nothing has ended.
    pub(crate) fn session_marks(
        &self,
    ) -> Option<archivefs_core::save_continuity::session::EmuWizMarks> {
        let (stop, saves) = match &self.tracked {
            Some((_, RetroArchLaunchStage::Exited { stop, saves, .. }))
            | Some((_, RetroArchLaunchStage::ExitedCheats { stop, saves, .. })) => (stop, saves),
            _ => return None,
        };
        Some(archivefs_core::save_continuity::session::EmuWizMarks {
            forced_close: stop.forced(),
            save_write_failed: match saves {
                SaveCheck::WriteFailed { headline, .. } => Some(headline.clone()),
                _ => None,
            },
        })
    }

    pub(crate) fn failure_detail(&self) -> Option<String> {
        match &self.tracked {
            // The program's own wording of what failed (for a refusal its kind and
            // reason, for a failed start the system's message), not the Rust
            // debug text of the error value.
            Some((_, RetroArchLaunchStage::Failed { error })) => {
                Some(launch_error_message(error).1)
            }
            Some((_, RetroArchLaunchStage::FailedCheats { message })) => Some(message.clone()),
            // RetroArch ended with an error that Daedalus names: the same words
            // as the Launch page, its output only under Technical details.
            Some((
                _,
                RetroArchLaunchStage::Exited {
                    process,
                    failure: Some(notice),
                    ..
                },
            )) => Some(ended_words::failure_text_with(
                &notice.plain_sentence(),
                process.exit_report(),
            )),
            Some((
                _,
                RetroArchLaunchStage::ExitedCheats {
                    session,
                    failure: Some(notice),
                    ..
                },
            )) => Some(ended_words::failure_text_with(
                &notice.plain_sentence(),
                session.process().and_then(|process| process.exit_report()),
            )),
            _ => None,
        }
    }

    pub(crate) fn start(
        &mut self,
        request: RetroArchLaunchRequest,
        playlist: Option<crate::multidisc_launch_view::PlaylistHandoff>,
    ) {
        // Visibly refused while an earlier launch waits for its RetroArch
        // to close: the page and the card say so (`waiting_for_close`).
        if self.is_active() || self.waiting_for_close().is_some() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        self.cheats_left_out = None;
        let key = RetroArchLaunchKey::from_request(&request);
        self.run_note = Some((request.expected_game_key.clone(), unix_now()));
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let filesystem = HostReadOnlyFilesystem;
            let environment = DiscoveryEnvironment::from_process_environment();
            // The storage answers first, whichever page's button this was.
            let result = crate::storage_gate::before_launch_io(&request.selected_content_path)
                .map_err(|error| {
                    archivefs_core::launch::LaunchExecutionError::Spawn(
                        archivefs_core::launch::LaunchSpawnError::Spawn(error),
                    )
                })
                .and_then(|()| {
                    archivefs_core::launch::preflight_and_launch_retroarch_with_playlist(
                        &request,
                        &filesystem,
                        &environment,
                        playlist
                            .as_ref()
                            .map(|(sets, list)| (sets.as_slice(), list)),
                    )
                });
            let _ = sender.send(result);
        });
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((key, RetroArchLaunchStage::Starting { receiver }));
    }

    /// Stage B: Play with the cheats saved for this game in EmuWiz's cheat
    /// library, those turned on already on and the others ready, through the canonical cheat launch (the person's own
    /// RetroArch settings, saves backed up first). Every refusal happens in
    /// the worker before RetroArch starts.
    pub(crate) fn start_library_cheats(&mut self, request: RetroArchLaunchRequest) {
        self.start_library(request, None);
    }

    /// Closes the running game normally, as Stop does, so it writes its own
    /// save, and starts it again without the cheat `off` (a library id). No
    /// save state is loaded or written. It is not started again when it did
    /// not close by itself. `false`: this game is not running with cheats,
    /// or is already being closed.
    pub(crate) fn restart_without(&mut self, request: &RetroArchLaunchRequest, off: &str) -> bool {
        let Some((
            key,
            RetroArchLaunchStage::RunningCheats {
                session,
                stop,
                live,
            },
        )) = self.tracked.as_mut()
        else {
            return false;
        };
        if *key != RetroArchLaunchKey::from_request(request) {
            return false;
        }
        let keep = live.as_ref().map_or_else(Vec::new, |live| {
            live.states()
                .into_iter()
                .filter(|s| s.on && !s.once && s.id != off)
                .map(|s| s.id)
                .collect()
        });
        let Some(process) = session.process_mut() else {
            return false;
        };
        if !stop.close_for_restart(process) {
            return false;
        }
        let off = off.to_string();
        self.restart = Some((
            request.clone(),
            library_cheats::RestartWithout { off, keep },
        ));
        true
    }

    /// After the game of a [`Self::restart_without`] has closed.
    fn finish_restart(&mut self) {
        let closed = match &self.tracked {
            // Not while it still waits for RetroArch to close: started then,
            // once (from `poll`).
            Some((_, RetroArchLaunchStage::ExitedCheats { session, .. }))
                if !session.is_finished() =>
            {
                None
            }
            Some((_, RetroArchLaunchStage::ExitedCheats { session, stop, .. })) => Some(
                !stop.forced()
                    && session
                        .receipt()
                        .process
                        .as_ref()
                        .and_then(|process| process.exit.as_ref())
                        .is_some_and(|exit| exit.success),
            ),
            _ => None,
        };
        if let Some(closed) = closed
            && let Some((request, restart)) = self.restart.take()
            && closed
        {
            self.start_library(request, Some(restart));
        }
    }

    fn start_library(
        &mut self,
        request: RetroArchLaunchRequest,
        restart: Option<library_cheats::RestartWithout>,
    ) {
        // Visibly refused while an earlier launch waits for its RetroArch
        // to close: the page and the card say so (`waiting_for_close`).
        if self.is_active() || self.waiting_for_close().is_some() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        let key = RetroArchLaunchKey::from_request(&request);
        let probe = self
            .probe
            .clone()
            .unwrap_or_else(retroarch_cheats::production_probe);
        let environment = self.environment.clone();
        let (sender, receiver) = mpsc::channel();
        let (note_sender, note_receiver) = mpsc::channel();
        thread::spawn(move || {
            let environment =
                environment.unwrap_or_else(DiscoveryEnvironment::from_process_environment);
            // The storage answers first, whichever page's button this was.
            let result = crate::storage_gate::before_launch(&request.selected_content_path)
                .and_then(|()| {
                    library_cheats::launch(&request, probe.as_ref(), &environment, restart.as_ref())
                })
                .map(|(launched, note)| {
                    if let Some(note) = note {
                        let _ = note_sender.send(note);
                    }
                    launched
                });
            let _ = sender.send(result);
        });
        self.cheats_left_out = Some((key.clone(), CheatsLeftOut::Waiting(note_receiver)));
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((key, RetroArchLaunchStage::StartingCheats { receiver }));
    }

    /// Launches with the user's cheat choices (Advanced view only). Without a
    /// choice for this exact request it is an ordinary launch. Every refusal
    /// happens in the worker before RetroArch starts.
    pub(crate) fn start_with_cheats(&mut self, request: RetroArchLaunchRequest) {
        // Visibly refused while an earlier launch waits for its RetroArch
        // to close: the page and the card say so (`waiting_for_close`).
        if self.is_active() || self.waiting_for_close().is_some() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        self.cheats_left_out = None;
        let Some(choice) = self
            .cheats
            .clone()
            .filter(|choice| choice.matches(&request))
        else {
            self.start(request, None);
            return;
        };
        self.start_chosen(request, choice, None);
    }

    /// Plain Play of a game whose cheat file EmuWiz wrote and left unchanged:
    /// the cheats switched on in it start on, through the same checked cheat
    /// launch. `note` is what the Play card says. Every refusal comes back as
    /// the launch's own reason, and "Play without cheats" stays one click away.
    pub(crate) fn start_installed_cheats(
        &mut self,
        request: RetroArchLaunchRequest,
        choice: retroarch_cheats::Choice,
        note: String,
    ) {
        // Visibly refused while an earlier launch waits for its RetroArch
        // to close: the page and the card say so (`waiting_for_close`).
        if self.is_active() || self.waiting_for_close().is_some() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        let key = RetroArchLaunchKey::from_request(&request);
        // Checked again in the worker, just before RetroArch starts: the game
        // and its cheat file must still be what the answer on the page was.
        let game = request.selected_content_path.clone();
        let file = choice.file.clone();
        let check: StartCheck = Box::new(move || {
            let data_dir = archivefs_core::app_dirs::data_dir()
                .map_err(|e| format!("RetroArch was not started: {e}"))?;
            match archivefs_core::patch_manager::written_cht_for_game(&game, &data_dir) {
                archivefs_core::patch_manager::WrittenCht::Ours(now) if now == file => Ok(()),
                _ => Err("RetroArch was not started: the game or its cheat file changed a moment ago, so no cheat was applied. Press Play again, or choose Play without cheats.".into()),
            }
        });
        self.start_chosen(request, choice, Some(check));
        self.cheats_left_out = Some((key, CheatsLeftOut::Known(note)));
    }

    /// Says on the card why a plain Play did not use a cheat that is switched on.
    pub(crate) fn note_not_used(&mut self, request: &RetroArchLaunchRequest, note: String) {
        let key = RetroArchLaunchKey::from_request(request);
        self.cheats_left_out = Some((key, CheatsLeftOut::Known(note)));
    }

    /// The player just said the saved cheats are for this game: why the last
    /// Play left them out is no longer true of the next one.
    pub(crate) fn forget_not_used(&mut self, content: &Path) {
        if self
            .cheats_left_out
            .as_ref()
            .is_some_and(|(key, _)| key.content_path == content)
        {
            self.cheats_left_out = None;
        }
    }

    fn start_chosen(
        &mut self,
        request: RetroArchLaunchRequest,
        choice: retroarch_cheats::Choice,
        check: Option<StartCheck>,
    ) {
        let key = RetroArchLaunchKey::from_request(&request);
        self.run_note = Some((request.expected_game_key.clone(), unix_now()));
        let probe = self
            .probe
            .clone()
            .unwrap_or_else(retroarch_cheats::production_probe);
        let environment = self.environment.clone();
        let (again, read_again) = mpsc::channel();
        self.cheats_message = None;
        self.cheats_read_again = Some((choice.clone(), read_again));
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let environment =
                environment.unwrap_or_else(DiscoveryEnvironment::from_process_environment);
            let result = crate::storage_gate::before_launch(&request.selected_content_path)
                .and_then(|()| check.map_or(Ok(()), |check| check()))
                .and_then(|()| {
                    retroarch_cheats::launch(&request, &choice, probe.as_ref(), &environment)
                });
            if (result.as_ref().err()).is_some_and(|why| why.contains(CHEAT_FILE_CHANGED)) {
                // Sent first, so it is there when the refusal is seen.
                let _ = again.send(retroarch_cheats::Choice::load(&request, &choice.file));
            }
            let _ = sender.send(result);
        });
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((key, RetroArchLaunchStage::StartingCheats { receiver }));
    }

    fn start_with_pokes(
        &mut self,
        request: RetroArchLaunchRequest,
        selected: classic_pokes::Selection,
    ) {
        // Visibly refused while an earlier launch waits for its RetroArch
        // to close: the page and the card say so (`waiting_for_close`).
        if self.is_active() || self.waiting_for_close().is_some() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        self.cheats_left_out = None;
        let key = RetroArchLaunchKey::from_request(&request);
        self.run_note = Some((request.expected_game_key.clone(), unix_now()));
        let probe = self
            .probe
            .clone()
            .unwrap_or_else(retroarch_cheats::production_probe);
        let environment = self.environment.clone();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let environment =
                environment.unwrap_or_else(DiscoveryEnvironment::from_process_environment);
            let _ = sender.send(
                crate::storage_gate::before_launch(&request.selected_content_path).and_then(|()| {
                    classic_pokes::launch(&request, &selected, probe.as_ref(), &environment)
                }),
            );
        });
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((key, RetroArchLaunchStage::StartingCheats { receiver }));
    }

    /// Cheat-specific lines for the launch tracked for `request`, if any.
    pub(crate) fn cheat_lines(&mut self, request: &RetroArchLaunchRequest) -> Vec<String> {
        let this_key = RetroArchLaunchKey::from_request(request);
        match self.tracked.as_mut() {
            Some((key, RetroArchLaunchStage::RunningCheats { session, .. }))
                if *key == this_key =>
            {
                retroarch_cheats::running_lines(session)
            }
            Some((key, RetroArchLaunchStage::ExitedCheats { session, .. })) if *key == this_key => {
                retroarch_cheats::session_summary(session)
            }
            _ => Vec::new(),
        }
    }

    /// Owner 2026-12-03: when this game's Play with cheats session is not
    /// witnessed by the save observer, why, so its saves are never silently
    /// left unrecorded as made with cheats. `None` when it is witnessed, for
    /// plain Play, and for another game's launch.
    pub(crate) fn cheat_tracking_warning_for(
        &self,
        request: &RetroArchLaunchRequest,
    ) -> Option<CheatTrackingNote> {
        let (key, _) = self.tracked.as_ref()?;
        if *key != RetroArchLaunchKey::from_request(request) {
            return None;
        }
        self.tracked_cheat_tracking_warning()
    }

    /// [`Self::cheat_tracking_warning_for`] for whichever launch is tracked.
    pub(crate) fn tracked_cheat_tracking_warning(&self) -> Option<CheatTrackingNote> {
        let (_, stage) = self.tracked.as_ref()?;
        let (session, running) = match stage {
            // Nothing to say about cheats nobody has used.
            RetroArchLaunchStage::RunningCheats { session, live, .. }
                if live.as_ref().is_none_or(|live| live.used()) =>
            {
                (session, true)
            }
            RetroArchLaunchStage::ExitedCheats {
                session,
                used: true,
                ..
            } => (session, false),
            _ => return None,
        };
        cheat_tracking_warning(session.process()?.cheat_tracking.as_ref()?, running)
    }

    /// The cheats that can be switched in this game while it runs, for the
    /// shared switches (`live_cheats`). `None` when it is not running with
    /// cheats, or they cannot be switched.
    pub(crate) fn live_cheats_for_content(
        &self,
        content: &Path,
    ) -> Option<&archivefs_core::launch::cheat_runtime_retroarch::live::LiveControls> {
        match self.tracked.as_ref()? {
            (key, RetroArchLaunchStage::RunningCheats { live, .. })
                if key.content_path == content =>
            {
                live.as_ref()
            }
            _ => None,
        }
    }

    /// Stage B: which turned-on cheats this game's last Play with cheats
    /// left out, and why. Shown while that launch is the one tracked.
    pub(crate) fn cheats_left_out_for(
        &mut self,
        request: &RetroArchLaunchRequest,
    ) -> Option<String> {
        self.cheats_left_out_for_key(&RetroArchLaunchKey::from_request(request))
    }

    /// Owner 2026-12-03: Game Details shows its game's last Play with cheats
    /// notes (cheats left out, tracking) where Play was pressed, not only on
    /// the Launch page. Nothing for another game's launch.
    pub(crate) fn cheat_notes_for_content(&mut self, content: &Path) -> Vec<CheatTrackingNote> {
        let Some(key) = self
            .tracked
            .as_ref()
            .map(|(key, _)| key)
            .filter(|key| key.content_path == content)
            .cloned()
        else {
            return Vec::new();
        };
        let left_out = self
            .cheats_left_out_for_key(&key)
            .map(|text| CheatTrackingNote {
                // "Started with 2 cheats on: …" is good news; only a cheat that
                // was left out is a warning.
                attention: !text.starts_with(installed_cheats::STARTED_WITH),
                text,
            });
        left_out
            .into_iter()
            .chain(self.tracked_cheat_tracking_warning())
            .chain(self.tracked_game_boy_bank1_notes())
            .chain(self.tracked_kept_folder_notes())
            .collect()
    }

    /// A folder the game stored files in was kept, not deleted: where it is
    /// (and, if it is still in the temporary area, that a restart empties
    /// it). Said once the launch has ended.
    fn tracked_kept_folder_notes(&self) -> Vec<CheatTrackingNote> {
        use archivefs_core::launch::cheat_runtime::is_kept_folder_note;
        let Some((_, RetroArchLaunchStage::ExitedCheats { session, .. })) = self.tracked.as_ref()
        else {
            return Vec::new();
        };
        let waiting = !session.is_finished() && session.closing_unproven();
        session
            .receipt()
            .notes
            .iter()
            .filter(|text| {
                is_kept_folder_note(text)
                    || text.as_str() == RESTART_DROPPED
                    || (waiting
                        && text.starts_with(
                            archivefs_core::launch::cheat_runtime_retroarch::RETROARCH_CLOSED_UNKNOWN,
                        ))
            })
            .map(|text| CheatTrackingNote {
                text: text.clone(),
                attention: true,
            })
            .collect()
    }

    /// Game Boy work RAM bank 1 (CALIBURN, owner 2026-12-03): whether those
    /// cheats were turned on or left off and why, and that core option
    /// changes in a session that used the launch's own options copy are not
    /// kept. Said from the start of play, while the launch is tracked.
    fn tracked_game_boy_bank1_notes(&self) -> Vec<CheatTrackingNote> {
        use archivefs_core::launch::cheat_runtime_retroarch::gb_bank1;
        let Some((_, stage)) = self.tracked.as_ref() else {
            return Vec::new();
        };
        let session = match stage {
            RetroArchLaunchStage::RunningCheats { session, .. }
            | RetroArchLaunchStage::ExitedCheats { session, .. } => session,
            _ => return Vec::new(),
        };
        session
            .receipt()
            .notes
            .iter()
            .filter_map(|text| {
                let attention = if text.starts_with(gb_bank1::LEFT_OFF_NOTE)
                    || text.starts_with(gb_bank1::MAYBE_ON_NOTE)
                    || text == gb_bank1::OPTIONS_COPY_NOTE
                {
                    true
                } else if text == gb_bank1::ON_NOTE {
                    false
                } else {
                    return None;
                };
                Some(CheatTrackingNote {
                    text: text.clone(),
                    attention,
                })
            })
            .collect()
    }

    fn cheats_left_out_for_key(&mut self, this_key: &RetroArchLaunchKey) -> Option<String> {
        let this_key = this_key.clone();
        let tracked = self.tracked.as_ref().map(|(key, _)| key);
        let (key, left_out) = self.cheats_left_out.as_mut()?;
        if *key != this_key || tracked != Some(&this_key) {
            return None;
        }
        if let CheatsLeftOut::Waiting(receiver) = left_out {
            match receiver.try_recv() {
                Ok(note) => *left_out = CheatsLeftOut::Known(note),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.cheats_left_out = None;
                    return None;
                }
            }
        }
        let started = matches!(
            self.tracked.as_ref().map(|(_, stage)| stage),
            Some(
                RetroArchLaunchStage::RunningCheats { .. }
                    | RetroArchLaunchStage::ExitedCheats { .. }
            )
        );
        match left_out {
            // "Started with …" only once RetroArch really did.
            CheatsLeftOut::Known(note)
                if !started && note.starts_with(installed_cheats::STARTED_WITH) =>
            {
                None
            }
            CheatsLeftOut::Known(note) => Some(note.clone()),
            CheatsLeftOut::Waiting(_) => None,
        }
    }

    pub(crate) fn display_for(
        &mut self,
        request: &RetroArchLaunchRequest,
    ) -> RetroArchLaunchDisplay {
        let this_key = RetroArchLaunchKey::from_request(request);
        match self.tracked.as_mut() {
            Some((key, stage)) if *key == this_key => match stage {
                RetroArchLaunchStage::Starting { .. } => RetroArchLaunchDisplay::Starting,
                RetroArchLaunchStage::Running { process, .. } => {
                    RetroArchLaunchDisplay::Running { pid: process.pid }
                }
                RetroArchLaunchStage::Exited {
                    process,
                    stop,
                    saves,
                    failure,
                } => {
                    let report: &LaunchExitReport = process
                        .poll()
                        .expect("Exited stage always has a cached exit report");
                    let success = matches!(&report.status, Ok(status) if status.success());
                    let status_detail = match &report.status {
                        Ok(status) => format!("{status}"),
                        Err(error) => format!("wait() failed: {error}"),
                    };
                    let stderr_tail = ((!success || saves.is_problem())
                        && !report.stderr.is_empty())
                    .then(|| shown_output_tail(&report.stderr));
                    if success && !saves.is_problem() {
                        // Nothing a launch that ended well printed is held
                        // once it has been seen to end well. The save check
                        // was taken from it when the exit was seen.
                        process.discard_captured_output();
                    }
                    RetroArchLaunchDisplay::Exited {
                        success,
                        status_detail,
                        stderr_tail,
                        stop_outcome: stop.outcome(),
                        forced_stop: stop.forced(),
                        saves: saves.clone(),
                        failure: failure.clone(),
                    }
                }
                RetroArchLaunchStage::Failed { error } => {
                    let (message, detail) = launch_error_message(error);
                    RetroArchLaunchDisplay::Failed { message, detail }
                }
                RetroArchLaunchStage::StartingCheats { .. } => RetroArchLaunchDisplay::Starting,
                RetroArchLaunchStage::RunningCheats { session, .. } => {
                    RetroArchLaunchDisplay::Running {
                        pid: session.process().map_or(0, |p| p.pid),
                    }
                }
                RetroArchLaunchStage::ExitedCheats {
                    session,
                    stop,
                    saves,
                    failure,
                    ..
                } => {
                    // `poll` on an exited process returns its cached report, so
                    // calling it every frame is cheap and idempotent.
                    let exit = session
                        .receipt()
                        .process
                        .as_ref()
                        .and_then(|p| p.exit.clone());
                    let success = exit.as_ref().is_some_and(|e| e.success);
                    let status_detail = match &exit {
                        Some(archivefs_core::launch::cheat_runtime::ExitSummary {
                            code: Some(code),
                            ..
                        }) => format!("exit code {code}"),
                        Some(_) => "ended without an exit code".to_string(),
                        None => "status unknown".to_string(),
                    };
                    let stderr_tail = (!success || saves.is_problem())
                        .then(|| {
                            session
                                .process_mut()
                                .and_then(|p| p.poll())
                                .filter(|report| !report.stderr.is_empty())
                                .map(|report| shown_output_tail(&report.stderr))
                        })
                        .flatten();
                    if success
                        && !saves.is_problem()
                        && let Some(process) = session.process_mut()
                    {
                        process.discard_captured_output();
                    }
                    RetroArchLaunchDisplay::Exited {
                        success,
                        status_detail,
                        stderr_tail,
                        stop_outcome: stop.outcome(),
                        forced_stop: stop.forced(),
                        saves: saves.clone(),
                        failure: failure.clone(),
                    }
                }
                RetroArchLaunchStage::FailedCheats { message } => RetroArchLaunchDisplay::Failed {
                    message: "RetroArch was not started.",
                    detail: message.clone(),
                },
            },
            _ => RetroArchLaunchDisplay::Idle,
        }
    }
}

// ---------------------------------------------------------------------------
// Launch Dolphin state
// ---------------------------------------------------------------------------

/// Identifies exactly which candidate a tracked Dolphin launch belongs to -
/// the selected content path plus the exact requested Dolphin profile id.
/// Compared against the candidate currently being rendered so a result for
/// one selection is never displayed as belonging to a different one - the
/// same reasoning as [`RetroArchLaunchKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct DolphinLaunchKey {
    content_path: PathBuf,
    profile_id: String,
}

impl DolphinLaunchKey {
    fn from_request(request: &DolphinLaunchRequest) -> Self {
        Self {
            content_path: request.selected_content_path.clone(),
            profile_id: request.profile_id.clone(),
        }
    }
}

enum DolphinLaunchStage {
    Starting {
        receiver: Receiver<Result<LaunchedDolphinProcess, DolphinLaunchExecutionError>>,
    },
    Running {
        process: LaunchedDolphinProcess,
        stop: dolphin_stop::StopControl,
    },
    Exited {
        process: LaunchedDolphinProcess,
        stop: dolphin_stop::StopControl,
    },
    Failed {
        error: DolphinLaunchExecutionError,
    },
}

/// A very small sibling of [`RetroArchLaunchState`] rather than a shared
/// generic tracker - the two processes/errors/requests are distinct core
/// types with no shared trait today, and genericizing this over both would
/// add real risk to the already-working RetroArch path for no benefit this
/// phase needs. Same "tracks at most one launch, reaped regardless of the
/// currently rendered selection" contract as [`RetroArchLaunchState`] - see
/// its own doc comment.
#[derive(Default)]
pub(crate) struct DolphinLaunchState {
    tracked: Option<(DolphinLaunchKey, DolphinLaunchStage)>,
    /// The one-time choice this start was made with, if any.
    claim: Option<launch_choice::UseClaim>,
    /// What a button offers its start (see [`launch_choice::ClaimedStart`]).
    offer: Option<launch_choice::UseClaim>,
}

impl DolphinLaunchState {
    /// Non-blocking. Returns whether anything changed (a repaint hint).
    pub(crate) fn poll(&mut self) -> bool {
        let Some((key, stage)) = self.tracked.take() else {
            return false;
        };
        match stage {
            DolphinLaunchStage::Starting { receiver } => match receiver.try_recv() {
                Ok(Ok(process)) => {
                    self.tracked = Some((
                        key,
                        DolphinLaunchStage::Running {
                            process,
                            stop: Default::default(),
                        },
                    ));
                    true
                }
                Ok(Err(error)) => {
                    self.tracked = Some((key, DolphinLaunchStage::Failed { error }));
                    true
                }
                Err(TryRecvError::Empty) => {
                    self.tracked = Some((key, DolphinLaunchStage::Starting { receiver }));
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.tracked = Some((
                        key,
                        DolphinLaunchStage::Failed {
                            error: DolphinLaunchExecutionError::Spawn(
                                DolphinLaunchSpawnError::Spawn(std::io::Error::other(
                                    "the launch worker stopped without reporting a result",
                                )),
                            ),
                        },
                    ));
                    true
                }
            },
            DolphinLaunchStage::Running { mut process, stop } => {
                if process.poll().is_some() {
                    self.tracked = Some((key, DolphinLaunchStage::Exited { process, stop }));
                    true
                } else {
                    self.tracked = Some((key, DolphinLaunchStage::Running { process, stop }));
                    false
                }
            }
            other @ (DolphinLaunchStage::Exited { .. } | DolphinLaunchStage::Failed { .. }) => {
                self.tracked = Some((key, other));
                false
            }
        }
    }

    /// Whether the caller should keep repainting - a `Starting` preflight
    /// or a `Running` process can change state without any user input.
    pub(crate) fn is_active(&self) -> bool {
        matches!(
            self.tracked,
            Some((
                _,
                DolphinLaunchStage::Starting { .. } | DolphinLaunchStage::Running { .. }
            ))
        )
    }

    /// What went wrong in words, without the particulars.
    pub(crate) fn failure_message(&self) -> Option<&'static str> {
        match &self.tracked {
            Some((_, DolphinLaunchStage::Failed { error })) => {
                Some(dolphin_launch_error_message(error).0)
            }
            _ => None,
        }
    }

    pub(crate) fn failure_detail(&self) -> Option<String> {
        match &self.tracked {
            Some((_, DolphinLaunchStage::Failed { error })) => Some(ended_words::with_detail(
                dolphin_launch_error_message(error).0,
                &format!("{error:?}"),
            )),
            // Dolphin ended almost at once with an error: said in plain words,
            // what it printed only in the technical part.
            Some((_, DolphinLaunchStage::Exited { process, .. })) => process
                .stopped_early_report()
                .and_then(|report| exit_failure_text("Dolphin", report)),
            _ => None,
        }
    }

    /// Re-derives the Dolphin discovery roots fresh from the environment
    /// inside the background thread (never the roots captured at button-
    /// render time) - the same "never trust cached readiness as execution
    /// authority" reasoning [`preflight_dolphin_launch`] itself documents.
    /// A `HOME`-unavailable failure has no dedicated
    /// [`DolphinLaunchPreflightErrorKind`] (roots are a precondition
    /// `preflight_dolphin_launch` never constructs itself), so it is
    /// reported through the same `Spawn` bucket the disconnected-worker
    /// case above already uses.
    fn start(&mut self, request: DolphinLaunchRequest) {
        let key = DolphinLaunchKey::from_request(&request);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            // The storage answers first, whichever page's button this was.
            let roots = crate::storage_gate::before_launch_io(&request.selected_content_path)
                .and_then(|()| {
                    DolphinLocalDiscoveryRoots::from_environment()
                        .map(|mut roots| {
                            // GUI tests never read the saved choices.
                            roots.follow_choice = !cfg!(test);
                            roots
                        })
                        .map_err(|error| std::io::Error::other(error.to_string()))
                });
            let result = match roots {
                Ok(roots) => preflight_and_launch_dolphin(&request, &roots),
                Err(error) => Err(DolphinLaunchExecutionError::Spawn(
                    DolphinLaunchSpawnError::Spawn(error),
                )),
            };
            let _ = sender.send(result);
        });
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((key, DolphinLaunchStage::Starting { receiver }));
    }
}

// ---------------------------------------------------------------------------
// Launch PCSX2 state
// ---------------------------------------------------------------------------

/// Identifies exactly which candidate a tracked PCSX2 launch belongs to -
/// the selected content path plus the exact requested PCSX2 profile id.
/// Same reasoning as [`DolphinLaunchKey`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pcsx2LaunchKey {
    content_path: PathBuf,
    profile_id: String,
}

impl Pcsx2LaunchKey {
    fn from_request(request: &Pcsx2LaunchRequest) -> Self {
        Self {
            content_path: request.selected_content_path.clone(),
            profile_id: request.profile_id.clone(),
        }
    }
}

enum Pcsx2LaunchStage {
    Starting {
        receiver: Receiver<Result<LaunchedPcsx2Process, Pcsx2LaunchExecutionError>>,
    },
    Running {
        process: LaunchedPcsx2Process,
    },
    Exited {
        process: LaunchedPcsx2Process,
    },
    Failed {
        error: Pcsx2LaunchExecutionError,
    },
}

/// A small sibling of [`DolphinLaunchState`] - same "tracks at most one
/// launch, reaped regardless of the currently rendered selection" contract,
/// same reasoning for staying a distinct, non-generic tracker rather than
/// unifying all three emulators' launch state into one generic type.
#[derive(Default)]
pub(crate) struct Pcsx2LaunchState {
    tracked: Option<(Pcsx2LaunchKey, Pcsx2LaunchStage)>,
    /// The one-time choice this start was made with, if any.
    claim: Option<launch_choice::UseClaim>,
    /// What a button offers its start (see [`launch_choice::ClaimedStart`]).
    offer: Option<launch_choice::UseClaim>,
    #[cfg(target_os = "linux")]
    cheats: pcsx2_cheats::State,
}

impl Pcsx2LaunchState {
    /// Non-blocking. Returns whether anything changed (a repaint hint).
    pub(crate) fn poll(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        let changed = self.cheats.poll();
        #[cfg(not(target_os = "linux"))]
        let changed = false;
        let Some((key, stage)) = self.tracked.take() else {
            return changed;
        };
        let ordinary_changed = match stage {
            Pcsx2LaunchStage::Starting { receiver } => match receiver.try_recv() {
                Ok(Ok(process)) => {
                    self.tracked = Some((key, Pcsx2LaunchStage::Running { process }));
                    true
                }
                Ok(Err(error)) => {
                    self.tracked = Some((key, Pcsx2LaunchStage::Failed { error }));
                    true
                }
                Err(TryRecvError::Empty) => {
                    self.tracked = Some((key, Pcsx2LaunchStage::Starting { receiver }));
                    false
                }
                Err(TryRecvError::Disconnected) => {
                    self.tracked = Some((
                        key,
                        Pcsx2LaunchStage::Failed {
                            error: Pcsx2LaunchExecutionError::Spawn(Pcsx2LaunchSpawnError::Spawn(
                                std::io::Error::other(
                                    "the launch worker stopped without reporting a result",
                                ),
                            )),
                        },
                    ));
                    true
                }
            },
            Pcsx2LaunchStage::Running { mut process } => {
                if process.poll().is_some() {
                    self.tracked = Some((key, Pcsx2LaunchStage::Exited { process }));
                    true
                } else {
                    self.tracked = Some((key, Pcsx2LaunchStage::Running { process }));
                    false
                }
            }
            other @ (Pcsx2LaunchStage::Exited { .. } | Pcsx2LaunchStage::Failed { .. }) => {
                self.tracked = Some((key, other));
                false
            }
        };
        changed || ordinary_changed
    }

    /// Whether the caller should keep repainting - a `Starting` preflight
    /// or a `Running` process can change state without any user input.
    pub(crate) fn is_active(&self) -> bool {
        #[cfg(target_os = "linux")]
        if self.cheats.is_active() {
            return true;
        }
        matches!(
            self.tracked,
            Some((
                _,
                Pcsx2LaunchStage::Starting { .. } | Pcsx2LaunchStage::Running { .. }
            ))
        )
    }

    /// What went wrong in words, without the particulars.
    pub(crate) fn failure_message(&self) -> Option<&'static str> {
        // What is told then is what the cheats said.
        #[cfg(target_os = "linux")]
        if self.cheats.failure_detail().is_some() {
            return None;
        }
        match &self.tracked {
            Some((_, Pcsx2LaunchStage::Failed { error })) => {
                Some(pcsx2_launch_error_message(error).0)
            }
            _ => None,
        }
    }

    pub(crate) fn failure_detail(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        if let Some(detail) = self.cheats.failure_detail() {
            return Some(detail);
        }
        match &self.tracked {
            Some((_, Pcsx2LaunchStage::Failed { error })) => Some(ended_words::with_detail(
                pcsx2_launch_error_message(error).0,
                &format!("{error:?}"),
            )),
            Some((_, Pcsx2LaunchStage::Exited { process })) => process
                .stopped_early_report()
                .and_then(|report| exit_failure_text("PCSX2", report)),
            _ => None,
        }
    }

    /// Play with the cheats turned on for this disc in Game Details.
    pub(crate) fn start_library_cheats(
        &mut self,
        request: &Pcsx2LaunchRequest,
        evidence: &[FirmwareIdentityRecord],
    ) {
        if self.is_active() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        // The cheat start has its own state: this start takes the claim
        // offered for it, and the plain start's old stage no longer counts.
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = None;
        #[cfg(target_os = "linux")]
        self.cheats.start_library(request, evidence);
        #[cfg(not(target_os = "linux"))]
        let _ = (request, evidence);
    }

    /// Re-derives the PCSX2 discovery roots fresh from the environment
    /// inside the background thread (never the roots captured at button-
    /// render time) - the same "never trust cached readiness as execution
    /// authority" reasoning as [`DolphinLaunchState::start`]. `evidence` is
    /// the already-loaded PS2 firmware evidence snapshot (see
    /// `main.rs`'s `Pcsx2FirmwareEvidenceState`) - core's own preflight
    /// still re-hashes the actual BIOS file fresh against it at this exact
    /// moment, so a stale on-disk BIOS is never silently accepted; only the
    /// evidence *records themselves* are not re-parsed from the DAT source
    /// on every click, the same way this whole panel does not re-scan
    /// RetroArch/Dolphin/PCSX2 profiles on every click either.
    fn start(&mut self, request: Pcsx2LaunchRequest, evidence: Vec<FirmwareIdentityRecord>) {
        if self.is_active() {
            // A refused start leaves no offered claim behind for a later one.
            launch_choice::ClaimedStart::drop_offer(self);
            return;
        }
        #[cfg(target_os = "linux")]
        self.cheats.plain_start();
        let key = Pcsx2LaunchKey::from_request(&request);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            // The storage answers first, whichever page's button this was.
            let roots = crate::storage_gate::before_launch_io(&request.selected_content_path)
                .and_then(|()| {
                    Pcsx2ProfileDiscoveryRoots::from_environment()
                        .map_err(|error| std::io::Error::other(error.to_string()))
                });
            let result = match roots {
                Ok(roots) => preflight_and_launch_pcsx2(&request, &roots, &evidence),
                Err(error) => Err(Pcsx2LaunchExecutionError::Spawn(
                    Pcsx2LaunchSpawnError::Spawn(error),
                )),
            };
            let _ = sender.send(result);
        });
        launch_choice::ClaimedStart::adopt_offer(self);
        self.tracked = Some((key, Pcsx2LaunchStage::Starting { receiver }));
    }
}

/// Whether `path` has a directly launchable Dolphin disc-image extension
/// (case-insensitive). Kept as a
/// small local re-derivation rather than reaching into
/// `archivefs_core::launch::dolphin_command`'s private extension check: this
/// is only ever used to decide whether to *show* the button, never to
/// authorize a launch - core's own preflight re-checks this independently
/// and is the only thing that can actually refuse a launch on this basis.
fn is_direct_dolphin_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["iso", "gcm", "rvz", "ciso", "wbfs"]
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
}

fn is_wbfs(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("wbfs"))
}

/// The single eligibility rule for the "Launch Dolphin" button, and the
/// exact facts sent to core when it is clicked - one function so the button
/// can never show for a request core's own preflight would refuse. `Some`
/// only when every current Dolphin Phase-2 condition holds:
/// [`LaunchTarget::Standalone`] for adapter id `"dolphin"`, the resolved
/// plan platform is `GameCube` or `Wii`,
/// strictly [`LaunchReadiness::Ready`], direct loose/plain content
/// ([`LaunchContainerKind::PlainFile`], `requires_mount == false`, a direct
/// Dolphin extension), no blockers, no warnings, the named profile is
/// still present in `context.discovery`, and
/// [`resolve_dolphin_native_launch_binding`] proves a real launch binding
/// for it right now (this is what actually excludes Flatpak/AppImage/
/// portable Dolphin installs and any other binding-refusing state - see its
/// own doc comment - never re-derived or guessed here).
fn dolphin_launch_request(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    context: &DolphinLaunchContext,
) -> Option<DolphinLaunchRequest> {
    let (Some(platform_id), Some(game_key)) = (&plan.platform_id, &plan.game_key) else {
        return None;
    };
    if platform_id != DOLPHIN_SUPPORTED_PLATFORM_ID && platform_id != "Wii" {
        return None;
    }
    if candidate.readiness != LaunchReadiness::Ready {
        return None;
    }
    if !candidate.blockers.is_empty() || !candidate.warnings.is_empty() {
        return None;
    }
    if candidate.content.requires_mount {
        return None;
    }
    if candidate.content.container != Some(LaunchContainerKind::PlainFile) {
        return None;
    }
    let content_path = candidate.content.resolved_path.clone()?;
    if !is_direct_dolphin_extension(&content_path) {
        return None;
    }
    if is_wbfs(&content_path) && platform_id != "Wii" {
        return None;
    }
    let LaunchTarget::Standalone {
        adapter_id,
        profile_id,
        ..
    } = &candidate.target
    else {
        return None;
    };
    if *adapter_id != "dolphin" {
        return None;
    }
    let profile = context
        .discovery
        .profiles
        .iter()
        .find(|profile| &profile.profile_id == profile_id)?;
    let binding = resolve_dolphin_native_launch_binding(profile, &context.roots).ok()?;
    Some(dolphin_launch_request_from_binding(
        profile.profile_id.clone(),
        game_key.clone(),
        content_path,
        binding,
    ))
}

/// The pure fact-carrying step of [`dolphin_launch_request`], split out so
/// it can be exercised directly against a hand-built
/// [`archivefs_core::patch_manager::DolphinNativeLaunchBinding`] without a
/// real filesystem fixture: proof that this module only ever *copies*
/// `binding.executable`/`binding.user_directory_mode` into the request's
/// facts, never reconstructs, reinterprets, or turns either into an argv
/// string (`-u`/`-e`) itself.
fn dolphin_launch_request_from_binding(
    profile_id: String,
    expected_game_id: String,
    selected_content_path: PathBuf,
    binding: archivefs_core::patch_manager::DolphinNativeLaunchBinding,
) -> DolphinLaunchRequest {
    DolphinLaunchRequest {
        selected_content_path,
        expected_game_id,
        profile_id,
        expected_executable: binding.executable,
        expected_user_directory_mode: binding.user_directory_mode,
    }
}

/// Translates a core Dolphin launch error into a short player-facing
/// message - the same reasoning as [`launch_error_message`].
fn dolphin_launch_error_message(error: &DolphinLaunchExecutionError) -> (&'static str, String) {
    match error {
        DolphinLaunchExecutionError::Preflight(preflight) => {
            let message = match preflight.kind {
                DolphinLaunchPreflightErrorKind::ContentNotFound
                | DolphinLaunchPreflightErrorKind::ContentIsSymlink
                | DolphinLaunchPreflightErrorKind::ContentNotRegularFile
                | DolphinLaunchPreflightErrorKind::ContentChangedBeforeSpawn => {
                    "This game's file is no longer available where it was last seen."
                }
                DolphinLaunchPreflightErrorKind::ContentRequiresMount => {
                    "This game's content needs to be mounted before it can launch."
                }
                DolphinLaunchPreflightErrorKind::ContentFormatUnsupported => {
                    "Dolphin can be launched here only from a direct .iso, .gcm, .rvz or .ciso \
                     disc file (or .wbfs for Wii). NKit and archived files are refused."
                }
                DolphinLaunchPreflightErrorKind::IdentityUnresolved
                | DolphinLaunchPreflightErrorKind::IdentityMismatch => {
                    "This game's identity changed since it was last checked."
                }
                DolphinLaunchPreflightErrorKind::ProfileNotFound
                | DolphinLaunchPreflightErrorKind::BindingUnavailable
                | DolphinLaunchPreflightErrorKind::BindingDrift => {
                    "The selected Dolphin installation is no longer available the way it was \
                     last checked."
                }
                DolphinLaunchPreflightErrorKind::RequestedCandidateNotFound
                | DolphinLaunchPreflightErrorKind::CandidateNotReady
                | DolphinLaunchPreflightErrorKind::CandidateContentUnsupported => {
                    "This launch option changed since it was last checked - re-check readiness \
                     and try again."
                }
                DolphinLaunchPreflightErrorKind::CommandBlocked
                | DolphinLaunchPreflightErrorKind::CommandMissing
                | DolphinLaunchPreflightErrorKind::ExecutableMissing
                | DolphinLaunchPreflightErrorKind::ExecutableUnsafe
                | DolphinLaunchPreflightErrorKind::ExecutableNotExecutable
                | DolphinLaunchPreflightErrorKind::ExplicitRootInvalid => {
                    "Dolphin is no longer available where it was last found."
                }
                DolphinLaunchPreflightErrorKind::ContentPathNotAbsolute => {
                    "This game's file path is invalid."
                }
            };
            (
                message,
                format!("{:?}: {}", preflight.kind, preflight.detail),
            )
        }
        DolphinLaunchExecutionError::Spawn(DolphinLaunchSpawnError::Spawn(io_error)) => {
            ("Dolphin failed to launch.", io_error.to_string())
        }
    }
}

/// Whether `path`'s extension is `.iso` (case-insensitive) - the only
/// direct PS2 content this native launch slice supports (no CHD yet). Same
/// reasoning as [`is_direct_dolphin_extension`]: only ever decides whether
/// to *show* the button, never authorizes a launch.
fn is_direct_ps2_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("iso"))
}

/// The single eligibility rule for the "Launch PCSX2" button, and the exact
/// facts sent to core when it is clicked - one function so the button can
/// never show for a request core's own preflight would refuse. `Some` only
/// when every current PCSX2 first-slice condition holds:
/// [`LaunchTarget::Standalone`] for adapter id `"pcsx2"`, the resolved plan
/// platform is exactly [`PCSX2_SUPPORTED_PLATFORM_ID`] (`"PS2"`), a verified
/// PS2 serial actually exists for this game (never just any resolved
/// `game_key`, which may instead be a verified executable CRC - see
/// [`Pcsx2LaunchContext::verified_ps2_serial`]), strictly
/// [`LaunchReadiness::Ready`] with [`FirmwareReadiness::Verified`], direct loose/plain content
/// ([`LaunchContainerKind::PlainFile`], `requires_mount == false`, a `.iso`
/// extension), no blockers, no warnings, the named profile is still present
/// in `context.discovery`, and [`resolve_pcsx2_native_launch_binding`]
/// proves a real launch binding for it right now - the same reasoning as
/// [`dolphin_launch_request`], plus the additional PS2-serial requirement
/// core's own [`Pcsx2LaunchRequest`] needs that Dolphin's does not.
///
/// This function deliberately does not re-check firmware/BIOS verification
/// itself: `candidate.readiness`/`candidate.firmware` already reflect
/// whatever [`archivefs_core::launch::build_launch_plan`] computed from the
/// same `context.firmware_evidence` this function hands to the request, so
/// a candidate whose BIOS is not genuinely `Verified` is already `Blocked`
/// or `ReadyWithWarnings`, never `Ready` - see
/// `main.rs`'s `build_launch_readiness_input` for where that projection
/// happens.
fn pcsx2_launch_request(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    context: &Pcsx2LaunchContext,
) -> Option<Pcsx2LaunchRequest> {
    let (Some(platform_id), Some(_game_key)) = (&plan.platform_id, &plan.game_key) else {
        return None;
    };
    if platform_id != PCSX2_SUPPORTED_PLATFORM_ID {
        return None;
    }
    let verified_ps2_serial = context.verified_ps2_serial.clone()?;
    // Verified BIOS and a clean candidate, or PCSX2 choosing a BIOS itself:
    // then the one note is exactly that, never a verified BIOS.
    let chooses = candidate.readiness == LaunchReadiness::ReadyWithWarnings
        && candidate.firmware == FirmwareReadiness::EmulatorChooses
        && !candidate.warnings.is_empty()
        && candidate
            .warnings
            .iter()
            .all(|warning| warning.kind == LaunchWarningKind::Pcsx2ChoosesBios);
    if !chooses {
        if candidate.readiness != LaunchReadiness::Ready {
            return None;
        }
        if candidate.firmware != FirmwareReadiness::Verified {
            return None;
        }
        if !candidate.warnings.is_empty() {
            return None;
        }
    }
    if !candidate.blockers.is_empty() {
        return None;
    }
    if candidate.content.requires_mount {
        return None;
    }
    if candidate.content.container != Some(LaunchContainerKind::PlainFile) {
        return None;
    }
    let content_path = candidate.content.resolved_path.clone()?;
    if !is_direct_ps2_extension(&content_path) {
        return None;
    }
    let LaunchTarget::Standalone {
        adapter_id,
        profile_id,
        ..
    } = &candidate.target
    else {
        return None;
    };
    if *adapter_id != "pcsx2" {
        return None;
    }
    let profile = context
        .discovery
        .profiles
        .iter()
        .find(|profile| &profile.profile_id == profile_id)?;
    let binding = resolve_pcsx2_native_launch_binding(profile, &context.roots).ok()?;
    Some(Pcsx2LaunchRequest {
        selected_content_path: content_path,
        expected_platform_id: platform_id.clone(),
        expected_game_key: verified_ps2_serial.clone(),
        expected_ps2_serial: verified_ps2_serial,
        profile_id: profile.profile_id.clone(),
        expected_executable: binding.executable,
        expected_user_directory_mode: binding.user_directory_mode,
        expected_installation: binding.installation,
        expected_firmware: if chooses {
            Pcsx2ExpectedFirmware::EmulatorChooses
        } else {
            Pcsx2ExpectedFirmware::Verified
        },
    })
}

/// Translates a core PCSX2 launch error into a short player-facing message -
/// the same reasoning as [`dolphin_launch_error_message`]. Core's own
/// [`Pcsx2LaunchPreflightErrorKind::CandidateNotReady`]/
/// `CandidateContentUnsupported`/`RequestedCandidateNotFound` cover *every*
/// readiness regression at click time - including the BIOS having stopped
/// verifying since the panel was last drawn - as one coarse bucket; core
/// does not report a separate "BIOS specifically regressed" kind, so this
/// function is honest about that rather than fabricating a BIOS-specific
/// message it cannot actually prove.
fn pcsx2_launch_error_message(error: &Pcsx2LaunchExecutionError) -> (&'static str, String) {
    match error {
        Pcsx2LaunchExecutionError::Preflight(preflight) => {
            let message = match preflight.kind {
                Pcsx2LaunchPreflightErrorKind::ContentNotFound
                | Pcsx2LaunchPreflightErrorKind::ContentIsSymlink
                | Pcsx2LaunchPreflightErrorKind::ContentNotRegularFile
                | Pcsx2LaunchPreflightErrorKind::ContentChangedBeforeSpawn => {
                    "Game file changed since readiness was checked."
                }
                Pcsx2LaunchPreflightErrorKind::ContentRequiresMount => {
                    "This game's content needs to be mounted before it can launch."
                }
                Pcsx2LaunchPreflightErrorKind::ContentFormatUnsupported => {
                    "Only a direct PS2 .iso file can be launched here."
                }
                Pcsx2LaunchPreflightErrorKind::IdentityUnresolved
                | Pcsx2LaunchPreflightErrorKind::IdentityMismatch
                | Pcsx2LaunchPreflightErrorKind::Ps2SerialUnavailable
                | Pcsx2LaunchPreflightErrorKind::Ps2SerialMismatch => {
                    "Game identity changed; refresh readiness."
                }
                Pcsx2LaunchPreflightErrorKind::DiscoveryFailed
                | Pcsx2LaunchPreflightErrorKind::ProfileNotFound
                | Pcsx2LaunchPreflightErrorKind::BindingUnavailable
                | Pcsx2LaunchPreflightErrorKind::BindingDrift => {
                    "PCSX2 installation changed; refresh readiness."
                }
                Pcsx2LaunchPreflightErrorKind::FirmwareChanged => {
                    "The PS2 BIOS changed since you looked: PCSX2 would now choose one itself. Check the BIOS, then press Play again."
                }
                Pcsx2LaunchPreflightErrorKind::RequestedCandidateNotFound
                | Pcsx2LaunchPreflightErrorKind::CandidateNotReady
                | Pcsx2LaunchPreflightErrorKind::CandidateContentUnsupported => {
                    "PCSX2 is no longer ready to launch - re-check readiness and try again."
                }
                Pcsx2LaunchPreflightErrorKind::CommandBlocked
                | Pcsx2LaunchPreflightErrorKind::CommandMissing
                | Pcsx2LaunchPreflightErrorKind::ExecutableMissing
                | Pcsx2LaunchPreflightErrorKind::ExecutableUnsafe
                | Pcsx2LaunchPreflightErrorKind::ExecutableNotExecutable
                | Pcsx2LaunchPreflightErrorKind::DataPathRootInvalid => {
                    "PCSX2 executable is no longer available."
                }
                Pcsx2LaunchPreflightErrorKind::ContentPathNotAbsolute => {
                    "This game's file path is invalid."
                }
            };
            (
                message,
                format!("{:?}: {}", preflight.kind, preflight.detail),
            )
        }
        Pcsx2LaunchExecutionError::Spawn(Pcsx2LaunchSpawnError::Spawn(io_error)) => {
            ("PCSX2 failed to launch.", io_error.to_string())
        }
    }
}

/// The single eligibility rule for the "Launch RetroArch" button, and the
/// exact facts sent to core when it is clicked - one function so the button
/// can never show for a request core's own preflight would refuse. `Some`
/// only when every Phase-1 condition holds: [`LaunchTarget::RetroArchCore`],
/// [`ProfileKind::Native`] or an exact, verified RetroArch
/// [`ProfileKind::AppImage`], [`LaunchReadiness::Ready`] with no warnings, or
/// `ReadyWithWarnings` carrying ONLY the allow-listed unverified-firmware
/// warning (see `LaunchCandidate::retroarch_play_eligible`), direct
/// loose/plain content ([`LaunchContainerKind::PlainFile`],
/// `requires_mount == false`), no blockers, and a resolved plan-level
/// platform/game key.
/// The single multi-disc decision for a candidate, used by Preview, Launch and
/// Game Details alike. Only DuckStation and RetroArch can receive a playlist.
pub(crate) fn multidisc_decision(
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
) -> archivefs_core::launch::MultiDiscLaunch {
    multidisc_decision_with(candidate, retroarch, duckstation, None)
}

/// [`multidisc_decision`] with an explicit media-set context for emulators
/// other than RetroArch and DuckStation (which carry their own). Those other
/// emulators never receive a playlist; the decision only explains that.
pub(crate) fn multidisc_decision_with(
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
    fallback: Option<&crate::multidisc_launch_view::MultiDiscLaunchContext>,
) -> archivefs_core::launch::MultiDiscLaunch {
    use archivefs_core::launch::MultiDiscLaunch;
    match &candidate.target {
        LaunchTarget::RetroArchCore {
            profile, core_stem, ..
        } => {
            let Some(context) = retroarch else {
                return MultiDiscLaunch::NotMultiDisc;
            };
            let Some(multidisc) = &context.multidisc else {
                return MultiDiscLaunch::NotMultiDisc;
            };
            multidisc.decide(
                candidate,
                context.core_extensions(*profile, core_stem),
                false,
            )
        }
        LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } if *adapter_id == "duckstation" => {
            let Some(context) = duckstation else {
                return MultiDiscLaunch::NotMultiDisc;
            };
            let Some(multidisc) = &context.multidisc else {
                return MultiDiscLaunch::NotMultiDisc;
            };
            let sandboxed = context
                .discovery
                .profiles
                .iter()
                .find(|profile| &profile.profile_id == profile_id)
                .and_then(|profile| {
                    archivefs_core::patch_manager::resolve_duckstation_native_launch_binding(
                        profile,
                        &context.roots,
                    )
                    .ok()
                })
                .is_none_or(|binding| {
                    binding.installation.kind()
                        == archivefs_core::launch::installation::InstallationKind::Flatpak
                });
            multidisc.decide(candidate, None, sandboxed)
        }
        _ => {
            let multidisc = fallback
                .or_else(|| retroarch.and_then(|context| context.multidisc.as_ref()))
                .or_else(|| duckstation.and_then(|context| context.multidisc.as_ref()));
            match multidisc {
                Some(multidisc) => multidisc.decide(candidate, None, false),
                None => MultiDiscLaunch::NotMultiDisc,
            }
        }
    }
}

pub(crate) fn retroarch_playlist(
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
) -> Option<crate::multidisc_launch_view::PlaylistHandoff> {
    let decision = multidisc_decision(candidate, retroarch, None);
    retroarch?.multidisc.as_ref()?.handoff(&decision)
}

/// What a plain launch of `request` would hand RetroArch: see
/// [`retroarch_cheats::bezel_identity`]. Starts a probe child; call it from a
/// worker thread.
pub(crate) fn retroarch_bezel_identity(
    request: &RetroArchLaunchRequest,
) -> Result<RetroArchBezelLaunch, String> {
    retroarch_cheats::bezel_identity(request)
}

/// The RetroArch install a plain launch uses, as far as a per-game bezel
/// needs it: the launched content and core, plus that profile's own settings
/// file and overlay folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RetroArchBezelLaunch {
    pub(crate) identity: archivefs_core::bezel_apply::RetroArchContentIdentity,
    pub(crate) config: PathBuf,
    pub(crate) overlays: PathBuf,
}

fn retroarch_launch_request(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
) -> Option<RetroArchLaunchRequest> {
    retroarch_launch_request_unexplained(plan, candidate, retroarch).ok()
}

thread_local! {
    /// Whether this thread may open a game file while building a launch
    /// request. Off everywhere by default: the UI thread never blocks on a
    /// game or archive that may sit on a remote mount.
    static FILE_READS_ALLOWED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the calling thread as a background worker, which may open game files
/// while building a launch request (see `nes_core_format`). Called by
/// `backend::spawn_worker`, the one launcher of GUI background threads.
pub(crate) fn allow_file_reads_on_this_thread() {
    FILE_READS_ALLOWED.with(|allowed| allowed.set(true));
}

/// Why a candidate has no plain RetroArch launch request, from the same
/// checks that build one, so Play, the launch page and the bezel panel
/// explain the refusal that actually applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RetroArchRequestRefusal {
    /// The saved installation choice (or the program found) can't be used.
    Installation(crate::retroarch_installation_setup::SelectionIssue),
    /// The RetroArch program this launch was checked with has gone or
    /// changed since; a recheck is due.
    ProgramChanged(PathBuf),
    /// RetroArch's settings were found but no program to start, as after it
    /// was uninstalled. Preflight always refuses this launch.
    ProgramMissing,
    NotRetroArch,
    NotReady,
    MultiDisc,
    NeedsMount,
    NotPlainFile,
    /// A headerless NES dump with the genuine Nestopia core, which cannot
    /// start it (see `archivefs_core::launch::nes_core_format`). A game-level
    /// refusal: the installation is not the problem.
    NesHeaderRequired,
    /// The Flatpak RetroArch cannot start this game: the reason the command
    /// planner gave (no `flatpak` program, or a file or folder its sandbox
    /// cannot be shown safely). Preflight refuses the same launch.
    FlatpakRefused(String),
    Unconfirmed,
}

impl RetroArchRequestRefusal {
    /// A problem with the RetroArch installation rather than the game.
    pub(crate) fn installation_problem(&self) -> bool {
        matches!(
            self,
            Self::Installation(_)
                | Self::ProgramChanged(_)
                | Self::ProgramMissing
                | Self::FlatpakRefused(_)
        )
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::Installation(issue) => issue.message(),
            Self::ProgramChanged(path) => format!(
                "The RetroArch program {} has changed or is no longer available since this game was checked. EmuWiz is checking RetroArch again; nothing was started.",
                path.display()
            ),
            Self::ProgramMissing => "EmuWiz found RetroArch's settings but no RetroArch program to start. Install RetroArch, then choose Check installations again in Emulator Setup.".into(),
            Self::NotRetroArch => "This game launches with another emulator, not RetroArch.".into(),
            Self::NotReady => "This game's launch check has not found a ready RetroArch launch.".into(),
            Self::MultiDisc => {
                "This multi-disc game can't be launched safely as a single file.".into()
            }
            Self::NeedsMount => {
                "This game's content has to be mounted before RetroArch can open it.".into()
            }
            Self::NotPlainFile => {
                "This game is not a single plain file RetroArch opens directly (for example it is inside an archive).".into()
            }
            Self::NesHeaderRequired => {
                archivefs_core::launch::nes_core_format::NESTOPIA_NEEDS_HEADER.into()
            }
            Self::FlatpakRefused(detail) => format!(
                "The Flatpak RetroArch can't start this game: {detail}. EmuWiz does not switch to another RetroArch by itself; to use a different one, choose it in Emulator Setup. Nothing was started or changed."
            ),
            Self::Unconfirmed => {
                "EmuWiz can't confirm the RetroArch settings this game launches with.".into()
            }
        }
    }
}

/// [`retroarch_launch_request`] with the reason when there is none. Only a
/// refusal reads the saved installation choice: when that choice is unusable
/// it is the reason discovery and preflight would give, so it is named
/// instead of a game-level guess. Genuine game-format refusals stay as they
/// are.
pub(crate) fn retroarch_launch_request_checked(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
) -> Result<RetroArchLaunchRequest, RetroArchRequestRefusal> {
    use RetroArchRequestRefusal as R;
    retroarch_launch_request_unexplained(plan, candidate, retroarch).map_err(|refusal| {
        let game_format = matches!(
            refusal,
            R::MultiDisc | R::NeedsMount | R::NotPlainFile | R::NotRetroArch | R::NesHeaderRequired
        );
        if game_format {
            return refusal;
        }
        crate::retroarch_installation_setup::current_selection_issue()
            .map(R::Installation)
            .unwrap_or(refusal)
    })
}

fn retroarch_launch_request_unexplained(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
) -> Result<RetroArchLaunchRequest, RetroArchRequestRefusal> {
    use RetroArchRequestRefusal as R;
    let LaunchTarget::RetroArchCore {
        profile, core_stem, ..
    } = &candidate.target
    else {
        return Err(R::NotRetroArch);
    };
    // A supported multi-disc game whose playlist cannot be prepared safely is
    // not offered as a single-disc Play.
    if matches!(
        multidisc_decision(candidate, retroarch, None),
        archivefs_core::launch::MultiDiscLaunch::Refused { .. }
    ) {
        return Err(R::MultiDisc);
    }
    let (Some(platform_id), Some(game_key)) = (&plan.platform_id, &plan.game_key) else {
        return Err(R::NotReady);
    };
    // Ready, or ReadyWithWarnings carrying ONLY the allow-listed
    // unverified-firmware warning (owner policy B); every other warning kind
    // and every blocker still refuses.
    if !candidate.retroarch_play_eligible() {
        return Err(R::NotReady);
    }
    if candidate.content.requires_mount {
        return Err(R::NeedsMount);
    }
    // One plain file, or a validated PlayStation CUE/BIN release, which is
    // handed over as its sheet (owner 2026-12-05). Preflight inspects the
    // sheet and its tracks again before anything starts.
    if !matches!(
        candidate.content.container,
        Some(LaunchContainerKind::PlainFile | LaunchContainerKind::CueBin)
    ) {
        return Err(R::NotPlainFile);
    }
    let content_path = candidate
        .content
        .resolved_path
        .clone()
        .ok_or(R::NotPlainFile)?;
    // The genuine Nestopia cannot start a headerless NES dump: Play would open
    // and close RetroArch without a game, so the game is not Ready. A core
    // that is not found, or any file that cannot be read, is never refused.
    if let Some(context) = retroarch
        && platform_id == "NES"
        && core_stem == "nestopia"
        && context
            .environment
            .profiles
            .iter()
            .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)
            .and_then(|found| found.cores.iter().find(|core| core.core_stem == *core_stem))
            .is_some_and(|core| {
                let core_path = std::path::Path::new(&core.full_path.display);
                // Only a background thread opens the game; everywhere else
                // (the UI thread) reads what the background check found.
                if FILE_READS_ALLOWED.with(std::cell::Cell::get) {
                    archivefs_core::launch::nes_core_format::nestopia_cannot_start(
                        core_path,
                        platform_id,
                        &content_path,
                    )
                } else {
                    archivefs_core::launch::nes_core_format::nestopia_cannot_start_cached(
                        core_path,
                        platform_id,
                        &content_path,
                    )
                }
            })
    {
        return Err(R::NesHeaderRequired);
    }
    let expected_appimage_executable = match profile.profile_kind {
        ProfileKind::Native => None,
        ProfileKind::AppImage => retroarch
            .ok_or(R::Unconfirmed)?
            .exact_appimage_executable(*profile),
        // Plain Play starts a Flatpak RetroArch with `flatpak run`, showing
        // its sandbox only this game's folder. Whether that can be done is
        // the command planner's decision, taken here from the same report
        // preflight rebuilds, so Play is never offered for a press that
        // would be refused.
        ProfileKind::Flatpak => {
            let context = retroarch.ok_or(R::Unconfirmed)?;
            let planned = build_retroarch_command_plan(
                &preview_identity(plan),
                candidate,
                &context.environment,
            );
            if let Some(blocker) = planned.blockers.first() {
                return Err(R::FlatpakRefused(blocker.detail.clone()));
            }
            None
        }
    };
    let no_verified_appimage = expected_appimage_executable.is_none();
    Ok(RetroArchLaunchRequest {
        selected_content_path: content_path.clone(),
        expected_platform_id: platform_id.clone(),
        expected_game_key: game_key.clone(),
        profile: *profile,
        core_stem: core_stem.clone(),
        // The explicit choice that made this candidate usable, re-applied by
        // preflight to its freshly rebuilt plan.
        launch_choice: (archivefs_core::launch::launch_choice::is_adopted(plan)
            && candidate.preference == CandidatePreference::Remembered)
            .then(|| archivefs_core::launch::launch_choice::launch_option_id(&candidate.target)),
        saturn_core_selection: if platform_id == "Saturn" {
            saturn_core::load().ok().flatten()
        } else {
            None
        },
        expected_snapshot_evidence: if platform_id == "ZX Spectrum"
            && !archivefs_core::launch::unverified_media::is_unverified_key(game_key)
        {
            // An unproven snapshot is a game-level refusal, never an
            // installation one.
            let evidence =
                crate::emulator_setup::zx_snapshot::readiness(&content_path).ok_or(R::NotReady)?;
            if !matches!(evidence.identity(), CanonicalIdentityStatus::Resolved(ref identity) if &identity.game_key == game_key)
            {
                return Err(R::NotReady);
            }
            Some(evidence)
        } else {
            None
        },
        expected_appimage_executable,
        expected_configuration_file: if let Some(context) = retroarch {
            let selected = context
                .environment
                .profiles
                .iter()
                .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)
                .ok_or(R::Unconfirmed)?;
            if selected.config_file.path.lossy {
                return Err(R::Unconfirmed);
            }
            Some(PathBuf::from(&selected.config_file.path.display))
        } else {
            None
        },
        expected_executable_binding: if let Some(context) = retroarch {
            let profile = context
                .environment
                .profiles
                .iter()
                .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)
                .ok_or(R::Unconfirmed)?;
            let executable_paths: Vec<_> = match profile.profile_kind {
                ProfileKind::AppImage => profile
                    .app_images
                    .iter()
                    .map(|candidate| &candidate.path)
                    .collect(),
                // What is started is the `flatpak` program; a launcher
                // script listed as evidence never is.
                ProfileKind::Flatpak => profile.evidence.flatpak_program.iter().collect(),
                ProfileKind::Native => profile.evidence.executables.iter().collect(),
            };
            match executable_paths.as_slice() {
                [executable] if !executable.lossy => {
                    let path = PathBuf::from(&executable.display);
                    Some(
                        archivefs_core::launch::execution::RetroArchExecutableBinding::capture(
                            path.clone(),
                        )
                        .map_err(|_| R::ProgramChanged(path))?,
                    )
                }
                // Nothing to start: Play is withheld, never offered as Ready
                // for a press that preflight would refuse.
                [] if no_verified_appimage => return Err(R::ProgramMissing),
                // Retain the normal preflight's actionable ambiguous refusal;
                // it never chooses the first PATH executable.
                _ => None,
            }
        } else {
            None
        },
    })
}

/// Translates a core launch error into a short player-facing message. Never
/// says "no emulator installed" for an identity/content revalidation
/// failure - the detailed technical text stays available behind
/// [`widgets::technical_details`].
/// Plain wording for a refused or failed ScummVM start. Nothing was launched
/// unless the spawn itself succeeded.
fn scummvm_launch_error_message(
    error: &archivefs_core::launch::ScummVmLaunchExecutionError,
) -> String {
    use archivefs_core::launch::ScummVmLaunchExecutionError as E;
    match error {
        E::Preflight(e) => format!(
            "ScummVM was not started: {:?}: {}. Check ScummVM readiness and the game folder, then try again.",
            e.kind, e.detail
        ),
        E::Spawn(e) => format!("ScummVM could not be started: {e:?}"),
    }
}

fn launch_error_message(error: &LaunchExecutionError) -> (&'static str, String) {
    match error {
        LaunchExecutionError::Preflight(preflight)
            if preflight.kind == LaunchPreflightErrorKind::ExecutableAmbiguous =>
        {
            (
                "More than one RetroArch program was found, so EmuWiz did not start either. \
                 Choose the RetroArch installation you want in Emulator Setup, then check \
                 readiness again. Technical details list the programs found.",
                format!("{:?}: {}", preflight.kind, preflight.detail),
            )
        }
        LaunchExecutionError::Preflight(preflight) => {
            let message = match preflight.kind {
                LaunchPreflightErrorKind::ExecutableAmbiguous => {
                    "More than one RetroArch program was found, so EmuWiz did not start either."
                }
                LaunchPreflightErrorKind::ExecutableSelectionStale => {
                    "The chosen RetroArch installation or its settings scope changed. Choose it again in Emulator Setup, then recheck readiness. Nothing was started."
                }
                LaunchPreflightErrorKind::ContentNotFound
                | LaunchPreflightErrorKind::ContentIsSymlink
                | LaunchPreflightErrorKind::ContentNotRegularFile
                | LaunchPreflightErrorKind::ContentChangedBeforeSpawn => {
                    "This game's file is no longer available where it was last seen."
                }
                LaunchPreflightErrorKind::ContentRequiresMount => {
                    "EmuWiz could not start this game from inside its archive. Technical details say why. An unpacked copy of the game may work. Nothing was started."
                }
                LaunchPreflightErrorKind::IdentityUnresolved
                | LaunchPreflightErrorKind::IdentityMismatch => {
                    "This game's identity changed since it was last checked."
                }
                LaunchPreflightErrorKind::UnsupportedProfileKind => {
                    "This kind of launch needs RetroArch's own program on this computer; the Flatpak RetroArch is supported for Play, with or without cheats. Nothing was started."
                }
                LaunchPreflightErrorKind::AppImageMissing => {
                    "The selected RetroArch AppImage is no longer available."
                }
                LaunchPreflightErrorKind::AppImageVerificationStale => {
                    "The selected RetroArch AppImage can no longer be verified."
                }
                LaunchPreflightErrorKind::AppImageUnsafe => {
                    "The selected RetroArch AppImage is not a safe regular file."
                }
                LaunchPreflightErrorKind::AppImageNotExecutable => {
                    "The selected RetroArch AppImage is not executable. Restore its execute permission and try again."
                }
                LaunchPreflightErrorKind::DiscoveryFailed => {
                    "RetroArch could not be re-checked on this machine."
                }
                LaunchPreflightErrorKind::RequestedCandidateNotFound
                | LaunchPreflightErrorKind::CandidateNotReady
                | LaunchPreflightErrorKind::CandidateContentUnsupported => {
                    "This launch option changed since it was last checked - re-check readiness \
                     and try again."
                }
                LaunchPreflightErrorKind::CommandBlocked
                | LaunchPreflightErrorKind::CommandMissing
                | LaunchPreflightErrorKind::ExecutableMissing
                | LaunchPreflightErrorKind::ExecutableUnsafe
                | LaunchPreflightErrorKind::ExecutableNotExecutable
                | LaunchPreflightErrorKind::CoreMissing
                | LaunchPreflightErrorKind::CoreUnsafe => {
                    "RetroArch or its core is no longer available where it was last found."
                }
                LaunchPreflightErrorKind::ContentPathNotAbsolute => {
                    "This game's file path is invalid."
                }
                LaunchPreflightErrorKind::MultiDiscPlaylistRefused => {
                    "A disc in this multi-disc game changed, or its disc playlist could not be \
                     prepared - re-check readiness and try again."
                }
            };
            (
                message,
                format!("{:?}: {}", preflight.kind, preflight.detail),
            )
        }
        LaunchExecutionError::Spawn(LaunchSpawnError::Spawn(io_error)) => {
            use archivefs_core::launch::kept_disk_turns::START_WAITS;
            let detail = io_error.to_string();
            if detail == START_WAITS {
                (START_WAITS, detail)
            } else {
                ("RetroArch failed to launch.", detail)
            }
        }
    }
}

/// The panel's one-line introduction. The DOSBox folder-approval note is
/// only for DOS games: shown everywhere it read as if a Wii or Acorn game
/// needed DOSBox (owner screenshot 08, 2026-11-07).
fn panel_intro(input: &LaunchReadinessInput) -> &'static str {
    const BASE: &str = "Ways this game can be played. Check emulator readiness and content.";
    const DOS: &str = "Ways this game can be played. Check emulator readiness and content. DOSBox also requires explicit approval of its local folder and start target; that approval does not verify a release.";
    let dos = match input {
        LaunchReadinessInput::DosBoxReview => true,
        LaunchReadinessInput::Plan { plan, .. } => plan
            .platform_id
            .as_deref()
            .is_some_and(|platform| matches!(platform, "DOS" | "PC")),
        _ => false,
    };
    if dos { DOS } else { BASE }
}

// The panel's inputs are the read-only launch input, each emulator's own
// launch tracker and the read-only emulator choices; nothing else.
#[allow(clippy::too_many_arguments)]
pub(crate) fn show_launch_readiness_panel(
    ui: &mut egui::Ui,
    input: &LaunchReadinessInput,
    retroarch_launch_state: &mut RetroArchLaunchState,
    dolphin_launch_state: &mut DolphinLaunchState,
    pcsx2_launch_state: &mut Pcsx2LaunchState,
    standalone_launch_state: &mut StandaloneLaunchState,
    amiga_whdload_launch_state: &mut AmigaWHDLoadLaunchState,
    launch_choices: &launch_choice::LaunchChoiceState,
) -> Option<LaunchReadinessPageAction> {
    let mut action = None;
    standalone_launch_state.retroarch_busy =
        retroarch_launch_state.is_active() || retroarch_launch_state.waiting_for_close().is_some();
    retroarch_launch_state.kept_disk_moving = standalone_launch_state.kept_disk.is_acting();
    standalone_launch_state.vice_trainers.reconcile(input);
    if ui.is_enabled() {
        standalone_launch_state.show_cemu_lifecycle(ui);
        retroarch_launch_state.show_stop_control(ui);
    }
    widgets::section_header(ui, "Play / Launch readiness", Some(panel_intro(input)));

    match input {
        LaunchReadinessInput::AtariSt(snapshot) => snapshot.show(ui),
        LaunchReadinessInput::Bbc(snapshot) => {
            snapshot.show(ui);
            if let Some(request) = snapshot.launch_request() {
                show_standalone_launch_action(
                    ui,
                    standalone_launch_state,
                    StandaloneLaunchRequest::Beebjit(request.clone()),
                );
                kept_disk::show(ui, standalone_launch_state, &request.key().0, None);
            }
        }
        LaunchReadinessInput::Pocket(snapshot) => {
            snapshot.show(ui);
            if let Some(request) = snapshot.launch_request() {
                for limitation in request.limitations() {
                    ui.small(limitation);
                }
                show_standalone_launch_action(
                    ui,
                    standalone_launch_state,
                    StandaloneLaunchRequest::Pocket(request),
                );
            }
        }
        LaunchReadinessInput::Switch(snapshot) => {
            snapshot.show(ui);
            if let Some(request) = snapshot
                .launch_request()
                .or_else(|| snapshot.setup_request())
            {
                ryujinx::show_action(ui, standalone_launch_state, request);
            }
        }
        LaunchReadinessInput::DosBoxReview => dosbox::show(
            ui,
            &CanonicalIdentityStatus::Unknown,
            standalone_launch_state,
        ),
        LaunchReadinessInput::EvidenceNotLoaded => {
            widgets::card(ui, |ui| {
                ui.label(
                    "EmuWiz is checking this game's file. Play stays off until it has finished.",
                );
                ui.label("If nothing is being checked: Load ROM Identity & Evidence first.");
            });
        }
        LaunchReadinessInput::RetroArchNotScanned => {
            widgets::card(ui, |ui| {
                ui.label("Scan RetroArch profiles to check installed cores.");
                if ui.button("Open Emulator Setup").clicked() {
                    action = Some(LaunchReadinessPageAction::Navigate(
                        crate::navigation::NavClick::View(
                            crate::navigation::MainView::EmulatorSetup,
                        ),
                    ));
                }
            });
        }
        LaunchReadinessInput::IdentityUnknown(reason) => {
            tsugaru::show_unresolved(ui, standalone_launch_state);
            amiberry_cd::show_unresolved(ui, standalone_launch_state);
            widgets::banner(
                ui,
                reason.banner_title(),
                &reason.banner_body(),
                widgets::StatusTone::Pending,
            );
        }
        LaunchReadinessInput::DiscFilesUnresolved(detail) => {
            widgets::banner(
                ui,
                "Disc files need attention",
                detail,
                widgets::StatusTone::Warning,
            );
        }
        LaunchReadinessInput::InspectionIncomplete => {
            widgets::banner(
                ui,
                "Rescan to finish checking",
                archivefs_core::launch::INSPECTION_INCOMPLETE_REASON,
                widgets::StatusTone::Pending,
            );
        }
        LaunchReadinessInput::IdentityConflicting => {
            widgets::banner(
                ui,
                "Identity conflicts",
                "Evidence for this game's identity conflicts and needs resolution before \
                 launch options can be planned.",
                widgets::StatusTone::Warning,
            );
        }
        LaunchReadinessInput::Plan {
            plan,
            retroarch,
            dolphin,
            pcsx2,
            duckstation,
            ppsspp,
            rpcs3,
            xemu,
            xenia,
            melonds,
            cemu,
            flycast,
            xroar,
            azahar,
            vita3k,
            vice,
            amiga_whdload,
            #[cfg(target_os = "linux")]
            shadps4,
            ..
        } => {
            fbneo::show(ui, plan);
            tsugaru::show(ui, plan, standalone_launch_state);
            amiberry_cd::show(ui, plan, standalone_launch_state);
            if plan.platform_id.as_deref() == Some("Saturn")
                && let Some(context) = retroarch
            {
                saturn_core::show(ui, &context.environment);
            }
            if let Some(context) = vice {
                for candidate in &plan.candidates {
                    context.show(ui, plan, candidate, standalone_launch_state);
                }
            }
            if let Some(context) = xroar {
                for candidate in &plan.candidates {
                    if matches!(
                        candidate.target,
                        LaunchTarget::Standalone {
                            adapter_id: "xroar",
                            ..
                        }
                    ) {
                        context.show(ui, plan, candidate, standalone_launch_state);
                    }
                }
            }
            if let Some(context) = azahar {
                for candidate in &plan.candidates {
                    if matches!(
                        candidate.target,
                        LaunchTarget::Standalone {
                            adapter_id: "azahar",
                            ..
                        }
                    ) {
                        context.show(ui, plan, candidate, standalone_launch_state);
                    }
                }
            }
            if let Some(context) = vita3k {
                ui.small(context.status_text());
                for candidate in &plan.candidates {
                    if matches!(
                        candidate.target,
                        LaunchTarget::Standalone {
                            adapter_id: "vita3k",
                            ..
                        }
                    ) {
                        context.show(ui, plan, candidate, standalone_launch_state);
                    }
                }
            }
            if let Some(context) = flycast {
                for candidate in &plan.candidates {
                    context.show(ui, plan, candidate, standalone_launch_state);
                }
            }
            if let Some(context) = cemu {
                for candidate in &plan.candidates {
                    if matches!(
                        candidate.target,
                        LaunchTarget::Standalone {
                            adapter_id: "cemu",
                            ..
                        }
                    ) {
                        context.show(ui, plan, candidate, standalone_launch_state);
                    }
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(snapshot) = shadps4 {
                for candidate in &plan.candidates {
                    if matches!(
                        candidate.target,
                        LaunchTarget::Standalone {
                            adapter_id: "shadps4",
                            ..
                        }
                    ) {
                        if let Some(request) =
                            crate::emulator_setup::shadps4::show(ui, snapshot, candidate)
                        {
                            show_standalone_launch_action(
                                ui,
                                standalone_launch_state,
                                StandaloneLaunchRequest::ShadPs4(request),
                            );
                        }
                    }
                }
            }
            let dos = plan.platform_id.as_deref() == Some(dosbox::DOS_PLATFORM_ID);
            if dos {
                dosbox::show(ui, &preview_identity(plan), standalone_launch_state);
            }
            if retroarch_setup::show(ui, plan, retroarch.as_ref()) {
                action = Some(LaunchReadinessPageAction::Navigate(
                    crate::navigation::NavClick::View(crate::navigation::MainView::EmulatorSetup),
                ));
            }
            launch_choice::show_notices(ui, plan, launch_choices);
            let mut choice_action = None;
            if !(dos && plan.candidates.is_empty())
                && show_plan(
                    ui,
                    input,
                    plan,
                    retroarch.as_ref(),
                    dolphin.as_ref(),
                    pcsx2.as_ref(),
                    duckstation.as_ref(),
                    ppsspp.as_ref(),
                    rpcs3.as_ref(),
                    xemu.as_ref(),
                    xenia.as_ref(),
                    melonds.as_ref(),
                    retroarch_launch_state,
                    dolphin_launch_state,
                    pcsx2_launch_state,
                    standalone_launch_state,
                    amiga_whdload.as_ref(),
                    amiga_whdload_launch_state,
                    launch_choices,
                    &mut choice_action,
                )
            {
                action = Some(LaunchReadinessPageAction::OpenDoctor);
            }
            if let Some(choice) = choice_action {
                action = Some(LaunchReadinessPageAction::LaunchChoice(choice));
            }
        }
    }
    if std::mem::take(&mut retroarch_launch_state.open_cheats_mods) {
        action = Some(LaunchReadinessPageAction::Navigate(
            crate::navigation::NavClick::View(crate::navigation::MainView::CheatsMods),
        ));
    }

    action
}

/// The turbo R is never offered an MSX2: its games need the real machine.
const MSX_TURBO_R_CANNOT_PLAY: &str = "MSX turbo R games need RetroArch's real blueMSX core, and EmuWiz found none. Some packages ship another emulator, fMSX, under blueMSX's name; it does not have this computer. The core also needs the turbo R's own system files in RetroArch's system folder (Machines), which EmuWiz cannot supply.";

// This is the UI boundary for the complete launch plan and its per-adapter
// state; keeping these inputs explicit makes ownership and dispatch visible.
#[allow(clippy::too_many_arguments)]
fn show_plan(
    ui: &mut egui::Ui,
    input: &LaunchReadinessInput,
    plan: &LaunchPlan,
    retroarch: Option<&RetroArchLaunchContext>,
    dolphin: Option<&DolphinLaunchContext>,
    pcsx2: Option<&Pcsx2LaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xemu: Option<&XemuLaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
    retroarch_launch_state: &mut RetroArchLaunchState,
    dolphin_launch_state: &mut DolphinLaunchState,
    pcsx2_launch_state: &mut Pcsx2LaunchState,
    standalone_launch_state: &mut StandaloneLaunchState,
    amiga_whdload: Option<&AmigaWHDLoadLaunchContext>,
    amiga_whdload_launch_state: &mut AmigaWHDLoadLaunchState,
    launch_choices: &launch_choice::LaunchChoiceState,
    choice_action: &mut Option<launch_choice::LaunchChoiceAction>,
) -> bool {
    let mut open_doctor = false;
    if let Some(context) = duckstation
        && plan.candidates.iter().any(|candidate| {
            matches!(
                &candidate.target,
                LaunchTarget::Standalone {
                    adapter_id: "duckstation",
                    ..
                }
            )
        })
    {
        for notice in context.notices() {
            ui.colored_label(ui.visuals().warn_fg_color, notice);
        }
    }
    if plan.candidates.is_empty() {
        widgets::empty_state(
            ui,
            "No launch options found",
            if matches!(plan.platform_id.as_deref(), Some("MSX" | "MSX2")) {
                "No openMSX installation or compatible RetroArch core was found. Install openMSX or configure it on PATH, then check readiness again. No configuration was changed."
            } else if plan.platform_id.as_deref() == Some("MSX turboR") {
                MSX_TURBO_R_CANNOT_PLAY
            } else {
                "No installed RetroArch core is a candidate for this game's platform yet."
            },
            None,
        );
        return false;
    }
    if let Some(topology) = &plan.media_topology {
        widgets::card(ui, |ui| {
            ui.strong("Multi-disc launch composition");
            let total = topology
                .media_sequence
                .iter()
                .filter_map(|step| step.ordinal.as_ref().map(|ordinal| ordinal.number))
                .max()
                .unwrap_or(topology.media_sequence.len() as u16);
            if topology.missing_media.is_empty() {
                ui.label(format!("Complete set · {total} disc(s) in verified order"));
            } else {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!(
                        "Incomplete set · {} required disc(s) missing",
                        topology.missing_media.len()
                    ),
                );
            }
            ui.label(&topology.explanation);
            for (index, step) in topology.media_sequence.iter().enumerate() {
                let ordinal = step
                    .ordinal
                    .as_ref()
                    .map(|ordinal| format!("Disc {}", ordinal.number))
                    .unwrap_or_else(|| format!("Medium {}", index + 1));
                let side = step
                    .side
                    .as_ref()
                    .map(|side| format!(" · Side {}", side.number))
                    .unwrap_or_default();
                ui.label(format!("{ordinal}{side}"));
                if let Some(source) = &step.preferred_representation {
                    ui.small(format!("Source evidence: {}", source.path.display()));
                }
            }
            for missing in &topology.missing_media {
                ui.colored_label(ui.visuals().warn_fg_color, &missing.detail);
            }
        });
    }
    let display_order = candidate_display_order(plan, |candidate| {
        retroarch_launch_request_checked(plan, candidate, retroarch).is_ok()
    });
    for candidate in display_order
        .into_iter()
        .map(|index| &plan.candidates[index])
    {
        if matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "cemu",
                ..
            }
        ) {
            continue;
        }
        #[cfg(target_os = "linux")]
        if matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "shadps4",
                ..
            }
        ) {
            continue;
        }
        ui.add_space(6.0);
        open_doctor |= show_candidate(
            ui,
            input,
            plan,
            candidate,
            retroarch,
            dolphin,
            pcsx2,
            duckstation,
            ppsspp,
            rpcs3,
            xemu,
            xenia,
            melonds,
            retroarch_launch_state,
            dolphin_launch_state,
            pcsx2_launch_state,
            standalone_launch_state,
            amiga_whdload,
            amiga_whdload_launch_state,
            launch_choices,
            choice_action,
        );
    }
    open_doctor
}

/// The GBA RetroArch candidate to recommend: only when no emulator is already
/// remembered or explicitly chosen (that choice always stands), the platform
/// is Game Boy Advance, and the candidate is not blocked and builds a real
/// launch request right now (`launchable`). Display only; it never changes
/// the plan, a preference, or what Play launches.
fn recommended_gba_candidate(
    plan: &LaunchPlan,
    launchable: impl Fn(&LaunchCandidate) -> bool,
) -> Option<usize> {
    if plan.platform_id.as_deref() != Some("Game Boy Advance")
        || plan
            .candidates
            .iter()
            .any(|c| c.preference == CandidatePreference::Remembered)
    {
        return None;
    }
    // Follow the same preferred set Play uses: when any candidate is the
    // sole eligible one, only those are considered.
    let sole_only = plan
        .candidates
        .iter()
        .any(|c| c.preference == CandidatePreference::SoleEligible);
    plan.candidates.iter().position(|c| {
        (!sole_only || c.preference == CandidatePreference::SoleEligible)
            && matches!(c.target, LaunchTarget::RetroArchCore { .. })
            && c.readiness != LaunchReadiness::Blocked
            && launchable(c)
    })
}

/// Render order for the candidate cards. The plan lists standalone emulators
/// before RetroArch cores (core `build_launch_plan`), which buried a working
/// RetroArch below several competing choices: an NES ZIP opened on a blocked
/// native Mesen card, and Big Picture put focus on that card's buttons.
///
/// The first card is the GBA recommendation, the Sega Pico card, or on other
/// systems the usable card Play uses (Remembered, then Sole eligible). Blocked cards then
/// follow every usable one, except a Remembered choice, so a person's own
/// pick is never moved away from its explanation. Otherwise the plan order is
/// kept. Display only: it never changes the plan, a preference, or what Play
/// launches.
fn candidate_display_order(
    plan: &LaunchPlan,
    launchable: impl Fn(&LaunchCandidate) -> bool,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..plan.candidates.len()).collect();
    if let Some(index) = recommended_gba_candidate(plan, launchable)
        .or_else(|| sega_pico_first_candidate(plan))
        .or_else(|| play_candidate(plan))
    {
        order.retain(|&i| i != index);
        order.insert(0, index);
    }
    // Stable: usable cards keep their order, then blocked ones keep theirs.
    order.sort_by_key(|&i| {
        let candidate = &plan.candidates[i];
        candidate.readiness == LaunchReadiness::Blocked
            && candidate.preference != CandidatePreference::Remembered
    });
    order
}

/// The usable card Play would use, if one stands out: a Remembered choice,
/// otherwise the Sole eligible candidate. GBA and Sega Pico keep their own
/// reviewed rules above.
fn play_candidate(plan: &LaunchPlan) -> Option<usize> {
    if matches!(
        plan.platform_id.as_deref(),
        Some("Game Boy Advance" | archivefs_core::launch::unverified_media::SEGA_PICO_PLATFORM)
    ) {
        return None;
    }
    let usable = |c: &LaunchCandidate| c.readiness != LaunchReadiness::Blocked;
    [
        CandidatePreference::Remembered,
        CandidatePreference::SoleEligible,
    ]
    .into_iter()
    .find_map(|preference| {
        plan.candidates
            .iter()
            .position(|c| usable(c) && c.preference == preference)
    })
}

/// The Sega Pico card to show first. Cores are listed alphabetically, so a
/// Genesis Plus GX build whose `.info` lists `Sega - PICO` came before
/// PicoDrive, the reviewed Pico core whose pen and Storyware controls the page
/// describes. An explicit saved or one-time choice (Remembered) always comes
/// first; otherwise the reviewed-preferred PicoDrive card does. Blocked cards
/// never move. Display only: it never changes the plan, a preference, or what
/// Play launches, and every other core stays listed as a choice.
fn sega_pico_first_candidate(plan: &LaunchPlan) -> Option<usize> {
    if plan.platform_id.as_deref()
        != Some(archivefs_core::launch::unverified_media::SEGA_PICO_PLATFORM)
    {
        return None;
    }
    let usable = |c: &LaunchCandidate| c.readiness != LaunchReadiness::Blocked;
    plan.candidates
        .iter()
        .position(|c| usable(c) && c.preference == CandidatePreference::Remembered)
        .or_else(|| {
            plan.candidates.iter().position(|c| {
                usable(c)
                    && c.preference == CandidatePreference::SoleEligible
                    && matches!(
                        &c.target,
                        LaunchTarget::RetroArchCore { core_stem, .. }
                            if core_stem == crate::emulator_setup::unverified_media::SEGA_PICO_REVIEWED_CORE
                    )
            })
        })
}

fn readiness_label_and_tone(candidate: &LaunchCandidate) -> (&'static str, widgets::StatusTone) {
    // What could not be looked at is never called ready.
    if candidate.blockers.is_empty()
        && candidate
            .warnings
            .iter()
            .any(|warning| warning.kind == LaunchWarningKind::WhdloadHelperNotChecked)
    {
        return ("Not checked", widgets::StatusTone::Warning);
    }
    match candidate.readiness {
        LaunchReadiness::Ready => ("Ready", widgets::StatusTone::Success),
        LaunchReadiness::ReadyWithWarnings => ("Ready with warnings", widgets::StatusTone::Warning),
        LaunchReadiness::Blocked => ("Blocked", widgets::StatusTone::Blocked),
    }
}

fn preference_label(preference: CandidatePreference) -> &'static str {
    match preference {
        CandidatePreference::Remembered => "Remembered",
        CandidatePreference::SoleEligible => "Sole eligible",
        CandidatePreference::Undetermined => "Choice needed",
    }
}

/// Draws the human-facing recipe for the exact candidate already present in
/// the shared launch plan. For RetroArch and PCSX2 this projects the same
/// typed command builders used by preflight; adapter preflight still owns
/// executable discovery, identity revalidation, and final launch authority.
#[allow(clippy::too_many_arguments)]
fn show_launch_recipe(
    ui: &mut egui::Ui,
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
    dolphin: Option<&DolphinLaunchContext>,
    pcsx2: Option<&Pcsx2LaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
    readiness_override: Option<(&'static str, widgets::StatusTone)>,
) {
    let (emulator, profile) = target_labels(&candidate.target);
    let system = plan.platform_id.as_deref().unwrap_or("Unknown system");
    let input = candidate
        .content
        .resolved_path
        .as_deref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "No runnable game file has been resolved".into());
    let command = launch_command_preview(
        plan,
        candidate,
        retroarch,
        dolphin,
        pcsx2,
        duckstation,
        ppsspp,
        rpcs3,
        xenia,
        melonds,
    );
    let readiness = readiness_override.unwrap_or_else(|| readiness_label_and_tone(candidate));

    widgets::card(ui, |ui| {
        ui.label(egui::RichText::new("Launch recipe").strong());
        detail_label(ui, "System", system);
        detail_label(ui, "Emulator", &emulator);
        detail_label(ui, "Profile", &profile);
        detail_label(ui, "Game file", &input);
        if let Some(note) = crate::multidisc_launch_view::launch_note(&multidisc_decision(
            candidate,
            retroarch,
            duckstation,
        )) {
            detail_label(ui, "Discs", &note);
        }
        if let Some(command) = &command {
            detail_label(ui, "Executable", &command.executable.display().to_string());
            detail_label(
                ui,
                "Working directory",
                command
                    .working_directory
                    .as_deref()
                    .map(|path| path.display().to_string())
                    .as_deref()
                    .unwrap_or("Inherited"),
            );
            ui.label(egui::RichText::new("Arguments").strong());
            for (index, argument) in command.arguments.iter().enumerate() {
                detail_label(ui, &format!("[{index}]"), &argument.to_string_lossy());
            }
        } else if let Some(note) = flatpak_preview_note(candidate, retroarch) {
            detail_label(ui, "Command", &note);
        } else {
            detail_label(ui, "Command", "Final command resolved at launch");
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Readiness").strong());
            widgets::status_badge(ui, readiness.0, readiness.1);
        });
        if candidate.firmware != FirmwareReadiness::NotRequired {
            let firmware = firmware_summary(candidate.firmware, &candidate.blockers);
            detail_label(ui, "Firmware", firmware.status);
        }
        if let Some(blocker) = candidate.blockers.first() {
            detail_label(ui, "Why", &blocker.detail);
        }
        ui.label(
            egui::RichText::new(
                "Preview only. EmuWiz rechecks this command immediately before launch.",
            )
            .small()
            .color(theme::muted(ui)),
        );
    });
}

/// What Play adds for a Flatpak RetroArch candidate because of where its
/// settings keep saves: `None` while not known yet (or not a RetroArch
/// candidate), `Some(Err)` when Play would refuse.
fn flatpak_play_grants<'a>(
    candidate: &LaunchCandidate,
    retroarch: Option<&'a RetroArchLaunchContext>,
) -> Option<&'a crate::emulator_setup::flatpak_save_grants::Grants> {
    let LaunchTarget::RetroArchCore { core_stem, .. } = &candidate.target else {
        return None;
    };
    retroarch?.flatpak_save_grants.for_core(core_stem)
}

/// Why a Flatpak RetroArch candidate's command is not shown yet, or what
/// Play would refuse with.
fn flatpak_preview_note(
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
) -> Option<String> {
    let LaunchTarget::RetroArchCore { profile, .. } = &candidate.target else {
        return None;
    };
    if profile.profile_kind != ProfileKind::Flatpak
        || matches!(
            multidisc_decision(candidate, retroarch, None),
            archivefs_core::launch::MultiDiscLaunch::Playlist(_)
        )
    {
        return None;
    }
    match flatpak_play_grants(candidate, retroarch) {
        None => Some(
            "Checking where this RetroArch keeps saves for this game; the command is shown once that is known"
                .into(),
        ),
        Some(Err(why)) => Some(format!("Play would refuse: {why}")),
        Some(Ok(_)) => None,
    }
}

fn preview_identity(plan: &LaunchPlan) -> CanonicalIdentityStatus {
    match (&plan.platform_id, &plan.game_key) {
        (Some(platform_id), Some(game_key)) => {
            CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: platform_id.clone(),
                game_key: game_key.clone(),
            })
        }
        _ => CanonicalIdentityStatus::Unknown,
    }
}

#[allow(clippy::too_many_arguments)]
fn launch_command_preview(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
    dolphin: Option<&DolphinLaunchContext>,
    pcsx2: Option<&Pcsx2LaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
) -> Option<LaunchCommandSpec> {
    let identity = preview_identity(plan);
    match &candidate.target {
        LaunchTarget::RetroArchCore { profile, .. } => {
            let decision = multidisc_decision(candidate, retroarch, None);
            // A Flatpak RetroArch handed a playlist is shown the playlist and
            // every disc's folder: the preview lists exactly what Play grants.
            // Otherwise a Flatpak RetroArch is shown what Play adds because
            // of where its settings keep saves, found off the GUI thread; a
            // command is shown only once that is known (and Play would start).
            let grants = match &decision {
                archivefs_core::launch::MultiDiscLaunch::Playlist(playlist)
                    if profile.profile_kind == ProfileKind::Flatpak =>
                {
                    archivefs_core::launch::multidisc_launch::flatpak_playlist_grants(playlist)
                }
                _ if profile.profile_kind == ProfileKind::Flatpak => {
                    flatpak_play_grants(candidate, retroarch)?.clone().ok()?
                }
                _ => Vec::new(),
            };
            archivefs_core::launch::build_retroarch_command_plan_with_grants(
                &identity,
                candidate,
                &retroarch?.environment,
                &grants,
            )
            .command
            .map(|command| {
                let mut spec = command.command_spec();
                crate::multidisc_launch_view::preview_arguments(
                    &mut spec.arguments,
                    candidate.content.resolved_path.as_deref(),
                    &decision,
                );
                spec
            })
        }
        LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } => match *adapter_id {
            "vice" => vice::command_preview(plan, candidate),
            "dolphin" => {
                let context = dolphin?;
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding = resolve_dolphin_native_launch_binding(profile, &context.roots);
                build_dolphin_command_plan(&identity, candidate, &binding)
                    .command
                    .map(|command| command.command_spec())
            }
            "pcsx2" => {
                let context = pcsx2?;
                let serial = context.verified_ps2_serial.as_deref();
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding = resolve_pcsx2_native_launch_binding(profile, &context.roots);
                build_pcsx2_command_plan(&identity, serial, candidate, &binding)
                    .command
                    .map(|command| command.command_spec())
            }
            "duckstation" => {
                let context = duckstation?;
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding =
                    archivefs_core::patch_manager::resolve_duckstation_native_launch_binding(
                        profile,
                        &context.roots,
                    );
                build_duckstation_command_plan(
                    &identity,
                    context.verified_ps1_serial.as_deref(),
                    candidate,
                    &binding,
                )
                .command
                .map(|command| {
                    let mut spec = command.command_spec();
                    crate::multidisc_launch_view::preview_arguments(
                        &mut spec.arguments,
                        candidate.content.resolved_path.as_deref(),
                        &multidisc_decision(candidate, None, Some(context)),
                    );
                    spec
                })
            }
            "melonds" => {
                let context = melonds?;
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding =
                    archivefs_core::patch_manager::resolve_melonds_native_launch_binding(profile);
                archivefs_core::launch::build_melonds_command_plan(
                    &identity,
                    context.verified_game_key.as_deref(),
                    candidate,
                    &binding,
                )
                .command
                .map(|command| LaunchCommandSpec {
                    executable: command.executable,
                    arguments: command.arguments,
                    working_directory: command.working_directory,
                })
            }
            "ppsspp" => {
                let context = ppsspp?;
                let disc_id = context.verified_psp_disc_id.as_deref();
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding =
                    archivefs_core::patch_manager::resolve_ppsspp_native_launch_binding(profile);
                archivefs_core::launch::ppsspp_command::build_ppsspp_command_plan_with_pbp(
                    &identity,
                    disc_id,
                    context.verified_standalone_pbp_sha256.as_deref(),
                    candidate,
                    &binding,
                )
                .command
                .map(|command| command.command_spec())
            }
            "rpcs3" => {
                let context = rpcs3?;
                let title_id = context.verified_ps3_title_id.as_deref();
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding =
                    archivefs_core::patch_manager::resolve_rpcs3_native_launch_binding(profile);
                build_rpcs3_command_plan(&identity, title_id, candidate, &binding)
                    .command
                    .map(|command| command.command_spec())
            }
            "xenia" => {
                let context = xenia?;
                let profile = context
                    .discovery
                    .profiles
                    .iter()
                    .find(|profile| &profile.profile_id == profile_id)?;
                let binding = archivefs_core::patch_manager::resolve_xenia_launch_binding_with(
                    profile,
                    context.roots.chosen_executable.as_deref(),
                );
                build_xenia_command_plan(
                    &identity,
                    context.verified_xex_title_id.as_deref(),
                    context.verified_xex_media_id.as_deref(),
                    candidate,
                    &binding,
                )
                .command
                .map(|command| command.command_spec())
            }
            _ => None,
        },
    }
}

/// Plain-language firmware presentation, projected solely from the existing
/// shared readiness value and the existing launch blockers. It deliberately
/// does not derive a requirement from an emulator name, a filename, or a
/// filesystem probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FirmwareSummary {
    status: &'static str,
    description: &'static str,
    tone: widgets::StatusTone,
    show_doctor_action: bool,
}

fn firmware_summary(firmware: FirmwareReadiness, blockers: &[LaunchBlocker]) -> FirmwareSummary {
    let launch_blocked_by_missing_firmware = blockers
        .iter()
        .any(|blocker| blocker.kind == LaunchBlockerKind::RequiredFirmwareMissing);

    match firmware {
        FirmwareReadiness::Verified => FirmwareSummary {
            status: "Firmware ready",
            description: "EmuWiz recognised the required firmware by hash.",
            tone: widgets::StatusTone::Success,
            show_doctor_action: false,
        },
        FirmwareReadiness::PresentUnverified => FirmwareSummary {
            status: "Firmware unverified",
            description: "Firmware was found, but EmuWiz could not verify its contents.",
            tone: widgets::StatusTone::Warning,
            show_doctor_action: true,
        },
        FirmwareReadiness::Missing if launch_blocked_by_missing_firmware => FirmwareSummary {
            status: "Firmware missing",
            description: "This emulator needs firmware before it can launch.",
            tone: widgets::StatusTone::Blocked,
            show_doctor_action: true,
        },
        FirmwareReadiness::Missing => FirmwareSummary {
            status: "Firmware missing",
            description: "EmuWiz could not find firmware this emulator expects.",
            tone: widgets::StatusTone::Blocked,
            show_doctor_action: true,
        },
        FirmwareReadiness::Unknown => FirmwareSummary {
            status: "Firmware state unknown",
            description: "EmuWiz could not determine whether the required firmware is ready.",
            tone: widgets::StatusTone::Pending,
            show_doctor_action: true,
        },
        FirmwareReadiness::EmulatorChooses => FirmwareSummary {
            status: "PCSX2 chooses the BIOS",
            description: "PCSX2 will choose a BIOS itself. EmuWiz has not verified which.",
            tone: widgets::StatusTone::Warning,
            show_doctor_action: true,
        },
        FirmwareReadiness::NotRequired => FirmwareSummary {
            status: "Firmware not required",
            description: "This launch option does not need separate firmware.",
            tone: widgets::StatusTone::Info,
            show_doctor_action: false,
        },
    }
}

/// Draws a concise, read-only firmware summary. Exact expected firmware
/// records remain in the adapter-specific diagnostic seams: a launch
/// candidate only carries the shared readiness projection, so this UI never
/// invents filenames or hashes it was not given.
fn show_firmware_summary(ui: &mut egui::Ui, candidate: &LaunchCandidate) -> bool {
    let summary = firmware_summary(candidate.firmware, &candidate.blockers);
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new("Firmware").strong());
        widgets::status_badge(ui, summary.status, summary.tone);
    });
    ui.label(
        egui::RichText::new(summary.description)
            .small()
            .color(theme::muted(ui)),
    );

    if summary.show_doctor_action {
        ui.label(
            egui::RichText::new(
                "EmuWiz verifies firmware; it does not supply BIOS or system ROM files.",
            )
            .small()
            .color(theme::muted(ui)),
        );
        return widgets::action_button(
            ui,
            "Open BIOS & Firmware",
            widgets::ActionStyle::Secondary,
            true,
        )
        .clicked();
    }

    false
}

/// The name a person knows an emulator by (the launch adapter's id is
/// internal); an unknown id is shown as it is.
fn emulator_display_name(adapter_id: &str) -> &str {
    match adapter_id {
        "amiberry" => "Amiberry",
        "amiga_whdload" => "Amiga WHDLoad",
        "atari800" => "Atari800",
        "azahar" => "Azahar",
        "beebjit" => "beebjit",
        "caprice32" => "Caprice32",
        "custom" => "An emulator you added",
        "cemu" => "Cemu",
        "desmume" => "DeSmuME",
        "dolphin" => "Dolphin",
        "dosbox-staging" => "DOSBox Staging",
        "duckstation" => "DuckStation",
        "fbneo" => "FinalBurn Neo",
        "flycast" => "Flycast",
        "freej2me" => "FreeJ2ME",
        "fsuae" => "FS-UAE",
        "fuse" => "Fuse",
        "hatari" => "Hatari",
        "mame" | "mame_software" => "MAME",
        "melonds" => "melonDS",
        "mesen" => "Mesen",
        "mgba" => "mGBA",
        "openmsx" => "openMSX",
        "pcsx2" => "PCSX2",
        "ppsspp" => "PPSSPP",
        "pumpkinos" => "PumpkinOS",
        "rmg" => "RMG",
        "rpcs3" => "RPCS3",
        "ryujinx" => "Ryujinx",
        "sameboy" => "SameBoy",
        "scummvm" => "ScummVM",
        "shadps4" => "shadPS4",
        "snes9x" => "Snes9x",
        "stella" => "Stella",
        "tsugaru" => "Tsugaru",
        "vice" => "VICE",
        "vita3k" => "Vita3K",
        "xemu" => "xemu",
        "xenia" => "Xenia",
        "xroar" => "XRoar",
        other => other,
    }
}

/// How a person tells two copies of one emulator apart: what kind it is
/// (read from its profile id) and, when the id names one, where its program
/// is. `None` for the ordinary installed program with nothing to tell.
fn copy_words(profile_id: &str, settings_folder: Option<&Path>) -> Option<String> {
    let id = profile_id.to_ascii_lowercase();
    let kind = if id.contains("flatpak") {
        Some("Flatpak")
    } else if id.contains("appimage") {
        Some("AppImage")
    } else if id.contains("portable") {
        Some("portable copy")
    } else {
        None
    };
    // An id such as "vice:native:/opt/vice/x64sc" names the program.
    let program = profile_id.find(":/").map(|at| &profile_id[at + 1..]);
    match (kind, program, settings_folder) {
        (Some(kind), Some(path), _) => Some(format!("{kind} at {path}")),
        (None, Some(path), _) => Some(format!("program at {path}")),
        (Some(kind), None, Some(folder)) => {
            Some(format!("{kind}, settings in {}", folder.display()))
        }
        (Some(kind), None, None) => Some(kind.to_owned()),
        (None, None, _) => None,
    }
}

/// `(name, profile description)` for one candidate's target: the name a
/// person knows the emulator by, with what tells two copies apart; never the
/// command that would launch it, only what it is. The profile description is
/// the technical line (its internal id).
fn target_labels(target: &LaunchTarget) -> (String, String) {
    match target {
        LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            profile_path,
        } => {
            if *adapter_id == archivefs_core::launch::CUSTOM_STANDALONE_ADAPTER {
                let name = archivefs_core::custom_emulator::display_name(profile_id)
                    .unwrap_or_else(|| "An emulator you added".to_owned());
                return (
                    format!("{name} (an emulator you added)"),
                    format!("Profile {profile_id}"),
                );
            }
            let name = emulator_display_name(adapter_id);
            (
                match copy_words(profile_id, profile_path.as_deref()) {
                    Some(words) => format!("{name} ({words})"),
                    None => name.to_owned(),
                },
                format!("Profile {profile_id}"),
            )
        }
        LaunchTarget::RetroArchCore {
            profile, core_stem, ..
        } => {
            let kind = match profile.profile_kind {
                ProfileKind::Native => "installed program",
                ProfileKind::AppImage => "AppImage",
                ProfileKind::Flatpak => "Flatpak",
            };
            let settings = match profile.scope {
                archivefs_core::emulator_environment::retroarch::ProfileScope::User => {
                    "your settings"
                }
                archivefs_core::emulator_environment::retroarch::ProfileScope::System => {
                    "system-wide settings"
                }
            };
            (
                format!("RetroArch core {core_stem} ({kind})"),
                format!("RetroArch, {kind}, {settings}"),
            )
        }
    }
}

/// A validated CUE/BIN release is DuckStation content only; every other
/// standalone adapter keeps requiring one plain file.
fn standalone_container_allowed(adapter_id: &str, container: Option<LaunchContainerKind>) -> bool {
    match container {
        Some(LaunchContainerKind::PlainFile) => true,
        Some(LaunchContainerKind::CueBin) => adapter_id == "duckstation",
        // openMSX reads a ZIP cartridge itself (checked again at launch).
        Some(LaunchContainerKind::Archive) => adapter_id == "openmsx",
        _ => false,
    }
}

/// Whether the candidate's readiness/blockers/warnings permit building a
/// standalone launch request. Only MAME's own driver flags are tolerated as
/// warnings: they are informational by contract
/// (`LaunchWarningKind::MameMachineFlagged`: "never a launch gate"), and real
/// "not working" verdicts are blockers, not warnings. Any other warning, for
/// any adapter, still withdraws Play.
/// The zipped-IPF FS-UAE route starts a game by its content key (owner
/// decision 2026-12-02: FS-UAE as a per-game alternative for these games),
/// so the visible "game not identified" warning and an unverified Kickstart
/// do not withdraw Play, exactly as for RetroArch. Every other warning and
/// every blocker still does.
pub(crate) fn fsuae_ipf_zip_status_allows_request(candidate: &LaunchCandidate) -> bool {
    candidate.blockers.is_empty()
        && matches!(
            candidate.readiness,
            LaunchReadiness::Ready | LaunchReadiness::ReadyWithWarnings
        )
        && candidate.warnings.iter().all(|warning| {
            matches!(
                warning.kind,
                LaunchWarningKind::IdentityUnverified
                    | LaunchWarningKind::FirmwarePresentUnverified
            )
        })
}

/// A catalogue-verified Amiberry ADF offer plays only when fully ready. A
/// "Try anyway" offer (an unidentified disk the person confirmed as Amiga)
/// keeps Play with its visible "game not identified" warning, exactly as
/// RetroArch and the zipped-IPF FS-UAE route do; core re-derives the disk's
/// key at the click and records nothing.
#[cfg(target_os = "linux")]
pub(crate) fn amiberry_adf_status_allows_request(
    candidate: &LaunchCandidate,
    request: &archivefs_core::launch::AmiberryAdfLaunchRequest,
) -> bool {
    if request.unverified {
        return fsuae_ipf_zip_status_allows_request(candidate);
    }
    candidate.readiness == LaunchReadiness::Ready
        && candidate.blockers.is_empty()
        && candidate.warnings.is_empty()
}

pub(crate) fn standalone_status_allows_request(candidate: &LaunchCandidate) -> bool {
    if !candidate.blockers.is_empty() {
        return false;
    }
    if candidate.warnings.is_empty() {
        return candidate.readiness == LaunchReadiness::Ready;
    }
    if matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "openmsx",
            ..
        }
    ) {
        // An MSX game the catalogue has not verified starts exactly as the
        // other systems' unverified games do (owner decision 2026-11-09,
        // ORACLE 2026-12-29): the "game not identified" warning stays visible,
        // nothing is recorded as identity.
        return matches!(
            candidate.readiness,
            LaunchReadiness::Ready | LaunchReadiness::ReadyWithWarnings
        ) && candidate
            .warnings
            .iter()
            .all(|warning| warning.kind == LaunchWarningKind::IdentityUnverified);
    }
    matches!(
        candidate.target,
        LaunchTarget::Standalone {
            adapter_id: "mame",
            ..
        }
    ) && matches!(
        candidate.readiness,
        LaunchReadiness::Ready | LaunchReadiness::ReadyWithWarnings
    ) && candidate
        .warnings
        .iter()
        .all(|warning| warning.kind == LaunchWarningKind::MameMachineFlagged)
}

/// [`standalone_launch_request`] as a background worker sees it: the row's
/// link answer is read, not awaited (tests).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn standalone_launch_request_now(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xemu: Option<&XemuLaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
) -> Option<StandaloneLaunchRequest> {
    crate::storage_gate::waiting(|| {
        standalone_launch_request(
            plan,
            candidate,
            duckstation,
            ppsspp,
            rpcs3,
            xemu,
            xenia,
            melonds,
        )
    })
}

fn standalone_launch_request(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xemu: Option<&XemuLaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
) -> Option<StandaloneLaunchRequest> {
    if !standalone_status_allows_request(candidate) || candidate.content.requires_mount {
        return None;
    }
    let path = candidate.content.resolved_path.clone()?;
    let LaunchTarget::Standalone {
        adapter_id,
        profile_id,
        profile_path,
    } = &candidate.target
    else {
        return None;
    };
    if !standalone_container_allowed(adapter_id, candidate.content.container) {
        return None;
    }
    let platform = plan.platform_id.clone()?;
    let game_key = plan.game_key.clone()?;
    match *adapter_id {
        "scummvm" => {
            // The plan's resolved key is the detector's engine:game ID; core
            // re-runs detection and rejects any disagreement. Only a real
            // game directory and a named executable are offered; a folder
            // reached through a library link is resolved by the shared link
            // gate first, and core launches it from its real folder.
            // Worked out off the drawing thread (no request until known).
            let link = row_link::row_link(&path)?;
            let folder_ok = link.content.is_ok() && link.real_is_dir;
            (platform == archivefs_core::launch::SCUMMVM_SUPPORTED_PLATFORM_ID && folder_ok)
                .then(|| {
                    profile_path.clone().map(|expected_executable| {
                        StandaloneLaunchRequest::ScummVm(
                            archivefs_core::launch::ScummVmLaunchRequest {
                                offered_content: link.content.clone().ok(),
                                selected_game_folder: path,
                                expected_game_key: game_key,
                                expected_executable,
                                trainer: None,
                            },
                        )
                    })
                })
                .flatten()
        }
        "openmsx" => {
            let identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: platform.clone(),
                game_key: game_key.clone(),
            });
            let planned = archivefs_core::launch::openmsx_command::build_openmsx_command_plan(
                &identity, candidate,
            );
            let command = planned.command?;
            let executable = command.executable.clone();
            let content_identity = linked_or_plain_content_identity(&path)?;
            let executable_metadata = std::fs::symlink_metadata(&command.executable).ok()?;
            Some(StandaloneLaunchRequest::OpenMsx(
                archivefs_core::launch::OpenMsxLaunchRequest {
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    profile_id: profile_id.clone(),
                    expected_executable: command.executable,
                    expected_machine: command.machine.into(),
                    content_identity,
                    executable_identity:
                        archivefs_core::launch::process_spawn::CapturedFileIdentity::capture(
                            &executable_metadata,
                        ),
                },
                archivefs_core::patch_manager::OpenMsxProfileDiscoveryRoots {
                    explicit_executables: vec![executable],
                    path_env: None,
                },
            ))
        }
        "mame" => mame_launch_request(plan, candidate)
            .ok()
            .map(StandaloneLaunchRequest::Mame),
        "duckstation" => {
            let context = duckstation?;
            let decision = multidisc_decision(candidate, None, Some(context));
            if matches!(
                decision,
                archivefs_core::launch::MultiDiscLaunch::Refused { .. }
            ) {
                return None;
            }
            let playlist = context
                .multidisc
                .as_ref()
                .and_then(|multidisc| multidisc.handoff(&decision));
            let serial = context.verified_ps1_serial.clone()?;
            let profile = context
                .discovery
                .profiles
                .iter()
                .find(|p| &p.profile_id == profile_id)?;
            let binding = archivefs_core::patch_manager::resolve_duckstation_native_launch_binding(
                profile,
                &context.roots,
            )
            .ok()?;
            Some(StandaloneLaunchRequest::DuckStation(
                DuckStationLaunchRequest {
                    expected_cue_members: None, // bound to the displayed preview by the launch state
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    expected_ps1_serial: serial,
                    profile_id: profile.profile_id.clone(),
                    expected_executable: binding.executable,
                    expected_user_directory_mode: binding.user_directory_mode,
                    expected_installation: binding.installation,
                },
                context.roots.clone(),
                context.firmware_evidence.clone(),
                playlist,
            ))
        }
        "melonds" => {
            let context = melonds?;
            // The independently verified key is the identity; a plan key that
            // disagrees with it is never launched.
            let game_key = context
                .verified_game_key
                .clone()
                .filter(|key| key == &game_key)?;
            let profile = context
                .discovery
                .profiles
                .iter()
                .find(|p| &p.profile_id == profile_id)?;
            let binding =
                archivefs_core::patch_manager::resolve_melonds_native_launch_binding(profile)
                    .ok()?;
            // Only a real file is ever offered: a link or special file could
            // never launch, so no Launch button is shown for it.
            let identity_of = |path: &std::path::Path| {
                std::fs::symlink_metadata(path)
                    .ok()
                    .filter(|meta| meta.file_type().is_file())
                    .map(|meta| {
                        archivefs_core::launch::process_spawn::CapturedFileIdentity::capture(&meta)
                    })
            };
            // The configuration is guarded like the ROM and executable. If it
            // is missing, a link or not a regular file there is no request;
            // the core requires this identity and always compares it.
            let config_identity = identity_of(profile.config_path.as_deref()?)?;
            Some(StandaloneLaunchRequest::MelonDs(
                archivefs_core::launch::MelonDsLaunchRequest {
                    content_identity: linked_or_plain_content_identity(&path)?,
                    executable_identity: identity_of(&binding.executable)?,
                    config_identity,
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    profile_id: profile.profile_id.clone(),
                    expected_executable: binding.executable,
                    expected_installation: binding.installation,
                },
                context.roots.clone(),
            ))
        }
        "ppsspp" => {
            let context = ppsspp?;
            let disc_id = context.verified_psp_disc_id.clone()?;
            let profile = context
                .discovery
                .profiles
                .iter()
                .find(|p| &p.profile_id == profile_id)?;
            let binding =
                archivefs_core::patch_manager::resolve_ppsspp_native_launch_binding(profile)
                    .ok()?;
            Some(StandaloneLaunchRequest::Ppsspp(
                PpssppLaunchRequest {
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    expected_psp_disc_id: disc_id,
                    expected_standalone_pbp_sha256: context.verified_standalone_pbp_sha256.clone(),
                    profile_id: profile.profile_id.clone(),
                    expected_executable: binding.executable,
                    expected_installation: binding.installation,
                },
                context.roots.clone(),
            ))
        }
        "rpcs3" => {
            let context = rpcs3?;
            let title_id = context.verified_ps3_title_id.clone()?;
            let profile = context
                .discovery
                .profiles
                .iter()
                .find(|p| &p.profile_id == profile_id)?;
            let binding =
                archivefs_core::patch_manager::resolve_rpcs3_native_launch_binding(profile).ok()?;
            let link = row_link::row_link(&path)?;
            Some(StandaloneLaunchRequest::Rpcs3(
                Rpcs3LaunchRequest {
                    offered_content: link.content.clone().ok(),
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    expected_ps3_title_id: title_id,
                    profile_id: profile.profile_id.clone(),
                    expected_executable: binding.executable,
                },
                context.roots.clone(),
            ))
        }
        "xemu" => {
            let context = xemu?;
            let title_id = context.verified_xbox_title_id.clone()?;
            // Another xemu than the decided one: its own settings and roots.
            let (discovery, roots) = context
                .alternatives
                .iter()
                .find(|other| &other.profile_id == profile_id)
                .map_or((&context.discovery, &context.roots), |other| {
                    (&other.discovery, &other.roots)
                });
            let profile = discovery
                .profiles
                .iter()
                .find(|p| &p.profile_id == profile_id)?;
            let binding =
                archivefs_core::patch_manager::resolve_xemu_native_launch_binding(profile).ok()?;
            Some(StandaloneLaunchRequest::Xemu(
                XemuLaunchRequest {
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    expected_xbox_title_id: title_id,
                    profile_id: profile.profile_id.clone(),
                    expected_executable: binding.executable,
                },
                roots.clone(),
                context.once_by_player,
            ))
        }
        "xenia" => {
            let context = xenia?;
            if context.verified_xex_title_id.is_none() && context.verified_xex_media_id.is_none() {
                return None;
            }
            let profile = context
                .discovery
                .profiles
                .iter()
                .find(|p| &p.profile_id == profile_id)?;
            let binding = archivefs_core::patch_manager::resolve_xenia_launch_binding_with(
                profile,
                context.roots.chosen_executable.as_deref(),
            )
            .ok()?;
            let link = row_link::row_link(&path)?;
            Some(StandaloneLaunchRequest::Xenia(
                XeniaLaunchRequest {
                    offered_content: link.content.clone().ok(),
                    selected_content_path: path,
                    expected_platform_id: platform,
                    expected_game_key: game_key,
                    expected_xex_title_id: context.verified_xex_title_id.clone(),
                    expected_xex_media_id: context.verified_xex_media_id.clone(),
                    profile_id: profile.profile_id.clone(),
                    expected_executable: binding.executable,
                },
                context.roots.clone(),
            ))
        }
        _ => None,
    }
}

fn mame_launch_request(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Result<MameLaunchRequest, LaunchBlocker> {
    let path = candidate.content.resolved_path.clone().ok_or_else(|| {
        mame_blocker(
            LaunchBlockerKind::MameSetVerdictUnavailable,
            "the trusted MAME logical-set path is unavailable",
        )
    })?;
    let LaunchTarget::Standalone {
        adapter_id,
        profile_path,
        ..
    } = &candidate.target
    else {
        return Err(mame_blocker(
            LaunchBlockerKind::MameEmulatorUnavailable,
            "the MAME launch target is unavailable",
        ));
    };
    if *adapter_id != "mame" {
        return Err(mame_blocker(
            LaunchBlockerKind::MameEmulatorUnavailable,
            "the selected launch target is not MAME",
        ));
    }
    let executable = profile_path.clone().ok_or_else(|| {
        mame_blocker(
            LaunchBlockerKind::MameEmulatorUnavailable,
            "no exact MAME executable is selected",
        )
    })?;
    let platform_id = plan.platform_id.clone().ok_or_else(|| {
        mame_blocker(
            LaunchBlockerKind::IdentityUnresolved,
            "the Arcade platform identity is unresolved",
        )
    })?;
    let game_key = plan.game_key.clone().ok_or_else(|| {
        mame_blocker(
            LaunchBlockerKind::IdentityUnresolved,
            "the MAME logical-set identity is unresolved",
        )
    })?;
    // An extracted set folder is judged by the installed MAME's own per-set
    // data (cached, probed in the background, never on this thread).
    // `peek` never starts a probe: only the catalogue-gated readiness build
    // (arcade_probe_target) does, so an uncatalogued folder is never probed.
    let arcade_lookup = (platform_id == "Arcade")
        .then(|| crate::arcade_mame_probe::peek(&executable, &path))
        .flatten();
    let (resolution, extra_rompaths, default_bios_evidence) = if let Some(lookup) = arcade_lookup {
        match lookup {
            crate::arcade_mame_probe::Lookup::Checking => {
                return Err(crate::arcade_mame_probe::checking_blocker());
            }
            crate::arcade_mame_probe::Lookup::Done(probe) => {
                if probe.verdict.readiness
                    == archivefs_core::arcade_mame_routing::ArcadeReadiness::Blocked
                {
                    return Err(crate::arcade_mame_probe::blocker_for(&probe));
                }
                // No resolution means MAME gave no answer: never launched.
                let Some(resolution) = probe.resolution.clone() else {
                    return Err(crate::arcade_mame_probe::blocker_for(&probe));
                };
                (
                    resolution,
                    probe.extra_rompaths.clone(),
                    probe.bios_evidence.clone(),
                )
            }
        }
    } else {
        let database_path = archivefs_core::default_database_path().map_err(|error| {
            mame_blocker(
                LaunchBlockerKind::MameSetVerdictUnavailable,
                format!("the MAME audit database path is unavailable: {error}"),
            )
        })?;
        let database =
            archivefs_core::Database::open_read_only(database_path).map_err(|error| {
                mame_blocker(
                    LaunchBlockerKind::MameSetVerdictUnavailable,
                    format!("the MAME audit database cannot be read: {error}"),
                )
            })?;
        // A ZIP arcade set the DAT engine audited as complete is played in
        // place; an extracted folder keeps the exact-path join below.
        let zip_resolution = database
            .mame_zip_set_resolution_for_archive_path(&path)
            .map_err(|error| {
                mame_blocker(
                    LaunchBlockerKind::MameSetVerdictUnavailable,
                    format!("the MAME ZIP set audit cannot be read: {error}"),
                )
            })?;
        let resolution = if let Some(resolution) = zip_resolution {
            resolution
        } else {
            let evidence = database
                .mame_arcade_join_for_archive_path(
                    archivefs_core::dat::mame_arcade_join::MAME_0174_SHA256,
                    &path,
                )
                .map_err(|error| {
                    mame_blocker(
                        LaunchBlockerKind::MameSetVerdictUnavailable,
                        format!("the exact MAME audit evidence cannot be read: {error}"),
                    )
                })?
                .ok_or_else(|| {
                    mame_blocker(
                        LaunchBlockerKind::MameSetVerdictUnavailable,
                        "no current exact-path MAME audit evidence is available",
                    )
                })?;
            archivefs_core::dat::mame_arcade_join::launch_resolution_for_join(&evidence, &path)
                .ok_or_else(|| {
                    mame_blocker(
                        LaunchBlockerKind::MameSetVerdictUnavailable,
                        "the persisted MAME audit does not authorize this logical set",
                    )
                })?
        };
        (resolution, Vec::new(), None)
    };
    let rom_search_path = path.parent().map(Path::to_path_buf).ok_or_else(|| {
        mame_blocker(
            LaunchBlockerKind::MameSearchPathUnconfigured,
            "the trusted MAME collection root cannot be determined",
        )
    })?;
    Ok(MameLaunchRequest {
        identity: CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id,
            game_key,
        }),
        set_resolutions: vec![resolution],
        expected_executable: executable,
        selected_content: path,
        expected_content_identity: None,
        rom_search_path,
        extra_rompaths,
        default_bios_evidence,
    })
}

fn mame_blocker(kind: LaunchBlockerKind, detail: impl Into<String>) -> LaunchBlocker {
    LaunchBlocker::new(kind, detail)
}

/// Reconcile generic launch planning with the actual strict MAME preflight.
/// A MAME card can only remain Ready when the same typed request used by the
/// launch button passes core preflight now.
pub(crate) fn project_mame_strict_readiness(plan: &mut LaunchPlan, strict: &MameCommandPlan) {
    for candidate in &mut plan.candidates {
        let LaunchTarget::Standalone { adapter_id, .. } = &candidate.target else {
            continue;
        };
        if *adapter_id != "mame" {
            continue;
        }
        for blocker in &strict.blockers {
            if !candidate.blockers.contains(blocker) {
                candidate.blockers.push(blocker.clone());
            }
        }
        candidate.readiness = if !candidate.blockers.is_empty() {
            LaunchReadiness::Blocked
        } else if !candidate.warnings.is_empty() {
            LaunchReadiness::ReadyWithWarnings
        } else {
            LaunchReadiness::Ready
        };
    }
    plan.summary.ready = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Ready)
        .count();
    plan.summary.ready_with_warnings = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    plan.summary.blocked = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Blocked)
        .count();
}

pub(crate) fn apply_mame_strict_preflight(plan: &mut LaunchPlan) {
    for index in 0..plan.candidates.len() {
        let snapshot = plan.candidates[index].clone();
        let is_mame = matches!(
            &snapshot.target,
            LaunchTarget::Standalone {
                adapter_id: "mame",
                ..
            }
        );
        if !is_mame {
            continue;
        }
        let blockers = match mame_launch_request(plan, &snapshot) {
            // Readiness is rebuilt on every frame, so the BIOS-settings
            // evidence is not re-read here: the probe cache revalidates it
            // every REVALIDATE_EVERY and the launch itself checks it.
            Ok(mut request) => {
                request.default_bios_evidence = None;
                preflight_mame_launch(&request)
                    .err()
                    .map(|error| error.blockers)
                    .unwrap_or_default()
            }
            Err(blocker) => vec![blocker],
        };
        if !blockers.is_empty() {
            block_mame_candidate(plan, index, blockers);
        }
    }
}

fn block_mame_candidate(plan: &mut LaunchPlan, index: usize, blockers: Vec<LaunchBlocker>) {
    let candidate = &mut plan.candidates[index];
    candidate.readiness = LaunchReadiness::Blocked;
    candidate.blockers = blockers;
    plan.summary.ready = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Ready)
        .count();
    plan.summary.ready_with_warnings = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::ReadyWithWarnings)
        .count();
    plan.summary.blocked = plan
        .candidates
        .iter()
        .filter(|candidate| candidate.readiness == LaunchReadiness::Blocked)
        .count();
}

/// Whether choosing `candidate` once would give a real Launch request
/// through the very dispatch Play uses ([`candidate_launch_request`]): the
/// check behind "Use once" and "Choose" on the Launch page and "Play once
/// using …" on a held game's card.
fn launchable_if_chosen(
    input: &LaunchReadinessInput,
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> bool {
    request_if_chosen(input, plan, candidate).is_some()
}

/// The launch request `candidate` gives once chosen, judged on the plan as
/// it would be then (`plan_if_chosen`), so a hold warning on the held plan
/// never refuses the stand-in. A RetroArch route needs the RetroArch that
/// discovery found.
fn request_if_chosen(
    input: &LaunchReadinessInput,
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
) -> Option<TypedLaunchRequest> {
    // A RetroArch request can be built with no discovered RetroArch (Play's
    // preflight looks for it again), but with none found there is no
    // RetroArch to start: such a route is never offered to choose or to
    // play once.
    if matches!(candidate.target, LaunchTarget::RetroArchCore { .. })
        && !matches!(
            input,
            LaunchReadinessInput::Plan {
                retroarch: Some(_),
                ..
            }
        )
    {
        return None;
    }
    let chosen_plan = launch_choice::plan_if_chosen(plan, candidate)?;
    let chosen = chosen_plan
        .candidates
        .iter()
        .find(|chosen| chosen.target == candidate.target)?;
    candidate_launch_request(input, &chosen_plan, chosen)
}

/// What "Play once using …" on a held card starts for `candidate`: the
/// launch request choosing it once gives, or `None` when it can't be chosen
/// or gives none.
#[must_use]
pub(crate) fn request_once(
    input: &LaunchReadinessInput,
    candidate: &LaunchCandidate,
) -> Option<TypedLaunchRequest> {
    let LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    if !archivefs_core::launch::launch_choice::is_choosable(plan, candidate) {
        return None;
    }
    request_if_chosen(input, plan, candidate)
}

/// Whether "Play once using …" on a held card can really start `candidate`
/// once ([`request_once`]).
#[must_use]
pub(crate) fn launchable_once(input: &LaunchReadinessInput, candidate: &LaunchCandidate) -> bool {
    request_once(input, candidate).is_some()
}

#[allow(clippy::too_many_arguments)]
fn typed_launch_request(
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
    dolphin: Option<&DolphinLaunchContext>,
    pcsx2: Option<&Pcsx2LaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xemu: Option<&XemuLaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
    amiga_whdload: Option<&AmigaWHDLoadLaunchContext>,
) -> Option<TypedLaunchRequest> {
    if let Some(request) = retroarch_launch_request(plan, candidate, retroarch) {
        let playlist = retroarch_playlist(candidate, retroarch);
        return Some(TypedLaunchRequest::RetroArch(request, playlist));
    }
    if let Some(context) = dolphin
        && let Some(request) = dolphin_launch_request(plan, candidate, context)
    {
        return Some(TypedLaunchRequest::Dolphin(request));
    }
    if let Some(context) = pcsx2
        && let Some(request) = pcsx2_launch_request(plan, candidate, context)
    {
        return Some(TypedLaunchRequest::Pcsx2(
            request,
            context.firmware_evidence.clone(),
        ));
    }
    if let Some(context) = amiga_whdload
        && let LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } = &candidate.target
        && let Some((candidate_adapter, candidate_profile, request)) =
            context
                .requests
                .iter()
                .find(|(candidate_adapter, candidate_profile, _)| {
                    candidate_adapter == adapter_id && candidate_profile == profile_id
                })
        && amiga_boot::whdload_status_allows_request(candidate)
    {
        let _ = (candidate_adapter, candidate_profile);
        return Some(TypedLaunchRequest::AmigaWHDLoad(request.clone()));
    }
    if let Some(context) = amiga_whdload
        && let LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } = &candidate.target
        && let Some((_, _, request)) = context
            .adf
            .iter()
            .find(|(adapter, profile, _)| adapter == adapter_id && profile == profile_id)
        && candidate.readiness == LaunchReadiness::Ready
        && candidate.blockers.is_empty()
        && candidate.warnings.is_empty()
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::FsUaeAdf(Box::new(request.clone())),
        ));
    }
    if let Some(context) = amiga_whdload
        && let LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } = &candidate.target
        && let Some((_, _, request)) = context
            .ipf_zip
            .iter()
            .find(|(adapter, profile, _)| adapter == adapter_id && profile == profile_id)
        && fsuae_ipf_zip_status_allows_request(candidate)
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::FsUaeIpfZip(Box::new(request.clone())),
        ));
    }
    #[cfg(target_os = "linux")]
    if let Some(context) = amiga_whdload
        && let LaunchTarget::Standalone {
            adapter_id,
            profile_id,
            ..
        } = &candidate.target
        && let Some((_, _, request)) = context
            .amiberry_adf
            .iter()
            .find(|(adapter, profile, _)| adapter == adapter_id && profile == profile_id)
        && amiberry_adf_status_allows_request(candidate, request)
    {
        return Some(TypedLaunchRequest::Standalone(
            StandaloneLaunchRequest::AmiberryAdf(Box::new(request.clone())),
        ));
    }
    standalone_launch_request(
        plan,
        candidate,
        duckstation,
        ppsspp,
        rpcs3,
        xemu,
        xenia,
        melonds,
    )
    .map(TypedLaunchRequest::Standalone)
}

/// What the request builder of this candidate's emulator says now, for the
/// builders that say why (Hatari, RMG, Stella, Snes9x, Mesen): `Err` is its
/// own reason for declining (the first of them), `Ok` that it accepts, `None`
/// that none of them applies.
fn builder_verdict(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Option<Result<(), String>> {
    let answers = [
        hatari::offer_for(plan, candidate).map(|offer| offer.map(drop)),
        rmg::offer_for(plan, candidate).map(|offer| offer.map(drop)),
        stella::offer_for(plan, candidate).map(|offer| offer.map(drop)),
        snes9x::offer_for(plan, candidate).map(|offer| offer.map(drop)),
        mesen::offer_for(plan, candidate).map(|offer| offer.map(drop)),
    ];
    let mut accepted = false;
    for answer in answers.into_iter().flatten() {
        match answer {
            Err(reason) => return Some(Err(reason)),
            Ok(()) => accepted = true,
        }
    }
    accepted.then_some(Ok(()))
}

fn candidate_emulator_name(candidate: &LaunchCandidate) -> Option<&'static str> {
    match &candidate.target {
        LaunchTarget::Standalone { adapter_id, .. } => match *adapter_id {
            "mesen" => Some("Mesen"),
            "duckstation" => Some("DuckStation"),
            "pcsx2" => Some("PCSX2"),
            "ppsspp" => Some("PPSSPP"),
            "melonds" => Some("melonDS"),
            "rpcs3" => Some("RPCS3"),
            "shadps4" => Some("shadPS4"),
            "xemu" => Some("xemu"),
            "cemu" => Some("Cemu"),
            "xenia" => Some("Xenia"),
            "amiberry" => Some("Amiberry"),
            "fsuae" => Some("FS-UAE"),
            "dolphin" => Some("Dolphin"),
            "scummvm" => Some("ScummVM"),
            "fuse" => Some("Fuse"),
            "tsugaru" => Some("Tsugaru"),
            "xroar" => Some("XRoar"),
            "azahar" => Some("Azahar"),
            "vita3k" => Some("Vita3K"),
            "vice" => Some("VICE"),
            "ryujinx" => Some("Ryujinx"),
            _ => None,
        },
        LaunchTarget::RetroArchCore { .. } => Some("RetroArch"),
    }
}

/// Standalone Flycast is the chosen Dreamcast route but cannot start: say
/// exactly why, naming Flycast, instead of a generic blocker. Nothing else
/// is started in its place.
fn flycast_blocker<'a>(
    plan: &LaunchPlan,
    preferred: impl Iterator<Item = &'a LaunchCandidate>,
) -> Option<GamerBlocker> {
    for candidate in preferred {
        if !matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "flycast",
                ..
            }
        ) {
            continue;
        }
        let reason = if let Some(blocker) = candidate.blockers.first() {
            blocker.detail.clone()
        } else if let Some(warning) = candidate.warnings.first() {
            format!(
                "EmuWiz only starts Flycast from a clean check: {}",
                warning.detail
            )
        } else if let Some(Err(reason)) = flycast::direct_offer_for(plan, candidate) {
            reason
        } else {
            continue;
        };
        return Some(GamerBlocker::new(
            GamerBlockerKind::NoSafeEmulator,
            format!("Flycast cannot start this game: {reason} Nothing else was started instead."),
        ));
    }
    None
}

/// The planner's own words when a profile cannot be bound and it keeps no
/// reason (see `launch/planning.rs`); any other blocker is more specific.
const PLANNER_GENERIC_NOT_ELIGIBLE: &str = "the discovered profile is not eligible";

/// The sentence for a chosen PCSX2 copy whose BIOS EmuWiz cannot verify.
pub(crate) const PS2_BIOS_UNCONFIRMED: &str = "EmuWiz can't confirm your PS2 BIOS yet. Add your PS2 BIOS file, or get the PS2 BIOS catalogue, in PCSX2's setup.";

/// What the player's saved PCSX2 choice means for this plan. Reads no file:
/// the plan already carries the truth worked out off the window thread
/// (Emulator Setup's `chosen_copy::unusable` and `explain`).
pub(crate) enum SavedCopy<'a> {
    /// No saved choice, or the plan has no PCSX2 route to apply one to.
    NoChoice,
    /// The plan says the chosen copy can't be used, in its own sentence
    /// (gone, drive away, not ready, choices unreadable...): shown unchanged.
    Stopped { sentence: String },
    /// The chosen copy and the plan's candidates for it.
    Found {
        name: String,
        candidates: Vec<&'a LaunchCandidate>,
    },
    /// A choice is saved but neither a stopped entry nor a matching profile
    /// is in the plan.
    Unmatched { name: String },
}

pub(crate) fn saved_pcsx2_copy<'a>(
    plan: &'a LaunchPlan,
    saved: Option<&archivefs_core::emulator_install_choice::Choice>,
) -> SavedCopy<'a> {
    use archivefs_core::emulator_install_choice::Choice;
    let Some(saved) = saved else {
        return SavedCopy::NoChoice;
    };
    let pcsx2: Vec<&LaunchCandidate> = plan
        .candidates
        .iter()
        .filter(|candidate| {
            matches!(
                candidate.target,
                LaunchTarget::Standalone {
                    adapter_id: "pcsx2",
                    ..
                }
            )
        })
        .collect();
    if pcsx2.is_empty() {
        return SavedCopy::NoChoice;
    }
    // The plan's own answer first: a candidate the chosen copy stops, with
    // the sentence Emulator Setup gave it.
    if let Some(sentence) = pcsx2
        .iter()
        .filter(|candidate| crate::emulator_setup::chosen_copy::stopped_by_chosen_copy(candidate))
        .find_map(|candidate| {
            candidate
                .blockers
                .iter()
                .find(|blocker| {
                    blocker.kind == LaunchBlockerKind::ProfileIneligible
                        && crate::emulator_setup::chosen_copy::is_chosen_copy_text(&blocker.detail)
                })
                .map(|blocker| blocker.detail.clone())
        })
    {
        return SavedCopy::Stopped { sentence };
    }
    let is_entry = |candidate: &&LaunchCandidate| {
        crate::emulator_setup::chosen_copy::stopped_by_chosen_copy(candidate)
            && matches!(&candidate.target, LaunchTarget::Standalone { profile_id, .. }
                if !profile_id.starts_with("pcsx2-"))
    };
    let is_flatpak = |candidate: &&LaunchCandidate| {
        matches!(&candidate.target, LaunchTarget::Standalone { profile_id, .. }
            if profile_id.starts_with("pcsx2-flatpak"))
    };
    let (name, candidates): (String, Vec<&LaunchCandidate>) = match saved {
        Choice::Flatpak { .. } => (
            "PCSX2 (Flatpak)".into(),
            pcsx2.iter().copied().filter(is_flatpak).collect(),
        ),
        Choice::Path { path } => (
            format!(
                "PCSX2 ({})",
                path.file_name().map_or_else(
                    || "the program you chose".into(),
                    |name| name.to_string_lossy().into_owned()
                )
            ),
            pcsx2
                .iter()
                .copied()
                .filter(|candidate| !is_flatpak(candidate) && !is_entry(candidate))
                .collect(),
        ),
    };
    if candidates.is_empty() {
        SavedCopy::Unmatched { name }
    } else {
        SavedCopy::Found { name, candidates }
    }
}

/// The saved PCSX2 choice, read once with the plan. Tests never read the
/// real saved choices.
pub(crate) fn saved_pcsx2_choice() -> Option<archivefs_core::emulator_install_choice::Choice> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        archivefs_core::emulator_install_choice::get("pcsx2")
    }
}

/// The blocked candidate to show. With a saved PCSX2 choice it is that
/// copy's, never another copy's; otherwise the one that gives a real reason:
/// one with a blocker other than the planner's generic "not eligible" (an
/// unchosen copy of the same emulator only ever carries that), else the first
/// blocked one.
pub(crate) fn most_specific_blocked<'a>(
    plan: &'a LaunchPlan,
    saved: Option<&archivefs_core::emulator_install_choice::Choice>,
) -> Option<&'a LaunchCandidate> {
    let among = |pool: Vec<&'a LaunchCandidate>| {
        let blocked = || pool.iter().copied().filter(|c| !c.blockers.is_empty());
        blocked()
            .find(|candidate| {
                candidate
                    .blockers
                    .iter()
                    .any(|blocker| blocker.detail != PLANNER_GENERIC_NOT_ELIGIBLE)
            })
            .or_else(|| blocked().next())
    };
    if let SavedCopy::Found { candidates, .. } = saved_pcsx2_copy(plan, saved) {
        return among(candidates);
    }
    among(plan.candidates.iter().collect())
}

/// The candidates Play would choose from: the remembered choice if there is
/// one, else the only eligible one, else all of them.
fn chosen_candidates(plan: &LaunchPlan) -> Vec<&LaunchCandidate> {
    let with = |preference| {
        plan.candidates
            .iter()
            .filter(|candidate| candidate.preference == preference)
            .collect::<Vec<_>>()
    };
    let remembered = with(CandidatePreference::Remembered);
    if !remembered.is_empty() {
        return remembered;
    }
    let sole = with(CandidatePreference::SoleEligible);
    if !sole.is_empty() {
        return sole;
    }
    plan.candidates.iter().collect()
}

/// The generic reason when nothing more specific explains a missing route.
pub(crate) const NO_SAFE_CANDIDATE_DETAIL: &str = "No safe emulator launch candidate is available.";

fn gamer_blocker_for_plan(
    plan: &LaunchPlan,
    retroarch_scanned: bool,
    standalone_scans_complete: bool,
) -> GamerBlocker {
    gamer_blocker_for_plan_with(
        plan,
        retroarch_scanned,
        standalone_scans_complete,
        saved_pcsx2_choice().as_ref(),
    )
}

fn gamer_blocker_for_plan_with(
    plan: &LaunchPlan,
    retroarch_scanned: bool,
    standalone_scans_complete: bool,
    saved_pcsx2: Option<&archivefs_core::emulator_install_choice::Choice>,
) -> GamerBlocker {
    let platform_has_standalone = plan
        .platform_id
        .as_deref()
        .and_then(archivefs_core::launch::launch_compatibility_for_platform)
        .is_some_and(|compatibility| !compatibility.standalone_adapters.is_empty());

    if let Some(candidate) = plan.candidates.iter().find(|candidate| {
        candidate.blockers.iter().any(|blocker| {
            matches!(
                blocker.kind,
                LaunchBlockerKind::ContentNotResolved
                    | LaunchBlockerKind::DolphinContentFormatUnsupported
                    | LaunchBlockerKind::Pcsx2ContentFormatUnsupported
                    | LaunchBlockerKind::DuckStationContentFormatUnsupported
                    | LaunchBlockerKind::PpssppContentFormatUnsupported
                    | LaunchBlockerKind::Rpcs3ContentFormatUnsupported
                    | LaunchBlockerKind::XemuContentFormatUnsupported
                    | LaunchBlockerKind::XeniaContentFormatUnsupported
            )
        })
    }) {
        let detail = candidate
            .blockers
            .iter()
            .find(|blocker| {
                matches!(
                    blocker.kind,
                    LaunchBlockerKind::ContentNotResolved
                        | LaunchBlockerKind::DolphinContentFormatUnsupported
                        | LaunchBlockerKind::Pcsx2ContentFormatUnsupported
                        | LaunchBlockerKind::DuckStationContentFormatUnsupported
                        | LaunchBlockerKind::PpssppContentFormatUnsupported
                        | LaunchBlockerKind::Rpcs3ContentFormatUnsupported
                        | LaunchBlockerKind::XemuContentFormatUnsupported
                        | LaunchBlockerKind::XeniaContentFormatUnsupported
                )
            })
            .map(|blocker| blocker.detail.clone())
            .unwrap_or_else(|| "game content needs preparation".into());
        return GamerBlocker::new(GamerBlockerKind::ContentNeedsPreparation, detail);
    }

    // Only a RetroArch PlayStation core whose CHD support cannot be confirmed
    // is available: say so and name the routes that can play it.
    if plan.candidates.iter().any(|candidate| {
        candidate
            .warnings
            .iter()
            .any(|warning| warning.kind == LaunchWarningKind::RetroArchChdSupportUnconfirmed)
    }) {
        return GamerBlocker::new(
            GamerBlockerKind::NoSafeEmulator,
            "The installed RetroArch PlayStation core may not be able to read CHD files, so Play is not offered. Install the PCSX ReARMed or SwanStation RetroArch core, or set up DuckStation, to play this game.",
        );
    }

    if let Some(candidate) = plan.candidates.iter().find(|candidate| {
        candidate.preference == CandidatePreference::Undetermined
            && (candidate
                .blockers
                .iter()
                .any(|blocker| matches!(blocker.kind, LaunchBlockerKind::AmbiguousCore))
                || candidate.warnings.iter().any(|warning| {
                    matches!(
                        warning.kind,
                        LaunchWarningKind::MultipleEligibleProfiles
                            | LaunchWarningKind::PreferredLaunchChoiceUnavailable
                    )
                }))
    }) {
        // A held preference explains itself first; it is never "no emulator".
        let detail = candidate
            .warnings
            .iter()
            .find(|warning| warning.kind == LaunchWarningKind::PreferredLaunchChoiceUnavailable)
            .map(|warning| warning.detail.clone())
            .or_else(|| {
                candidate
                    .blockers
                    .first()
                    .map(|blocker| blocker.detail.clone())
            })
            .or_else(|| {
                candidate
                    .warnings
                    .first()
                    .map(|warning| warning.detail.clone())
            })
            .unwrap_or_else(|| "more than one safe launch choice is available".into());
        return GamerBlocker::new(GamerBlockerKind::MultipleChoices, detail);
    }

    // A discovered but unsupported Mesen contract is distinct from absence
    // of an emulator; an unscanned RetroArch lane must not hide this reason.
    if let Some(blocker) = plan.candidates.iter().find_map(|candidate| {
        matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "mesen",
                ..
            }
        )
        .then(|| {
            candidate
                .blockers
                .iter()
                .find(|b| b.kind == LaunchBlockerKind::MesenBindingUnavailable)
        })
        .flatten()
    }) {
        return GamerBlocker::for_emulator(
            GamerBlockerKind::EmulatorSetupIncomplete,
            "Mesen",
            blocker.detail.clone(),
        );
    }

    if let Some(candidate) = plan.candidates.iter().find(|candidate| {
        candidate
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::NoInstallationCandidate)
    }) {
        if !standalone_scans_complete || (!retroarch_scanned && !platform_has_standalone) {
            return GamerBlocker::new(
                GamerBlockerKind::EmulatorNotChecked,
                "Emulator readiness has not been checked yet.",
            );
        }
        if let Some(platform) = plan.platform_id.as_deref()
            && let Some(compatibility) =
                archivefs_core::launch::launch_compatibility_for_platform(platform)
            && compatibility.standalone_adapters.len() == 1
        {
            let emulator = match compatibility.standalone_adapters[0] {
                "pcsx2" => "PCSX2",
                "duckstation" => "DuckStation",
                "ppsspp" => "PPSSPP",
                "melonds" => "melonDS",
                "rpcs3" => "RPCS3",
                "xemu" => "xemu",
                "xenia" => "Xenia",
                "dolphin" => "Dolphin",
                "snes9x" => "Snes9x",
                "openmsx" => "openMSX",
                adapter => adapter,
            };
            return GamerBlocker::for_emulator(
                GamerBlockerKind::EmulatorNotInstalled,
                emulator,
                candidate
                    .blockers
                    .first()
                    .map(|blocker| blocker.detail.clone())
                    .unwrap_or_else(|| "no installed profile was found".into()),
            );
        }
    }

    // The reason belongs to the copy Play would use: the player's chosen one
    // (or the only eligible one), never to another copy of the same emulator
    // that was not chosen.
    let saved_copy = saved_pcsx2_copy(plan, saved_pcsx2);
    // A saved PCSX2 choice names the copy: only that copy's reason, by its
    // name, and never another copy's.
    let chosen = match &saved_copy {
        SavedCopy::Found { candidates, .. } => candidates.clone(),
        _ => chosen_candidates(plan),
    };
    if !matches!(saved_copy, SavedCopy::NoChoice) && !standalone_scans_complete {
        // The search is still running: it decides nothing about the copy.
        return GamerBlocker::new(
            GamerBlockerKind::EmulatorNotChecked,
            "Emulator readiness has not been checked yet.",
        );
    }
    match &saved_copy {
        // The plan's own sentence for a chosen copy it can't use, unchanged.
        SavedCopy::Stopped { sentence } => {
            return GamerBlocker::for_emulator(
                GamerBlockerKind::EmulatorSetupIncomplete,
                "PCSX2",
                sentence.clone(),
            );
        }
        SavedCopy::Unmatched { name } => {
            return GamerBlocker::for_emulator(
                GamerBlockerKind::EmulatorSetupIncomplete,
                "PCSX2",
                format!("EmuWiz can't use {name} yet. Open Emulator Setup to see why."),
            );
        }
        SavedCopy::Found { .. } | SavedCopy::NoChoice => {}
    }
    // A chosen PCSX2 copy with nothing blocking it that still has no launch
    // request: its BIOS is there but EmuWiz cannot confirm it.
    if chosen.iter().any(|candidate| {
        candidate.blockers.is_empty()
            && matches!(
                candidate.target,
                LaunchTarget::Standalone {
                    adapter_id: "pcsx2",
                    ..
                }
            )
            && candidate.firmware == archivefs_core::launch::FirmwareReadiness::PresentUnverified
    }) {
        return GamerBlocker::for_emulator(
            GamerBlockerKind::EmulatorSetupIncomplete,
            "PCSX2",
            PS2_BIOS_UNCONFIRMED,
        );
    }
    if let Some(candidate) = chosen
        .iter()
        .find(|candidate| !candidate.blockers.is_empty())
        .copied()
        .or_else(|| most_specific_blocked(plan, saved_pcsx2))
    {
        // A specific reason beats the planner's generic "not eligible".
        let blocker = candidate
            .blockers
            .iter()
            .find(|blocker| blocker.detail != PLANNER_GENERIC_NOT_ELIGIBLE)
            .unwrap_or_else(|| candidate.blockers.first().expect("non-empty blockers"));
        // The chosen copy, with only the general reason: say that EmuWiz
        // can't use it yet, by its name; never borrow another copy's reason.
        let detail = match &saved_copy {
            SavedCopy::Found { name, .. } if blocker.detail == PLANNER_GENERIC_NOT_ELIGIBLE => {
                format!("EmuWiz can't use {name} yet. Open Emulator Setup to see why.")
            }
            SavedCopy::Found { name, .. } => format!("{name}: {}", blocker.detail),
            _ => blocker.detail.clone(),
        };
        let emulator = candidate_emulator_name(candidate);
        if matches!(
            blocker.kind,
            LaunchBlockerKind::ProfileIneligible
                | LaunchBlockerKind::RequiredFirmwareMissing
                | LaunchBlockerKind::CoreMissing
                | LaunchBlockerKind::RetroArchProfileMissing
                | LaunchBlockerKind::AmbiguousRetroArchProfile
                | LaunchBlockerKind::RetroArchCoreMismatch
                | LaunchBlockerKind::RetroArchExecutableMissing
                | LaunchBlockerKind::AmbiguousRetroArchExecutable
                | LaunchBlockerKind::RetroArchPathNotExact
                | LaunchBlockerKind::DolphinBindingUnavailable
                | LaunchBlockerKind::Pcsx2BindingUnavailable
                | LaunchBlockerKind::DuckStationBindingUnavailable
                | LaunchBlockerKind::PpssppBindingUnavailable
                | LaunchBlockerKind::Rpcs3BindingUnavailable
                | LaunchBlockerKind::XemuBindingUnavailable
                | LaunchBlockerKind::XeniaBindingUnavailable
        ) {
            return match emulator {
                Some(emulator) => GamerBlocker::for_emulator(
                    GamerBlockerKind::EmulatorSetupIncomplete,
                    emulator,
                    detail.clone(),
                ),
                None => GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, detail.clone()),
            };
        }
        return GamerBlocker::new(GamerBlockerKind::LaunchPlanInvalid, detail.clone());
    }

    if !standalone_scans_complete || (!retroarch_scanned && !platform_has_standalone) {
        return GamerBlocker::new(
            GamerBlockerKind::EmulatorNotChecked,
            "RetroArch has not been checked yet, and no standalone launch is ready.",
        );
    }
    GamerBlocker::new(GamerBlockerKind::NoSafeEmulator, NO_SAFE_CANDIDATE_DETAIL)
}

// One immediate-mode render call: the draw target, the plan/candidate being
// drawn, the read-only per-emulator contexts, and the mutable per-emulator
// launch states it toggles. A parameter struct would only rename the same
// arguments.
#[allow(clippy::too_many_arguments)]
fn show_candidate(
    ui: &mut egui::Ui,
    input: &LaunchReadinessInput,
    plan: &LaunchPlan,
    candidate: &LaunchCandidate,
    retroarch: Option<&RetroArchLaunchContext>,
    dolphin: Option<&DolphinLaunchContext>,
    pcsx2: Option<&Pcsx2LaunchContext>,
    duckstation: Option<&DuckStationLaunchContext>,
    ppsspp: Option<&PpssppLaunchContext>,
    rpcs3: Option<&Rpcs3LaunchContext>,
    xemu: Option<&XemuLaunchContext>,
    xenia: Option<&XeniaLaunchContext>,
    melonds: Option<&MelonDsLaunchContext>,
    retroarch_launch_state: &mut RetroArchLaunchState,
    dolphin_launch_state: &mut DolphinLaunchState,
    pcsx2_launch_state: &mut Pcsx2LaunchState,
    standalone_launch_state: &mut StandaloneLaunchState,
    amiga_whdload: Option<&AmigaWHDLoadLaunchContext>,
    amiga_whdload_launch_state: &mut AmigaWHDLoadLaunchState,
    launch_choices: &launch_choice::LaunchChoiceState,
    choice_action: &mut Option<launch_choice::LaunchChoiceAction>,
) -> bool {
    // Answers worked out off this thread ask this window to draw again.
    row_link::remember_window(ui.ctx());
    let mut open_doctor = false;
    // The one-time choice a Launch button of THIS card is made with: only
    // this candidate, only when it is the very program that choice names.
    let card_claim = card_claim(plan, candidate, launch_choices.once.as_ref());
    {
        use launch_choice::ClaimedStart;
        retroarch_launch_state.offer_claim(card_claim.clone());
        dolphin_launch_state.offer_claim(card_claim.clone());
        pcsx2_launch_state.offer_claim(card_claim.clone());
        amiga_whdload_launch_state.offer_claim(card_claim.clone());
        standalone_launch_state.offer_claim(card_claim);
    }
    widgets::card(ui, |ui| {
        let (name, profile) = target_labels(&candidate.target);
        let strict_mame_blocked = candidate.readiness == LaunchReadiness::Blocked
            && matches!(
                &candidate.target,
                LaunchTarget::Standalone {
                    adapter_id: "mame",
                    ..
                }
            );
        // Built once and used for both the badge and Play, so the page can't
        // say Ready while Play is withheld for an installation problem.
        let retroarch_request = matches!(candidate.target, LaunchTarget::RetroArchCore { .. })
            .then(|| retroarch_launch_request_checked(plan, candidate, retroarch));
        let installation_blocked = matches!(
            &retroarch_request,
            Some(Err(refusal)) if refusal.installation_problem()
        );
        let mgba_offer = mgba::offer_for(plan, candidate);
        let mgba_blocked = matches!(mgba_offer, Some(Err(_)));
        let custom_offer = custom::offer_for(plan, candidate);
        let custom_blocked = matches!(custom_offer, Some(Err(_)));
        let desmume_offer = desmume::offer_for(plan, candidate);
        let desmume_blocked = matches!(desmume_offer, Some(Err(_)));
        let stella_offer = stella::offer_for(plan, candidate);
        let stella_blocked = matches!(stella_offer, Some(Err(_)));
        #[cfg(target_os = "linux")]
        let atari800_offer = atari800::offer_for(plan, candidate);
        #[cfg(target_os = "linux")]
        let atari800_blocked = matches!(atari800_offer, Some(Err(_)));
        #[cfg(not(target_os = "linux"))]
        let atari800_blocked = false;
        #[cfg(target_os = "linux")]
        let caprice32_offer = caprice32::offer_for(plan, candidate);
        #[cfg(target_os = "linux")]
        let caprice32_blocked = matches!(caprice32_offer, Some(Err(_)));
        #[cfg(not(target_os = "linux"))]
        let caprice32_blocked = false;
        let snes9x_offer = snes9x::offer_for(plan, candidate);
        let snes9x_blocked = matches!(snes9x_offer, Some(Err(_)));
        let mesen_offer = mesen::offer_for(plan, candidate);
        let mesen_blocked = matches!(mesen_offer, Some(Err(_)));
        let sameboy_offer = sameboy::offer_for(plan, candidate);
        let sameboy_blocked = matches!(sameboy_offer, Some(Err(_)));
        let rmg_offer = rmg::offer_for(plan, candidate);
        let rmg_blocked = matches!(rmg_offer, Some(Err(_)));
        let readiness_override = (strict_mame_blocked
            || installation_blocked
            || mgba_blocked
            || custom_blocked
            || desmume_blocked
            || stella_blocked
            || atari800_blocked
            || caprice32_blocked
            || snes9x_blocked
            || mesen_blocked
            || sameboy_blocked
            || rmg_blocked)
            .then_some(("Needs attention", widgets::StatusTone::Blocked));
        let (readiness_label, readiness_tone) =
            readiness_override.unwrap_or_else(|| readiness_label_and_tone(candidate));

        let recommended = recommended_gba_candidate(plan, |c| {
            retroarch_launch_request_checked(plan, c, retroarch).is_ok()
        })
        .is_some_and(|index| std::ptr::eq(&plan.candidates[index], candidate));
        ui.horizontal_wrapped(|ui| {
            widgets::status_badge(ui, readiness_label, readiness_tone);
            ui.label(egui::RichText::new(&name).strong().size(15.0));
            if recommended {
                widgets::status_badge(ui, "Recommended", widgets::StatusTone::Success);
            }
        });
        ui.label(
            egui::RichText::new(&profile)
                .small()
                .color(theme::muted(ui)),
        );
        if strict_mame_blocked {
            ui.label("MAME cannot launch this set yet.");
        }
        ui.label(
            egui::RichText::new(format!(
                "Preference: {}",
                preference_label(candidate.preference)
            ))
            .small()
            .color(theme::muted(ui)),
        );
        // Offer a choice only where choosing would produce a real Launch
        // request through the very gate the Launch buttons use. An emulator
        // that can't be chosen for this game says why ("Can't be chosen for
        // this game" and its reason), so no one picks it blind.
        let launchable = archivefs_core::launch::launch_choice::is_choosable(plan, candidate)
            && launchable_if_chosen(input, plan, candidate);
        if let Some(choice) =
            launch_choice::show_controls(ui, plan, candidate, launch_choices, launchable)
        {
            *choice_action = Some(choice);
        }

        show_launch_recipe(
            ui,
            plan,
            candidate,
            retroarch,
            dolphin,
            pcsx2,
            duckstation,
            ppsspp,
            rpcs3,
            xenia,
            melonds,
            installation_blocked.then_some(("Needs attention", widgets::StatusTone::Blocked)),
        );

        if let Some(context) = dolphin {
            dolphin_profile_guidance::show(ui, plan, candidate, context);
        }
        controller_readiness::show(ui, plan, candidate, pcsx2);

        open_doctor = show_firmware_summary(ui, candidate);

        for blocker in &candidate.blockers {
            show_blocker(ui, blocker);
        }
        for warning in &candidate.warnings {
            show_warning(ui, warning);
        }

        widgets::technical_details(ui, (&name, &profile), |ui| {
            detail_label(
                ui,
                "Content resolved",
                &candidate.content.has_runnable_path().to_string(),
            );
            detail_label(
                ui,
                "Requires mount",
                &candidate.content.requires_mount.to_string(),
            );
            detail_label(ui, "Content provenance", &candidate.content.provenance);
        });

        if let Some(offer) = mesen_offer {
            mesen::show_offer(ui, standalone_launch_state, offer);
        }
        match retroarch_request {
            Some(Ok(request)) => {
                ui.add_space(6.0);
                let playlist = retroarch_playlist(candidate, retroarch);
                // RetroArch keeps a saved disk for these systems too (C64/128,
                // Amstrad CPC, X68000, PC-88): its Reset and "Use this one
                // again" belong beside its Play, as for a standalone emulator.
                let kept_row = retroarch_kept_disk_row(&request);
                show_launch_action(ui, retroarch_launch_state, request, playlist);
                if let Some(row) = kept_row {
                    kept_disk::show(ui, standalone_launch_state, &row, None);
                }
            }
            // Say why Play is withheld instead of leaving a Ready card with no
            // action. Refusals for a candidate that never reached Ready are
            // already explained by its blockers above.
            Some(Err(refusal))
                if refusal.installation_problem()
                    || candidate.readiness == LaunchReadiness::Ready =>
            {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().warn_fg_color, refusal.message());
            }
            _ => {}
        }
        if let Some(context) = dolphin
            && let Some(request) = dolphin_launch_request(plan, candidate, context)
        {
            ui.add_space(6.0);
            show_dolphin_launch_action(ui, dolphin_launch_state, request);
        }
        if let Some(context) = pcsx2
            && let Some(request) = pcsx2_launch_request(plan, candidate, context)
        {
            ui.add_space(6.0);
            #[cfg(target_os = "linux")]
            pcsx2_launch_state
                .cheats
                .show(ui, &request, &context.firmware_evidence);
            show_pcsx2_launch_action(
                ui,
                pcsx2_launch_state,
                request,
                context.firmware_evidence.clone(),
            );
        }
        if let Some(request) = standalone_launch_request(
            plan,
            candidate,
            duckstation,
            ppsspp,
            rpcs3,
            xemu,
            xenia,
            melonds,
        ) {
            ui.add_space(6.0);
            if let StandaloneLaunchRequest::OpenMsx(ref request, _) = request {
                ui.small(format!(
                    "openMSX installation found · planned machine {} · direct {} cartridge (machine files are not inspected)",
                    request.expected_machine,
                    if request.expected_platform_id == "MSX" {
                        ".mx1"
                    } else {
                        ".mx2"
                    },
                ));
            }
            show_standalone_launch_action(ui, standalone_launch_state, request);
        }
        if let Some(offer) = mgba_offer {
            mgba::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(offer) = custom_offer {
            custom::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(offer) = desmume_offer {
            desmume::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(offer) = stella_offer {
            stella::show_offer(ui, standalone_launch_state, offer);
        }
        #[cfg(target_os = "linux")]
        if let Some(offer) = atari800_offer {
            atari800::show_offer(ui, standalone_launch_state, offer);
        }
        #[cfg(target_os = "linux")]
        if let Some(offer) = caprice32_offer {
            caprice32::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(offer) = snes9x_offer {
            snes9x::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(offer) = sameboy_offer {
            sameboy::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(offer) = rmg_offer {
            rmg::show_offer(ui, standalone_launch_state, offer);
        }
        if let Some(context) = amiga_whdload {
            amiga_boot::show_configuration(ui, candidate, context);
        }
        // FS-UAE for a zipped IPF set: install (or undo) its IPF plugin here.
        if let Some(context) = amiga_whdload
            && let LaunchTarget::Standalone {
                adapter_id: "fsuae",
                profile_id,
                ..
            } = &candidate.target
            && let Some((_, _, request)) = context
                .ipf_zip
                .iter()
                .find(|(_, profile, _)| profile == profile_id)
        {
            ui.add_space(6.0);
            component_repair::show_fsuae_plugin_repair(ui, &request.plugins_dir);
            component_repair::show_fsuae_states(ui, request);
            component_repair::show_fsuae_disk_progress(ui, request);
        }
        if let Some(context) = amiga_whdload
            && let Some(TypedLaunchRequest::AmigaWHDLoad(request)) = typed_launch_request(
                plan,
                candidate,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(context),
            )
        {
            ui.add_space(6.0);
            show_amiga_whdload_launch_action(ui, amiga_whdload_launch_state, request);
        }
        if let Some(context) = amiga_whdload
            && let Some(TypedLaunchRequest::Standalone(request)) = typed_launch_request(
                plan,
                candidate,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(context),
            )
            && is_amiga_floppy_request(&request)
        {
            ui.add_space(6.0);
            show_standalone_launch_action(ui, standalone_launch_state, request);
        }
    });
    {
        use launch_choice::ClaimedStart;
        retroarch_launch_state.offer_claim(None);
        dolphin_launch_state.offer_claim(None);
        pcsx2_launch_state.offer_claim(None);
        amiga_whdload_launch_state.offer_claim(None);
        standalone_launch_state.offer_claim(None);
    }
    open_doctor
}

/// The standalone Amiga floppy routes offered from the Amiga launch context.
fn is_amiga_floppy_request(request: &StandaloneLaunchRequest) -> bool {
    match request {
        StandaloneLaunchRequest::FsUaeAdf(_) | StandaloneLaunchRequest::FsUaeIpfZip(_) => true,
        #[cfg(target_os = "linux")]
        StandaloneLaunchRequest::AmiberryAdf(_) => true,
        _ => false,
    }
}

/// What EmuWiz can honestly say once melonDS has exited: the process result,
/// never whether the game booted or played.
fn melonds_exit_line(report: &archivefs_core::launch::process_spawn::ProcessExitReport) -> String {
    exit_line("melonDS", report)
}

/// Whether choosing native Caprice32 would produce a real launch request,
/// for the emulator chooser's own "can this be chosen" gate.
#[cfg(test)]
fn caprice32_launchable(plan: &LaunchPlan, candidate: &LaunchCandidate) -> bool {
    #[cfg(target_os = "linux")]
    {
        matches!(caprice32::offer_for(plan, candidate), Some(Ok(_)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (plan, candidate);
        false
    }
}

/// Whether choosing native Atari800 would produce a real launch request, for
/// the emulator chooser's own "can this be chosen" gate.
#[cfg(test)]
fn atari800_launchable(plan: &LaunchPlan, candidate: &LaunchCandidate) -> bool {
    #[cfg(target_os = "linux")]
    {
        matches!(atari800::offer_for(plan, candidate), Some(Ok(_)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (plan, candidate);
        false
    }
}

/// The same honest wording for any adapter: a process result only. A start
/// that ended with an error is said in plain words, never with what the
/// program printed (that is in [`exit_failure_text`]'s technical part).
fn exit_line(
    name: &str,
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> String {
    match &report.status {
        Ok(status) if status.success() => {
            format!("{name} exited normally; this does not prove the game ran.")
        }
        _ => ended_words::of_failed_exit(name, report)
            .map_or_else(|| format!("{name} was closed."), |words| words.sentence),
    }
}

/// What a launch state keeps when an emulator ended with an error: the plain
/// sentence, then the technical part. `None` for a normal close and for a stop
/// the player or EmuWiz asked for.
fn exit_failure_text(
    name: &str,
    report: &archivefs_core::launch::process_spawn::ProcessExitReport,
) -> Option<String> {
    ended_words::failure_text(name, report)
}

pub(crate) fn show_standalone_launch_action(
    ui: &mut egui::Ui,
    state: &mut StandaloneLaunchState,
    mut request: StandaloneLaunchRequest,
) {
    if let Err(detail) = state.bind_cue_review(&mut request) {
        ui.label(detail);
        return;
    }
    let (path, adapter) = request.key();
    let same = state
        .tracked
        .as_ref()
        .is_some_and(|(p, a, _)| *p == path && *a == adapter);
    melonds_cheats::show_chooser(ui, state, &request);
    scummvm_profile::show_chooser(ui, state, &request);
    #[cfg(target_os = "linux")]
    if let StandaloneLaunchRequest::AmiberryAdf(adf) = &request {
        kept_disk::show(ui, state, &adf.reviewed.request.selected_content, None);
    }
    if request.plays_kept_disk() && !state.is_active() && state.kept_disk.is_acting() {
        ui.label(kept_disk::PLAY_WAITS);
        return;
    }
    if same {
        // Cemu's owned lifecycle is rendered independently of readiness, so
        // Stop remains usable when this preview expires or becomes blocked.
        if matches!(
            state.tracked,
            Some((
                _,
                _,
                StandaloneLaunchStage::Running(StandaloneProcess::Cemu(_))
                    | StandaloneLaunchStage::Exited(StandaloneProcess::Cemu(_))
            ))
        ) {
            return;
        }
        let label = match state.tracked.as_ref().map(|(_, _, stage)| stage) {
            Some(StandaloneLaunchStage::Starting(_)) => "Launching…",
            Some(
                StandaloneLaunchStage::Running(StandaloneProcess::ViceTrainers(session))
                | StandaloneLaunchStage::Exited(StandaloneProcess::ViceTrainers(session)),
            ) => vice::trainers::phase_label(session),
            Some(StandaloneLaunchStage::Running(_)) => "Running",
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Custom(p))) => {
                if p.exit_report().and_then(custom::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Mgba(p))) => {
                if p.exit_report().and_then(mgba::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Desmume(p))) => {
                if p.exit_report().and_then(desmume::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Stella(p))) => {
                if p.exit_report().and_then(stella::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            #[cfg(target_os = "linux")]
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Atari800(launched))) => {
                if atari800::exit_failure(launched).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            #[cfg(target_os = "linux")]
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Caprice32(launched))) => {
                if caprice32::exit_failure(launched).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Hatari(p))) => {
                if p.exit_report().and_then(hatari::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Beebjit(p))) => {
                if p.exit_report().and_then(beebjit::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Pocket(system, p))) => {
                if p.exit_report()
                    .and_then(|report| pocket::exit_failure(*system, report))
                    .is_some()
                {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Ryujinx(p))) => {
                if p.exit_report().and_then(ryujinx::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Snes9x(p))) => {
                if p.exit_report().and_then(snes9x::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Mesen(p))) => {
                if mesen::exit_failure(p).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::SameBoy(p))) => {
                if p.exit_report().and_then(sameboy::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(StandaloneProcess::Rmg(p))) => {
                if p.exit_report().and_then(rmg::exit_failure).is_some() {
                    "Failed"
                } else {
                    "Exited"
                }
            }
            Some(StandaloneLaunchStage::Exited(_)) => "Process exited",
            Some(StandaloneLaunchStage::Failed(_)) => "Launch failed",
            None => "Launch",
        };
        ui.label(label);
        if matches!(
            state.tracked.as_ref().map(|(_, _, stage)| stage),
            Some(StandaloneLaunchStage::Running(StandaloneProcess::Flycast(
                _
            )))
        ) && let Some(note) = crate::vmu_link::note()
        {
            ui.small(note);
        }
        match state.tracked.as_mut() {
            Some((
                _,
                _,
                StandaloneLaunchStage::Exited(StandaloneProcess::MelonDsCheats(session)),
            )) => {
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
                for line in melonds_cheats::session_summary(session) {
                    ui.label(line);
                }
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::MelonDsCheats(_)))) => {
                ui.small(melonds_cheats::activation_label());
            }
            Some((
                _,
                _,
                StandaloneLaunchStage::Running(StandaloneProcess::ScummVmTrainer(process)),
            )) => {
                ui.small("ScummVM process started with the saved trainer profile you chose. Starting is all EmuWiz can confirm: it cannot see the game, and ScummVM does not report whether a trainer option took effect.");
                if !process.inherited.is_empty() {
                    ui.small(format!(
                        "Kept from your ScummVM settings: {}.",
                        process
                            .inherited
                            .iter()
                            .map(|(k, _)| k.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                for (key, reason) in &process.not_inherited {
                    ui.small(format!("Not carried over: {key} ({reason})."));
                }
            }
            Some((
                _,
                _,
                StandaloneLaunchStage::Running(StandaloneProcess::DuckStation(process)),
            )) => {
                ui.small(format!("DuckStation running · PID {}", process.pid));
                ui.small("Starting the process does not prove the game ran.");
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Tsugaru(p)))) => {
                ui.small(format!("Tsugaru running · PID {}", p.pid));
                ui.small("Starting the process does not prove the game ran.");
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Mgba(p)))) => {
                mgba::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Custom(p)))) => {
                custom::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Desmume(p)))) => {
                desmume::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Stella(p)))) => {
                stella::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Hatari(p)))) => {
                hatari::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Beebjit(p)))) => {
                beebjit::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Pocket(system, p)))) => {
                pocket::show_running(ui, *system, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Ryujinx(p)))) => {
                ryujinx::show_running(ui, p);
            }
            #[cfg(target_os = "linux")]
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Atari800(launched)))) => {
                atari800::show_running(ui, launched);
            }
            #[cfg(target_os = "linux")]
            Some((
                _,
                _,
                StandaloneLaunchStage::Running(StandaloneProcess::Caprice32(launched)),
            )) => {
                caprice32::show_running(ui, launched);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Snes9x(p)))) => {
                snes9x::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Mesen(p)))) => {
                mesen::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::SameBoy(p)))) => {
                sameboy::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Rmg(p)))) => {
                rmg::show_running(ui, p);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::AmiberryCd(p)))) => {
                ui.small(format!("Amiberry CD running · PID {}", p.pid));
                ui.small("Starting the process does not prove the game ran.");
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::ScummVm(_)))) => {
                ui.small("ScummVM process started; EmuWiz cannot tell whether the game itself is running.");
            }
            Some((
                _,
                _,
                StandaloneLaunchStage::Running(StandaloneProcess::ViceTrainers(session)),
            )) => {
                vice::trainers::show_receipt(ui, session);
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::Vice(process)))) => {
                ui.small(format!("VICE running · PID {}", process.pid));
                ui.small("Starting the process does not prove the game ran.");
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::OpenMsx(process)))) => {
                ui.small(format!("openMSX running · PID {}", process.pid));
                ui.small("Starting the process does not prove the game ran.");
            }
            Some((_, _, StandaloneLaunchStage::Running(StandaloneProcess::DosBox(process)))) => {
                ui.small(format!(
                    "DOSBox running in the sandbox · PID {}",
                    process.pid
                ));
                ui.small("Starting the process does not prove the game ran.");
            }
            Some((_, _, StandaloneLaunchStage::Exited(process))) => {
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
                if let StandaloneProcess::Tsugaru(p) = process
                    && let Some(report) = p.poll()
                {
                    ui.label(exit_line("Tsugaru", report));
                }
                if let StandaloneProcess::Mgba(p) = process {
                    mgba::show_exited(ui, p);
                }
                if let StandaloneProcess::Custom(p) = process {
                    custom::show_exited(ui, p);
                }
                if let StandaloneProcess::Desmume(p) = process {
                    desmume::show_exited(ui, p);
                }
                if let StandaloneProcess::Stella(p) = process {
                    stella::show_exited(ui, p);
                }
                if let StandaloneProcess::Hatari(p) = process {
                    hatari::show_exited(ui, p);
                }
                if let StandaloneProcess::Beebjit(p) = process {
                    beebjit::show_exited(ui, p);
                }
                if let StandaloneProcess::Pocket(system, p) = process {
                    pocket::show_exited(ui, *system, p);
                }
                if let StandaloneProcess::Ryujinx(p) = process {
                    ryujinx::show_exited(ui, p);
                }
                #[cfg(target_os = "linux")]
                if let StandaloneProcess::Atari800(launched) = process {
                    atari800::show_exited(ui, launched);
                }
                #[cfg(target_os = "linux")]
                if let StandaloneProcess::Caprice32(launched) = process {
                    caprice32::show_exited(ui, launched);
                }
                if let StandaloneProcess::Snes9x(p) = process {
                    snes9x::show_exited(ui, p);
                }
                if let StandaloneProcess::Mesen(p) = process {
                    mesen::show_exited(ui, p);
                }
                if let StandaloneProcess::SameBoy(p) = process {
                    sameboy::show_exited(ui, p);
                }
                if let StandaloneProcess::Rmg(p) = process {
                    rmg::show_exited(ui, p);
                }
                if let StandaloneProcess::AmiberryCd(p) = process
                    && let Some(report) = p.poll()
                {
                    ui.label(exit_line("Amiberry CD", report));
                }
                if let StandaloneProcess::DuckStation(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("DuckStation", report));
                }
                if let StandaloneProcess::Pcsx2(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("PCSX2", report));
                }
                if let StandaloneProcess::MelonDs(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(melonds_exit_line(report));
                }
                if let StandaloneProcess::ScummVm(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("ScummVM", report));
                }
                if let StandaloneProcess::ViceTrainers(session) = process {
                    vice::trainers::show_receipt(ui, session);
                }
                if let StandaloneProcess::Vice(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("VICE", report));
                }
                if let StandaloneProcess::OpenMsx(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("openMSX", report));
                }
                if let StandaloneProcess::Azahar(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("Azahar", report));
                }
                if let StandaloneProcess::Vita3k(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("Vita3K", report));
                }
                if let StandaloneProcess::OpenRct2(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("OpenRCT2", report));
                }
                if let StandaloneProcess::DosBox(process) = process
                    && let Some(report) = process.poll()
                {
                    ui.label(exit_line("DOSBox", report));
                }
                if let StandaloneProcess::ScummVmTrainer(process) = process {
                    if let Some(report) = process.poll() {
                        ui.label(exit_line("ScummVM", report));
                    }
                    ui.label("It was started with the saved trainer profile you chose. EmuWiz did not observe whether any trainer option took effect.");
                    if let Some(Err(e)) = process.cleanup_result() {
                        ui.label(format!("The private profile copy could not be removed: {e}. Your own ScummVM configuration and saves were not changed."));
                    }
                }
            }
            Some((_, _, StandaloneLaunchStage::Failed(detail))) => {
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
                ui.label(
                    egui::RichText::new(detail.as_str())
                        .small()
                        .color(theme::muted(ui)),
                );
            }
            _ => {}
        }
        if adapter == "duckstation" && !state.is_active() {
            let changed = state.cue_review_changes();
            if !changed.is_empty() {
                ui.label(format!(
                    "The CUE/BIN files changed after the preview: {}. Review their current state before another launch.",
                    changed.join(", ")
                ));
                if ui.button("Recheck CUE/BIN files").clicked() {
                    state.clear_cue_review();
                    state.tracked = None;
                    return;
                }
            } else if ui.button("Launch DuckStation again (recheck)").clicked() {
                state.start(request);
                return;
            }
        }
        if adapter == "tsugaru"
            && !state.is_active()
            && ui.button("Launch Tsugaru again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "mgba"
            && !state.is_active()
            && ui.button("Launch mGBA again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "desmume"
            && !state.is_active()
            && ui.button("Launch DeSmuME again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "stella"
            && !state.is_active()
            && ui.button("Launch Stella again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        #[cfg(target_os = "linux")]
        if adapter == atari800::ADAPTER_KEY
            && !state.is_active()
            && ui.button("Launch Atari800 again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        #[cfg(target_os = "linux")]
        if adapter == caprice32::ADAPTER_KEY
            && !state.is_active()
            && ui.button("Launch Caprice32 again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "snes9x"
            && !state.is_active()
            && ui.button("Launch Snes9x again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "mesen"
            && !state.is_active()
            && ui.button("Launch Mesen again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "sameboy"
            && !state.is_active()
            && ui.button("Launch SameBoy again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "rmg"
            && !state.is_active()
            && ui.button("Launch RMG again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "amiberry_cd"
            && !state.is_active()
            && ui.button("Launch Amiberry CD again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "vita3k"
            && !state.is_active()
            && ui.button("Launch Vita3K again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if let Some(label) = ryujinx::again_label(&adapter)
            && !state.is_active()
            && ui.button(label).clicked()
        {
            state.start(request);
            return;
        }
        if openrct2::is_openrct2(&adapter)
            && !state.is_active()
            && ui.button("Play with OpenRCT2 again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "azahar"
            && !state.is_active()
            && ui.button("Launch Azahar again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "xroar"
            && !state.is_active()
            && ui.button("Launch XRoar again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "flycast"
            && !state.is_active()
            && ui.button("Launch Flycast again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "vice"
            && !state.is_active()
            && ui.button("Play in VICE again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "melonds"
            && !state.is_active()
            && ui.button("Launch melonDS again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == "scummvm"
            && !state.is_active()
            && ui.button("Launch ScummVM again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        if adapter == dosbox::ADAPTER_KEY
            && !state.is_active()
            && ui.button("Play in DOSBox again (recheck)").clicked()
        {
            state.start(request);
            return;
        }
        #[cfg(target_os = "linux")]
        if adapter == "shadps4"
            && !state.is_active()
            && ui.button("Launch shadPS4 again (recheck)").clicked()
        {
            state.start(request);
        }
        return;
    }
    let label = match state.melonds_cheats.as_ref() {
        Some(choice) if adapter == "melonds" && choice.chosen_count() > 0 => {
            format!("Launch {adapter} with {} cheat(s)", choice.chosen_count())
        }
        _ if adapter == "amiberry_cd" => "Launch Amiberry CD".to_string(),
        _ if adapter == dosbox::ADAPTER_KEY => "Play in DOSBox".to_string(),
        _ if adapter == "vice" => "Play in VICE".to_string(),
        _ if adapter == ryujinx::PLAY_KEY => "Play in Ryujinx".to_string(),
        _ if adapter == ryujinx::SETUP_KEY => "Open Ryujinx to install keys".to_string(),
        _ if openrct2::is_openrct2(&adapter) => {
            "Play with OpenRCT2 (alternative to the original game)".to_string()
        }
        // ScummVM's Play reads as the product name, like its recheck button.
        _ if adapter == "scummvm" => format!("Launch {}", request.adapter_name()),
        _ => format!("Launch {adapter}"),
    };
    if ui.button(label).clicked() {
        state.start(request);
    }
}

fn show_amiga_whdload_launch_action(
    ui: &mut egui::Ui,
    state: &mut AmigaWHDLoadLaunchState,
    request: WHDLoadLaunchInput,
) {
    crate::cheats_mods::whdload_trainer_flow::show_launch_status(
        ui,
        Some(request.profile.emulator),
    );
    if request.profile.emulator == archivefs_core::patch_manager::AmigaEmulatorKind::FsUae {
        ui.small(WHDLOAD_SAVES_NOT_KEPT);
    }
    let same_request = state.tracked.as_ref().is_some_and(|(path, adapter, _)| {
        let request_path = request
            .target
            .as_ref()
            .map(|target| target.package_path.as_path());
        let request_adapter = match request.profile.emulator {
            archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry => "amiberry",
            archivefs_core::patch_manager::AmigaEmulatorKind::FsUae => "fsuae",
        };
        request_path == Some(path.as_path()) && request_adapter == adapter
    });
    if same_request {
        match state.tracked.as_ref().map(|(_, _, stage)| stage) {
            Some(AmigaWHDLoadStage::Starting(_)) => {
                ui.label("Launching WHDLoad…");
            }
            Some(AmigaWHDLoadStage::Running(_)) => {
                ui.label("WHDLoad running");
            }
            Some(AmigaWHDLoadStage::Exited(_)) => {
                ui.label("WHDLoad process exited");
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
            }
            Some(AmigaWHDLoadStage::Failed(detail)) => {
                ui.label("WHDLoad launch failed");
                ui.small("Historical result from the last launch attempt.");
                ui.label(egui::RichText::new(detail).small().color(theme::muted(ui)));
            }
            None => {}
        }
        if state.is_active() {
            return;
        }
    }
    let label = match request.profile.emulator {
        archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry => "Amiberry",
        archivefs_core::patch_manager::AmigaEmulatorKind::FsUae => "FS-UAE",
    };
    let action = if same_request { "Retry" } else { "Launch" };
    if ui
        .add_enabled(
            !state.is_active(),
            egui::Button::new(format!("{action} {label} WHDLoad")),
        )
        .clicked()
    {
        state.start(request);
    }
}

/// Cheats, pokes and multi-disc playlists are not supported for a zipped
/// cartridge: launch would refuse the ZIP, so readiness says so up front.
const ZIPPED_NO_EXTRAS_NOTE: &str =
    "Cheats and pokes aren't supported for games inside an archive yet; plain Play works.";

pub(crate) fn is_zipped_cartridge_request(request: &RetroArchLaunchRequest) -> bool {
    archivefs_core::archive_mount_stage::is_staged_request(
        &request.selected_content_path,
        &request.expected_platform_id,
    )
}

/// The reason Play must be Blocked for a zipped cartridge with an unsupported
/// workflow chosen, or `None` for plain Play (and for any non-ZIP request).
pub(crate) fn zipped_play_block_reason(
    request: &RetroArchLaunchRequest,
    cheats_selected: bool,
    multi_disc: bool,
) -> Option<&'static str> {
    if !is_zipped_cartridge_request(request) {
        return None;
    }
    if cheats_selected {
        Some("Blocked: cheats and pokes aren't supported for zipped games yet.")
    } else if multi_disc {
        Some("Blocked: multi-disc play isn't supported for zipped games.")
    } else {
        None
    }
}

/// Shown instead of an enabled Play button while another game's RetroArch is
/// starting or running (one tracked launch at a time).
pub(crate) const RETROARCH_BUSY_HINT: &str = "RetroArch is already running for another game";

/// Why no RetroArch game starts for the moment the closed launch's files are
/// still being saved and put away.
pub(crate) fn finishing_sentence(game: &str) -> String {
    format!(
        "EmuWiz is still saving and putting away the files of {game}'s RetroArch launch. Another \
         RetroArch game can be started in a moment."
    )
}

/// What a launch that was to start again without a cheat says when its
/// RetroArch's close could not be proven: it is not started on its own later.
pub(crate) const RESTART_DROPPED: &str = "This game was not started again without that cheat: \
     EmuWiz could not tell whether RetroArch had closed. Press Play again when you want to play it.";

/// Why no RetroArch game starts while an earlier launch waits for its
/// RetroArch to close, and what helps. Other emulators are not held up.
pub(crate) fn waiting_for_close_sentence(game: &str) -> String {
    format!(
        "EmuWiz is still waiting for {game}'s RetroArch to close, so no other RetroArch game can \
         be started yet. Close RetroArch, or restart EmuWiz (the RetroArch settings changed \
         during that game are then not saved). Games for other emulators can be played."
    )
}

/// The game the saved-disk panel is shown for beside RetroArch's Play: the
/// selected content where RetroArch plays from a saved disk EmuWiz keeps
/// (`game_working_copy::applies`), nothing where it does not.
fn retroarch_kept_disk_row(request: &RetroArchLaunchRequest) -> Option<std::path::PathBuf> {
    archivefs_core::launch::game_working_copy::applies(
        &request.expected_platform_id,
        &request.selected_content_path,
    )
    .then(|| request.selected_content_path.clone())
}

/// Renders the user-facing "Play" action for one eligible candidate while
/// retaining the adapter name for technical clarity,
/// entirely from an owned snapshot of `launch_state` so the click handler
/// below never needs to mutate `launch_state` while a borrow of it is still
/// live from a `match`.
fn show_launch_action(
    ui: &mut egui::Ui,
    launch_state: &mut RetroArchLaunchState,
    request: RetroArchLaunchRequest,
    playlist: Option<crate::multidisc_launch_view::PlaylistHandoff>,
) {
    let busy = launch_state.is_active() || launch_state.waiting_for_close().is_some();
    if launch_state.kept_disk_moving
        && !busy
        && archivefs_core::launch::game_working_copy::applies(
            &request.expected_platform_id,
            &request.selected_content_path,
        )
    {
        ui.label(kept_disk::PLAY_WAITS);
        return;
    }
    let zipped = is_zipped_cartridge_request(&request);
    if !zipped && let Some(selected) = launch_state.classic_pokes.show(ui, &request, busy) {
        launch_state.start_with_pokes(request.clone(), selected);
    }
    let display = launch_state.display_for(&request);
    show_retroarch_launch_feedback(ui, &display);
    if let Some(note) = launch_state.cheat_tracking_warning_for(&request) {
        note.show(ui);
    }
    for line in launch_state.cheat_lines(&request) {
        ui.small(line);
    }
    if !zipped {
        retroarch_cheats::show_chooser(ui, launch_state, &request, playlist.is_some());
    }
    let cheat_count = launch_state
        .cheats
        .as_ref()
        .filter(|choice| choice.matches(&request) && playlist.is_none())
        .map(retroarch_cheats::Choice::ticked_count)
        .filter(|count| *count > 0);
    if zipped {
        ui.small(ZIPPED_NO_EXTRAS_NOTE);
        if let Some(reason) =
            zipped_play_block_reason(&request, cheat_count.is_some(), playlist.is_some())
        {
            ui.add_enabled(false, egui::Button::new("Play — Launch RetroArch"));
            ui.small(reason);
            return;
        }
    }
    let label = match cheat_count {
        Some(count) => format!("Play — Launch RetroArch with {count} cheat(s)"),
        None => "Play — Launch RetroArch".to_string(),
    };
    let launch =
        |state: &mut RetroArchLaunchState,
         request: RetroArchLaunchRequest,
         playlist: Option<crate::multidisc_launch_view::PlaylistHandoff>| {
            if cheat_count.is_some() && playlist.is_none() {
                state.start_with_cheats(request);
            } else {
                state.start(request, playlist);
            }
        };

    match display {
        RetroArchLaunchDisplay::Idle => {
            if launch_state.blocked_by_other_launch(&request) {
                ui.add_enabled(false, egui::Button::new(&label));
                ui.small(launch_state.busy_hint());
            } else if ui.button(&label).clicked() {
                launch(launch_state, request, playlist);
            }
        }
        RetroArchLaunchDisplay::Starting => {
            ui.add_enabled(false, egui::Button::new("Starting RetroArch…"));
        }
        RetroArchLaunchDisplay::Running { .. } => {
            ui.add_enabled(false, egui::Button::new("Play — Launch RetroArch"));
        }
        RetroArchLaunchDisplay::Exited { .. } if launch_state.waiting_for_close().is_some() => {
            ui.add_enabled(false, egui::Button::new(&label));
            ui.small(launch_state.busy_hint());
        }
        RetroArchLaunchDisplay::Exited { .. } => {
            if ui.button(&label).clicked() {
                launch(launch_state, request, playlist);
            }
        }
        RetroArchLaunchDisplay::Failed { .. } => {
            if ui.button(&label).clicked() {
                launch(launch_state, request, playlist);
            }
        }
    }
}

/// Shared launch outcome/status renderer. It deliberately owns no button and
/// cannot start a process; each view keeps its own control styling while both
/// expose the exact same executor result and actionable failure detail.
pub(crate) fn show_retroarch_launch_feedback(ui: &mut egui::Ui, display: &RetroArchLaunchDisplay) {
    match display {
        RetroArchLaunchDisplay::Idle | RetroArchLaunchDisplay::Starting => {}
        RetroArchLaunchDisplay::Running { pid } => {
            widgets::status_badge(ui, "RetroArch running", widgets::StatusTone::Success);
            ui.label(egui::RichText::new(format!("PID {pid}")).small());
        }
        RetroArchLaunchDisplay::Exited {
            success,
            status_detail,
            stderr_tail,
            stop_outcome,
            forced_stop,
            saves,
            failure,
        } => {
            // A save problem comes first and is never folded into how the
            // process ended: a clean exit is exactly why it would be missed.
            match saves {
                SaveCheck::WriteFailed {
                    headline,
                    explanation,
                    next_step,
                } => {
                    widgets::banner(ui, headline, explanation, widgets::StatusTone::Blocked);
                    ui.small(next_step);
                }
                SaveCheck::AtRisk {
                    headline,
                    explanation,
                    next_step,
                } => {
                    widgets::banner(ui, headline, explanation, widgets::StatusTone::Warning);
                    ui.small(next_step);
                }
                SaveCheck::NoFailureDetected { .. } | SaveCheck::Unavailable { .. } => {}
            }
            if *forced_stop {
                widgets::banner(
                    ui,
                    "RetroArch forced to close",
                    retroarch_stop::FORCED_EXIT,
                    widgets::StatusTone::Warning,
                );
                ui.small(format!("Exit status: {status_detail}"));
                if let Some(stderr_tail) = stderr_tail {
                    widgets::technical_details(ui, "retroarch-forced-stderr", |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(stderr_tail).monospace()).wrap(),
                        );
                    });
                }
            } else if let Some(summary) = retroarch_stop::requested_exit(*stop_outcome, *success) {
                let summary = if *success && saves.is_problem() {
                    (
                        "RetroArch closed after you asked it to stop, but it reported a save problem (above).",
                        widgets::StatusTone::Warning,
                    )
                } else {
                    summary
                };
                widgets::banner(ui, "RetroArch stopped", summary.0, summary.1);
                if *success
                    && saves.is_problem()
                    && let Some(stderr_tail) = stderr_tail
                {
                    widgets::technical_details(ui, "retroarch-stopped-save-stderr", |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(stderr_tail).monospace()).wrap(),
                        );
                    });
                }
                if !*success {
                    ui.small(format!("Exit status: {status_detail}"));
                    if let Some(stderr_tail) = stderr_tail {
                        widgets::technical_details(ui, "retroarch-stopped-stderr", |ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(stderr_tail).monospace())
                                    .wrap(),
                            );
                        });
                    }
                }
            } else if *success && saves.is_problem() {
                widgets::banner(
                    ui,
                    "RetroArch exited",
                    "RetroArch closed normally, but it reported a save problem (above).",
                    widgets::StatusTone::Warning,
                );
                if let Some(stderr_tail) = stderr_tail {
                    widgets::technical_details(ui, "retroarch-save-stderr", |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(stderr_tail).monospace()).wrap(),
                        );
                    });
                }
            } else if *success {
                // RetroArch can report that a game did not start and still
                // exit with status 0.
                if let Some(failure) = failure {
                    failure.show(ui, widgets::StatusTone::Warning);
                }
                widgets::banner(
                    ui,
                    "RetroArch exited",
                    "RetroArch closed normally.",
                    widgets::StatusTone::Success,
                );
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
            } else {
                if let Some(failure) = failure {
                    failure.show(ui, widgets::StatusTone::Blocked);
                }
                widgets::banner(
                    ui,
                    "RetroArch exited",
                    &format!("RetroArch exited unexpectedly ({status_detail})."),
                    widgets::StatusTone::Warning,
                );
                if let Some(stderr_tail) = stderr_tail {
                    widgets::technical_details(ui, "retroarch-exit-stderr", |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(stderr_tail).monospace()).wrap(),
                        );
                    });
                }
            }
            // What the save check covered. It never says saves were written.
            match saves {
                SaveCheck::NoFailureDetected { coverage } | SaveCheck::Unavailable { coverage } => {
                    ui.small(coverage);
                }
                SaveCheck::WriteFailed { .. } | SaveCheck::AtRisk { .. } => {}
            }
        }
        RetroArchLaunchDisplay::Failed { message, detail } => {
            widgets::banner(ui, "Launch failed", message, widgets::StatusTone::Blocked);
            ui.small(
                "Historical result from the last launch attempt; current readiness is shown above.",
            );
            widgets::technical_details(ui, "retroarch-launch-error", |ui| {
                ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap());
            });
        }
    }
}

/// Renders the "Launch Dolphin" action for one eligible candidate - the
/// same structure as [`show_launch_action`], for [`DolphinLaunchState`].
fn show_dolphin_launch_action(
    ui: &mut egui::Ui,
    launch_state: &mut DolphinLaunchState,
    request: DolphinLaunchRequest,
) {
    enum Display {
        Idle,
        Starting,
        Running {
            pid: u32,
        },
        Exited {
            success: bool,
            status_detail: String,
            stderr_tail: Option<String>,
            stop_outcome: Option<archivefs_core::launch::process_spawn::GracefulStopOutcome>,
        },
        Failed {
            message: &'static str,
            detail: String,
        },
    }

    let this_key = DolphinLaunchKey::from_request(&request);
    let display = match launch_state.tracked.as_mut() {
        Some((key, stage)) if *key == this_key => match stage {
            DolphinLaunchStage::Starting { .. } => Display::Starting,
            DolphinLaunchStage::Running { process, .. } => Display::Running { pid: process.pid },
            DolphinLaunchStage::Exited { process, stop } => {
                let report: &DolphinLaunchExitReport = process
                    .poll()
                    .expect("Exited stage always has a cached exit report");
                let success = matches!(&report.status, Ok(status) if status.success());
                let status_detail = match &report.status {
                    Ok(status) => format!("{status}"),
                    Err(error) => format!("wait() failed: {error}"),
                };
                let stderr_tail = (!success && !report.stderr.is_empty())
                    .then(|| String::from_utf8_lossy(&report.stderr).into_owned());
                Display::Exited {
                    success,
                    status_detail,
                    stderr_tail,
                    stop_outcome: stop.outcome(),
                }
            }
            DolphinLaunchStage::Failed { error } => {
                let (message, detail) = dolphin_launch_error_message(error);
                Display::Failed { message, detail }
            }
        },
        _ => Display::Idle,
    };

    match display {
        Display::Idle => {
            if ui.button("Launch Dolphin").clicked() {
                launch_state.start(request);
            }
        }
        Display::Starting => {
            ui.add_enabled(false, egui::Button::new("Starting Dolphin…"));
        }
        Display::Running { pid } => {
            widgets::status_badge(ui, "Dolphin running", widgets::StatusTone::Success);
            ui.label(egui::RichText::new(format!("PID {pid}")).small());
            ui.add_enabled(false, egui::Button::new("Launch Dolphin"));
            if let Some((_, DolphinLaunchStage::Running { process, stop })) =
                launch_state.tracked.as_mut()
            {
                stop.show(ui, process);
            }
        }
        Display::Exited {
            success,
            status_detail,
            stderr_tail,
            stop_outcome,
        } => {
            if let Some(outcome) = stop_outcome {
                dolphin_stop::show_exit(ui, outcome, &status_detail, stderr_tail.as_deref());
            } else if success {
                widgets::banner(
                    ui,
                    "Dolphin exited",
                    "Dolphin closed normally.",
                    widgets::StatusTone::Success,
                );
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
            } else {
                widgets::banner(
                    ui,
                    "Dolphin exited",
                    &format!("Dolphin exited unexpectedly ({status_detail})."),
                    widgets::StatusTone::Warning,
                );
                if let Some(stderr_tail) = stderr_tail {
                    widgets::technical_details(ui, "dolphin-exit-stderr", |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(stderr_tail).monospace()).wrap(),
                        );
                    });
                }
            }
            if ui.button("Launch Dolphin").clicked() {
                launch_state.start(request);
            }
        }
        Display::Failed { message, detail } => {
            widgets::banner(ui, "Launch failed", message, widgets::StatusTone::Blocked);
            ui.small(
                "Historical result from the last launch attempt; current readiness is shown above.",
            );
            widgets::technical_details(ui, "dolphin-launch-error", |ui| {
                ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap());
            });
            if ui.button("Launch Dolphin").clicked() {
                launch_state.start(request);
            }
        }
    }
}

/// Renders the "Launch PCSX2" action for one eligible candidate - the same
/// structure as [`show_dolphin_launch_action`], for [`Pcsx2LaunchState`].
/// `firmware_evidence` is the already-loaded PS2 BIOS evidence snapshot,
/// only ever cloned here to move into the click handler's background
/// thread - see [`Pcsx2LaunchState::start`].
fn show_pcsx2_launch_action(
    ui: &mut egui::Ui,
    launch_state: &mut Pcsx2LaunchState,
    request: Pcsx2LaunchRequest,
    firmware_evidence: Vec<FirmwareIdentityRecord>,
) {
    enum Display {
        Idle,
        Starting,
        Running {
            pid: u32,
        },
        Exited {
            success: bool,
            status_detail: String,
            stderr_tail: Option<String>,
        },
        Failed {
            message: &'static str,
            detail: String,
        },
    }

    let this_key = Pcsx2LaunchKey::from_request(&request);
    let display = match launch_state.tracked.as_mut() {
        Some((key, stage)) if *key == this_key => match stage {
            Pcsx2LaunchStage::Starting { .. } => Display::Starting,
            Pcsx2LaunchStage::Running { process } => Display::Running { pid: process.pid },
            Pcsx2LaunchStage::Exited { process } => {
                let report: &Pcsx2LaunchExitReport = process
                    .poll()
                    .expect("Exited stage always has a cached exit report");
                let success = matches!(&report.status, Ok(status) if status.success());
                let status_detail = match &report.status {
                    Ok(status) => format!("{status}"),
                    Err(error) => format!("wait() failed: {error}"),
                };
                let stderr_tail = (!success && !report.stderr.is_empty())
                    .then(|| String::from_utf8_lossy(&report.stderr).into_owned());
                Display::Exited {
                    success,
                    status_detail,
                    stderr_tail,
                }
            }
            Pcsx2LaunchStage::Failed { error } => {
                let (message, detail) = pcsx2_launch_error_message(error);
                Display::Failed { message, detail }
            }
        },
        _ => Display::Idle,
    };

    match display {
        Display::Idle => {
            if ui.button("Launch PCSX2").clicked() {
                launch_state.start(request, firmware_evidence);
            }
        }
        Display::Starting => {
            ui.add_enabled(false, egui::Button::new("Starting PCSX2…"));
        }
        Display::Running { pid } => {
            widgets::status_badge(ui, "PCSX2 running", widgets::StatusTone::Success);
            ui.label(egui::RichText::new(format!("PID {pid}")).small());
            ui.add_enabled(false, egui::Button::new("Launch PCSX2"));
        }
        Display::Exited {
            success,
            status_detail,
            stderr_tail,
        } => {
            if success {
                widgets::banner(
                    ui,
                    "PCSX2 exited",
                    "PCSX2 closed normally.",
                    widgets::StatusTone::Success,
                );
                ui.small("Historical result from the last launch attempt; current readiness is shown above.");
            } else {
                widgets::banner(
                    ui,
                    "PCSX2 exited",
                    &format!("PCSX2 exited unexpectedly ({status_detail})."),
                    widgets::StatusTone::Warning,
                );
                if let Some(stderr_tail) = stderr_tail {
                    widgets::technical_details(ui, "pcsx2-exit-stderr", |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(stderr_tail).monospace()).wrap(),
                        );
                    });
                }
            }
            if ui.button("Launch PCSX2").clicked() {
                launch_state.start(request, firmware_evidence);
            }
        }
        Display::Failed { message, detail } => {
            widgets::banner(ui, "Launch failed", message, widgets::StatusTone::Blocked);
            ui.small(
                "Historical result from the last launch attempt; current readiness is shown above.",
            );
            widgets::technical_details(ui, "pcsx2-launch-error", |ui| {
                ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap());
            });
            if ui.button("Launch PCSX2").clicked() {
                launch_state.start(request, firmware_evidence);
            }
        }
    }
}

fn show_blocker(ui: &mut egui::Ui, blocker: &LaunchBlocker) {
    ui.horizontal_wrapped(|ui| {
        widgets::status_badge(ui, "Blocked", widgets::StatusTone::Blocked);
        ui.label(egui::RichText::new(&blocker.detail).small());
    });
}

fn show_warning(ui: &mut egui::Ui, warning: &LaunchWarning) {
    ui.horizontal_wrapped(|ui| {
        widgets::status_badge(ui, "Warning", widgets::StatusTone::Warning);
        ui.label(egui::RichText::new(&warning.detail).small());
    });
}

fn detail_label(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.add_sized(
            [140.0, 0.0],
            egui::Label::new(egui::RichText::new(label).strong()),
        );
        ui.add(egui::Label::new(value).wrap());
    });
}

#[cfg(test)]
mod chosen_copy_reason_tests;
#[cfg(all(test, unix))]
mod early_error_tests;
#[cfg(test)]
mod mame_start_tests;
#[cfg(test)]
mod melonds_tests;
#[cfg(test)]
mod retroarch_cheat_sets_tests;
#[cfg(test)]
mod retroarch_cheats_tests;
#[cfg(test)]
mod retroarch_kept_disk_tests;
#[cfg(test)]
pub(crate) use retroarch_cheats_tests::TestProbe;
#[cfg(test)]
mod scummvm_tests;
/// The game file's identity for a launch request: bound through the shared
/// link gate when the row involves a library link (a file link, or a
/// followed folder link above it), otherwise a regular file that is not a
/// link. `None` when it cannot be offered.
fn linked_or_plain_content_identity(
    path: &std::path::Path,
) -> Option<archivefs_core::launch::process_spawn::CapturedFileIdentity> {
    row_link::row_link(path)?.identity
}

#[cfg(test)]
pub(crate) mod tests;

/// Game Details uses the exact same candidates and discovery as Launch. No
/// additional resolver or readiness mutation is involved.
pub(crate) fn show_dolphin_profile_guidance(ui: &mut egui::Ui, input: &LaunchReadinessInput) {
    if let LaunchReadinessInput::Plan {
        plan,
        dolphin: Some(context),
        ..
    } = input
    {
        for candidate in &plan.candidates {
            dolphin_profile_guidance::show(ui, plan, candidate, context);
        }
    }
}

#[cfg(all(test, unix))]
mod amiga_retry_tests;

pub(crate) mod amiga_boot;
pub(crate) mod component_repair;
pub(crate) mod held_look;

#[cfg(test)]
mod panel_intro_tests {
    use super::*;

    #[test]
    fn the_dosbox_approval_note_is_only_for_dos_games() {
        assert!(panel_intro(&LaunchReadinessInput::DosBoxReview).contains("DOSBox"));
        for other in [
            LaunchReadinessInput::IdentityUnknown(IdentityUnknownReason::NotConfirmed),
            LaunchReadinessInput::IdentityConflicting,
            LaunchReadinessInput::EvidenceNotLoaded,
        ] {
            assert!(!panel_intro(&other).contains("DOSBox"));
        }
    }
}
