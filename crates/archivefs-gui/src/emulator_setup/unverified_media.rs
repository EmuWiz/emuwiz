//! Controlled "identity unverified" launch for games whose system is known
//! but whose exact game is not.
//!
//! Owner decisions: ZX Spectrum tapes (2026-11-07); generalised 2026-11-09
//! with this policy - exact game identity (DAT, title, serial) is not
//! mandatory, but a system inferred only from a folder never silently becomes
//! trusted platform identity:
//!
//! 1. The file's own header, signature or a format only this system uses
//!    establishes the system ([`SystemBasis::Media`]): launch with a visible
//!    "game not identified" warning.
//! 2. The person chose the system ([`SystemBasis::Chosen`]), or confirmed it
//!    for the folder the game is in ([`SystemBasis::ConfirmedFolder`]): the
//!    same. A confirmed folder is the person's choice, never identity; a
//!    folder EmuWiz settled from its name ([`SystemBasis::FolderName`]) says
//!    that instead and never claims the person confirmed it.
//! 3. Only the folder (or another automatic hint) says so and the format is
//!    shared: [`Outcome::NeedsConfirmation`]. The person may either press
//!    "Try anyway" - a one-launch, in-memory trial ([`SystemBasis::Trial`])
//!    that saves nothing, never becomes a manual choice and never outranks
//!    later content identification - or change the system permanently through
//!    the existing Change system flow (owner decision 2026-11-09).
//! 4. The file's own content names another system: [`Outcome::Contradicted`],
//!    refused with the conflict explained.
//!
//! Nothing here is ever a *verified* identity: the key is prefixed
//! `unverified:`, every candidate carries the warning, and media, archive,
//! firmware, executable and click-time checks are unchanged. Systems and
//! formats without a launch route stay unsupported (the format must be one
//! the system lists; the planner still needs a real installed route).

use super::media_checks::{self, Checked};
use std::path::Path;

use archivefs_core::game_identity::IdentityPlatform;
use archivefs_core::launch::unverified_media::MediaSystemEvidence;
use archivefs_core::launch::{
    LaunchPlan, LaunchReadiness, LaunchWarning, LaunchWarningKind, ResolvedIdentity,
};

/// Why the system of an unidentified game is trusted for launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SystemBasis {
    /// The file's own header, structure or system-specific format.
    Media,
    /// A current SHA-1 or SHA-256 match to a catalogue of exactly the
    /// recorded system ([`Established::verified_system`]).
    Verified,
    /// The person's own (saved) system choice.
    Chosen,
    /// The person confirmed this system for every game in the folder this
    /// game is in (`crate::confirmed_folders`). Their choice, never identity.
    ConfirmedFolder,
    /// EmuWiz itself settled the folder's system from the folder's own name
    /// (Detect Systems). Never the person's confirmation, never identity.
    FolderName,
    /// A one-launch "Try anyway" for a system the person picked on the
    /// Launch page. Held in memory only; nothing is saved.
    Trial,
    /// The person ticked "Remember this launch choice" for this unchanged
    /// file (owner decision 2026-11-10). Launch-only; never identity.
    Remembered,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    Allowed(ResolvedIdentity, SystemBasis),
    /// Folder-only system, compatible but shared format (canonical id).
    NeedsConfirmation(&'static str),
    /// The file's own content names another system (canonical ids).
    Contradicted {
        recorded: &'static str,
        content: &'static str,
    },
    /// Not a case this lane handles; the existing review block applies.
    NotApplicable,
    /// The file is still being read in the background: nothing is allowed,
    /// refused or forgotten yet.
    Checking,
    /// Nothing but the library's verified match could settle the system, and
    /// whether there is one is not known yet.
    AwaitingVerification,
    /// The file could not be checked (why); nothing is allowed.
    NotChecked(&'static str),
}

/// What is known about exactly this file besides its recorded system.
#[derive(Debug, Clone, Default)]
pub(crate) struct Established {
    /// The system a current verified catalogue match gives this unchanged
    /// file. Read from saved evidence for this launch only. While that is
    /// still being found out, a game nothing else settles the system of is
    /// undecided; when it could not be, the game is treated as one that is
    /// not verified.
    pub(crate) verified_system: Checked<Option<&'static str>>,
    /// The one game inside this archive is itself media of the recorded
    /// system, by the rules a loose file is held to.
    pub(crate) member_shows_system: bool,
}

/// Platform sources that come from the file's own bytes or an established
/// catalogue/structure match, never from a folder name.
fn source_is_media_evidence(source: &str) -> bool {
    matches!(
        source,
        "header_identity"
            | "archive_member_structure"
            | archivefs_core::ROMM_PLATFORM_SOURCE
            | archivefs_core::VERIFIED_DAT_PLATFORM_SOURCE
            | archivefs_core::DAT_ROMM_AGREEMENT_SOURCE
    )
}

/// The warning every candidate of an unverified launch carries.
#[cfg(test)]
pub(crate) fn warning_text(platform_id: &str, basis: SystemBasis) -> String {
    warning_text_with_header(platform_id, basis, false)
}

/// [`warning_text`], where `header_agrees` says the file's own header names
/// `platform_id` (for example `SEGA PICO`). A try or a remembered choice then
/// must not claim that nothing in the file confirms the system: only the game
/// is unconfirmed.
pub(crate) fn warning_text_with_header(
    platform_id: &str,
    basis: SystemBasis,
    header_agrees: bool,
) -> String {
    let name = archivefs_core::platform::platform_by_id(platform_id)
        .map_or(platform_id, |p| p.display_name);
    match basis {
        SystemBasis::Verified => format!(
            "Verified by a catalogue: this file is an exact match for {a_name} game. EmuWiz has no check of its own for this format, so the match identifies the file; it does not promise the game starts.",
            a_name = archivefs_core::platform::with_article(name)
        ),
        SystemBasis::Remembered if header_agrees => format!(
            "Game not identified: you chose to remember {name} as the launch choice for this unchanged file, and the file's own header says it is {a_name} game. EmuWiz could not confirm which game it is; your choice is not identification, and it stops applying if the file changes.",
            a_name = archivefs_core::platform::with_article(name)
        ),
        SystemBasis::Trial if header_agrees => format!(
            "Game not identified: this is a one-time try as {name}, and the file's own header says it is {a_name} game. EmuWiz has no system recorded for it yet and could not confirm which game it is; nothing is saved.",
            a_name = archivefs_core::platform::with_article(name)
        ),
        SystemBasis::Media => format!(
            "Game not identified: the file itself shows it is {a_name} game EmuWiz can start, but EmuWiz could not confirm which game it is. It will still play; catalogue (DAT) verification is optional.",
            a_name = archivefs_core::platform::with_article(name)
        ),
        SystemBasis::Chosen => format!(
            "Game not identified: you chose {name} for this file, and EmuWiz could not confirm which game it is. It will still play; your choice is not catalogue (DAT) verification."
        ),
        SystemBasis::ConfirmedFolder => format!(
            "Game not identified: you confirmed {name} for the folder this game is in, and EmuWiz could not confirm which game it is. It will still play; your confirmation is not catalogue (DAT) verification."
        ),
        SystemBasis::FolderName => format!(
            "Game not identified: EmuWiz set {name} for the folder this game is in because of the folder's name (you did not confirm it), and EmuWiz could not confirm which game it is. It will still play; a folder's name is not catalogue (DAT) verification."
        ),
        SystemBasis::Remembered => format!(
            "System not confirmed: you chose to remember {name} as the launch choice for this unchanged file. Neither the system nor the game was confirmed from the file; your choice is not identification, and it stops applying if the file changes."
        ),
        SystemBasis::Trial => format!(
            "System not confirmed: this is a one-time try as {name}. Neither the system nor the game was confirmed from the file, and nothing is saved; the game may not start correctly."
        ),
    }
}

/// Applies the owner's policy to one file whose system is recorded as
/// `platform_hint` (from `platform_source`, when known). `content_platform`
/// is what the evidence worker read from the file's own content, if anything.
///
/// `trial` is a one-launch "Try anyway" system for exactly this file. It
/// replaces the recorded system for this plan only and passes the same
/// format, content and media checks; anything the file says about itself
/// still wins over it.
///
/// `remembered` is the person's saved "Remember this launch choice" for this
/// unchanged file. It is consulted only where the recorded system alone would
/// need confirmation (a folder-only guess): a manual system choice, the
/// file's own evidence and a one-time try all come first, and it passes the
/// same format, content and media checks as a try.
///
/// `established` can only answer a system that would otherwise need the
/// person's confirmation, or word the warning truthfully: the format, content,
/// archive and contradiction checks all come first and are unchanged.
pub(crate) fn resolve(
    path: &Path,
    platform_hint: &str,
    platform_source: Option<&str>,
    content_platform: Option<IdentityPlatform>,
    trial: Option<&'static str>,
    remembered: Option<&'static str>,
    established: Established,
) -> Outcome {
    // A manual system choice saved after a try was pressed outranks that try
    // (the try is a one-launch guess; the choice is the person's decision).
    let trial = trial.filter(|_| platform_source != Some(archivefs_core::MANUAL_PLATFORM_SOURCE));
    let verified_awaited = established.verified_system == Checked::Checking;
    let outcome = resolve_for(
        path,
        platform_hint,
        platform_source,
        content_platform,
        trial,
        established,
    );
    // No system recorded at all (owner decision 2026-11-10): a remembered
    // choice answers that exactly as it answers a folder guess.
    let system_unknown =
        trial.is_none() && archivefs_core::canonical_platform_for_alias(platform_hint).is_none();
    let remembered_applies = |outcome: &Outcome| match outcome {
        Outcome::NeedsConfirmation(_) => true,
        Outcome::NotApplicable => system_unknown,
        _ => false,
    };
    let outcome = match (outcome, remembered) {
        (outcome, Some(system)) if remembered_applies(&outcome) => {
            match resolve_for(
                path,
                system,
                None,
                content_platform,
                Some(system),
                Established::default(),
            ) {
                // A choice remembered before the folder rule existed is not
                // applied; a contradiction is still explained.
                Outcome::Allowed(..) if !remembering_allowed(path, system) => outcome,
                Outcome::Allowed(identity, _) => {
                    Outcome::Allowed(identity, SystemBasis::Remembered)
                }
                other => other,
            }
        }
        (outcome, _) => outcome,
    };
    {
        static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        let line = format!(
            "unverified resolve: file={:?} hint={platform_hint:?} verified_awaited={verified_awaited} outcome={:?}",
            path.file_name(),
            outcome
        );
        if let Ok(mut last) = LAST.lock()
            && *last != line
        {
            log::info!("{line}");
            *last = line;
        }
    }
    match outcome {
        // Only a verified match could still settle it: not a guess yet.
        Outcome::NeedsConfirmation(_) if verified_awaited => Outcome::AwaitingVerification,
        outcome => outcome,
    }
}

fn resolve_for(
    path: &Path,
    platform_hint: &str,
    platform_source: Option<&str>,
    content_platform: Option<IdentityPlatform>,
    trial: Option<&'static str>,
    established: Established,
) -> Outcome {
    let Some(platform) =
        trial.or_else(|| archivefs_core::canonical_platform_for_alias(platform_hint))
    else {
        return Outcome::NotApplicable;
    };
    if let Some(content) = content_platform
        && content != IdentityPlatform::Other
    {
        match archivefs_core::launch::evidence_bridge::launch_platform_id(content) {
            Some(other) if other != platform => {
                return Outcome::Contradicted {
                    recorded: platform,
                    content: other,
                };
            }
            Some(_) => {}
            // No launch identity kind exists for this system (C64, VIC-20,
            // ...), but a report that names the very system recorded - for
            // example the library's own platform context - is no
            // contradiction; the file's bytes are still checked below.
            None if content == IdentityPlatform::from_catalogue(Some(platform)) => {}
            None => return Outcome::NotApplicable,
        }
    }
    // A loose cartridge format the system's own identity check reads is
    // decided by that check alone: valid bytes resolve there, invalid bytes
    // (a failed header or logo) stay blocked as a media-integrity failure.
    let identity_platform = IdentityPlatform::from_catalogue(Some(platform));
    if identity_platform != IdentityPlatform::Other
        && archivefs_core::game_identity::supported_loose_rom_format(path, identity_platform)
            .is_some()
    {
        return Outcome::NotApplicable;
    }
    // Content naming another system is refused first, even for a format
    // this system does not list (a C64 cartridge filed under VIC-20): the
    // conflict is explained instead of a generic review. Refusing is never
    // a launch permission.
    let media = match media_checks::system(path, platform) {
        Checked::Known(media) => media,
        Checked::Checking => return Outcome::Checking,
        Checked::Failed(reason) => return Outcome::NotChecked(reason),
    };
    if let MediaSystemEvidence::Contradicts(other) = media {
        return Outcome::Contradicted {
            recorded: platform,
            content: other,
        };
    }
    // An archive Play would mount must hold exactly one game of this system.
    match media_checks::mounted(path, platform) {
        Checked::Known(Some(false)) => return Outcome::NotApplicable,
        Checked::Known(_) => {}
        Checked::Checking => return Outcome::Checking,
        Checked::Failed(reason) => return Outcome::NotChecked(reason),
    }
    // A zipped BBC disc is read off the drawing thread first.
    if super::archive_member::is_bbc_zip(path, platform)
        && !super::archive_member::is_bbc_disc(path, platform)
    {
        return Outcome::NotApplicable;
    }
    // The format must be one this system lists; otherwise nothing is offered.
    let identity = match media_checks::identity(path, platform) {
        Checked::Known(Some(identity)) => identity,
        Checked::Known(None) => return Outcome::NotApplicable,
        Checked::Checking => return Outcome::Checking,
        Checked::Failed(reason) => return Outcome::NotChecked(reason),
    };
    // A ZX tape that passed the strict structural validator is media evidence.
    let zx_tape = platform == archivefs_core::launch::unverified_media::ZX_PLATFORM
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("tap") || e.eq_ignore_ascii_case("tzx"));
    if trial.is_some() {
        return Outcome::Allowed(identity, SystemBasis::Trial);
    }
    if established.verified_system == Checked::Known(Some(platform)) {
        return Outcome::Allowed(identity, SystemBasis::Verified);
    }
    if platform_source == Some(archivefs_core::MANUAL_PLATFORM_SOURCE) {
        return Outcome::Allowed(identity, SystemBasis::Chosen);
    }
    // The library row says what the last scan saw. The folder must still be
    // the one confirmed, on the same storage; otherwise the other checks
    // decide, as for any game.
    // A folder confirmed by the person, or by EmuWiz from the folder's own
    // name, lets shared-format files start (neither proves a disc's identity).
    if platform_source.is_some_and(archivefs_core::is_folder_confirmation) {
        match media_checks::confirmed(path, platform) {
            Checked::Known(true) => {
                let basis = if platform_source == Some(archivefs_core::FOLDER_NAME_AUTO_SOURCE) {
                    SystemBasis::FolderName
                } else {
                    SystemBasis::ConfirmedFolder
                };
                return Outcome::Allowed(identity, basis);
            }
            Checked::Known(false) => {}
            Checked::Checking => return Outcome::Checking,
            Checked::Failed(reason) => return Outcome::NotChecked(reason),
        }
    }
    if zx_tape
        || media == MediaSystemEvidence::Agrees
        || established.member_shows_system
        || platform_source.is_some_and(source_is_media_evidence)
    {
        return Outcome::Allowed(identity, SystemBasis::Media);
    }
    Outcome::NeedsConfirmation(platform)
}

