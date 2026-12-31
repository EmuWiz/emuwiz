//! Why a launch was refused before its emulator started.
//!
//! Every emulator's last check names its refusal by its own kind, and the
//! launch worker hands the page a sentence. The page cannot tell a game whose
//! identity could not be read again from an emulator that is not set up by a
//! sentence, so the cause travels beside it: whoever makes the sentence
//! notes the cause ([`said`]) on the launch's own thread, and that thread
//! takes it ([`take`]) with the refusal. The table below has no "everything
//! else" arm: a new kind does not compile until it has a cause.

use std::cell::Cell;

/// What a person has to deal with. One recovery action belongs to each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopCause {
    /// The file is not there, or its drive is away.
    GameFileMissing,
    /// The file or folder could not be read in time: nothing is known
    /// against it, and trying again may do.
    GameNotRead,
    /// The file changed after it was checked.
    GameFileChanged,
    /// Which game it is could not be confirmed again.
    IdentityUnknown,
    /// It is confirmed to be another game than expected.
    IdentityChanged,
    /// The emulator is not started with a file stored like this.
    FormNotStartable,
    /// The console's own startup software is missing or changed.
    FirmwareMissing,
    /// The emulator's program or settings are not there.
    EmulatorMissing,
    /// The emulator is there, but cannot be used as it is set up.
    EmulatorSettings,
    /// The emulator changed after it was checked: check again.
    EmulatorChanged,
    /// Refused for a reason only its own words tell.
    Other,
}

/// A refusal that knows its cause. `None` for a start that was tried and
/// failed: the operating system's words tell more there.
pub trait Stops {
    fn stop_cause(&self) -> Option<StopCause>;
}

thread_local! {
    static NOTED: Cell<Option<StopCause>> = const { Cell::new(None) };
}

/// The sentence `text` for `error`, with its cause noted on this thread.
pub fn said(error: &impl Stops, text: String) -> String {
    NOTED.set(error.stop_cause());
    text
}

/// Notes a cause found outside an emulator's own check.
pub fn note(cause: StopCause) {
    NOTED.set(Some(cause));
}

/// The sentence `text` of a refusal met before the emulator's own check, with
/// its cause noted on this thread.
pub fn refused(cause: StopCause, text: impl Into<String>) -> String {
    note(cause);
    text.into()
}

/// The cause noted last on this thread; it is taken once.
pub fn take() -> Option<StopCause> {
    NOTED.take()
}

macro_rules! causes {
    ($module:ident::{$kind:ident, $error:ident},
     $($cause:ident: $($name:ident)|+;)+) => {
        impl Stops for super::$module::$kind {
            fn stop_cause(&self) -> Option<StopCause> {
                Some(match self {
                    $($(Self::$name { .. })|+ => StopCause::$cause,)+
                })
            }
        }
        impl Stops for super::$module::$error {
            fn stop_cause(&self) -> Option<StopCause> {
                self.kind.stop_cause()
            }
        }
    };
}

macro_rules! started_by {
    ($module:ident::$error:ident) => {
        impl Stops for super::$module::$error {
            fn stop_cause(&self) -> Option<StopCause> {
                match self {
                    Self::Preflight(refusal) => refusal.stop_cause(),
                    _ => None,
                }
            }
        }
    };
}

