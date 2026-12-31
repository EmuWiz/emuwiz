//! "Why can't I play this?" - plain-language findings derived only from the
//! blockers, warnings and firmware state the launch plan already carries, plus
//! a small record of the last launch attempt.
//!
//! Nothing here probes the machine, plans a launch or starts a process. Where
//! the plan cannot tell two situations apart (for example an emulator that is
//! installed but not detected versus not installed), this module says so
//! rather than guessing. Known backend evidence gaps are listed in
//! `docs/GUI_V2_LAUNCH_DIAGNOSIS.md`.

use super::ReadinessAction;
use archivefs_core::emulator_install_choice as choice;
use archivefs_core::launch::stop_cause::StopCause;
use archivefs_core::launch::{
    FirmwareReadiness, LaunchBlocker, LaunchBlockerKind, LaunchCandidate, LaunchReadiness,
    LaunchTarget,
};
use std::time::{Duration, Instant};

/// What is in the way, in the order a person should deal with it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Cause {
    InspectionIncomplete,
    /// MAME gave no answer about an arcade game (too slow, stopped): says
    /// nothing against the game, and Play may ask again.
    ArcadeCheckDidNotFinish,
    GameFileUnavailable,
    /// The game file is there, but nothing here can start it as it is stored.
    GameFileNotOpened,
    /// An arcade set that MAME cannot use because files of it are missing.
    ArcadeSetIncomplete,
    DiscSetProblem,
    DiscSetNeedsReview,
    IdentityNotConfirmed,
    EmulatorMissing,
    EmulatorSetupIncomplete,
    FirmwareMissing,
    FormatUnsupported,
    PlatformUnsupported,
    ChoiceNeeded,
    SafetyRefusal,
    /// No wording is known for this kind of problem.
    Unrecognised,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Finding {
    pub(crate) cause: Cause,
    pub(crate) title: &'static str,
    pub(crate) why: &'static str,
    pub(crate) fix: Option<ReadinessAction>,
    /// Exactly what is missing, in plain words, when the plan names it (for
    /// example "Missing RetroArch core: swanstation_libretro"). Shown under
    /// the title; never changes the fix.
    pub(crate) missing: Option<String>,
    /// Raw evidence for the Details disclosure only.
    pub(crate) technical: Vec<String>,
}

fn classify(kind: LaunchBlockerKind) -> Cause {
    use LaunchBlockerKind::*;
    match kind {
        InspectionIncomplete => Cause::InspectionIncomplete,
        MameCheckDidNotFinish => Cause::ArcadeCheckDidNotFinish,
        MameCouldNotRun => Cause::EmulatorSetupIncomplete,
        MameSetFolderNotUsable => Cause::GameFileUnavailable,
        ContentNotResolved => Cause::GameFileUnavailable,
        MediaTopologyBlocked => Cause::DiscSetProblem,
        MediaTopologyReviewRequired => Cause::DiscSetNeedsReview,
        IdentityUnresolved | IdentityConflict => Cause::IdentityNotConfirmed,
        NoInstallationCandidate => Cause::EmulatorMissing,
        ProfileIneligible
        | CoreMissing
        | RetroArchProfileMissing
        | AmbiguousRetroArchProfile
        | RetroArchCoreMismatch
        | RetroArchExecutableMissing
        | AmbiguousRetroArchExecutable
        | RetroArchPathNotExact => Cause::EmulatorSetupIncomplete,
        AmbiguousCore => Cause::ChoiceNeeded,
        RequiredFirmwareMissing => Cause::FirmwareMissing,
        other => classify_adapter_blocker(&format!("{other:?}")),
    }
}

/// The per-adapter blockers (about a hundred) follow a consistent naming
/// scheme, so they are grouped by what they mean instead of being listed one
/// by one. A refusal by name stays a safety refusal; anything else is said to be
/// unrecognised, with a way to the launch log, instead of inventing a reason.
fn classify_adapter_blocker(name: &str) -> Cause {
    let has = |part: &str| name.contains(part);
    if has("Firmware") || has("Bios") || has("BootRom") || has("Keys") {
        Cause::FirmwareMissing
    } else if has("ContentFormatUnsupported") || has("FormatUnsupported") {
        Cause::FormatUnsupported
    } else if has("PlatformMismatch") {
        Cause::PlatformUnsupported
    } else if has("BindingUnavailable")
        || has("ProfileUnavailable")
        || has("ExecutableMissing")
        || has("ExecutableUnavailable")
    {
        Cause::EmulatorSetupIncomplete
    } else if has("SerialMissing") || has("IdMissing") || has("IdentityMissing") {
        Cause::IdentityNotConfirmed
    } else if has("Refus")
        || has("Unsafe")
        || has("Symlink")
        || has("Sandbox")
        || has("Blocked")
        || has("Whdload")
    {
        Cause::SafetyRefusal
    } else {
        Cause::Unrecognised
    }
}

pub(super) const NO_EMULATOR: &str = "No emulator is set up for this system";

fn describe(cause: Cause) -> (&'static str, &'static str, Option<ReadinessAction>) {
    match cause {
        Cause::InspectionIncomplete => (
            "Rescan to finish checking this game",
            archivefs_core::launch::INSPECTION_INCOMPLETE_REASON,
            Some(ReadinessAction::CheckGamesFolder),
        ),
        Cause::ArcadeCheckDidNotFinish => (
            "MAME took too long to check this game",
            "The computer may be busy. MAME did not give an answer, so nothing is known against this game, and your files are unchanged. Try again.",
            Some(ReadinessAction::RecheckReadiness),
        ),
        Cause::ArcadeSetIncomplete => (
            "This arcade set is incomplete",
            "MAME needs every file of this set. Some are missing from your library. Your files are unchanged.",
            Some(ReadinessAction::CheckGamesFolder),
        ),
        Cause::GameFileUnavailable => (
            "The game file can't be found",
            "The library remembers this game, but its file or drive can't be reached right now. It may have moved, or its drive may be disconnected.",
            Some(ReadinessAction::CheckGamesFolder),
        ),
        Cause::GameFileNotOpened => (
            "EmuWiz can't start this game file as it is stored",
            "The file was found. None of the emulators set up here can start it in this form.",
            Some(ReadinessAction::SetUpEmulator),
        ),
        Cause::DiscSetProblem => (
            "There is a problem with this game's disc set",
            "EmuWiz found a problem with the discs or files that make up this game, so it won't choose a starting disc.",
            Some(ReadinessAction::ReviewDiscSet),
        ),
        Cause::DiscSetNeedsReview => (
            "The disc set needs your review",
            "EmuWiz can't safely choose which disc to start from until you review the set.",
            Some(ReadinessAction::ReviewDiscSet),
        ),
        Cause::IdentityNotConfirmed => (
            "This exact game isn't confirmed yet",
            "EmuWiz can't tell from this file's own evidence which game it is, and launching needs that to choose safe settings. Optional catalogue (DAT) verification is separate and is not what is stopping Play. Review identity shows what EmuWiz thinks it is.",
            Some(ReadinessAction::ReviewIdentity),
        ),
        Cause::EmulatorMissing => (
            NO_EMULATOR,
            "EmuWiz found no usable emulator for this game. If you already installed one, choose its program in Emulator Setup; EmuWiz can't tell an uninstalled emulator from one it simply didn't detect. Once an emulator is set up, EmuWiz checks what it needs next, such as BIOS files, and lists it here.",
            Some(ReadinessAction::SetUpEmulator),
        ),
        Cause::EmulatorSetupIncomplete => (
            "The emulator setup is incomplete",
            "An emulator was found, but EmuWiz can't use it safely yet. Its program or settings may have moved or be unsupported.",
            Some(ReadinessAction::SetUpEmulator),
        ),
        Cause::FirmwareMissing => (
            "Console startup software (BIOS / firmware) is needed",
            "This emulator needs the console's own startup software before it can run this game. Add your own legally obtained files in BIOS Setup; a matching filename alone doesn't prove it's the right file.",
            Some(ReadinessAction::CheckFirmware),
        ),
        Cause::FormatUnsupported => (
            "This kind of game file isn't supported for launching yet",
            "The emulator may be able to run it, but EmuWiz can't launch this file format safely. Your file is fine; nothing is wrong with it.",
            Some(ReadinessAction::ReviewProblem),
        ),
        Cause::PlatformUnsupported => (
            "Launching isn't supported for this system yet",
            "EmuWiz can inspect this game, but it doesn't launch this system's games through this emulator.",
            None,
        ),
        Cause::ChoiceNeeded => (
            "More than one emulator could run this",
            "EmuWiz won't guess between them. Choose the one you want.",
            Some(ReadinessAction::ChooseEmulator),
        ),
        Cause::Unrecognised => (
            "EmuWiz didn't recognise this problem",
            "Open the launch log to see what the emulator said. EmuWiz's own check is listed under Technical details.",
            Some(ReadinessAction::OpenActivity),
        ),
        Cause::SafetyRefusal => (
            "EmuWiz can't safely prepare this launch",
            "A safety check declined to build a launch for this game. EmuWiz can't determine more than that from what it knows; the technical details list exactly what was refused.",
            Some(ReadinessAction::ReviewProblem),
        ),
    }
}