/// Systems a one-time "Try anyway" (or a remembered launch choice) may use
/// for this file, recorded system first:
///
/// - the system lists the file's format, a try as it would pass every check
///   of this lane (loose-ROM header rules, content naming another system),
///   and `has_route` says an installed launch route exists for it;
/// - when the file's own bytes or a format only some systems use point at
///   particular systems ([`MediaSystemEvidence::Agrees`]), only those.
///
/// Display order otherwise follows the registry. Empty until every candidate
/// has been checked.
pub(crate) fn trial_systems(
    path: &Path,
    recorded: Option<&str>,
    has_route: &dyn Fn(&str) -> bool,
) -> Vec<&'static str> {
    checked_trial_systems(path, recorded, has_route).unwrap_or_default()
}

/// [`trial_systems`], or the [`Outcome::Checking`] or [`Outcome::NotChecked`]
/// that leaves the list undecided.
pub(crate) fn checked_trial_systems(
    path: &Path,
    recorded: Option<&str>,
    has_route: &dyn Fn(&str) -> bool,
) -> Result<Vec<&'static str>, Outcome> {
    let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
        return Ok(Vec::new());
    };
    let recorded = recorded.and_then(archivefs_core::canonical_platform_for_alias);
    let undecided = std::cell::RefCell::new(None);
    let mut systems: Vec<(&'static str, bool)> = archivefs_core::platform::PLATFORMS
        .iter()
        .map(|p| p.id)
        .filter(|id| {
            archivefs_core::launch::unverified_media::platform_lists_extension(id, extension)
                || archivefs_core::archive_mount_stage::is_archive_mount_request(path, id)
                || archivefs_core::zip_cartridge_stage::is_computer_archive(path, id)
                || crate::emulator_setup::archive_member::is_bbc_disc(path, id)
        })
        .filter(|id| has_route(id))
        .filter(|id| match decided(media_checks::mounted(path, id)) {
            Ok(_) => true,
            Err(pending) => {
                undecided.borrow_mut().get_or_insert(pending);
                false
            }
        })
        // A format the system's route explicitly does not start (Amiga IPF
        // and HDF, unsupported archives or cartridge formats) is never offered:
        // trying cannot manufacture launch support (owner rule 7).
        .filter(|id| {
            !matches!(
                crate::emulator_setup::readiness_input::identity_unknown_reason(
                    Some(path),
                    None,
                    Some(Some(id)),
                ),
                crate::launch_readiness_page::IdentityUnknownReason::AmigaHardDisk
                    | crate::launch_readiness_page::IdentityUnknownReason::AmigaIpf
                    | crate::launch_readiness_page::IdentityUnknownReason::UnsupportedArchive
                    | crate::launch_readiness_page::IdentityUnknownReason::UnsupportedFormat(_)
            )
        })
        .filter(
            |id| match resolve_for(path, id, None, None, Some(id), Established::default()) {
                Outcome::Allowed(..) => true,
                // Every candidate is still asked about, so one worker reads them all.
                pending @ (Outcome::Checking | Outcome::NotChecked(_)) => {
                    undecided.borrow_mut().get_or_insert(pending);
                    false
                }
                _ => false,
            },
        )
        .map(|id| {
            let agrees =
                media_checks::system(path, id) == Checked::Known(MediaSystemEvidence::Agrees);
            (id, agrees)
        })
        .collect();
    if let Some(undecided) = undecided.into_inner() {
        return Err(undecided);
    }
    if systems.iter().any(|(_, agrees)| *agrees) {
        systems.retain(|(_, agrees)| *agrees);
    }
    // A ZIP holding one cartridge ROM is evidence too: offer only the
    // cartridge systems whose staging would accept that member (a Sega Pico
    // `.md` is not an Atari 2600 game), and drop cartridge systems that would
    // refuse it at launch anyway.
    let zipped: Vec<Option<bool>> = systems
        .iter()
        .map(|(id, _)| decided(media_checks::cartridge(path, id)))
        // Every candidate is asked about before the first undecided one ends this.
        .collect::<Vec<_>>()
        .into_iter()
        .collect::<Result<_, _>>()?;
    // A home computer's cartridge (`.rom`, `.crt`) shares its extension with
    // other systems, so it fits without ruling any of them out.
    let only_fitting = systems.iter().zip(&zipped).any(|((id, _), fits)| {
        *fits == Some(true)
            && archivefs_core::zip_cartridge_stage::computer_cartridge_formats(id).is_none()
    });
    let mut zipped = zipped.into_iter();
    // A zipped cue/bin disc also looks like one cartridge `.bin`: that never
    // displaces the recorded system or one that would mount the disc.
    systems.retain(|(id, _)| match zipped.next().flatten() {
        Some(fits) => fits,
        None => {
            !only_fitting
                || recorded == Some(*id)
                || media_checks::mounted(path, id) == Checked::Known(Some(true))
        }
    });
    // A mounted archive's file name says less (a cue sheet or `.bin` names no
    // system): it only rules out a system that would refuse it.
    systems.retain(|(id, _)| media_checks::mounted(path, id) != Checked::Known(Some(false)));
    let mut systems: Vec<&'static str> = systems.into_iter().map(|(id, _)| id).collect();
    // The system a folder suggests is listed first (a hint orders, never
    // decides); a recorded system still comes before it.
    if let Some(hint) = folder_hint(path)
        && let Some(index) = systems.iter().position(|id| *id == hint)
    {
        let first = systems.remove(index);
        systems.insert(0, first);
    }
    if let Some(recorded) = recorded
        && let Some(index) = systems.iter().position(|id| *id == recorded)
    {
        let first = systems.remove(index);
        systems.insert(0, first);
    }
    Ok(systems)
}

/// Whether the one game in this archive is one `system` would start, by
/// extraction or by mounting; `None` when neither applies. While it is being
/// read the answer is yes, so no note says the archive cannot be opened.
pub(crate) fn archive_member_fits(path: &Path, system: &str) -> Option<bool> {
    match media_checks::cartridge(path, system) {
        Checked::Known(None) => match media_checks::mounted(path, system) {
            Checked::Known(fits) => fits,
            Checked::Checking | Checked::Failed(_) => Some(true),
        },
        Checked::Known(fits) => fits,
        Checked::Checking | Checked::Failed(_) => Some(true),
    }
}

fn decided<T>(checked: Checked<T>) -> Result<T, Outcome> {
    match checked {
        Checked::Known(answer) => Ok(answer),
        Checked::Checking => Err(Outcome::Checking),
        Checked::Failed(reason) => Err(Outcome::NotChecked(reason)),
    }
}