causes! {
    execution::{LaunchPreflightErrorKind, LaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentRequiresMount | CandidateContentUnsupported | MultiDiscPlaylistRefused;
    EmulatorMissing: AppImageMissing | ExecutableMissing | CoreMissing;
    EmulatorSettings: UnsupportedProfileKind | AppImageUnsafe | AppImageNotExecutable | DiscoveryFailed | ExecutableAmbiguous | ExecutableUnsafe | ExecutableNotExecutable | CoreUnsafe;
    EmulatorChanged: AppImageVerificationStale | ExecutableSelectionStale;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { execution::LaunchExecutionError }

causes! {
    amiberry_cd_execution::{AmiberryCdLaunchPreflightErrorKind, AmiberryCdLaunchPreflightError},
    GameFileMissing: ContentUnavailable;
    GameFileChanged: ContentDrift | EvidenceDrift;
    FirmwareMissing: FirmwareUnavailable | FirmwareDrift;
    EmulatorSettings: BindingUnavailable | DependencyUnavailable;
    EmulatorChanged: BindingDrift | ProfileDrift | DependencyDrift | MachineDrift;
    Other: CommandBlocked | CommandMissing;
}

started_by! { amiberry_cd_execution::AmiberryCdLaunchExecutionError }

causes! {
    amiberry_execution::{AmiberryLaunchPreflightErrorKind, AmiberryLaunchPreflightError},
    GameFileMissing: ContentUnavailable;
    GameFileChanged: ContentDrift;
    FirmwareMissing: KickstartUnavailable | KickstartDrift;
    EmulatorSettings: BindingUnavailable | ProfileUnavailable;
    EmulatorChanged: BindingDrift | ProfileDrift | MachineDrift;
    Other: CommandBlocked | CommandMissing;
}

started_by! { amiberry_execution::AmiberryLaunchExecutionError }

causes! {
    azahar_execution::{AzaharPreflightErrorKind, AzaharPreflightError},
    GameFileMissing: ContentUnavailable;
    GameFileChanged: ContentDrift;
    EmulatorMissing: ExecutableUnavailable;
    EmulatorChanged: ExecutableDrift;
    Other: CommandBlocked;
}

causes! {
    cemu_execution::{CemuLaunchPreflightErrorKind, CemuLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink;
    GameFileChanged: ContentChangedBeforeSpawn;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: CommandBlocked | CommandMissing;
}

started_by! { cemu_execution::CemuLaunchExecutionError }

causes! {
    desmume_execution::{DesmumeLaunchPreflightErrorKind, DesmumeLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift;
}

causes! {
    dolphin_execution::{DolphinLaunchPreflightErrorKind, DolphinLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable | ExplicitRootInvalid;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { dolphin_execution::DolphinLaunchExecutionError }

causes! {
    dosbox_execution::{DosBoxLaunchPreflightErrorKind, DosBoxLaunchPreflightError},
    GameFileMissing: GameDirectoryNotAbsolute | GameDirectoryNotFound | GameDirectoryIsSymlink | GameDirectoryNotDirectory;
    GameFileChanged: GameDirectoryChanged;
    EmulatorMissing: ExecutableUnavailable;
    EmulatorChanged: ConfigNotVerified | ConfigPathDrift;
    Other: AutoexecUnsafe | StartCommandNotApproved | CommandBlocked | CommandMissing;
}

started_by! { dosbox_execution::DosBoxLaunchExecutionError }

causes! {
    duckstation_execution::{DuckStationLaunchPreflightErrorKind, DuckStationLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | Ps1SerialUnavailable;
    IdentityChanged: IdentityMismatch | Ps1SerialMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported | MultiDiscPlaylistRefused;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: DiscoveryFailed | BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { duckstation_execution::DuckStationLaunchExecutionError }

causes! {
    flycast_execution::{FlycastLaunchPreflightErrorKind, FlycastLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | DreamcastProductCodeUnavailable;
    IdentityChanged: IdentityMismatch | DreamcastProductCodeMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: DiscoveryFailed | BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { flycast_execution::FlycastLaunchExecutionError }

causes! {
    fsuae_execution::{FsUaeLaunchPreflightErrorKind, FsUaeLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChanged;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentUnsupported;
    FirmwareMissing: KickstartUnavailable;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: WrongEmulator | ProfileIneligible | BindingUnavailable;
    EmulatorChanged: ConfigurationChanged | BindingDrift;
    Other: CommandBlocked;
}

causes! {
    hatari_execution::{HatariLaunchPreflightErrorKind, HatariLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    FirmwareMissing: TosUnavailable;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: ProfileIneligible | ExecutableUnsafe | ExecutableNotExecutable | ConfigurationMissing | MachineMismatch;
    EmulatorChanged: ConfigurationChanged | BindingDrift;
    Other: CommandBlocked;
}

started_by! { hatari_execution::HatariLaunchExecutionError }

causes! {
    melonds_execution::{MelonDsLaunchPreflightErrorKind, MelonDsLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported | DsiUnsupported;
    FirmwareMissing: FirmwareUnavailable;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: DiscoveryFailed | ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift | ConfigurationChanged;
}

causes! {
    mesen_execution::{MesenLaunchPreflightErrorKind, MesenLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    FirmwareMissing: FirmwareNotReady;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable | UnsupportedExecutable;
    EmulatorChanged: BindingDrift | ConfigurationChanged;
}

causes! {
    mgba_execution::{MgbaLaunchPreflightErrorKind, MgbaLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift | ConfigurationChanged;
}

causes! {
    openmsx_execution::{OpenMsxLaunchPreflightErrorKind, OpenMsxLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable | MachineMismatch;
    EmulatorChanged: BindingDrift;
}

started_by! { openmsx_execution::OpenMsxLaunchExecutionError }

causes! {
    pcsx2_execution::{Pcsx2LaunchPreflightErrorKind, Pcsx2LaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | Ps2SerialUnavailable;
    IdentityChanged: IdentityMismatch | Ps2SerialMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    FirmwareMissing: FirmwareChanged;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: DiscoveryFailed | BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable | DataPathRootInvalid;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { pcsx2_execution::Pcsx2LaunchExecutionError }

causes! {
    ppsspp_execution::{PpssppLaunchPreflightErrorKind, PpssppLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | PspDiscIdUnavailable;
    IdentityChanged: IdentityMismatch | PspDiscIdMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { ppsspp_execution::PpssppLaunchExecutionError }

causes! {
    rmg_execution::{RmgLaunchPreflightErrorKind, RmgLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift;
}

causes! {
    rpcs3_execution::{Rpcs3LaunchPreflightErrorKind, Rpcs3LaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | Ps3TitleIdUnavailable;
    IdentityChanged: IdentityMismatch | Ps3TitleIdMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { rpcs3_execution::Rpcs3LaunchExecutionError }

causes! {
    sameboy_execution::{SameBoyLaunchPreflightErrorKind, SameBoyLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: CommandBlocked | CommandMissing;
}

started_by! { sameboy_execution::SameBoyLaunchExecutionError }

causes! {
    scummvm_execution::{ScummVmLaunchPreflightErrorKind, ScummVmLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotDirectory;
    GameNotRead: ContentUnreadable | ScummVmGameIdUnavailable;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    EmulatorSettings: BindingUnavailable;
    EmulatorChanged: BindingDrift;
    Other: CommandBlocked | CommandMissing | TrainerConfigurationInvalid;
}

started_by! { scummvm_execution::ScummVmLaunchExecutionError }

causes! {
    snes9x_execution::{Snes9xLaunchPreflightErrorKind, Snes9xLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift;
}

causes! {
    stella_execution::{StellaLaunchPreflightErrorKind, StellaLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift;
}

causes! {
    tsugaru_execution::{TsugaruLaunchPreflightErrorKind, TsugaruLaunchPreflightError},
    GameFileMissing: ContentUnavailable;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    FirmwareMissing: RomDirectoryDrift | FirmwareUnavailable;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible;
    EmulatorChanged: ExecutableBindingDrift;
    Other: CommandBlocked;
}

started_by! { tsugaru_execution::TsugaruLaunchExecutionError }

causes! {
    vice_execution::{ViceLaunchPreflightErrorKind, ViceLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    FirmwareMissing: DriveRomMissing;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BindingUnavailable;
    EmulatorChanged: BindingDrift;
}

causes! {
    vita3k_execution::{Vita3kLaunchPreflightErrorKind, Vita3kLaunchPreflightError},
    GameFileMissing: PathNotAbsolute;
    IdentityChanged: TitleIdMismatch | IdentityMismatch;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: TitleMissing | TitleUnsafe | TitleMetadataInvalid | ProfileIneligible | ExecutableUnsafe;
    EmulatorChanged: ExecutableChanged | ConfigurationChanged;
}

causes! {
    xemu_execution::{XemuLaunchPreflightErrorKind, XemuLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | XboxTitleIdUnavailable;
    IdentityChanged: IdentityMismatch | XboxTitleIdMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { xemu_execution::XemuLaunchExecutionError }

causes! {
    xenia_execution::{XeniaLaunchPreflightErrorKind, XeniaLaunchPreflightError},
    GameFileMissing: ContentPathNotAbsolute | ContentNotFound | ContentIsSymlink | ContentNotRegularFile;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityUnknown: IdentityUnresolved | XexIdentityUnavailable;
    IdentityChanged: IdentityMismatch | XexIdentityMismatch;
    FormNotStartable: ContentRequiresMount | ContentFormatUnsupported | CandidateContentUnsupported;
    EmulatorMissing: ProfileNotFound | ExecutableMissing;
    EmulatorSettings: BindingUnavailable | ExecutableUnsafe | ExecutableNotExecutable;
    EmulatorChanged: BindingDrift;
    Other: RequestedCandidateNotFound | CandidateNotReady | CommandBlocked | CommandMissing;
}

started_by! { xenia_execution::XeniaLaunchExecutionError }

causes! {
    xroar_execution::{XRoarLaunchPreflightErrorKind, XRoarLaunchPreflightError},
    GameFileMissing: ContentUnavailable;
    GameFileChanged: ContentChangedBeforeSpawn;
    IdentityChanged: IdentityMismatch;
    FormNotStartable: ContentFormatUnsupported;
    FirmwareMissing: FirmwareUnavailable;
    EmulatorMissing: ProfileNotFound;
    EmulatorSettings: ProfileIneligible | BoundAssetsUnavailable;
    EmulatorChanged: ExecutableBindingDrift;
    Other: CommandBlocked;
}

started_by! { xroar_execution::XRoarLaunchExecutionError }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::desmume_execution::DesmumeLaunchPreflightErrorKind as Ds;
    use crate::launch::duckstation_execution::{
        DuckStationLaunchExecutionError, DuckStationLaunchPreflightError,
        DuckStationLaunchPreflightErrorKind as Ps1,
    };
    use crate::launch::scummvm_execution::ScummVmLaunchPreflightErrorKind as Scumm;

    #[test]
    fn an_identity_that_cannot_be_confirmed_is_never_an_emulator_problem() {
        for kind in [Ds::IdentityUnresolved, Ds::IdentityMismatch] {
            let cause = kind.stop_cause().unwrap();
            assert!(matches!(
                cause,
                StopCause::IdentityUnknown | StopCause::IdentityChanged
            ));
        }
        assert_eq!(
            Ps1::Ps1SerialUnavailable.stop_cause(),
            Some(StopCause::IdentityUnknown)
        );
        // A folder that was not read in time says nothing of the game.
        assert_eq!(
            Scumm::ScummVmGameIdUnavailable.stop_cause(),
            Some(StopCause::GameNotRead)
        );
    }

    #[test]
    fn the_cause_goes_with_its_sentence_and_is_taken_once() {
        let _ = take();
        let error = DuckStationLaunchExecutionError::Preflight(DuckStationLaunchPreflightError {
            kind: Ps1::IdentityUnresolved,
            detail: "x".into(),
        });
        assert_eq!(said(&error, "not started".into()), "not started");
        assert_eq!(take(), Some(StopCause::IdentityUnknown));
        assert_eq!(take(), None);
        note(StopCause::GameFileMissing);
        assert_eq!(take(), Some(StopCause::GameFileMissing));
    }
}