/// Exact words for a blocker whose meaning is known precisely, used instead of
/// its group's general text. Each says what is wrong, that the person's file
/// is untouched where that matters, and the next step in the emulator's own
/// terms. Grouping by name alone left these on "can't safely prepare this
/// launch" or "this kind of file isn't supported yet", which named no fix.
#[derive(Clone, Copy)]
struct Wording {
    cause: Cause,
    title: &'static str,
    why: &'static str,
    fix: Option<ReadinessAction>,
}

const ARCADE_CATALOGUE_NEEDED: Wording = Wording {
    cause: Cause::IdentityNotConfirmed,
    title: "A MAME catalogue needs setting up",
    why: "The game's files are there, but EmuWiz has no checked MAME catalogue to tell which arcade game they are. Set it up once and this game becomes ready. Your files are unchanged.",
    fix: Some(ReadinessAction::SetUpArcadeVerification),
};

const ARCADE_NOT_VERIFIED: Wording = Wording {
    cause: Cause::IdentityNotConfirmed,
    title: "This arcade game is not verified yet",
    why: "The game's files are there, but it has not been checked against your MAME catalogue. Verifying only reads the files and never changes them.",
    fix: Some(ReadinessAction::SetUpArcadeVerification),
};

/// MAME gave no answer: too slow, stopped, or could not be run. Not a verdict.
const ARCADE_CHECK_DID_NOT_FINISH: Wording = Wording {
    cause: Cause::ArcadeCheckDidNotFinish,
    title: "MAME took too long to check this game",
    why: "The computer may be busy. MAME did not give an answer, so nothing is known against this game, and your files are unchanged. Try again.",
    fix: Some(ReadinessAction::RecheckReadiness),
};

/// MAME itself could not be started to ask it about the game.
const ARCADE_MAME_COULD_NOT_RUN: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "EmuWiz couldn't start MAME",
    why: "EmuWiz tried to ask MAME about this game, and MAME would not start. Check the MAME that EmuWiz is set to use. Your files are unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

/// The set's folder cannot be handed to MAME as it is named or placed.
const ARCADE_FOLDER_NOT_USABLE: Wording = Wording {
    cause: Cause::GameFileUnavailable,
    title: "MAME can't be given this game's folder",
    why: "The folder's name or place has a character MAME cannot accept (for example a semicolon). Rename or move the folder, then check again. Your files are unchanged.",
    fix: Some(ReadinessAction::RecheckReadiness),
};

const ARCADE_NEEDS_REVIEW: Wording = Wording {
    cause: Cause::IdentityNotConfirmed,
    title: "This arcade set needs a closer look",
    why: "EmuWiz's evidence for this set does not allow starting it, and checking the catalogue again will not change that by itself. The technical details say why. Your files are unchanged.",
    fix: Some(ReadinessAction::ReviewProblem),
};

/// Whether a MAME set blocker is about something other than a catalogue that
/// was never checked against this game: stale or changed evidence, an
/// identity mismatch, or a verdict that needs review.
pub(super) fn arcade_needs_review(kind: LaunchBlockerKind, detail: &str) -> bool {
    match kind {
        LaunchBlockerKind::MameSetIdentityUnavailable => true,
        LaunchBlockerKind::MameSetVerdictUnavailable => [
            "lacks current disk/dependency declarations",
            "evidence is unverified",
            "requires review",
            "changed",
            "no longer",
        ]
        .iter()
        .any(|phrase| detail.contains(phrase)),
        _ => false,
    }
}

const ARCADE_SET_INCOMPLETE: Wording = Wording {
    cause: Cause::ArcadeSetIncomplete,
    title: "This arcade set is incomplete",
    why: "MAME needs every file of this set (and any parent set it depends on). Some are missing from your library. Your files are unchanged.",
    fix: Some(ReadinessAction::CheckGamesFolder),
};

const ARCADE_NEEDS_OTHER_FILES: Wording = Wording {
    cause: Cause::ArcadeSetIncomplete,
    title: "This arcade set is incomplete",
    why: "MAME needs the BIOS, device or parent sets this game depends on. If you keep them in another folder, add that folder. Your files are unchanged.",
    fix: Some(ReadinessAction::AddArcadeFolder),
};

const ARCADE_NEEDS_OTHER_MAME: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "Your MAME does not know this game",
    why: "The installed MAME has no game of this name. A newer MAME may have it, or yours has it under another name. Your files are unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const XEMU_NEEDS_DISC_IMAGE: Wording = Wording {
    cause: Cause::FormatUnsupported,
    title: "xemu can only start an Xbox disc image (.iso)",
    why: "This game is stored another way, for example inside a ZIP archive or as a single .xbe program file, and xemu cannot start those. Your file is fine and nothing was changed. Extract or convert it to an .iso disc image in your games folder, then scan the folder again.",
    fix: Some(ReadinessAction::CheckGamesFolder),
};

const XEMU_SYSTEM_FILES: Wording = Wording {
    cause: Cause::FirmwareMissing,
    title: "xemu needs its Xbox system files",
    why: "xemu starts every game through the Xbox's own startup files: the MCPX boot ROM, a flash BIOS, an EEPROM and a hard disk image. At least one is missing; the technical details name it. Choose your own legally obtained files in xemu's own settings (System), then check again.",
    fix: Some(ReadinessAction::CheckFirmware),
};

const RPCS3_NEEDS_DISC_OR_FOLDER: Wording = Wording {
    cause: Cause::FormatUnsupported,
    title: "RPCS3 can't start this PS3 file directly",
    why: "EmuWiz starts PS3 games from a disc image (.iso) or an extracted game folder. A .pkg file is an installer, not the game itself: install it once inside RPCS3 (File > Install Packages/Raps/Edats) and start the game from RPCS3's own list. Your file is fine and nothing was changed.",
    fix: Some(ReadinessAction::ReviewProblem),
};

const RPCS3_SYSTEM_SOFTWARE: Wording = Wording {
    cause: Cause::FirmwareMissing,
    title: "RPCS3 needs the PlayStation 3 system software",
    why: "EmuWiz could not confirm that the PS3 system software is installed in RPCS3, and RPCS3 cannot start any game without it. Download the official update file (PS3UPDAT.PUP) from PlayStation's own website, choose File > Install Firmware in RPCS3, then check again. EmuWiz never supplies it.",
    fix: Some(ReadinessAction::CheckFirmware),
};

const AMIGA_KICKSTART: Wording = Wording {
    cause: Cause::FirmwareMissing,
    title: "The Amiga emulator has no Kickstart ROM it can use",
    why: "Amiga games need a Kickstart ROM, the Amiga's own startup software, and EmuWiz could not confirm one: the emulator's settings name none, or the file they name is missing or cannot be read. Point the emulator at your own legally obtained Kickstart (in FS-UAE: the kickstart_file setting or its Kickstarts folder), then check again. EmuWiz never supplies one.",
    fix: Some(ReadinessAction::CheckFirmware),
};

/// Stands in for an adapter name when the candidate is RetroArch's Amiga core.
const RETROARCH_AMIGA: &str = "retroarch-amiga";

const RETROARCH_AMIGA_KICKSTART: Wording = Wording {
    cause: Cause::FirmwareMissing,
    title: "RetroArch's Amiga core has no Kickstart ROM it can use",
    why: "Amiga games need a Kickstart ROM, the Amiga's own startup software, and none was found where RetroArch's Amiga core (PUAE) looks. Put your own legally obtained Kickstart in RetroArch's system folder under the name the core expects, for example kick34005.A500 or kick40068.A1200, then check again. EmuWiz never supplies one.",
    fix: Some(ReadinessAction::CheckFirmware),
};

