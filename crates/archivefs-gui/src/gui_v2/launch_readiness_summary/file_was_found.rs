//! "The game file can't be found" is only true when it is not there. The plan
//! says no more than "nothing resolved a startable file", which is also what a
//! disc still inside its ZIP looks like. The callers get this far only once
//! the game's storage has answered that it is delivering the file, so here the
//! real reason is said instead.

use super::diagnosis::{Cause, Finding};
use super::{GameReadinessSummary, ReadinessAction, SourceSummary};
use super::{ReadinessPresentationState as State, diagnosis};
use crate::emulator_setup::media_checks::{self, Checked};
use crate::launch_readiness_page::{IdentityUnknownReason, LaunchReadinessInput};
use archivefs_core::archive_mount_stage::MountRefusal;
use archivefs_core::launch::LaunchBlockerKind;
use archivefs_core::launch::evidence_bridge::CUE_BIN_REFUSED_PREFIX;
use std::path::Path;

/// Puts the real reason in place of "can't be found" for `path`, a file its
/// storage is delivering. Every other finding is left as it is. `filed` is the
/// system the library lists the game under.
pub(crate) fn note(
    summary: &mut GameReadinessSummary,
    path: &Path,
    filed: Option<&str>,
    input: &LaunchReadinessInput,
) {
    if matches!(
        input,
        LaunchReadinessInput::IdentityUnknown(IdentityUnknownReason::NotConfirmed)
    ) {
        return note_unread_disc(summary, path, filed);
    }
    let missing = diagnosis::single(Cause::GameFileUnavailable)[0].title;
    // An arcade folder MAME cannot take shares the cause but has its own words.
    let Some(at) = summary
        .findings
        .iter()
        .position(|finding| finding.title == missing)
    else {
        return;
    };
    let LaunchReadinessInput::Plan { plan, .. } = input else {
        return;
    };
    if media_checks::facts(path) == Checked::Known(None) {
        return;
    }
    // The disc inspector's own reason: which track is missing, shared or
    // unsafe. No emulator can put that right.
    let disc = plan
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.blockers)
        .find(|blocker| {
            blocker.kind == LaunchBlockerKind::ContentNotResolved
                && blocker.detail.starts_with("CUE/BIN disc")
        });
    let told = match disc {
        Some(blocker) => disc_problem(&blocker.detail),
        None => {
            let platform = plan.platform_id.as_deref().unwrap_or_default();
            not_opened(path, platform, media_checks::mount_refusal(path, platform))
        }
    };
    put(summary, at, told);
}

/// A zipped disc nothing can open yet has no confirmed identity either, and
/// "Verify identity" cannot help: what stops the opening is said instead.
fn note_unread_disc(summary: &mut GameReadinessSummary, path: &Path, filed: Option<&str>) {
    let Some(system) = filed.and_then(archivefs_core::canonical_platform_for_alias) else {
        return;
    };
    if summary.status != State::NeedsIdentityReview {
        return;
    }
    let refusal = media_checks::mount_refusal(path, system);
    if matches!(
        refusal,
        Checked::Known(Some(
            MountRefusal::ToolMissing
                | MountRefusal::TooLarge
                | MountRefusal::FaultyReader(_)
                | MountRefusal::NotFromZip
        ))
    ) {
        stopped_by(summary, not_opened(path, system, refusal));
    }
}

fn stopped_by(summary: &mut GameReadinessSummary, told: Finding) {
    summary.status = State::Blocked;
    summary.headline = told.title.into();
    summary.explanation = told.why.into();
    summary.source = SourceSummary::Available;
    summary.primary_action = told.fix;
    summary.findings = vec![told];
}

fn put(summary: &mut GameReadinessSummary, at: usize, mut told: Finding) {
    let looking = told.title == STILL_LOOKING;
    told.technical.append(&mut summary.findings[at].technical);
    summary.findings[at] = told;
    summary.source = SourceSummary::Available;
    if at == 0 {
        // Without an emulator nothing else helps first.
        summary
            .findings
            .sort_by_key(|finding| finding.cause != Cause::EmulatorMissing);
        summary.primary_action = summary.findings[0].fix;
    }
    if summary.status == State::SourceUnavailable {
        summary.status = if looking && summary.findings[0].title == STILL_LOOKING {
            State::Checking
        } else {
            State::Blocked
        };
        summary.headline = summary.findings[0].title.into();
        summary.explanation = summary.findings[0].why.into();
    }
}

const UNPACK: &str =
    "Your game file was found. Unpack a copy into your games folder, then search for games again.";
/// Offers the checked copy first, then "Play once anyway".
pub(super) const FAULTY_RATARMOUNT: &str =
    "Your Ratarmount can't be trusted to read this ZIP correctly";
const STILL_LOOKING: &str = "Still checking what is inside this archive";