/// Shown once a system is settled, when Play cannot open the game's archive.
const ARCHIVE_PLAY_NOTE: &str = "EmuWiz cannot open this archive for launch from here yet, so it has no game file to start. Extracting the game first works today. The file itself is not the problem.";

/// Why a ZIP or 7z has nothing to start, when neither extraction nor mounting
/// applies to it: the explanation a try's card gives before the try.
pub(crate) fn archive_play_note(plan: &LaunchPlan, path: &Path) -> Option<&'static str> {
    let archive = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zip") || e.eq_ignore_ascii_case("7z"));
    let system = plan.platform_id.as_deref()?;
    (archive
        && !plan.candidates.is_empty()
        && plan
            .candidates
            .iter()
            .all(|c| !c.content.has_runnable_path() && !c.content.requires_mount)
        && archive_member_fits(path, system) != Some(true)
        && media_checks::cartridge_may_fit(path, system) == Checked::Known(false)
        && crate::emulator_setup::prepared_media::for_game(path, Some(system)).is_none())
    .then_some(ARCHIVE_PLAY_NOTE)
}

/// A system a folder name suggests for a file EmuWiz cannot tell apart from
/// another system by its bytes alone (today only the Sega Pico, whose ROMs
/// are Mega Drive-format): shown as a non-authoritative caution next to the
/// systems offered for a try, never used to choose, offer or refuse one.
pub(crate) fn folder_hint(path: &Path) -> Option<&'static str> {
    path.parent()?
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .any(|name| {
            matches!(
                archivefs_core::platform::normalize_alias(name).as_str(),
                "segapico" | "pico" | "kidspico"
            )
        })
        .then_some(archivefs_core::launch::unverified_media::SEGA_PICO_PLATFORM)
}

/// What the Launch page says about playing a Sega Pico game. PicoDrive's own
/// Pico controls (its input descriptors: pen moved with the D-pad, Storyware
/// pages on L/R); EmuWiz changes no emulator or controller setting.
pub(crate) const SEGA_PICO_CONTROLS: &str = "Sega Pico controls (PicoDrive): the Pico pen and Storyware book are emulated on the controller. Y puts the pen on the Storyware page, X puts it on the drawing pad, and the D-pad then moves it; Start lifts or lowers the pen and A is the pen button. L and R turn to the previous and next Storyware page. EmuWiz does not change PicoDrive's or RetroArch's input settings; a page or pen may not behave exactly like the real toy.";

/// The reviewed Sega Pico RetroArch core (the platform map's only hint). Its
/// pen and Storyware controls are the ones [`SEGA_PICO_CONTROLS`] describes.
pub(crate) const SEGA_PICO_REVIEWED_CORE: &str = "picodrive";

/// The Sega Pico controls note for the emulator the Launch page has selected:
/// an explicit choice (Remembered) first, otherwise the reviewed-preferred
/// card, otherwise the first card that is not blocked. PicoDrive gets its own
/// pen/Storyware controls; any other core gets a note that those controls are
/// PicoDrive's and that EmuWiz has not checked how this core maps the pen.
/// `None` when no Sega Pico card can be selected.
pub(crate) fn sega_pico_controls_note(plan: &LaunchPlan) -> Option<String> {
    use archivefs_core::launch::{CandidatePreference, LaunchTarget};
    if plan.platform_id.as_deref()
        != Some(archivefs_core::launch::unverified_media::SEGA_PICO_PLATFORM)
    {
        return None;
    }
    let usable =
        |c: &&archivefs_core::launch::LaunchCandidate| c.readiness != LaunchReadiness::Blocked;
    let selected = plan
        .candidates
        .iter()
        .filter(usable)
        .find(|c| c.preference == CandidatePreference::Remembered)
        .or_else(|| {
            plan.candidates
                .iter()
                .filter(usable)
                .find(|c| c.preference == CandidatePreference::SoleEligible)
        })
        .or_else(|| plan.candidates.iter().find(usable))?;
    match &selected.target {
        LaunchTarget::RetroArchCore { core_stem, .. } if core_stem == SEGA_PICO_REVIEWED_CORE => {
            Some(SEGA_PICO_CONTROLS.to_string())
        }
        LaunchTarget::RetroArchCore { core_stem, .. } => Some(format!(
            "Sega Pico with {core_stem}: this core's RetroArch information lists Sega Pico, but EmuWiz has not checked how it emulates the Pico pen and Storyware pages, so it may not be fully playable. The pen controls EmuWiz describes (Y/X pen, D-pad, L/R pages) are PicoDrive's; choose the picodrive card to use them. EmuWiz does not change RetroArch's input settings."
        )),
        LaunchTarget::Standalone { .. } => None,
    }
}

/// The warning the "Choose system" dialog shows before a lasting manual
/// choice of `selected` for this file (owner ruling 2026-11-10). The choice
/// stays available; it never overrides the file: a header naming another
/// system is still refused at launch, and the dialog says so.
pub(crate) fn manual_choice_warning(path: &Path, selected: &str) -> Option<String> {
    let chosen = archivefs_core::platform::display_name_for(selected);
    if let MediaSystemEvidence::Contradicts(other) =
        archivefs_core::launch::unverified_media::media_system_evidence_cached(path, selected)
    {
        let other = archivefs_core::platform::display_name_for(other);
        return Some(format!(
            "Warning: this file's own header says it is {a_other} game, not {chosen}. You can still save {chosen}, but EmuWiz will refuse to start this file as {chosen}.",
            a_other = archivefs_core::platform::with_article(other)
        ));
    }
    folder_hint(path)
        .filter(|hint| *hint != selected)
        .map(|hint| {
            let hint = archivefs_core::platform::display_name_for(hint);
            format!(
                "Caution: this file is in {a_hint} folder. Nothing in the file confirms {chosen}; if it is {a_hint} game, {chosen} may not run it correctly.", a_hint = archivefs_core::platform::with_article(hint))
        })
}

/// Whether "Remember this launch choice" may save (or apply) `system` for
/// this file. A folder that names a system EmuWiz has no route for (a
/// `sega-pico` folder) is a caution, not identification: such a file may
/// still be tried once, but no other system is remembered for it, so a
/// Mega Drive guess never becomes the file's standing launch answer
/// (owner ruling 2026-11-10). The file's own header is checked separately.
pub(crate) fn remembering_allowed(path: &Path, system: &str) -> bool {
    folder_hint(path).is_none_or(|hint| hint == system)
}

/// The extra caution a one-time try carries when the folder names a system
/// EmuWiz cannot start.
pub(crate) fn folder_hint_caution(path: &Path, system: &str) -> Option<String> {
    // Trying the folder's own system is not a reason for this caution.
    folder_hint(path).filter(|hint| *hint != system).map(|hint| {
        format!(
            " This file is in {a_hint} folder: it may be {a_hint} game, which this system may not run correctly. This try cannot be remembered.", a_hint = archivefs_core::platform::with_article(hint))
    })
}

/// Standalone adapters whose click-time preflight does not re-derive the
/// game's identity from the file (it trusts the identity it is handed).
/// Every other standalone adapter re-identifies the file with its own check
/// (a PS1 serial, an Xbox title ID, a verified ROM hash, ...) and refuses a
/// key that check does not produce, so an `unverified:` key can never pass
/// it; that is their safety contract, not a gap.
const STANDALONE_TRUSTS_CALLER_IDENTITY: &[&str] = &[
    "amiberry", "azahar", "cemu", "fuse", "hatari", "sameboy", "tsugaru", "xroar",
];

/// A standalone route that re-derives the file's launch-only key from the
/// file itself when Play is pressed (openMSX: `StandaloneLaunchRequest::OpenMsx`
/// recomputes it with `platform_media_identity_fresh`), so it is warned like
/// RetroArch instead of blocked.
pub(crate) fn rechecks_key_at_play(candidate: &archivefs_core::launch::LaunchCandidate) -> bool {
    matches!(
        &candidate.target,
        archivefs_core::launch::LaunchTarget::Standalone {
            adapter_id: "openmsx",
            ..
        }
    )
}

/// Why a standalone route is blocked for a system this lane resolved.
/// `retroarch_usable` says whether the plan has a usable RetroArch candidate
/// to point to; no other route is promised.
fn standalone_unconfirmed_reason(adapter_id: &str, retroarch_usable: bool) -> &'static str {
    match (
        STANDALONE_TRUSTS_CALLER_IDENTITY.contains(&adapter_id),
        retroarch_usable,
    ) {
        (true, true) => {
            "This emulator does not re-check the game file when you press Play, so EmuWiz will not start a file whose system is not confirmed with it. RetroArch re-checks the file and can start it."
        }
        (true, false) => {
            "This emulator does not re-check the game file when you press Play, so EmuWiz will not start a file whose system is not confirmed with it. No other installed emulator can start it either; confirm the system or identify the game first."
        }
        (false, true) => {
            "This emulator starts only a game its own check identifies when you press Play (for example a disc serial or title ID), and this file has not passed that check. RetroArch can start it with the warning."
        }
        (false, false) => {
            "This emulator starts only a game its own check identifies when you press Play (for example a disc serial or title ID), and this file has not passed that check."
        }
    }
}

/// Adds the visible warning to every usable RetroArch candidate (never
/// removes a blocker, never touches a blocked candidate), blocks every other
/// route, and refreshes the summary. Every caller outside the tests
/// names its re-checking routes through [`apply_warning_except`].
#[cfg(test)]
pub(crate) fn apply_warning(plan: &mut LaunchPlan, basis: SystemBasis, path: Option<&Path>) {
    apply_warning_except(plan, basis, path, &|_| false);
}

/// [`apply_warning`], where `rechecks_at_play` names a standalone route that
/// re-derives the file's content key when Play is pressed, as RetroArch does
/// (the zipped-IPF FS-UAE route): it is warned like RetroArch, not blocked.
pub(crate) fn apply_warning_except(
    plan: &mut LaunchPlan,
    basis: SystemBasis,
    path: Option<&Path>,
    rechecks_at_play: &dyn Fn(&archivefs_core::launch::LaunchCandidate) -> bool,
) {
    let retroarch_usable = plan.candidates.iter().any(|candidate| {
        candidate.readiness != LaunchReadiness::Blocked
            && matches!(
                candidate.target,
                archivefs_core::launch::LaunchTarget::RetroArchCore { .. }
            )
    });
    let platform_id = plan.platform_id.clone().unwrap_or_default();
    let caution = path
        .filter(|_| basis == SystemBasis::Trial)
        .and_then(|path| folder_hint_caution(path, &platform_id))
        .unwrap_or_default();
    let header_agrees = path.is_some_and(|path| {
        media_checks::system(path, &platform_id) == Checked::Known(MediaSystemEvidence::Agrees)
    });
    for candidate in &mut plan.candidates {
        // Only the RetroArch route was approved for an unconfirmed system: its
        // click-time preflight and spawn re-derive the file's key and re-check
        // its header. Standalone preflights trust the identity they are
        // handed, so they never start a file this lane resolved.
        if let archivefs_core::launch::LaunchTarget::Standalone { adapter_id, .. } =
            &candidate.target
            && !rechecks_at_play(candidate)
        {
            if candidate.readiness != LaunchReadiness::Blocked {
                candidate
                    .blockers
                    .push(archivefs_core::launch::LaunchBlocker::new(
                        archivefs_core::launch::LaunchBlockerKind::IdentityUnresolved,
                        standalone_unconfirmed_reason(adapter_id, retroarch_usable),
                    ));
                candidate.readiness = LaunchReadiness::Blocked;
            }
            continue;
        }
        if candidate.readiness == LaunchReadiness::Blocked
            || candidate
                .warnings
                .iter()
                .any(|w| w.kind == LaunchWarningKind::IdentityUnverified)
        {
            continue;
        }
        let text = warning_text_with_header(&platform_id, basis, header_agrees) + &caution;
        candidate.warnings.push(LaunchWarning::new(
            LaunchWarningKind::IdentityUnverified,
            text,
        ));
        if candidate.readiness == LaunchReadiness::Ready {
            candidate.readiness = LaunchReadiness::ReadyWithWarnings;
        }
    }
    let count = |r: LaunchReadiness| plan.candidates.iter().filter(|c| c.readiness == r).count();
    plan.summary.ready = count(LaunchReadiness::Ready);
    plan.summary.ready_with_warnings = count(LaunchReadiness::ReadyWithWarnings);
    plan.summary.blocked = count(LaunchReadiness::Blocked);
}