/// The finding's title, also how the card knows to offer the install.
pub(super) const AMIGA_IPF_PLUGIN_TITLE: &str =
    "This disk image (.ipf) needs the emulator's IPF plug-in";

const AMIGA_IPF_PLUGIN: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: AMIGA_IPF_PLUGIN_TITLE,
    why: "IPF disk images are read through a separate decoder library (CAPS, also called capsimg), and EmuWiz found no proof that this emulator has it. Install the plug-in named in the emulator's own documentation, then check again. Your file is fine and nothing was changed.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const PROGRAM_NOT_FOUND: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "The emulator's program is missing or not chosen",
    why: "EmuWiz found no program of this emulator that it can start. In Emulator Setup, choose the program, or install the emulator. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const PROGRAM_NOT_CHOSEN: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "More than one program could start this game",
    why: "EmuWiz found more than one program of this emulator and will not pick one for you. In Emulator Setup, choose the one you want. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const HATARI_TOS: Wording = Wording {
    cause: Cause::FirmwareMissing,
    title: "Hatari needs an Atari ST TOS image",
    why: "Hatari starts from a TOS image, the Atari ST's own startup software, and EmuWiz found none it can read. Add your own legally obtained file in BIOS Setup, then check again. Your game file is unchanged.",
    fix: Some(ReadinessAction::CheckFirmware),
};

const GAME_FILE_NOT_THERE: Wording = Wording {
    cause: Cause::GameFileUnavailable,
    title: "The game file can't be found",
    why: "The library remembers this game, but its file or drive can't be reached right now. It may have moved, or its drive may be disconnected.",
    fix: Some(ReadinessAction::CheckGamesFolder),
};

const IDENTITY_NOT_CONFIRMED: Wording = Wording {
    cause: Cause::IdentityNotConfirmed,
    title: "This exact game isn't confirmed yet",
    why: "This emulator needs to know exactly which game the file is, and EmuWiz does not have that confirmed. Review identity shows what EmuWiz knows. Your game file is unchanged.",
    fix: Some(ReadinessAction::ReviewIdentity),
};

const FILE_FORM_NOT_STARTABLE: Wording = Wording {
    cause: Cause::FormatUnsupported,
    title: "EmuWiz can't start this game as it is stored",
    why: "The file or folder was found, but not in a form this emulator is started with here. Nothing is wrong with your files, and nothing was changed. The technical details say what was expected.",
    fix: Some(ReadinessAction::ReviewProblem),
};

const ARCADE_NEEDS_ARCHIVE: Wording = Wording {
    cause: Cause::FormatUnsupported,
    title: "RetroArch needs this arcade game as an archive",
    why: "The game is stored as a folder, which RetroArch's arcade cores cannot load; they need the set as one archive. The file has not moved and nothing is missing. To play it in RetroArch, keep the set as one .zip file; MAME itself can start the folder.",
    fix: None,
};

const CHANGED_WHILE_PREPARING: Wording = Wording {
    cause: Cause::InspectionIncomplete,
    title: "The game or the emulator changed while EmuWiz prepared it",
    why: "Something EmuWiz had checked was different when it was about to start, so it stopped. Nothing was started and nothing was changed. Check again.",
    fix: Some(ReadinessAction::RecheckReadiness),
};

const DOSBOX_SETTINGS: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "This DOS game has no DOSBox settings EmuWiz can use",
    why: "EmuWiz starts a DOS game with the dosbox.conf in the game's own folder, and that file needs an [autoexec] section that says what to run. It found none it can use. Add such a dosbox.conf to the game's folder, then check again. Your files are unchanged.",
    fix: None,
};

const DOSBOX_VARIANT: Wording = Wording {
    cause: Cause::PlatformUnsupported,
    title: "This DOSBox is not one EmuWiz can start",
    why: "EmuWiz starts only DOSBox and DOSBox Staging, not other versions such as DOSBox-X. Use one of those two for this game. Your files are unchanged.",
    fix: None,
};

const AMIGA_MACHINE_UNCLEAR: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "EmuWiz can't tell which Amiga model this needs",
    why: "The Amiberry settings do not say clearly which Amiga model to use for this game, and EmuWiz will not guess. In Amiberry, choose the Amiga model for this game and save the configuration, then check again. Your files are unchanged.",
    fix: None,
};

const HATARI_MACHINE: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "Hatari's Atari ST model does not match this game",
    why: "The machine Hatari is set to is not the one EmuWiz expected for this game, so it stopped. In Hatari, set the machine to the Atari ST model this game is for and save, then check again. Your files are unchanged.",
    fix: None,
};

const MAME_SEARCH_PATH: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "MAME's folder for arcade sets is not set",
    why: "EmuWiz needs MAME's ROM folder to be set clearly before it starts an arcade game. In MAME, set the ROM folder (rompath in mame.ini) to the folder that holds your arcade sets, then check again. Your files are unchanged.",
    fix: None,
};

const FBNEO_COMPATIBILITY: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "EmuWiz has no trustworthy compatibility information for this game",
    why: "EmuWiz has no information it can trust about whether this FBNeo can run this game, so it will not start it. Your files are unchanged.",
    fix: None,
};

const VITA_TITLE_NOT_INSTALLED: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "This Vita game is not installed in Vita3K",
    why: "Vita3K starts installed titles, and this one is not installed there. Open Vita3K and install this game there, then check again. Your files are unchanged.",
    fix: None,
};

const VITA_LICENSE: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "This Vita game's licence is missing",
    why: "This game needs a licence, and none was found for it. Your files are unchanged.",
    fix: None,
};

const CEMU_MLC: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "Cemu's data folder is not set",
    why: "Cemu's own data folder (its MLC folder) is not set, missing, or not a folder, so EmuWiz cannot start a game with it. In Cemu, set its MLC folder to an existing folder, then check again. Your files are unchanged.",
    fix: None,
};

const SATELLAVIEW_BIOS: Wording = Wording {
    cause: Cause::FirmwareMissing,
    title: "Your Satellaview BIOS is missing",
    why: "This is a Satellaview broadcast for the Super Nintendo. It starts from your own copy of the Satellaview BIOS: a 1 MB file named exactly BS-X.bin in RetroArch's system folder. It is not there, or is not the right size. Put your copy there, then check again. The technical details name the folder.",
    fix: Some(ReadinessAction::CheckFirmware),
};

const ZIPPED_SAVES: Wording = Wording {
    cause: Cause::SafetyRefusal,
    title: "RetroArch would lose this zipped game's saves",
    why: "The game is inside an archive, and with RetroArch's current save settings its saves could be thrown away when you quit. EmuWiz will not start it like that. The technical details name the setting, and the file it is in when it is one RetroArch keeps for a core or a game. Change it, or play an unpacked copy, then check again.",
    fix: Some(ReadinessAction::RecheckReadiness),
};

const AMIGA_SETTINGS: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "The Amiga emulator has no settings EmuWiz can use",
    why: "EmuWiz starts Amiga games with the machine set up in the emulator itself, and found no readable settings for it. Open the emulator once, save a configuration with your Amiga model and Kickstart, then check again.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const MESEN_NEEDS_DIRECT_FILE: Wording = Wording {
    cause: Cause::FormatUnsupported,
    title: "Mesen can't open this game file as it is stored",
    why: "Mesen opens a .nes or .fds game file directly, and this one is stored in a form it cannot open: the technical details say exactly why (for example an archive, a UNIF file, or a file without the cartridge header Mesen reads). Your file was found and is unchanged; nothing is wrong with it. Choose RetroArch for this game: its NES core can start it.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

