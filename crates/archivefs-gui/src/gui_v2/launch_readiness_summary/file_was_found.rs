//! "The game file can't be found" is only true when it is not there. The plan
//! says no more than "nothing resolved a startable file", which is also what a
//! disc still inside its ZIP looks like. The callers get this far only once
//! the game's storage has answered that it is delivering the file, so here the
//! real reason is said instead.

use super::diagnosis::{Cause, Finding};
use super::{GameReadinessSummary, ReadinessAction, SourceSummary};
use super::{ReadinessPresentationState as State, diagnosis};
use crate::emulator_setup::media_checks::{self, Checked};
use crate::launch_readiness_page::LaunchReadinessInput;
use archivefs_core::archive_mount_stage::MountRefusal;
use archivefs_core::launch::LaunchBlockerKind;
use std::path::Path;

/// Puts the real reason in place of "can't be found" for `path`, a file its
/// storage is delivering. Every other finding is left as it is.
pub(crate) fn note(summary: &mut GameReadinessSummary, path: &Path, input: &LaunchReadinessInput) {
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
            not_opened(path, media_checks::mount_refusal(path, platform))
        }
    };
    put(summary, at, told);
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

const STILL_LOOKING: &str = "Still checking what is inside this archive";

fn disc_problem(reason: &str) -> Finding {
    let mut told = diagnosis::single(Cause::DiscSetProblem).remove(0);
    told.title = "There is a problem with this disc's files";
    told.why = "The disc's sheet was found, but EmuWiz can't use the track files it names. Put the right files beside the sheet, then press Check again.";
    told.fix = Some(ReadinessAction::RecheckReadiness);
    told.missing = Some(reason.trim_end_matches('.').to_string());
    told
}

fn not_opened(path: &Path, refusal: Checked<Option<MountRefusal>>) -> Finding {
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
            told.why = "Your game file was found. Ratarmount is a free program that opens a ZIP without unpacking it, and EmuWiz can't find it on this computer. Install it, then press Check again.";
            told.fix = Some(ReadinessAction::RecheckReadiness);
        }
        Checked::Known(Some(MountRefusal::Contents(why))) => {
            told.title = "EmuWiz can't play this game from its archive";
            told.why = "Your archive was found, but EmuWiz can't start what is inside it from there. The technical details say why. Unpacking a copy into your games folder may help.";
            told.fix = Some(ReadinessAction::RecheckReadiness);
            told.technical.push(format!("Inside the archive: {why}"));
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