#[cfg(test)]
mod tests {
    /// The five-input form, with nothing remembered.
    fn resolve5(
        path: &Path,
        hint: &str,
        source: Option<&str>,
        content: Option<IdentityPlatform>,
        trial: Option<&'static str>,
    ) -> Outcome {
        resolve(path, hint, source, content, trial, None)
    }

    use super::*;

    /// The rule without any established evidence, as most tests need it.
    fn resolve(
        path: &Path,
        hint: &str,
        source: Option<&str>,
        content: Option<IdentityPlatform>,
        trial: Option<&'static str>,
        remembered: Option<&'static str>,
    ) -> Outcome {
        super::resolve(
            path,
            hint,
            source,
            content,
            trial,
            remembered,
            Established::default(),
        )
    }

    #[test]
    fn an_msx_cartridge_chosen_by_the_person_is_allowed_on_the_unverified_lane() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Game (Japan).mx1");
        std::fs::write(
            &path,
            vec![0x41u8, 0x42, 0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0],
        )
        .unwrap();
        for (source, what) in [(MANUAL, "chosen"), (FOLDER, "folder")] {
            let outcome = resolve5(&path, "MSX", source, None, None);
            assert!(
                matches!(outcome, Outcome::Allowed(..)),
                "{what}: {outcome:?}"
            );
        }
    }

    const FOLDER: Option<&str> = Some("folder_alias");
    const MANUAL: Option<&str> = Some(archivefs_core::MANUAL_PLATFORM_SOURCE);

    fn allowed(outcome: &Outcome) -> Option<SystemBasis> {
        match outcome {
            Outcome::Allowed(identity, basis) => {
                assert!(archivefs_core::launch::unverified_media::is_unverified_key(
                    &identity.game_key
                ));
                Some(*basis)
            }
            _ => None,
        }
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn ines(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
        let mut bytes = b"NES\x1a".to_vec();
        bytes.resize(16 + 16 * 1024, 0);
        write(dir, name, &bytes)
    }

    #[test]
    fn zx_tapes_keep_the_2026_11_07_lane_whatever_recorded_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let tap = write(&dir, "Jetpac.tap", &[2u8, 0, 0, 1]);
        assert_eq!(
            allowed(&resolve5(&tap, "ZX Spectrum", FOLDER, None, None)),
            Some(SystemBasis::Media)
        );
        let tzx = write(&dir, "Jetpac.tzx", b"ZXTape!\x1a\x01\x14\x20\x00\x00");
        assert_eq!(
            allowed(&resolve5(&tzx, "ZX Spectrum", None, None, None)),
            Some(SystemBasis::Media)
        );
        assert_eq!(
            resolve5(&tzx, "Commodore 64", FOLDER, None, None),
            Outcome::NotApplicable
        );
    }

    #[test]
    fn a_system_known_only_from_the_folder_needs_confirmation_for_a_shared_format() {
        let dir = tempfile::tempdir().unwrap();
        // Confirmed platform (folder), unknown game, shared disc format.
        let chd = write(&dir, "The 7th Guest (Europe).chd", &[0u8; 4096]);
        assert_eq!(
            resolve5(&chd, "Philips CD-i", FOLDER, None, None),
            Outcome::NeedsConfirmation("Philips CD-i")
        );
        // Ambiguous ZIP in a cartridge folder.
        let zip = write(&dir, "Game (USA).zip", b"PK\x03\x04rest-of-archive");
        assert_eq!(
            resolve5(&zip, "SNES", FOLDER, None, None),
            Outcome::NeedsConfirmation("SNES")
        );
        // An unrecorded source is no better than a folder.
        assert_eq!(
            resolve5(&chd, "Dreamcast", None, None, None),
            Outcome::NeedsConfirmation("Dreamcast")
        );
    }

    /// A system confirmed for the folder plays like the person's own choice,
    /// is never called verified, and still loses to content naming another
    /// system.
    #[test]
    fn a_folder_confirmed_system_plays_as_the_persons_choice_never_as_verified() {
        let dir = tempfile::tempdir().unwrap();
        let confirmed = Some(archivefs_core::CONFIRMED_FOLDER_SOURCE);
        let chd = write(&dir, "The 7th Guest (Europe).chd", &[0u8; 4096]);
        let zip = write(&dir, "Game (USA).zip", b"PK\x03\x04rest-of-archive");
        let (_library, folder) =
            confirmed_folder(&dir, &[("Philips CD-i", "cdi"), ("SNES", "snes")]);
        let in_folder = |path: &Path, name: &str| {
            let moved = folder.join(name);
            std::fs::rename(path, &moved).unwrap();
            moved
        };
        let chd = in_folder(&chd, "cdi/The 7th Guest (Europe).chd");
        let zip = in_folder(&zip, "snes/Game (USA).zip");
        assert_eq!(
            allowed(&resolve5(&chd, "Philips CD-i", confirmed, None, None)),
            Some(SystemBasis::ConfirmedFolder)
        );
        assert_eq!(
            allowed(&resolve5(&zip, "SNES", confirmed, None, None)),
            Some(SystemBasis::ConfirmedFolder)
        );
        assert!(matches!(
            resolve5(
                &chd,
                "Philips CD-i",
                confirmed,
                Some(IdentityPlatform::PlayStation2),
                None
            ),
            Outcome::Contradicted { .. }
        ));
        let text = warning_text("SNES", SystemBasis::ConfirmedFolder);
        assert!(text.contains("you confirmed"), "{text}");
        assert!(!text.to_lowercase().contains("verified by"), "{text}");
    }

    #[test]
    fn a_game_in_a_folder_settled_by_its_name_plays_on_that_basis_not_as_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let named = Some(archivefs_core::FOLDER_NAME_AUTO_SOURCE);
        let zip = write(&dir, "Game (USA).zip", b"PK\x03\x04rest-of-archive");
        let (_library, folder) = confirmed_folder(&dir, &[("SNES", "snes")]);
        let moved = folder.join("snes/Game (USA).zip");
        std::fs::rename(&zip, &moved).unwrap();
        assert_eq!(
            allowed(&resolve5(&moved, "SNES", named, None, None)),
            Some(SystemBasis::FolderName)
        );
    }

    #[test]
    fn a_folder_settled_by_its_name_never_says_you_confirmed_it() {
        let text = warning_text("SNES", SystemBasis::FolderName);
        assert!(!text.contains("you confirmed"), "{text}");
        assert!(text.contains("because of the folder's name"), "{text}");
        assert!(text.contains("you did not confirm it"), "{text}");
        assert!(!text.to_lowercase().contains("verified by"), "{text}");
    }

    /// A library row still saying "confirmed folder" counts only while the
    /// folder is the one confirmed, on the same storage: replaced, or another
    /// drive at its path, the game needs its system again.
    #[test]
    fn a_confirmed_folder_replaced_since_the_scan_no_longer_lets_its_games_play() {
        let dir = tempfile::tempdir().unwrap();
        let confirmed = Some(archivefs_core::CONFIRMED_FOLDER_SOURCE);
        let (_library, folder) = confirmed_folder(&dir, &[("SNES", "snes")]);
        let zip = folder.join("snes/Game (USA).zip");
        std::fs::write(&zip, b"PK\x03\x04rest-of-archive").unwrap();
        assert_eq!(
            allowed(&resolve5(&zip, "SNES", confirmed, None, None)),
            Some(SystemBasis::ConfirmedFolder)
        );
        // The row is unchanged; the folder is not the one confirmed.
        let away = folder.join("snes-away");
        std::fs::rename(folder.join("snes"), &away).unwrap();
        std::fs::create_dir(folder.join("snes")).unwrap();
        std::fs::copy(away.join("Game (USA).zip"), &zip).unwrap();
        assert_eq!(
            resolve5(&zip, "SNES", confirmed, None, None),
            Outcome::NeedsConfirmation("SNES")
        );
        // Confirmed for another system: no permission for this one either.
        let (_other, other) = confirmed_folder(&dir, &[("MegaDrive", "md")]);
        let rom = other.join("md/Game (USA).zip");
        std::fs::write(&rom, b"PK\x03\x04rest-of-archive").unwrap();
        assert_eq!(
            resolve5(&rom, "SNES", confirmed, None, None),
            Outcome::NeedsConfirmation("SNES")
        );
        media_checks::use_confirmed_store(None);
    }

    /// A library in `dir` whose folders `<root>/<sub>` are confirmed for
    /// their systems, with this thread's checks pointed at its store.
    fn confirmed_folder(
        dir: &tempfile::TempDir,
        folders: &[(&str, &str)],
    ) -> (archivefs_core::Database, std::path::PathBuf) {
        let root = dir.path().join(format!("library-{}", folders[0].1));
        let database_path = root.join("library.sqlite3");
        std::fs::create_dir_all(&root).unwrap();
        let mut database = archivefs_core::Database::open_or_create(&database_path).unwrap();
        let store = archivefs_core::confirmed_folders::store_path(&database_path);
        let chosen: Vec<(std::path::PathBuf, String)> = folders
            .iter()
            .map(|(platform, sub)| {
                let folder = root.join(sub);
                std::fs::create_dir_all(&folder).unwrap();
                (folder, platform.to_string())
            })
            .collect();
        archivefs_core::confirmed_folders::confirm(&mut database, &store, &chosen).unwrap();
        media_checks::use_confirmed_store(Some(store));
        (database, root)
    }

    #[test]
    fn the_persons_own_system_choice_allows_the_same_file_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let chd = write(&dir, "Jet Set Radio (Europe).chd", &[0u8; 4096]);
        assert_eq!(
            allowed(&resolve5(&chd, "Dreamcast", MANUAL, None, None)),
            Some(SystemBasis::Chosen)
        );
        let zip = write(&dir, "Game (USA).zip", b"PK\x03\x04rest-of-archive");
        assert_eq!(
            allowed(&resolve5(&zip, "SNES", MANUAL, None, None)),
            Some(SystemBasis::Chosen)
        );
        assert!(
            warning_text("Dreamcast", SystemBasis::Chosen).contains("you chose Sega Dreamcast")
                || warning_text("Dreamcast", SystemBasis::Chosen).contains("you chose")
        );
    }

    #[test]
    fn the_files_own_format_or_header_establishes_the_system_without_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        // A Dreamcast-only disc format in a Dreamcast folder.
        let cdi = write(&dir, "Headhunter (Europe).cdi", &[0u8; 4096]);
        assert_eq!(
            allowed(&resolve5(&cdi, "Dreamcast", FOLDER, None, None)),
            Some(SystemBasis::Media)
        );
        // A header-detected platform recorded by the scan.
        let chd = write(&dir, "Disc.chd", &[0u8; 4096]);
        assert_eq!(
            allowed(&resolve5(
                &chd,
                "Dreamcast",
                Some("header_identity"),
                None,
                None
            )),
            Some(SystemBasis::Media)
        );
    }

    #[test]
    fn loose_cartridges_stay_with_their_own_identity_check() {
        let dir = tempfile::tempdir().unwrap();
        // The cartridge check decides these (valid -> its own identity,
        // invalid header -> blocked); this lane never second-guesses it,
        // even for a saved choice or a trial.
        let gb = write(&dir, "Broken.gb", &[0x55; 0x8000]);
        assert_eq!(
            resolve5(&gb, "Game Boy", MANUAL, None, None),
            Outcome::NotApplicable
        );
        assert_eq!(
            resolve5(&gb, "Game Boy", FOLDER, None, Some("Game Boy")),
            Outcome::NotApplicable
        );
        let nes = ines(&dir, "Game (USA).nes");
        assert_eq!(
            resolve5(&nes, "NES", FOLDER, None, None),
            Outcome::NotApplicable
        );
    }

    #[test]
    fn nes_games_misfiled_under_snes_are_refused_or_never_offered() {
        let dir = tempfile::tempdir().unwrap();
        // A .nes file in the SNES folder: not a format SNES lists, and its
        // own header names NES, so the conflict is explained (2026-11-10:
        // content conflicts are reported before the format check).
        let nes = ines(&dir, "Misfiled (USA).nes");
        assert_eq!(
            resolve5(&nes, "SNES", FOLDER, None, None),
            Outcome::Contradicted {
                recorded: "SNES",
                content: "NES"
            }
        );
        // An NES game zipped/renamed under a shared SNES format: its own
        // header contradicts the folder, even when the person chose SNES.
        let renamed = ines(&dir, "Misfiled (USA).bin");
        let conflict = Outcome::Contradicted {
            recorded: "SNES",
            content: "NES",
        };
        assert_eq!(resolve5(&renamed, "SNES", FOLDER, None, None), conflict);
        assert_eq!(resolve5(&renamed, "SNES", MANUAL, None, None), conflict);
    }

    #[test]
    fn content_pointing_to_another_system_is_never_overridden() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "Disc (Europe).cdi", &[1u8; 64]);
        // .cdi is Dreamcast-only, so the format itself establishes the system.
        assert!(allowed(&resolve5(&path, "Dreamcast", FOLDER, None, None)).is_some());
        assert!(
            allowed(&resolve5(
                &path,
                "Dreamcast",
                FOLDER,
                Some(IdentityPlatform::Other),
                None
            ))
            .is_some()
        );
        assert!(matches!(
            resolve5(
                &path,
                "Dreamcast",
                MANUAL,
                Some(IdentityPlatform::PlayStation2),
                None
            ),
            Outcome::Contradicted {
                recorded: "Dreamcast",
                ..
            }
        ));
        assert_eq!(
            resolve5(&path, "a folder name that is no system", MANUAL, None, None),
            Outcome::NotApplicable
        );
    }

    #[test]
    fn unsupported_formats_stay_unsupported_even_when_chosen() {
        let dir = tempfile::tempdir().unwrap();
        // The Acorn systems do not list .zip: nothing is manufactured.
        let zip = write(&dir, "Acheton.zip", b"PK\x03\x04rest-of-archive");
        assert_eq!(
            resolve5(&zip, "Acorn Archimedes", MANUAL, None, None),
            Outcome::NotApplicable
        );
    }

    #[test]
    fn try_anyway_is_one_plan_only_and_never_beats_the_files_own_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let chd = write(&dir, "Avenger (Japan).chd", &[0u8; 4096]);
        // Folder-only: blocked until the person tries it.
        assert_eq!(
            resolve5(&chd, "PC Engine CD", FOLDER, None, None),
            Outcome::NeedsConfirmation("PC Engine CD")
        );
        // A trial of the recorded system plans with the trial warning.
        assert_eq!(
            allowed(&resolve5(
                &chd,
                "PC Engine CD",
                FOLDER,
                None,
                Some("PC Engine CD")
            )),
            Some(SystemBasis::Trial)
        );
        // A temporary *different* system that lists the format is allowed for
        // that one plan; its identity names the trial system, not the folder.
        match resolve5(&chd, "PC Engine CD", FOLDER, None, Some("Dreamcast")) {
            Outcome::Allowed(identity, SystemBasis::Trial) => {
                assert_eq!(identity.platform_id, "Dreamcast")
            }
            other => panic!("{other:?}"),
        }
        // Without the trial (next plan, later rescan) nothing was remembered.
        assert_eq!(
            resolve5(&chd, "PC Engine CD", FOLDER, None, None),
            Outcome::NeedsConfirmation("PC Engine CD")
        );
        // A format the trial system does not list is never manufactured.
        assert_eq!(
            resolve5(&chd, "PC Engine CD", FOLDER, None, Some("SNES")),
            Outcome::NotApplicable
        );
        // Content identification after a rescan outranks a trial.
        assert!(matches!(
            resolve5(
                &chd,
                "PC Engine CD",
                FOLDER,
                Some(IdentityPlatform::PlayStation2),
                Some("PC Engine CD")
            ),
            Outcome::Contradicted {
                recorded: "PC Engine CD",
                ..
            }
        ));
        assert!(warning_text("PC Engine CD", SystemBasis::Trial).contains("nothing is saved"));
    }

    #[test]
    fn try_anyway_cannot_launch_an_nes_game_as_snes() {
        let dir = tempfile::tempdir().unwrap();
        let renamed = ines(&dir, "Misfiled (USA).bin");
        assert_eq!(
            resolve5(&renamed, "SNES", FOLDER, None, Some("SNES")),
            Outcome::Contradicted {
                recorded: "SNES",
                content: "NES"
            }
        );
        // The trial list never offers a system the header rules out.
        assert!(!trial_systems(&renamed, Some("SNES"), &|_| true).contains(&"SNES"));
        // A ZIP whose single member an SNES staging accepts lists SNES first.
        let zip = dir.path().join("Game (USA).zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip).unwrap());
            writer
                .start_file("Game (USA).sfc", zip::write::SimpleFileOptions::default())
                .unwrap();
            std::io::Write::write_all(&mut writer, &[0u8; 0x8000]).unwrap();
            writer.finish().unwrap();
        }
        let systems = trial_systems(&zip, Some("SNES"), &|_| true);
        assert_eq!(systems.first(), Some(&"SNES"), "{systems:?}");
        assert!(!systems.contains(&"NES"), "{systems:?}");
        // A zipped cue/bin names no system: the recorded one, whose emulator
        // takes a ZIP itself, is not displaced by one that would mount it.
        let disc = dir.path().join("Disc (USA).zip");
        {
            let mut writer = zip::ZipWriter::new(std::fs::File::create(&disc).unwrap());
            let cue: &[u8] =
                b"FILE \"d.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n";
            for (name, bytes) in [("d.cue", cue), ("d.bin", &[7u8; 2352 * 4])] {
                writer
                    .start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                std::io::Write::write_all(&mut writer, bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        let systems = trial_systems(&disc, Some("PSX"), &|_| true);
        assert_eq!(systems.first(), Some(&"PSX"), "{systems:?}");
        if archivefs_core::archive_mount_stage::mounted_member_fits(&disc, "Saturn") == Some(true) {
            let systems = trial_systems(&disc, Some("Saturn"), &|_| true);
            assert_eq!(systems.first(), Some(&"Saturn"), "{systems:?}");
        }
        // An unreadable ZIP would be refused by every cartridge staging, so
        // no cartridge system is offered for it.
        let broken = write(&dir, "Broken (USA).zip", b"PK\x03\x04rest-of-archive");
        let systems = trial_systems(&broken, Some("SNES"), &|_| true);
        assert!(
            !systems.contains(&"SNES") && !systems.contains(&"NES"),
            "{systems:?}"
        );
    }

    /// While the file is being read nothing is allowed, refused or offered,
    /// and neither a try nor a remembered choice is used up.
    #[test]
    fn a_pending_check_keeps_the_try_and_the_remembered_choice() {
        let dir = tempfile::tempdir().unwrap();
        let chd = write(&dir, "Jet Set Radio.chd", &[0u8; 4096]);
        let zip = zip_one(
            dir.path(),
            "Game (USA).zip",
            "Game (USA).sfc",
            &[0u8; 1024 * 1024],
        );
        let context = eframe::egui::Context::default();
        media_checks::poll(&context);
        let remembered = || resolve(&chd, "Dreamcast", FOLDER, None, None, Some("Dreamcast"));
        let tried = || resolve5(&chd, "PC Engine CD", FOLDER, None, Some("Dreamcast"));
        let offered = || checked_trial_systems(&zip, Some("SNES"), &|_| true);
        for _ in 0..3 {
            assert_eq!(remembered(), Outcome::Checking);
            assert_eq!(tried(), Outcome::Checking);
            assert_eq!(offered(), Err(Outcome::Checking));
            assert!(trial_systems(&zip, Some("SNES"), &|_| true).is_empty());
        }
        let mut settled = false;
        for _ in 0..500 {
            media_checks::poll(&context);
            std::thread::sleep(std::time::Duration::from_millis(10));
            settled = [remembered(), tried()]
                .iter()
                .all(|o| *o != Outcome::Checking)
                && offered() != Err(Outcome::Checking);
            if settled {
                break;
            }
        }
        assert!(settled);
        assert_eq!(allowed(&remembered()), Some(SystemBasis::Remembered));
        assert_eq!(allowed(&tried()), Some(SystemBasis::Trial));
        assert_eq!(offered().unwrap().first(), Some(&"SNES"));
    }

    #[test]
    fn a_remembered_launch_choice_replaces_try_anyway_only_for_a_folder_guess() {
        let dir = tempfile::tempdir().unwrap();
        let chd = write(&dir, "Jet Set Radio.chd", &[0u8; 4096]);
        let remembered = Some("Dreamcast");
        assert_eq!(
            allowed(&resolve(&chd, "Dreamcast", FOLDER, None, None, remembered)),
            Some(SystemBasis::Remembered)
        );
        // It may name another system that lists the format; the identity
        // names that system, and it is still launch-only.
        match resolve(&chd, "PC Engine CD", FOLDER, None, None, remembered) {
            Outcome::Allowed(identity, SystemBasis::Remembered) => {
                assert_eq!(identity.platform_id, "Dreamcast");
                assert!(identity.game_key.starts_with("unverified:"));
            }
            other => panic!("{other:?}"),
        }
        // A manual (permanent) system choice and a one-time try come first.
        assert_eq!(
            allowed(&resolve(
                &chd,
                "PC Engine CD",
                MANUAL,
                None,
                None,
                remembered
            )),
            Some(SystemBasis::Chosen)
        );
        assert_eq!(
            allowed(&resolve(
                &chd,
                "PC Engine CD",
                FOLDER,
                None,
                Some("PC Engine CD"),
                remembered
            )),
            Some(SystemBasis::Trial)
        );
        // Content identification still wins over the remembered choice.
        assert!(matches!(
            resolve(
                &chd,
                "Dreamcast",
                FOLDER,
                Some(IdentityPlatform::PlayStation2),
                None,
                remembered
            ),
            Outcome::Contradicted { .. }
        ));
        // A remembered system that does not list the format offers nothing.
        assert_eq!(
            resolve(&chd, "Dreamcast", FOLDER, None, None, Some("SNES")),
            Outcome::NotApplicable
        );
        assert!(warning_text("Dreamcast", SystemBasis::Remembered).contains("not identification"));
    }

    #[test]
    fn a_remembered_choice_never_overrides_a_header_naming_another_system() {
        let dir = tempfile::tempdir().unwrap();
        let renamed = ines(&dir, "Misfiled (USA).bin");
        assert_eq!(
            resolve(&renamed, "SNES", FOLDER, None, None, Some("SNES")),
            Outcome::Contradicted {
                recorded: "SNES",
                content: "NES"
            }
        );
    }

    /// The choice itself is bound to path, size and time only. A replacement
    /// that keeps all three and names another system is still refused.
    #[test]
    fn a_same_size_same_time_replacement_naming_another_system_is_refused() {
        use archivefs_core::launch::remembered_launch_system::RememberedLaunchSystem;
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "Game (USA).bin", &[0u8; 16 + 16 * 1024]);
        let time = std::fs::metadata(&path).unwrap().modified().unwrap();
        let remembered = RememberedLaunchSystem::for_current_file(&path, "SNES").unwrap();
        ines(&dir, "Game (USA).bin");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        assert!(remembered.matches_unchanged(&path), "the known limit");
        assert_eq!(
            resolve(&path, "SNES", FOLDER, None, None, Some("SNES")),
            Outcome::Contradicted {
                recorded: "SNES",
                content: "NES"
            }
        );
    }

    fn crt(dir: &tempfile::TempDir, name: &str, signature: &[u8; 16]) -> std::path::PathBuf {
        let mut bytes = signature.to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 0x40, 1, 0, 0, 0, 0, 1]);
        bytes.resize(0x40 + 0x10 + 0x2000, 0);
        write(dir, name, &bytes)
    }

    /// Census 2026-11-10: every C64 and VIC-20 cartridge stopped at "identity
    /// needs review" because these systems have no launch identity kind and
    /// the library's own platform context was read as a contradiction.
    #[test]
    fn commodore_cartridges_follow_their_own_crt_signature() {
        let dir = tempfile::tempdir().unwrap();
        let c64 = crt(&dir, "1942.crt", b"C64 CARTRIDGE   ");
        let vic = crt(&dir, "Omega Race.crt", b"VIC20 CARTRIDGE ");
        assert_eq!(
            allowed(&resolve5(
                &c64,
                "Commodore 64",
                FOLDER,
                Some(IdentityPlatform::Commodore64),
                None
            )),
            Some(SystemBasis::Media)
        );
        // VIC-20 has no `.crt` launch format in the shared registry; that is
        // deliberately unchanged so library scans classify `.crt` as before.
        assert_eq!(
            resolve5(&vic, "VIC-20", FOLDER, Some(IdentityPlatform::Vic20), None),
            Outcome::NotApplicable
        );
        // A VIC-20 cartridge is never started as a C64 one, even by choice.
        assert_eq!(
            resolve5(&vic, "Commodore 64", MANUAL, None, None),
            Outcome::Contradicted {
                recorded: "Commodore 64",
                content: "VIC-20"
            }
        );
        // A C64 cartridge filed under VIC-20 (real library: Gorf) is refused
        // with the conflict named, not left at a generic review.
        assert_eq!(
            resolve5(&c64, "VIC-20", FOLDER, Some(IdentityPlatform::Vic20), None),
            Outcome::Contradicted {
                recorded: "VIC-20",
                content: "Commodore 64"
            }
        );
        assert_eq!(
            resolve(&c64, "VIC-20", FOLDER, None, None, Some("VIC-20")),
            Outcome::Contradicted {
                recorded: "VIC-20",
                content: "Commodore 64"
            }
        );
        // Without a signature the format decides exactly as before: `.crt`
        // is a strong extension only the C64 lists.
        let bare = write(&dir, "Unknown.crt", &[0u8; 128]);
        assert_eq!(
            allowed(&resolve5(&bare, "Commodore 64", FOLDER, None, None)),
            Some(SystemBasis::Media)
        );
        // A report naming another system without a launch kind still stops.
        assert_eq!(
            resolve5(
                &bare,
                "Commodore 64",
                FOLDER,
                Some(IdentityPlatform::Enterprise),
                None
            ),
            Outcome::NotApplicable
        );
    }

    /// Owner decision 2026-11-10: the 1,815 games with no system at all use
    /// the same lane. Nothing is offered on a guess; the person picks a
    /// compatible system for one try or remembers it for the unchanged file.
    #[test]
    fn a_game_with_no_system_can_be_tried_or_remembered_but_never_guessed() {
        let dir = tempfile::tempdir().unwrap();
        let chd = write(&dir, "Avenger (Japan).chd", &[0u8; 4096]);
        assert_eq!(
            resolve(&chd, "", None, None, None, None),
            Outcome::NotApplicable
        );
        match resolve(&chd, "", None, None, Some("PC Engine CD"), None) {
            Outcome::Allowed(identity, SystemBasis::Trial) => {
                assert_eq!(identity.platform_id, "PC Engine CD");
                assert!(identity.game_key.starts_with("unverified:"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            allowed(&resolve(&chd, "", None, None, None, Some("Dreamcast"))),
            Some(SystemBasis::Remembered)
        );
        // The file's own header still wins over a try or a remembered choice.
        let nes = ines(&dir, "Unknown (USA).bin");
        assert!(matches!(
            resolve(&nes, "", None, None, None, Some("SNES")),
            Outcome::Contradicted { content: "NES", .. }
        ));
        assert!(matches!(
            resolve(&nes, "", None, None, Some("SNES"), None),
            Outcome::Contradicted { content: "NES", .. }
        ));
    }

    #[test]
    fn only_systems_the_media_allows_and_an_installed_route_serves_are_offered() {
        let dir = tempfile::tempdir().unwrap();
        let chd = write(&dir, "Avenger (Japan).chd", &[0u8; 4096]);
        let every = trial_systems(&chd, None, &|_| true);
        assert!(
            every.len() > 1 && every.contains(&"PC Engine CD"),
            "{every:?}"
        );
        // Only systems with an installed launch route.
        assert_eq!(
            trial_systems(&chd, None, &|system| system == "PC Engine CD"),
            vec!["PC Engine CD"]
        );
        assert!(trial_systems(&chd, None, &|_| false).is_empty());
        // A file whose own header names its system offers that system only,
        // never one it rules out.
        let rom = ines(&dir, "Unknown (USA).nes");
        let offered = trial_systems(&rom, None, &|_| true);
        assert!(!offered.contains(&"SNES"), "{offered:?}");
        // Formats no system lists offer nothing.
        let odd = write(&dir, "notes.xyz", b"hello");
        assert!(trial_systems(&odd, None, &|_| true).is_empty());
    }

    #[test]
    fn a_zipped_cartridge_offers_only_systems_that_accept_its_member() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Wan-chan (Japan).zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            zip.start_file(
                "Wan-chan (Japan).md",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            std::io::Write::write_all(&mut zip, &[0u8; 4096]).unwrap();
            zip.finish().unwrap();
        }
        let offered = trial_systems(&path, None, &|_| true);
        assert!(offered.contains(&"MegaDrive"), "{offered:?}");
        for never in ["Atari2600", "Arcade", "AtariST", "NES"] {
            assert!(!offered.contains(&never), "{never} offered: {offered:?}");
        }
    }

    /// A 7z whose directory is packed, as 7-Zip writes it: EmuWiz cannot see
    /// what is inside before Play.
    #[test]
    fn an_archive_that_cannot_be_looked_into_rules_no_system_out() {
        const PC_8801: &str = "NEC PC-8801";
        let packed: [u8; 41] = [
            55, 122, 188, 175, 39, 28, 0, 2, 0, 152, 56, 117, 0, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0,
            0, 0, 0, 0, 22, 59, 168, 46, 23, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Anything.7z");
        std::fs::write(&path, packed).unwrap();
        let others = trial_systems(&path, None, &|id| id != PC_8801);
        assert!(!others.is_empty());
        let mut offered = trial_systems(&path, None, &|_| true);
        offered.retain(|id| *id != PC_8801);
        assert_eq!(offered, others);
    }

    /// A Mega Drive-format ROM of `len` bytes with `system` at 0x100.
    fn md_rom(system: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x8000];
        bytes[0x100..0x100 + system.len()].copy_from_slice(system);
        bytes
    }

    fn zip_one(
        dir: &std::path::Path,
        name: &str,
        member: &str,
        bytes: &[u8],
    ) -> std::path::PathBuf {
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        zip.start_file(member, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, bytes).unwrap();
        zip.finish().unwrap();
        path
    }

    #[test]
    fn a_pico_header_rules_out_mega_drive_for_offers_tries_and_remembered_choices() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sega-pico");
        std::fs::create_dir(&folder).unwrap();
        for header in [
            &b"SEGA PICO       "[..],
            b"SEGATOYS PICO   ",
            b"SAMSUNG PICO    ",
        ] {
            let zip = zip_one(
                &folder,
                "Wan-chan (Japan).zip",
                "Wan-chan (Japan).md",
                &md_rom(header),
            );
            // CONTRADICTED for every other system: with a Pico route only
            // Sega Pico is offered, without one nothing is.
            assert_eq!(trial_systems(&zip, None, &|_| true), vec!["Sega Pico"]);
            assert!(trial_systems(&zip, None, &|s| s != "Sega Pico").is_empty());
            // The header agrees with Sega Pico: a recorded (or chosen) Sega
            // Pico plays with the "game not identified" warning, and Sega
            // Pico may be remembered.
            assert!(matches!(
                resolve(&zip, "Sega Pico", FOLDER, None, None, None),
                Outcome::Allowed(_, SystemBasis::Media)
            ));
            assert!(matches!(
                resolve(&zip, "", None, None, None, Some("Sega Pico")),
                Outcome::Allowed(_, SystemBasis::Remembered)
            ));
            // Picking or remembering Mega Drive is refused, never allowed.
            for outcome in [
                resolve(&zip, "", None, None, Some("MegaDrive"), None),
                resolve(&zip, "", None, None, None, Some("MegaDrive")),
                resolve(&zip, "MegaDrive", None, None, None, None),
            ] {
                assert!(
                    matches!(
                        outcome,
                        Outcome::Contradicted {
                            content: "Sega Pico",
                            ..
                        }
                    ),
                    "{outcome:?}"
                );
            }
            std::fs::remove_file(&zip).unwrap();
        }
        // The same for a loose Pico ROM.
        let loose = folder.join("Loose (Japan).md");
        std::fs::write(&loose, md_rom(b"SEGA PICO       ")).unwrap();
        assert!(!trial_systems(&loose, None, &|_| true).contains(&"MegaDrive"));
        assert!(archivefs_core::launch::unverified_media::is_sega_pico_rom(
            &loose
        ));
    }

    #[test]
    fn an_ambiguous_pico_folder_zip_keeps_try_once_with_the_folder_as_a_hint_only() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sega-pico");
        std::fs::create_dir(&folder).unwrap();
        // AMBIGUOUS: a blank header names nothing, so the systems that accept
        // the member stay available as a one-time try, with the folder shown
        // only as a hint (it never chooses or refuses a system).
        let blank = zip_one(
            &folder,
            "Blank (Japan).zip",
            "Blank (Japan).md",
            &md_rom(b""),
        );
        let offered = trial_systems(&blank, None, &|_| true);
        assert!(offered.contains(&"MegaDrive"), "{offered:?}");
        assert_eq!(folder_hint(&blank), Some("Sega Pico"));
        assert!(matches!(
            resolve(&blank, "", None, None, Some("MegaDrive"), None),
            Outcome::Allowed(_, SystemBasis::Trial)
        ));
        // POSITIVE: a Genesis header is still offered as Mega Drive.
        let genesis = zip_one(
            &folder,
            "Genesis (USA).zip",
            "Genesis (USA).md",
            &md_rom(b"SEGA GENESIS    "),
        );
        assert!(trial_systems(&genesis, None, &|_| true).contains(&"MegaDrive"));
        // No hint outside a Pico folder.
        let elsewhere = zip_one(dir.path(), "Other.zip", "Other.md", &md_rom(b""));
        assert_eq!(folder_hint(&elsewhere), None);
    }

    /// The 22 `sega-pico` files whose header does not name the Pico (blank,
    /// odd or Genesis-headed): a one-time try stays, with the folder as a
    /// visible caution, but no other system is ever remembered for them
    /// (owner ruling 2026-11-10).
    #[test]
    fn a_pico_folder_file_may_be_tried_once_but_never_remembered_as_mega_drive() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sega-pico");
        std::fs::create_dir(&folder).unwrap();
        for (name, header) in [
            ("Blank (Japan)", &b""[..]),
            ("Odd (Japan)", &b"IMA IKUNOUJYUKU "[..]),
            ("Genesis (USA)", &b"SEGA GENESIS    "[..]),
        ] {
            let path = zip_one(
                &folder,
                &format!("{name}.zip"),
                &format!("{name}.md"),
                &md_rom(header),
            );
            let offered = trial_systems(&path, None, &|_| true);
            assert!(offered.contains(&"MegaDrive"), "{name}: {offered:?}");
            assert_eq!(offered.first(), Some(&"Sega Pico"), "{name}: hint first");
            assert!(matches!(
                resolve(&path, "", None, None, Some("MegaDrive"), None),
                Outcome::Allowed(_, SystemBasis::Trial)
            ));
            assert!(!remembering_allowed(&path, "MegaDrive"), "{name}");
            assert!(remembering_allowed(&path, "Sega Pico"), "{name}");
            // A Mega Drive choice remembered before this rule is not applied.
            assert!(
                !matches!(
                    resolve(&path, "", None, None, None, Some("MegaDrive")),
                    Outcome::Allowed(..)
                ),
                "{name}"
            );
            // The try's warning carries the folder caution.
            let mut plan = plan_with(vec![retroarch_candidate(&path)]);
            apply_warning(&mut plan, SystemBasis::Trial, Some(&path));
            let text = &plan.candidates[0].warnings[0].detail;
            assert!(text.contains("one-time try as Sega Mega Drive"), "{text}");
            assert!(text.contains("Sega Pico folder"), "{text}");
            assert!(text.contains("cannot be remembered"), "{text}");
        }
        // Outside a Pico folder remembering works as before.
        let elsewhere = zip_one(dir.path(), "Other.zip", "Other.md", &md_rom(b""));
        assert!(remembering_allowed(&elsewhere, "MegaDrive"));
        assert!(matches!(
            resolve(&elsewhere, "", None, None, None, Some("MegaDrive")),
            Outcome::Allowed(_, SystemBasis::Remembered)
        ));
    }

    fn retroarch_candidate(path: &Path) -> archivefs_core::launch::LaunchCandidate {
        archivefs_core::launch::LaunchCandidate {
            target: archivefs_core::launch::LaunchTarget::RetroArchCore {
                profile: archivefs_core::emulator_environment::retroarch::ProfileRef {
                    profile_kind:
                        archivefs_core::emulator_environment::retroarch::ProfileKind::Native,
                    scope: archivefs_core::emulator_environment::retroarch::ProfileScope::User,
                },
                core_stem: "genesis_plus_gx".into(),
                platform_id: "MegaDrive",
            },
            ..standalone_candidate(path)
        }
    }

    #[test]
    fn an_archive_play_cannot_open_is_explained_once_its_system_is_settled() {
        let dir = tempfile::tempdir().unwrap();
        let path = zip_one(dir.path(), "Game.zip", "Game.tap", &[1u8; 64]);
        let without = |path: &Path| {
            let mut candidate = retroarch_candidate(path);
            candidate.content.resolved_path = None;
            let mut plan = plan_with(vec![candidate]);
            plan.platform_id = Some("Commodore 64".into());
            plan
        };
        assert_eq!(
            archive_play_note(&without(&path), &path),
            Some(ARCHIVE_PLAY_NOTE)
        );
        // Nothing to explain when something can be started, when the archive
        // is one EmuWiz opens, or when the file is not an archive.
        let ready = plan_with(vec![retroarch_candidate(&path)]);
        assert_eq!(archive_play_note(&ready, &path), None);
        let opens = zip_one(dir.path(), "Cart.zip", "Cart.md", &md_rom(b""));
        let mut plan = without(&opens);
        plan.platform_id = Some("MegaDrive".into());
        assert_eq!(archive_play_note(&plan, &opens), None);
        let loose = dir.path().join("Game.tap");
        assert_eq!(archive_play_note(&without(&loose), &loose), None);
    }

    fn standalone_candidate(path: &Path) -> archivefs_core::launch::LaunchCandidate {
        archivefs_core::launch::LaunchCandidate {
            target: archivefs_core::launch::LaunchTarget::Standalone {
                adapter_id: "tsugaru",
                profile_id: "p".into(),
                profile_path: None,
            },
            content: archivefs_core::launch::LaunchContentRef {
                kind: None,
                container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
                resolved_path: Some(path.to_path_buf()),
                requires_mount: false,
                provenance: "test".into(),
            },
            firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
            blockers: Vec::new(),
            warnings: Vec::new(),
            readiness: LaunchReadiness::Ready,
            preference: archivefs_core::launch::CandidatePreference::SoleEligible,
        }
    }

    fn plan_with(candidates: Vec<archivefs_core::launch::LaunchCandidate>) -> LaunchPlan {
        LaunchPlan {
            platform_id: Some("MegaDrive".into()),
            game_key: Some("unverified:test".into()),
            candidates,
            summary: Default::default(),
            media_topology: None,
        }
    }

    /// A lasting manual Mega Drive choice stays available in a Pico folder,
    /// with a contradiction warning when the header names the Pico.
    #[test]
    fn a_manual_mega_drive_choice_for_a_pico_file_warns_and_is_still_refused() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sega-pico");
        std::fs::create_dir(&folder).unwrap();
        let pico = zip_one(&folder, "Pico.zip", "Pico.md", &md_rom(b"SEGA PICO       "));
        let text = manual_choice_warning(&pico, "MegaDrive").expect("warned");
        assert!(
            text.starts_with("Warning:") && text.contains("Sega Pico"),
            "{text}"
        );
        assert!(text.contains("refuse to start"), "{text}");
        // Saved anyway, the launch is still refused.
        assert!(matches!(
            resolve(
                &pico,
                "MegaDrive",
                Some(archivefs_core::MANUAL_PLATFORM_SOURCE),
                None,
                None,
                None
            ),
            Outcome::Contradicted { .. }
        ));
        assert_eq!(manual_choice_warning(&pico, "Sega Pico"), None);
        // A silent header in the folder: a softer caution only.
        let blank = zip_one(&folder, "Blank.zip", "Blank.md", &md_rom(b""));
        let text = manual_choice_warning(&blank, "MegaDrive").expect("caution");
        assert!(text.starts_with("Caution:"), "{text}");
        // Elsewhere, nothing to say.
        let other = zip_one(dir.path(), "Other.zip", "Other.md", &md_rom(b""));
        assert_eq!(manual_choice_warning(&other, "MegaDrive"), None);
    }

    /// A file this lane resolved never reaches a standalone route (some
    /// trust the identity they are handed, the rest only accept their own
    /// identification); RetroArch keeps its warning, and the reason points
    /// to RetroArch only when it is usable.
    #[test]
    fn an_unconfirmed_system_blocks_every_standalone_route() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "Disc.chd", &[0u8; 64]);
        for basis in [
            SystemBasis::Trial,
            SystemBasis::Remembered,
            SystemBasis::Chosen,
            SystemBasis::Media,
        ] {
            let mut plan = plan_with(vec![
                standalone_candidate(&path),
                retroarch_candidate(&path),
            ]);
            apply_warning(&mut plan, basis, Some(&path));
            assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
            assert_eq!(
                plan.candidates[0].blockers[0].kind,
                archivefs_core::launch::LaunchBlockerKind::IdentityUnresolved
            );
            assert_eq!(
                plan.candidates[1].readiness,
                LaunchReadiness::ReadyWithWarnings
            );
            assert!(
                plan.candidates[0].blockers[0]
                    .detail
                    .contains("does not re-check"),
                "tsugaru trusts the identity it is handed"
            );
            assert_eq!(plan.summary.blocked, 1);
            assert_eq!(plan.summary.ready_with_warnings, 1);
            let mut alone = plan_with(vec![standalone_candidate(&path)]);
            apply_warning(&mut alone, basis, Some(&path));
            assert!(
                !alone.candidates[0].blockers[0].detail.contains("RetroArch"),
                "no RetroArch route is promised when none is usable"
            );
        }
    }

    /// Only a route that re-checks the file at Play (the zipped-IPF FS-UAE
    /// route) is warned like RetroArch; every other standalone route stays
    /// blocked in the same plan.
    #[test]
    fn only_a_route_that_rechecks_at_play_is_warned_not_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "Game.zip", &[0u8; 64]);
        let mut rechecking = standalone_candidate(&path);
        rechecking.target = archivefs_core::launch::LaunchTarget::Standalone {
            adapter_id: "fsuae",
            profile_id: "f".into(),
            profile_path: None,
        };
        let mut plan = plan_with(vec![standalone_candidate(&path), rechecking]);
        apply_warning_except(&mut plan, SystemBasis::Media, Some(&path), &|candidate| {
            matches!(
                &candidate.target,
                archivefs_core::launch::LaunchTarget::Standalone {
                    adapter_id: "fsuae",
                    ..
                }
            )
        });
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert_eq!(
            plan.candidates[1].readiness,
            LaunchReadiness::ReadyWithWarnings
        );
        assert!(plan.candidates[1].blockers.is_empty());
        assert!(
            plan.candidates[1]
                .warnings
                .iter()
                .any(|w| w.kind == LaunchWarningKind::IdentityUnverified)
        );
    }

    /// An MSX zip whose system a verified catalogue match confirmed: the
    /// openMSX route re-derives its key at Play, so it is warned, not blocked
    /// as "this emulator starts only a game its own check identifies".
    #[test]
    fn an_openmsx_route_is_warned_not_blocked_for_a_resolved_msx_zip() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "Game.zip", &[0u8; 64]);
        let mut openmsx = standalone_candidate(&path);
        openmsx.target = archivefs_core::launch::LaunchTarget::Standalone {
            adapter_id: "openmsx",
            profile_id: "o".into(),
            profile_path: None,
        };
        let mut plan = plan_with(vec![standalone_candidate(&path), openmsx]);
        plan.platform_id = Some("MSX".into());
        apply_warning_except(
            &mut plan,
            SystemBasis::Verified,
            Some(&path),
            &|candidate| rechecks_key_at_play(candidate),
        );
        assert_eq!(plan.candidates[0].readiness, LaunchReadiness::Blocked);
        assert_eq!(
            plan.candidates[1].readiness,
            LaunchReadiness::ReadyWithWarnings
        );
        assert!(plan.candidates[1].blockers.is_empty());
    }

    /// A manual system choice saved after "Try once" was pressed wins over
    /// the held try for the same file.
    #[test]
    fn a_manual_system_choice_outranks_a_held_try() {
        let dir = tempfile::tempdir().unwrap();
        let path = zip_one(dir.path(), "Game.zip", "Game.md", &md_rom(b""));
        let manual = Some(archivefs_core::MANUAL_PLATFORM_SOURCE);
        // A held try names some other system.
        let other = "SNES";
        match resolve(&path, "MegaDrive", manual, None, Some(other), None) {
            Outcome::Allowed(identity, SystemBasis::Chosen) => {
                assert_eq!(identity.platform_id, "MegaDrive")
            }
            other => panic!("{other:?}"),
        }
        // Without a manual choice the try still applies.
        assert!(matches!(
            resolve(&path, "MegaDrive", None, None, Some(other), None),
            Outcome::Allowed(_, SystemBasis::Trial)
        ));
    }

    #[test]
    fn ambiguous_chd_ipf_dsk_and_zip_games_with_no_system_keep_try_once() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes, expect) in [
            ("Disc (Japan).chd", vec![0u8; 4096], "PC Engine CD"),
            ("Disk (Europe).ipf", vec![0u8; 4096], "AtariST"),
            ("Disk (Japan).dsk", vec![0u8; 4096], "MSX"),
        ] {
            let path = write(&dir, name, &bytes);
            let offered = trial_systems(&path, None, &|_| true);
            // IPF is offered as both Atari ST and Amiga: Amiga IPF plays
            // through PUAE once its CAPS/SPS plugin check passes.
            assert!(offered.len() > 1, "{name}: {offered:?}");
            assert_eq!(
                offered.contains(&"Amiga"),
                name.ends_with(".ipf"),
                "{name}: {offered:?}"
            );
            assert!(offered.contains(&expect), "{name}: {offered:?}");
            assert!(matches!(
                resolve(&path, "", None, None, Some(expect), None),
                Outcome::Allowed(_, SystemBasis::Trial)
            ));
        }
        // A multi-file set (an arcade-style ZIP) is ambiguous too.
        let path = dir.path().join("ace.zip");
        {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
            for member in ["sa.txt", "sa_a3_u1.bin", "sa_a3_u2.bin"] {
                zip.start_file(member, zip::write::SimpleFileOptions::default())
                    .unwrap();
                std::io::Write::write_all(&mut zip, &[0u8; 512]).unwrap();
            }
            zip.finish().unwrap();
        }
        let offered = trial_systems(&path, None, &|_| true);
        assert!(offered.contains(&"Arcade"), "{offered:?}");
    }

    #[test]
    fn a_format_the_system_does_not_start_is_never_offered_for_a_try() {
        let dir = tempfile::tempdir().unwrap();
        // IPF is startable since 2026-11-11 (the launch checks for the
        // CAPS/SPS plugin), so it may be offered as Amiga too.
        let ipf = write(&dir, "5th Gear (Europe).ipf", &[0u8; 4096]);
        let offered = trial_systems(&ipf, None, &|_| true);
        assert!(offered.contains(&"Amiga"), "{offered:?}");
        // A hard-disk image is startable since 2026-11-11 (it runs from a
        // private working copy), so it may be offered as Amiga.
        let hdf = write(&dir, "Game.hdf", &[0u8; 4096]);
        assert!(trial_systems(&hdf, None, &|_| true).contains(&"Amiga"));
    }

    /// The 2026-11-10 smoke test: a `SEGA PICO`-headed ZIP in the sega-pico
    /// folder, with no system recorded, tried once as Sega Pico, was told that
    /// nothing in the file confirmed Sega Pico and that "this system" might not
    /// run a Sega Pico game.
    #[test]
    fn a_pico_header_try_as_sega_pico_says_the_header_confirms_the_system() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sega-pico");
        std::fs::create_dir(&folder).unwrap();
        let zip = zip_one(
            &folder,
            "3-choume no Tama (Japan) (Rev 1).zip",
            "3-choume no Tama (Japan) (Rev 1).md",
            &md_rom(b"SEGA PICO       "),
        );
        for basis in [SystemBasis::Trial, SystemBasis::Remembered] {
            let mut plan = plan_with(vec![retroarch_candidate(&zip)]);
            plan.platform_id = Some("Sega Pico".into());
            apply_warning(&mut plan, basis, Some(&zip));
            let text = &plan.candidates[0].warnings[0].detail;
            assert!(
                text.contains("the file's own header says it is a Sega Pico game"),
                "{text}"
            );
            assert!(text.contains("could not confirm which game"), "{text}");
            assert!(!text.contains("Neither the system"), "{text}");
            assert!(!text.contains("may not run correctly"), "{text}");
        }
        // A silent header in the Pico folder, tried as Sega Pico: the system is
        // honestly unconfirmed, but trying the folder's own system carries no
        // "this system may not run it" caution.
        let silent = zip_one(&folder, "Blank.zip", "Blank.md", &md_rom(b""));
        let mut plan = plan_with(vec![retroarch_candidate(&silent)]);
        plan.platform_id = Some("Sega Pico".into());
        apply_warning(&mut plan, SystemBasis::Trial, Some(&silent));
        let text = &plan.candidates[0].warnings[0].detail;
        assert!(text.contains("Neither the system nor the game"), "{text}");
        assert!(!text.contains("Sega Pico folder"), "{text}");
        assert_eq!(folder_hint_caution(&silent, "Sega Pico"), None);
        assert!(folder_hint_caution(&silent, "MegaDrive").is_some());
    }

    #[test]
    fn a_verified_match_to_the_recorded_system_replaces_the_prompt_and_the_wording() {
        let dir = tempfile::tempdir().unwrap();
        let with = |path: &Path, hint, source, content, trial, system| {
            super::resolve(
                path,
                hint,
                source,
                content,
                trial,
                None,
                Established {
                    verified_system: Checked::Known(system),
                    member_shows_system: false,
                },
            )
        };
        let zx = archivefs_core::launch::unverified_media::ZX_PLATFORM;
        let dsk = write(&dir, "Game.dsk", &[0u8; 4096]);
        assert_eq!(
            with(&dsk, zx, FOLDER, None, None, None),
            Outcome::NeedsConfirmation(zx)
        );
        assert_eq!(
            allowed(&with(&dsk, zx, FOLDER, None, None, Some(zx))),
            Some(SystemBasis::Verified)
        );
        // Another system's match settles nothing.
        assert_eq!(
            with(&dsk, zx, FOLDER, None, None, Some("Amstrad CPC")),
            Outcome::NeedsConfirmation(zx)
        );
        // The file's own content still wins over any match.
        let nes = write(&dir, "Renamed.zip", b"PK\x03\x04rest");
        assert!(matches!(
            with(
                &nes,
                "SNES",
                FOLDER,
                Some(IdentityPlatform::Nes),
                None,
                Some("SNES")
            ),
            Outcome::Contradicted { .. }
        ));
        // A format the system does not list is never offered.
        let odd = write(&dir, "Game.xyz", &[0u8; 64]);
        assert_eq!(
            with(&odd, zx, FOLDER, None, None, Some(zx)),
            Outcome::NotApplicable
        );
        // A one-time try stays a try.
        assert_eq!(
            allowed(&with(&dsk, zx, FOLDER, None, Some(zx), Some(zx))),
            Some(SystemBasis::Trial)
        );
        // Not known yet is not "no": nothing is decided. No answer in time
        // is treated as a game that is not verified.
        let with_answer = |verified_system, source, remembered, member_shows_system| {
            super::resolve(
                &dsk,
                zx,
                source,
                None,
                None,
                remembered,
                Established {
                    verified_system,
                    member_shows_system,
                },
            )
        };
        assert_eq!(
            with_answer(Checked::Checking, FOLDER, None, false),
            Outcome::AwaitingVerification
        );
        assert_eq!(
            with_answer(Checked::Failed("no answer"), FOLDER, None, false),
            Outcome::NeedsConfirmation(zx)
        );
        // A system settled without the match is not held up by it.
        for (source, remembered, member, basis) in [
            (MANUAL, None, false, SystemBasis::Chosen),
            (FOLDER, Some(zx), false, SystemBasis::Remembered),
            (FOLDER, None, true, SystemBasis::Media),
        ] {
            assert_eq!(
                allowed(&with_answer(Checked::Checking, source, remembered, member)),
                Some(basis)
            );
        }
        let text = warning_text(zx, SystemBasis::Verified);
        assert!(text.starts_with("Verified by a catalogue") && !text.contains("not identified"));
    }

    #[test]
    fn an_archived_game_that_shows_its_system_is_media_and_still_not_identified() {
        let dir = tempfile::tempdir().unwrap();
        let zx = archivefs_core::launch::unverified_media::ZX_PLATFORM;
        let dsk = write(&dir, "Game.dsk", &[0u8; 4096]);
        let outcome = super::resolve(
            &dsk,
            zx,
            FOLDER,
            None,
            None,
            None,
            Established {
                verified_system: Checked::Known(None),
                member_shows_system: true,
            },
        );
        assert_eq!(allowed(&outcome), Some(SystemBasis::Media));
        assert!(warning_text(zx, SystemBasis::Media).starts_with("Game not identified"));
    }
}