/// `adapter` is the standalone emulator the candidate targets, when it has one:
/// a shared blocker such as a missing firmware file reads differently for xemu,
/// whose system files are chosen in xemu and not in BIOS Setup.
fn specific(kind: LaunchBlockerKind, adapter: Option<&str>) -> Option<Wording> {
    use LaunchBlockerKind::*;
    Some(match kind {
        ContentNotResolved if adapter == Some("mame") => ARCADE_CATALOGUE_NEEDED,
        MameCheckDidNotFinish => ARCADE_CHECK_DID_NOT_FINISH,
        MameCouldNotRun => ARCADE_MAME_COULD_NOT_RUN,
        MameSetFolderNotUsable => ARCADE_FOLDER_NOT_USABLE,
        MameSetVerdictUnavailable | MameSetIdentityAmbiguous => ARCADE_NOT_VERIFIED,
        MameSetIdentityUnavailable => ARCADE_NEEDS_REVIEW,
        MameSetIncomplete => ARCADE_SET_INCOMPLETE,
        MameSetUnknown => ARCADE_NEEDS_OTHER_MAME,
        MameDependencyBlocked if adapter == Some("mame") => ARCADE_NEEDS_OTHER_FILES,
        XemuContentFormatUnsupported => XEMU_NEEDS_DISC_IMAGE,
        MesenContentFormatUnsupported => MESEN_NEEDS_DIRECT_FILE,
        RequiredFirmwareMissing if adapter == Some("xemu") => XEMU_SYSTEM_FILES,
        // The Amiga adapters report a missing Kickstart as missing firmware too.
        RequiredFirmwareMissing
            if matches!(adapter, Some("amiga_whdload" | "fsuae" | "amiberry")) =>
        {
            AMIGA_KICKSTART
        }
        Rpcs3ContentFormatUnsupported => RPCS3_NEEDS_DISC_OR_FOLDER,
        Rpcs3FirmwareUnavailable => RPCS3_SYSTEM_SOFTWARE,
        FsUaeKickstartUnavailable | AmiberryKickstartUnavailable | WhdloadKickstartUnavailable => {
            AMIGA_KICKSTART
        }
        RequiredFirmwareMissing if adapter == Some(RETROARCH_AMIGA) => RETROARCH_AMIGA_KICKSTART,
        FsUaeIpfBackendUnavailable | AmiberryIpfBackendUnavailable => AMIGA_IPF_PLUGIN,
        // Not `WhdloadProfileMissing`: it also carries every refused WHDLoad boot
        // preparation, which saving emulator settings cannot fix.
        FsUaeProfileRequired | AmiberryProfileRequired => AMIGA_SETTINGS,
        RetroArchZippedSaveLocationUnsafe => ZIPPED_SAVES,
        // The emulators that had no words of their own (each by its full name,
        // never by a part of it: a part is how they were lost before).
        MameEmulatorUnavailable | FbneoEmulatorUnavailable | HatariEmulatorUnavailable => {
            PROGRAM_NOT_FOUND
        }
        HatariBindingAmbiguous => PROGRAM_NOT_CHOSEN,
        HatariTosMissing | HatariTosUnavailable => HATARI_TOS,
        HatariIpfBackendUnavailable => AMIGA_IPF_PLUGIN,
        FbneoIdentityUnavailable => ARCADE_NEEDS_REVIEW,
        FbneoIdentityAmbiguous => ARCADE_NOT_VERIFIED,
        FbneoSetIncomplete => ARCADE_SET_INCOMPLETE,
        FbneoContentUnavailable => GAME_FILE_NOT_THERE,
        FlycastProductCodeMissing | MelonDsGameKeyMissing | SameBoyIdentityConflict => {
            IDENTITY_NOT_CONFIRMED
        }
        AmiberryMediaNotConfigured => AMIBERRY_OWN_REASON,
        ScummVmContentUnsupported
        | Vita3kContentUnsupported
        | DosBoxContentUnsupported
        | CemuLayoutInvalid
        | CemuNotABaseTitle
        | SameBoyRomHeaderInvalid
        | MameLaunchArrangementUnsupported => FILE_FORM_NOT_STARTABLE,
        RetroArchArcadeSetNeedsArchive => ARCADE_NEEDS_ARCHIVE,
        CemuDriftBeforeSpawn | SameBoyDriftBeforeSpawn => CHANGED_WHILE_PREPARING,
        // No place in EmuWiz puts these right, so no button is offered: the
        // sentence says what is missing.
        DosBoxConfigMissing | DosBoxConfigMalformed | DosBoxConfigNoAutoexec => DOSBOX_SETTINGS,
        DosBoxVariantUnsupported => DOSBOX_VARIANT,
        AmiberryMachineAmbiguous => AMIGA_MACHINE_UNCLEAR,
        HatariMachineMismatch => HATARI_MACHINE,
        MameSearchPathUnconfigured => MAME_SEARCH_PATH,
        FbneoCompatibilityUnavailable => FBNEO_COMPATIBILITY,
        Vita3kInstalledTitleMissing => VITA_TITLE_NOT_INSTALLED,
        Vita3kLicenseUnavailable => VITA_LICENSE,
        CemuMlcUnavailable => CEMU_MLC,
        _ => return None,
    })
}

/// One finding for a cause that is known without a candidate (no emulator
/// at all, or an identity that is not confirmed).
pub(crate) fn single(cause: Cause) -> Vec<Finding> {
    let (title, why, fix) = describe(cause);
    vec![Finding {
        cause,
        title,
        why,
        fix,
        missing: None,
        technical: Vec::new(),
    }]
}

/// What the planner says of any profile it did not find eligible.
const PROFILE_NOT_ELIGIBLE: &str = "the discovered profile is not eligible";

const AMIBERRY_OWN_REASON: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "Amiberry will not start this game as things are",
    why: "That is the exact reason from EmuWiz's check of this game file and your Amiberry profile. Your game file was found and is unchanged. The Launch page shows the same reason on the Amiberry option.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

/// A WHDLoad refusal that has its own plain sentence (no start-up file, an
/// unpacked folder, two sets of settings, ...): that sentence is the reason, not
/// "a safety check declined".
const WHDLOAD_OWN_REASON: Wording = Wording {
    cause: Cause::SafetyRefusal,
    title: "EmuWiz will not start this Amiga game as it is",
    why: "That is the exact reason from EmuWiz's check of this game and your Amiga emulator's settings. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::ReviewProblem),
};

const WHDLOAD_HELPER_MISSING: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "An Amiga file this game needs is missing",
    why: "WHDLoad games need a small Amiga program called WHDLoad and a Kickstart, the system software that was built into the Amiga. The emulator has to have both. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::RecheckReadiness),
};

const WHDLOAD_PROGRAM_MISSING: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "The Amiga emulator's program is missing or not chosen",
    why: "EmuWiz found the emulator's settings, but not one program it can start. In Emulator Setup, choose the program, or install the emulator. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const CHOSEN_COPY_GONE: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: choice::CHOSEN_COPY_GONE_TITLE,
    why: choice::CHOSEN_COPY_WHY,
    fix: Some(ReadinessAction::SetUpEmulator),
};

/// More than one xemu and none chosen: a question, not a lost copy.
const CHOOSE_WHICH_XEMU: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "Choose which xemu to use",
    why: "Each xemu keeps its own virtual hard drive and saves, so EmuWiz will not pick one for you. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::ChooseEmulator),
};

const CHOSEN_COPY_NOT_READY: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: choice::CHOSEN_COPY_NOT_READY_TITLE,
    why: choice::CHOSEN_COPY_WHY,
    fix: Some(ReadinessAction::SetUpEmulator),
};

const CHOSEN_COPY_AWAY: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: choice::CHOSEN_COPY_AWAY_TITLE,
    why: "Your choice is kept for when it is back. EmuWiz will not start a different copy by itself, because it may keep other saves and settings. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

impl Finding {
    /// Whether this is Play's refusal of a chosen emulator copy it cannot
    /// use (gone, on a drive that isn't available, or not ready).
    fn is_chosen_copy_refusal(&self) -> bool {
        [
            CHOSEN_COPY_GONE,
            CHOOSE_WHICH_XEMU,
            CHOSEN_COPY_AWAY,
            CHOSEN_COPY_NOT_READY,
            CHOSEN_FLATPAK_NOT_STARTABLE,
        ]
        .iter()
        .any(|wording| wording.cause == self.cause && wording.title == self.title)
    }