pub(super) fn disc_problem(reason: &str) -> Finding {
    let mut told = diagnosis::single(Cause::DiscSetProblem).remove(0);
    told.title = "There is a problem with this disc's files";
    told.why = "The disc's sheet was found, but EmuWiz can't use the track files it names. Put the right files beside the sheet, then press Check again.";
    told.fix = Some(ReadinessAction::RecheckReadiness);
    let named = reason
        .strip_prefix(CUE_BIN_REFUSED_PREFIX)
        .unwrap_or(reason)
        .trim_end_matches("Recheck its sheet and companion tracks")
        .trim_end()
        .trim_end_matches('.');
    // The library card has two lines: the file's name must fit on them, its
    // folder is under Technical details.
    let short = match named.split_once(": /") {
        Some((what, path)) => {
            told.technical.push(named.to_owned());
            format!("{what}: {}", path.rsplit('/').next().unwrap_or(path))
        }
        None => named.to_owned(),
    };
    let mut letters = short.chars();
    told.missing = letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect());
    told
}

fn play_a_copy(told: &mut Finding, path: &Path, system: &str) {
    if archivefs_core::recovery::preparation_may_apply(path, Some(system)) {
        told.why = "Your game file was found. EmuWiz can make a checked copy that it can play, as new files. Your ZIP stays as it is.";
        told.fix = Some(ReadinessAction::PrepareCopy);
    } else {
        told.why = UNPACK;
        told.fix = Some(ReadinessAction::CheckGamesFolder);
    }
}

fn not_opened(path: &Path, system: &str, refusal: Checked<Option<MountRefusal>>) -> Finding {
    let archive = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| ["zip", "7z", "rar"].contains(&&*value.to_ascii_lowercase()));
    let mut told = diagnosis::single(Cause::GameFileNotOpened).remove(0);
    match refusal {
        Checked::Checking => {
            told.title = STILL_LOOKING;
            told.why = "The archive was found. EmuWiz is reading its list of files.";
            told.fix = None;
        }
        Checked::Failed(why) => {
            told.title = "EmuWiz couldn't look inside this archive";
            told.why = "The archive was found, but its list of files could not be read this time. Press Check again to try once more.";
            told.fix = Some(ReadinessAction::RecheckReadiness);
            told.technical.push(format!("Inside the archive: {why}"));
        }
        Checked::Known(Some(MountRefusal::ToolMissing)) => {
            told.title = "EmuWiz needs Ratarmount to play this disc from its ZIP";
            told.why = "Your game file was found. Ratarmount is a free program that opens ZIP files. EmuWiz can install it for you after you say yes; you can also install it yourself and press Check again.";
            told.fix = Some(ReadinessAction::InstallRatarmount);
        }
        Checked::Known(Some(MountRefusal::TooLarge)) => {
            told.title = "This disc is too big to play smoothly from inside its ZIP";
            play_a_copy(&mut told, path, system);
        }
        Checked::Known(Some(MountRefusal::FaultyReader(why))) => {
            told.title = FAULTY_RATARMOUNT;
            play_a_copy(&mut told, path, system);
            told.technical.push(format!("Ratarmount: {why}"));
            if told.fix == Some(ReadinessAction::PrepareCopy) {
                told.why = "Your game file was found. EmuWiz can make a checked copy that always plays right; your ZIP stays as it is. Play once anyway usually works too, but if another program reads this ZIP at the same time, the game can get wrong data.";
            } else {
                told.why = "Your game file was found. Play once anyway usually works, but if another program reads this ZIP at the same time, the game can get wrong data. A corrected Ratarmount always reads it right; you can choose one in Settings.";
                told.fix = Some(ReadinessAction::PlayOnceAnyway);
            }
        }
        Checked::Known(Some(MountRefusal::NotFromZip)) => {
            told.title = "EmuWiz can't play this disc from inside a ZIP yet";
            told.why = UNPACK;
            told.fix = Some(ReadinessAction::CheckGamesFolder);
        }
        Checked::Known(Some(MountRefusal::Contents(why))) => {
            told.title = "EmuWiz can't play this game from its archive";
            told.why = "Your archive was found, but EmuWiz can't start what is inside it from there. The technical details say why. Unpacking a copy into your games folder may help.";
            told.fix = Some(ReadinessAction::RecheckReadiness);
            told.technical.push(format!("Inside the archive: {why}"));
        }
        // Dolphin plays an archive with one disc: no setup helps with another.
        Checked::Known(None) if archive && matches!(system, "GameCube" | "Wii") => {
            told.title = "This game is still inside its archive";
            told.why = "Your archive was found, but EmuWiz can't start this game from it. EmuWiz plays a GameCube or Wii game from an archive it can read that holds exactly one disc image. Unpack a copy into your games folder, then search for games again.";
            told.fix = Some(ReadinessAction::CheckGamesFolder);
            // Said only of a ZIP whose list of files was read.
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
            {
                match media_checks::unplayable(path) {
                    Checked::Checking => {
                        told.title = STILL_LOOKING;
                        told.why = "The archive was found. EmuWiz is reading its list of files.";
                        told.fix = None;
                    }
                    Checked::Known(None) => {
                        told.title = "This ZIP doesn't hold exactly one disc EmuWiz can start";
                    }
                    Checked::Known(Some(_)) | Checked::Failed(_) => {}
                }
            }
        }
        Checked::Known(None) if archive => {
            told.title = "This game is still inside its archive";
            told.why = "Your archive was found. None of the emulators set up here can start a game from this kind of archive. Another emulator may, or you can unpack a copy into your games folder.";
        }
        Checked::Known(None) => {}
    }
    told
}

#[cfg(test)]
mod tests;