    /// The fixes offered for this finding, in order, with their button
    /// labels. A chosen copy that can't be found, or whose drive isn't
    /// available, offers "Fix <emulator>" (Emulator Setup, at its card) and
    /// "Look again" (the drive may only need connecting). What is put right
    /// in the emulator itself ("…, then check again") offers "Check again".
    #[must_use]
    pub(crate) fn fixes(&self) -> Vec<(ReadinessAction, String)> {
        let Some(fix) = self.fix else {
            return Vec::new();
        };
        let reason = self.missing.as_deref().unwrap_or_default();
        if reason.ends_with("then check again")
            && [AMIBERRY_OWN_REASON.title, CHOSEN_COPY_NOT_READY.title].contains(&self.title)
        {
            let check = ReadinessAction::RecheckReadiness;
            return vec![(check, super::action_label(check).to_owned())];
        }
        if !self.is_chosen_copy_refusal() {
            return vec![(fix, super::action_label(fix).to_owned())];
        }
        // A chosen Flatpak that can't be started yet: one button, to the
        // one other installed copy, saved only when it is pressed.
        let set_up = ReadinessAction::SetUpEmulator;
        let label = crate::emulator_setup::chosen_copy::refused_name(reason).map_or_else(
            || super::action_label(set_up).to_owned(),
            |name| format!("Fix {name}"),
        );
        let fix_it = (set_up, label);
        if self.title == CHOSEN_FLATPAK_NOT_STARTABLE.title {
            return match self.use_other_copy() {
                Some((action, label)) => vec![(action, label)],
                None => vec![fix_it],
            };
        }
        // A chosen copy that has gone, with one other copy installed (an
        // AppImage an update renamed, say): the same button first.
        let mut fixes: Vec<(ReadinessAction, String)> = self.use_other_copy().into_iter().collect();
        fixes.push(fix_it);
        if self.title != CHOSEN_COPY_NOT_READY.title {
            fixes.push((ReadinessAction::RecheckReadiness, "Look again".to_owned()));
        }
        fixes
    }

    /// "Use <other copy> instead", when this is the refusal of a chosen
    /// Flatpak that can't be started yet, or of a chosen copy that has gone,
    /// and one other copy is installed.
    fn use_other_copy(&self) -> Option<(ReadinessAction, String)> {
        if !self.is_chosen_copy_refusal() {
            return None;
        }
        let (choice_id, label) =
            crate::emulator_setup::chosen_copy::use_other_copy(self.missing.as_deref()?)?;
        Some((ReadinessAction::UseOtherCopy(choice_id), label))
    }
}

const CHOSEN_FLATPAK_NOT_STARTABLE: Wording = Wording {
    cause: Cause::EmulatorSetupIncomplete,
    title: "EmuWiz can't start the Flatpak copy you chose yet",
    why: "EmuWiz will not start a different copy by itself, because it may keep other saves and settings. Your choice is only changed if you press the button. Your game file was found and is unchanged.",
    fix: Some(ReadinessAction::SetUpEmulator),
};

const AMIBERRY_REFUSES_FILE: Wording = Wording {
    cause: Cause::FormatUnsupported,
    title: "Amiberry will not start this game file as it is",
    why: "That is the exact reason from EmuWiz's check of this game file. Your Amiberry setup is not what stops it, and your file was found and is unchanged. The Launch page shows the same reason on the Amiberry option.",
    fix: Some(ReadinessAction::ReviewProblem),
};

/// An emulator's own reason for refusing this game file, where its setup
/// gave one: the wording that leads and the reason to show with it. The
/// Library card then says that reason, not a general "the emulator setup is
/// incomplete" (#753 acceptance: Mesen's unverifiable zip, Amiberry's ADF
/// that may be one disk of a set).
fn own_refusal(blocker: &LaunchBlocker, adapter: Option<&str>) -> Option<(Wording, String)> {
    let wording = match blocker.kind {
        LaunchBlockerKind::MesenContentFormatUnsupported => MESEN_NEEDS_DIRECT_FILE,
        LaunchBlockerKind::WhdloadExecutableMissing => WHDLOAD_PROGRAM_MISSING,
        LaunchBlockerKind::WhdloadHelperMissing => WHDLOAD_HELPER_MISSING,
        LaunchBlockerKind::WhdloadTargetMissing
        | LaunchBlockerKind::WhdloadSlaveMissing
        | LaunchBlockerKind::WhdloadProfileAmbiguous
        | LaunchBlockerKind::WhdloadTargetUnsupported
        | LaunchBlockerKind::WhdloadSlaveNotBound => WHDLOAD_OWN_REASON,
        LaunchBlockerKind::AmiberryContentFormatUnsupported if adapter == Some("amiberry") => {
            AMIBERRY_REFUSES_FILE
        }
        LaunchBlockerKind::ProfileIneligible
            if adapter == Some("amiberry")
                && blocker.detail != PROFILE_NOT_ELIGIBLE
                && !crate::emulator_setup::chosen_copy::is_refusal(&blocker.detail) =>
        {
            AMIBERRY_OWN_REASON
        }
        LaunchBlockerKind::ProfileIneligible
            if crate::emulator_setup::chosen_copy::is_refusal(&blocker.detail) =>
        {
            if blocker
                .detail
                .starts_with(crate::emulator_setup::chosen_copy::XEMU_ASK_START)
            {
                CHOOSE_WHICH_XEMU
            } else if crate::emulator_setup::chosen_copy::flatpak_not_startable(&blocker.detail)
                .is_some()
            {
                CHOSEN_FLATPAK_NOT_STARTABLE
            } else if crate::emulator_setup::chosen_copy::is_place_unavailable(&blocker.detail) {
                CHOSEN_COPY_AWAY
            } else if crate::emulator_setup::chosen_copy::is_not_ready(&blocker.detail) {
                CHOSEN_COPY_NOT_READY
            } else {
                CHOSEN_COPY_GONE
            }
        }
        _ => return None,
    };
    let reason = blocker
        .detail
        .trim_end_matches(crate::emulator_setup::mesen::NOTHING_CHANGED)
        .trim()
        .trim_end_matches('.');
    (!reason.is_empty()).then(|| (wording, reason.to_owned()))
}

fn blocker_line(blocker: &LaunchBlocker) -> String {
    format!("{:?}: {}", blocker.kind, blocker.detail)
}

/// Every distinct thing blocking this candidate, most actionable first.
/// Empty when nothing blocks it.
pub(crate) fn findings_for(candidate: &LaunchCandidate) -> Vec<Finding> {
    let adapter = match &candidate.target {
        LaunchTarget::Standalone { adapter_id, .. } => Some(*adapter_id),
        // RetroArch's Amiga core needs a Kickstart in RetroArch's own system folder.
        LaunchTarget::RetroArchCore { platform_id, .. } if platform_id.starts_with("Amiga") => {
            Some(RETROARCH_AMIGA)
        }
        // An arcade game's RetroArch (FBNeo/MAME core) option reads its files
        // from the same MAME catalogue, so its reasons are the arcade ones.
        LaunchTarget::RetroArchCore { platform_id, .. }
            if platform_id.eq_ignore_ascii_case("arcade") =>
        {
            Some("mame")
        }
        LaunchTarget::RetroArchCore { .. } => None,
    };
    // One finding per cause. The first blocker with exact words speaks for
    // its cause; the others stay listed under it as technical lines.
    let mut by_cause: Vec<(Cause, Option<Wording>, Vec<String>)> = Vec::new();
    let mut push = |cause: Cause, wording: Option<Wording>, line: String| {
        // One point per cause, but two blockers of one cause with different
        // sentences are two points: the person must learn both.
        let same_point = |c: &Cause, known: &Option<Wording>| {
            *c == cause
                && match (known, &wording) {
                    (Some(known), Some(wording)) => known.title == wording.title,
                    _ => true,
                }
        };
        if let Some((_, known, lines)) = by_cause
            .iter_mut()
            .find(|(c, known, _)| same_point(c, known))
        {
            if known.is_none() {
                *known = wording;
            }
            lines.push(line);
        } else {
            by_cause.push((cause, wording, vec![line]));
        }
    };
    // Without a program, what else the emulator lacks can wait.
    let mut blockers: Vec<&LaunchBlocker> = candidate.blockers.iter().collect();
    // The program first: the settings of an emulator that is not there can wait.
    blockers.sort_by_key(|blocker| {
        !matches!(
            blocker.kind,
            LaunchBlockerKind::WhdloadExecutableMissing
                | LaunchBlockerKind::MameEmulatorUnavailable
                | LaunchBlockerKind::FbneoEmulatorUnavailable
                | LaunchBlockerKind::HatariEmulatorUnavailable
        )
    });
    let refusal = blockers
        .iter()
        .find_map(|blocker| own_refusal(blocker, adapter));
    for blocker in blockers {
        if let Some((refused, _)) = &refusal
            && blocker.kind == LaunchBlockerKind::ProfileIneligible
            && blocker.detail == PROFILE_NOT_ELIGIBLE
        {
            // The planner's general "not eligible" only repeats that refusal.
            push(refused.cause, None, blocker_line(blocker));
            continue;
        }
        let wording = own_refusal(blocker, adapter)
            .map(|(wording, _)| wording)
            .or_else(|| {
                arcade_needs_review(blocker.kind, &blocker.detail).then_some(ARCADE_NEEDS_REVIEW)
            })
            .or_else(|| {
                archivefs_core::satellaview::is_bios_refusal(&blocker.detail)
                    .then_some(SATELLAVIEW_BIOS)
            })
            .or_else(|| specific(blocker.kind, adapter));
        push(
            wording.map_or_else(|| classify(blocker.kind), |wording| wording.cause),
            wording,
            blocker_line(blocker),
        );
    }
    if candidate.firmware == FirmwareReadiness::Missing
        && candidate.readiness == LaunchReadiness::Blocked
    {
        push(
            Cause::FirmwareMissing,
            specific(LaunchBlockerKind::RequiredFirmwareMissing, adapter),
            "Firmware state: missing".to_string(),
        );
    }
    by_cause.sort_by_key(|(cause, _, _)| *cause);
    // MAME's own list of what it could not find.
    let mame_said = candidate
        .blockers
        .iter()
        .find(|blocker| {
            matches!(
                blocker.kind,
                LaunchBlockerKind::MameSetIncomplete | LaunchBlockerKind::MameDependencyBlocked
            )
        })
        .map(|blocker| mame_shortfall(&blocker.detail));
    // The one missing thing the plan names exactly: the RetroArch core.
    let missing_core = match &candidate.target {
        LaunchTarget::RetroArchCore { core_stem, .. }
            if candidate
                .blockers
                .iter()
                .any(|blocker| blocker.kind == LaunchBlockerKind::CoreMissing)
                && !core_stem.trim().is_empty() =>
        {
            Some(format!("Missing RetroArch core: {}", core_stem.trim()))
        }
        _ => None,
    };
    by_cause
        .into_iter()
        .map(|(cause, wording, technical)| {
            let (title, why, fix) = match wording {
                Some(wording) => (wording.title, wording.why, wording.fix),
                None => describe(cause),
            };
            let mut finding = Finding {
                cause,
                title,
                why,
                fix,
                missing: match &refusal {
                    Some((refused, reason)) if refused.cause == cause => Some(reason.clone()),
                    _ if cause == Cause::ArcadeSetIncomplete => mame_said.clone(),
                    _ => (cause == Cause::EmulatorSetupIncomplete)
                        .then(|| missing_core.clone())
                        .flatten(),
                },
                technical,
            };
            // The card's own button for a chosen Flatpak that can't be
            // started yet, or a chosen copy that has gone, is the switch to
            // the other copy, when there is one.
            if let Some((action, _)) = finding.use_other_copy() {
                finding.fix = Some(action);
            }
            finding
        })
        .collect()
}

/// The card has three short lines: the files MAME cannot find come first, and
/// the whole explanation stays under the technical details.
pub(super) fn mame_shortfall(detail: &str) -> String {
    let listed = |start: &str, end: char| {
        detail
            .split_once(start)
            .and_then(|(_, rest)| rest.split_once(end).map(|(l, _)| l).or(Some(rest)))
    };
    let files: Vec<&str> = [
        listed("missing files: ", ';'),
        listed("could not find (missing: ", ')'),
    ]
    .into_iter()
    .flatten()
    .collect();
    if files.is_empty() {
        return detail.to_string();
    }
    let mut said = format!("Your MAME cannot find: {}.", first_three(&files));
    if detail.contains("identifies this set as complete") {
        said.push_str(" Your DAT names the game correctly.");
    }
    said
}

/// Three names and a count of the rest; MAME's own "and N more" is included.
fn first_three(lists: &[&str]) -> String {
    let mut names = Vec::new();
    let mut unnamed = 0usize;
    for list in lists {
        let (list, more) = list
            .rsplit_once(" and ")
            .and_then(|(head, tail)| Some((head, tail.strip_suffix(" more")?.parse().ok()?)))
            .unwrap_or((list, 0));
        unnamed += more;
        names.extend(list.split(", "));
    }
    let hidden = names.len().saturating_sub(3) + unnamed;
    names.truncate(3);
    match hidden {
        0 => names.join(", "),
        n => format!("{} and {n} more", names.join(", ")),
    }
}

/// How a launch check words a refusal: "Atari800 was not started: …",
/// "Caprice32 was not started: …", "Amiberry was not started: …".
const NOT_STARTED: &str = " was not started";

/// How every cheat launch's refusal begins (retroarch_cheats, library_cheats).
pub(crate) const CHEAT_LAUNCH_REFUSED: &str = "RetroArch was not started: ";
/// The refusal when the chosen cheat file is not the one the player reviewed.
pub(crate) const CHEAT_FILE_CHANGED: &str = "the cheat file has changed since you chose it";

/// What happened the last time the person pressed Play.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Attempt {
    /// The launch plan was accepted but the emulator could not be started.
    CouldNotStart {
        cause: StartFailure,
        /// What the launch itself said, in words; empty when it said nothing.
        reason: String,
        technical: String,
    },
    /// The emulator started and closed again almost at once.
    EndedQuickly { seconds: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartFailure {
    ProgramMissing,
    PermissionDenied,
    Refused,
    /// A cheat launch declined before RetroArch was started (the cheat
    /// launches all say "RetroArch was not started: <why>"). Nothing ran.
    CheatsRefused,
    /// EmuWiz did start the emulator, and the emulator itself then stopped
    /// with an error (non-zero exit, a stop code, a graphics error). This is
    /// the emulator's failure, not a launch failure.
    EmulatorStopped,
    /// The emulator's last check refused the launch and named the cause.
    /// Nothing ran.
    Stopped(StopCause),
    Other,
}

/// Sorts a failed start into a *hint* from the rendered error text. The launch
/// workers currently hand back a rendered error string, not a typed spawn
/// result, so this is a best-effort reading of that text, never a confirmed
/// diagnosis; the UI words it as "may" and keeps the original text in Details.
/// (Backend evidence gap, see the launch-diagnosis doc.)
pub(crate) fn classify_start_failure(technical: &str) -> StartFailure {
    if technical.starts_with(CHEAT_LAUNCH_REFUSED) {
        StartFailure::CheatsRefused
    } else if emulator_stopped_text(technical) {
        StartFailure::EmulatorStopped
    } else if technical.contains("NotFound") {
        StartFailure::ProgramMissing
    } else if technical.contains("PermissionDenied") {
        StartFailure::PermissionDenied
    } else if technical.contains("Preflight") {
        StartFailure::Refused
    } else {
        StartFailure::Other
    }
}

/// Text that only a program which was started can have produced: it ran, and
/// then ended with an error ("closed 2 second(s) after it started", a
/// non-zero exit, a signal, an SPU STOP code, a graphics-driver error).
fn emulator_stopped_text(technical: &str) -> bool {
    if technical.contains(NOT_STARTED) || technical.contains("Preflight") {
        return false;
    }
    let lower = technical.to_ascii_lowercase();
    [
        "after it started",
        "stopped with an error",
        "exited with",
        "terminated by signal",
        "stop code",
        "segmentation fault",
        "vk_error",
        "vulkan error",
        "opengl error",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// What went wrong with a launch, as its emulator's launch state tells it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct LaunchFailure {
    pub reason: String,
    pub technical: String,
    /// The cause the launch's own check named, where it did.
    pub stop: Option<StopCause>,
}

impl LaunchFailure {
    /// `technical` is what the launch state keeps: a sentence, or a rendered
    /// error with the sentence in it. `message` says it in general.
    pub(crate) fn new(message: Option<&str>, technical: String) -> Self {
        // What the program printed comes after the plain sentence and is never
        // read as words (see `ended_words`).
        let said = said_in(crate::launch_readiness_page::ended_words::sentence_of(
            &technical,
        ));
        let reason = match (message, said) {
            (Some(message), Some(said)) if !message.contains(said.as_str()) => {
                format!("{message} {said}")
            }
            (Some(message), _) => message.to_string(),
            (None, said) => said.unwrap_or_default(),
        };
        Self {
            reason,
            technical,
            stop: None,
        }
    }

    pub(crate) fn because(mut self, stop: Option<StopCause>) -> Self {
        self.stop = stop;
        self
    }
}

/// A letters-only name such as `ContentNotFound`: how errors name their kind.
fn kind_name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_uppercase())
        && word.chars().all(|c| c.is_ascii_alphanumeric())
        && word.chars().skip(1).any(|c| c.is_ascii_uppercase())
        && word.chars().any(|c| c.is_ascii_lowercase())
}

/// Where a rendered error, `Name(…)` or `Name { … }`, starts in `text`.
fn rendered_at(text: &str) -> Option<usize> {
    let mut start = None;
    let mut before = ' ';
    for (at, c) in text.char_indices() {
        match (start, c) {
            (Some(_), c) if c.is_ascii_alphanumeric() => {}
            (Some(from), '(') if is_tuple(text, at) => return Some(from),
            (Some(from), ' ') if text[at..].starts_with(" { ") => return Some(from),
            (_, c) if c.is_ascii_uppercase() && !before.is_ascii_alphanumeric() => {
                start = Some(at);
            }
            _ => start = None,
        }
        before = c;
    }
    None
}

/// Whether what is bracketed from `open` is a rendered error's, and not part of
/// a file name such as `Game(USA).crt`.
fn is_tuple(text: &str, open: usize) -> bool {
    let inside = &text[open + 1..];
    let mut depth = 1;
    let end = inside.char_indices().find_map(|(at, c)| {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    });
    let Some(end) = end else {
        return true;
    };
    let mut after = inside[end + 1..].chars();
    match after.next() {
        Some('.') => after.next().is_none_or(char::is_whitespace),
        after => after.is_none_or(|c| !c.is_alphanumeric()),
    }
}

/// What a launch's own error says, without the rendered error around it: those
/// stay in Technical details. `None` when it holds no words.
fn said_in(technical: &str) -> Option<String> {
    // Rendered text is quoted: what it says is inside.
    if technical.starts_with('"') {
        return said_in(&unquoted(technical)?);
    }
    let said = match rendered_at(technical) {
        None => technical.to_string(),
        Some(at) => {
            let before = technical[..at].trim_end_matches([' ', ':', '(']);
            let before = before.trim_end_matches("Technical detail").trim_end();
            let before = before.trim_end_matches('.');
            let words = quoted_in(&technical[at..]);
            match (before.is_empty(), words) {
                (true, words) => words?,
                (false, Some(words)) => format!("{before}: {words}"),
                (false, None) => format!("{before}."),
            }
        }
    };
    // A name before ": " or alone in brackets is the error's kind, not words.
    let mut said: String = said
        .split(": ")
        .filter(|part| !kind_name(part.trim()))
        .collect::<Vec<_>>()
        .join(": ");
    if let Some((before, kind)) = said.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
        && kind_name(kind.split(':').next().unwrap_or(kind))
    {
        said = before.to_string();
    }
    let said = said.trim();
    // Still a rendered error within: say nothing rather than that.
    (!said.is_empty() && rendered_at(said).is_none()).then(|| said.to_string())
}

/// The words in a rendered error: `Preflight(Error { detail: "…" })`.
fn quoted_in(rendered: &str) -> Option<String> {
    ["detail: \"", "error: \"", "message: \"", "(\""]
        .iter()
        .find_map(|key| rendered.find(key).map(|at| at + key.len() - 1))
        .and_then(|at| unquoted(&rendered[at..]))
}

/// The text quoted at the start of `quoted`.
fn unquoted(quoted: &str) -> Option<String> {
    let text = quoted.strip_prefix('"')?;
    let mut said = String::new();
    let mut letters = text.chars();
    loop {
        match letters.next()? {
            '"' => break,
            '\\' => match letters.next()? {
                'n' | 't' | 'r' => said.push(' '),
                'u' => return None,
                other => said.push(other),
            },
            other => said.push(other),
        }
    }
    (!said.is_empty()).then_some(said)
}

/// What is said of a launch refused for `stop`: its title, a plain sentence,
/// and whether that sentence replaces the check's own words, which are then
/// only under Technical details.
fn stop_words(stop: StopCause) -> (&'static str, &'static str, bool) {
    match stop {
        StopCause::GameFileMissing => (
            "The game file can't be reached.",
            "Its drive may be disconnected, or the file may have moved.",
            false,
        ),
        StopCause::GameNotRead => (
            "EmuWiz could not read this game in time.",
            "Its drive may be busy or still waking up. Nothing is known to be wrong with the game. Try again.",
            false,
        ),
        StopCause::GameFileChanged => (
            "The game file changed after it was checked.",
            "EmuWiz stopped so that it does not start the wrong file. Check again.",
            true,
        ),
        StopCause::IdentityUnknown => (
            "EmuWiz could not confirm which game this is.",
            "It looked at the file again just before starting and could not tell which game it is. Your emulator is not the problem.",
            true,
        ),
        StopCause::IdentityChanged => (
            "This file is not the game EmuWiz expected.",
            "Just before starting, the file looked like a different game. Your emulator is not the problem.",
            true,
        ),
        StopCause::FormNotStartable => (
            "The emulator can't start this game as it is stored.",
            "The file was found, but not in a form this emulator opens.",
            false,
        ),
        StopCause::FirmwareMissing => (
            "The console's startup software (BIOS) is missing or changed.",
            "This emulator needs it before it can start the game.",
            false,
        ),
        StopCause::EmulatorMissing => (
            "The emulator can't be found.",
            "Its program or settings are not where EmuWiz last found them.",
            false,
        ),
        StopCause::EmulatorSettings => (
            "The emulator can't be used as it is set up.",
            "EmuWiz found it, but not in a state it can start.",
            false,
        ),
        StopCause::EmulatorChanged => (
            "The emulator changed after it was checked.",
            "It may just have been updated. Check again.",
            true,
        ),
        StopCause::Other => (
            "EmuWiz did not start this game.",
            "Its last check before starting said no.",
            false,
        ),
    }
}

/// The one way on for each cause.
pub(crate) fn stop_action(stop: StopCause) -> ReadinessAction {
    match stop {
        StopCause::GameFileMissing => ReadinessAction::CheckGamesFolder,
        StopCause::GameNotRead | StopCause::GameFileChanged | StopCause::EmulatorChanged => {
            ReadinessAction::RecheckReadiness
        }
        StopCause::IdentityUnknown | StopCause::IdentityChanged => ReadinessAction::ReviewIdentity,
        StopCause::FormNotStartable => ReadinessAction::ReviewProblem,
        StopCause::Other => ReadinessAction::OpenActivity,
        StopCause::FirmwareMissing => ReadinessAction::CheckFirmware,
        StopCause::EmulatorMissing | StopCause::EmulatorSettings => ReadinessAction::SetUpEmulator,
    }
}

impl Attempt {
    /// The last Play was declined, with a reason in words, before any
    /// emulator ran. A refused cheat launch is not one: the game itself
    /// still plays.
    pub(crate) fn refused_before_start(&self) -> bool {
        matches!(
            self,
            Self::CouldNotStart { cause, reason, .. }
                // A named cause says enough by itself.
                if matches!(cause, StartFailure::Stopped(_))
                    || (*cause != StartFailure::CheatsRefused && !reason.is_empty())
        )
    }

    /// [`Self::refused_before_start`], and the emulator never ran: a launch
    /// check turned the game down ("<emulator> was not started: …"), or the
    /// program could not be run at all. A session that ran and then exited
    /// with an error is not one (#753 acceptance at 151ae17a: Atari800 exiting
    /// with status 1 after Boulder Dash had played was shown as a refusal).
    pub(crate) fn never_started(&self) -> bool {
        self.refused_before_start()
            && matches!(
                self,
                Self::CouldNotStart { cause, reason, technical }
                    if matches!(
                        cause,
                        StartFailure::Refused
                            | StartFailure::Stopped(_)
                            | StartFailure::ProgramMissing
                            | StartFailure::PermissionDenied
                    ) || reason.contains(NOT_STARTED)
                        || technical.contains(NOT_STARTED)
            )
    }

    pub(crate) fn title(&self) -> &'static str {
        match self {
            Self::CouldNotStart {
                cause: StartFailure::CheatsRefused,
                ..
            } => "Play with cheats did not start.",
            Self::CouldNotStart {
                cause: StartFailure::EmulatorStopped,
                ..
            } => "The emulator started, then stopped with an error.",
            Self::CouldNotStart {
                cause: StartFailure::Stopped(stop),
                ..
            } => stop_words(*stop).0,
            // Nothing ran, so nothing says that the emulator is at fault.
            Self::CouldNotStart {
                cause: StartFailure::Refused,
                ..
            } => stop_words(StopCause::Other).0,
            Self::CouldNotStart { .. } => "The emulator could not be started.",
            Self::EndedQuickly { .. } => QUICK_CLOSE_EMULATOR,
        }
    }

    /// What EmuWiz actually knows, with no cause implied.
    pub(crate) fn why(&self) -> &str {
        match self {
            Self::CouldNotStart {
                cause: StartFailure::CheatsRefused,
                technical,
                ..
            } if technical.contains(CHEAT_FILE_CHANGED) => {
                "The cheat file has changed since you chose it, so EmuWiz did not start the game. RetroArch itself saves that file when a game closes. Under \"Cheats for this launch\", tick the cheats you want again, then press Play. You can also play without cheats."
            }
            Self::CouldNotStart {
                cause: StartFailure::CheatsRefused,
                ..
            } => {
                "EmuWiz stopped before starting the game, so nothing ran and nothing was changed. The reason is in Technical details. You can play without cheats."
            }
            Self::CouldNotStart {
                cause: StartFailure::Stopped(stop),
                reason,
                ..
            } if reason.is_empty() || stop_words(*stop).2 => stop_words(*stop).1,
            Self::CouldNotStart { reason, .. } if !reason.is_empty() => reason,
            Self::CouldNotStart { .. } => {
                "EmuWiz tried to start the emulator and it did not start."
            }
            Self::EndedQuickly { .. } => QUICK_CLOSE_NOTHING_TO_DO,
        }
    }

    /// [`Self::why`] for a card, which has no title line for it.
    pub(crate) fn card_words(&self) -> String {
        match self {
            Self::CouldNotStart {
                cause: StartFailure::Stopped(stop),
                ..
            } if stop_words(*stop).2 => format!("{} {}", self.title(), self.why()),
            _ => self.why().to_owned(),
        }
    }

    /// An optional, hedged pointer taken from the error text. Not authoritative.
    pub(crate) fn hint(&self) -> Option<&'static str> {
        let Self::CouldNotStart {
            cause, technical, ..
        } = self
        else {
            return None;
        };
        match cause {
            StartFailure::EmulatorStopped
                if technical.to_ascii_uppercase().contains("SPU")
                    && technical.to_ascii_uppercase().contains("STOP") =>
            {
                Some(
                    "EmuWiz started the emulator normally. RPCS3 itself then reported an SPU STOP code, a problem inside the emulator while running this game, not an EmuWiz launch problem. Close RPCS3 and try again after moving this game's folder in RPCS3's cache aside (named after the game's serial; RPCS3 rebuilds it). RPCS3's own message is under Technical details.",
                )
            }
            StartFailure::EmulatorStopped => Some(
                "EmuWiz started the emulator normally; the emulator itself then stopped. Its own message is under Technical details. This is a hint, not a confirmed diagnosis.",
            ),
            StartFailure::ProgramMissing => Some(
                "The error text suggests the emulator's program may not be where EmuWiz expected it; it may have been moved or removed. This is a hint, not a confirmed diagnosis.",
            ),
            StartFailure::PermissionDenied => Some(
                "The error text suggests the system may not have allowed that program to run. This is a hint, not a confirmed diagnosis.",
            ),
            StartFailure::Refused => Some(
                "The error text suggests EmuWiz's final pre-launch check declined to start it. This is a hint, not a confirmed diagnosis.",
            ),
            StartFailure::CheatsRefused | StartFailure::Stopped(_) | StartFailure::Other => None,
        }
    }

    /// Whether it can be tried again, and when.
    pub(crate) fn again(&self) -> &'static str {
        match self {
            Self::CouldNotStart {
                cause: StartFailure::EmulatorStopped,
                ..
            } => {
                "EmuWiz did not change your game files. You can try again, or check the emulator's settings."
            }
            Self::CouldNotStart { .. } => {
                "EmuWiz did not change your game files. It is safe to try again once this is put right."
            }
            Self::EndedQuickly { .. } => "EmuWiz did not change your game files.",
        }
    }

    pub(crate) fn fix(&self) -> ReadinessAction {
        match self {
            Self::CouldNotStart {
                cause: StartFailure::CheatsRefused,
                ..
            } => ReadinessAction::PlayWithoutCheats,
            Self::CouldNotStart {
                cause: StartFailure::EmulatorStopped,
                ..
            } => ReadinessAction::OpenActivity,
            Self::CouldNotStart {
                cause: StartFailure::Stopped(stop),
                ..
            } => stop_action(*stop),
            // The program was run and the system said no.
            Self::CouldNotStart {
                cause: StartFailure::ProgramMissing | StartFailure::PermissionDenied,
                ..
            } => ReadinessAction::SetUpEmulator,
            Self::CouldNotStart { technical, .. } if technical.contains("Spawn(") => {
                ReadinessAction::SetUpEmulator
            }
            // Nobody knows that the emulator is at fault.
            Self::CouldNotStart { .. } => ReadinessAction::OpenActivity,
            Self::EndedQuickly { .. } => ReadinessAction::OpenActivity,
        }
    }

    pub(crate) fn technical(&self) -> String {
        match self {
            Self::CouldNotStart { technical, .. } => technical.clone(),
            Self::EndedQuickly { seconds } => format!(
                "Startup observation window: {} s (an EmuWiz display rule, not a backend result). Observed about {seconds} s. No error was reported.",
                QUICK_EXIT.as_secs()
            ),
        }
    }
}

/// Startup observation window: a process that stops sooner than this after
/// starting is shown as "closed shortly after it was started". It is an
/// EmuWiz display rule, not a backend success/failure boundary.
const QUICK_EXIT: Duration = Duration::from_secs(5);

/// What every place says when an emulator closed within seconds without
/// reporting an error (it must not sound like a fault: the player may simply
/// have closed it). One wording for Game Details, Game Doctor and the Big
/// Picture browser.
pub(crate) const QUICK_CLOSE_EMULATOR: &str =
    "The emulator closed after a few seconds without reporting an error.";
pub(crate) const QUICK_CLOSE_NOTHING_TO_DO: &str = "If you closed it yourself, there's nothing to do. Otherwise the emulator's own messages or settings may say more.";

/// [`QUICK_CLOSE_EMULATOR`] for a named subject, such as a game's title.
pub(crate) fn quick_close_headline(subject: &str) -> String {
    format!("{subject} closed after a few seconds without reporting an error.")
}

/// Remembers the last launch attempt for the game it belongs to.
#[derive(Debug, Default)]
pub(crate) struct AttemptTracker {
    started: Option<Instant>,
    last: Option<(i64, Attempt)>,
}

impl AttemptTracker {
    pub(crate) fn started(&mut self) {
        self.started = Some(Instant::now());
        self.last = None;
    }

    pub(crate) fn finished(&mut self, game: Option<i64>, failure: Option<LaunchFailure>) {
        let elapsed = self.started.take().map(|at| at.elapsed());
        let Some(game) = game else {
            return;
        };
        self.last = match (failure, elapsed) {
            (Some(failure), _) => Some((
                game,
                Attempt::CouldNotStart {
                    cause: match (classify_start_failure(&failure.technical), failure.stop) {
                        (StartFailure::CheatsRefused, _) => StartFailure::CheatsRefused,
                        (_, Some(stop)) => StartFailure::Stopped(stop),
                        (read, None) => read,
                    },
                    reason: failure.reason,
                    technical: failure.technical,
                },
            )),
            (None, Some(elapsed)) if elapsed < QUICK_EXIT => Some((
                game,
                Attempt::EndedQuickly {
                    seconds: elapsed.as_secs(),
                },
            )),
            _ => None,
        };
    }

    /// The person asked for a new check: a refusal that asked for exactly
    /// that has had its answer. Any other stays until the next start.
    pub(crate) fn checked_again(&mut self, game: i64) {
        let asked_for_it = matches!(
            self.for_game(game),
            Some(Attempt::CouldNotStart { cause: StartFailure::Stopped(stop), .. })
                if stop_action(*stop) == ReadinessAction::RecheckReadiness
        );
        if asked_for_it {
            self.last = None;
        }
    }

    /// Only an attempt for this very game is ever shown.
    pub(crate) fn for_game(&self, game: i64) -> Option<&Attempt> {
        self.last
            .as_ref()
            .filter(|(owner, _)| *owner == game)
            .map(|(_, attempt)| attempt)
    }
}
