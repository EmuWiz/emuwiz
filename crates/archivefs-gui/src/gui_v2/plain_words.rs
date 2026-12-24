//! Plain sentences for states that pages used to print with `{:?}` (the
//! program's own variant names). Pure, so each wording is a test.

use archivefs_core::alternative_launch_provider_planner::AlternativeLaunchReadiness;
use archivefs_core::identity_source::hackhash_readiness::HackHashPatchReadinessStatus;
use archivefs_core::optical_layout_integrity::{OpticalLayoutComparisonKind, OpticalLayoutIssue};
use archivefs_core::patch_manager::{GameGenieDecodeStatus, SharedApplyStatus};

pub(super) fn apply_result(status: SharedApplyStatus) -> &'static str {
    match status {
        SharedApplyStatus::DryRun => "Previewed only. Nothing was changed.",
        SharedApplyStatus::Success => "Done.",
        SharedApplyStatus::PartialFailure => "Only part of it could be done.",
        SharedApplyStatus::Failed => "It could not be done.",
    }
}

pub(super) fn patch_readiness(status: HackHashPatchReadinessStatus) -> &'static str {
    match status {
        HackHashPatchReadinessStatus::ReadyToPatch => "Ready to patch",
        HackHashPatchReadinessStatus::ReadyToStage => "Ready to prepare the patched copy",
        HackHashPatchReadinessStatus::PossiblyReady => "Possibly ready, not confirmed",
        HackHashPatchReadinessStatus::NotReady => "Not ready",
        HackHashPatchReadinessStatus::Ambiguous => "Cannot tell: more than one entry fits",
    }
}

pub(super) fn code_reading(status: GameGenieDecodeStatus) -> &'static str {
    match status {
        GameGenieDecodeStatus::Decoded => "Read successfully",
        GameGenieDecodeStatus::Ambiguous => "More than one reading fits",
        GameGenieDecodeStatus::Unsupported => "Not a kind EmuWiz can read",
        GameGenieDecodeStatus::Invalid => "Not a valid code",
    }
}

pub(super) fn provider_readiness(readiness: AlternativeLaunchReadiness) -> &'static str {
    match readiness {
        AlternativeLaunchReadiness::Ready => "The supplied details agree",
        AlternativeLaunchReadiness::ProviderMissing => "The provider is not installed",
        AlternativeLaunchReadiness::OriginalAssetsMissing => "The original game files are missing",
        AlternativeLaunchReadiness::IdentityInsufficient => {
            "The game is not identified well enough"
        }
        AlternativeLaunchReadiness::VersionUnsupported => "This version is not supported",
        AlternativeLaunchReadiness::RequirementsUnknown => "What it needs is not known",
        AlternativeLaunchReadiness::Ambiguous => "Cannot tell: more than one reading fits",
        AlternativeLaunchReadiness::UnsupportedGame => "This game is not supported",
    }
}

pub(super) fn disc_layout(kind: OpticalLayoutComparisonKind) -> &'static str {
    use OpticalLayoutComparisonKind as K;
    match kind {
        K::ExactEquivalent => "The two discs have the same layout",
        K::LayoutEquivalent => "The two discs have the same track layout",
        K::AudioEquivalent => "The audio tracks match",
        K::DataEquivalent => "The data tracks match",
        K::PregapMismatch => "The gaps before the tracks differ",
        K::IndexMismatch => "The track index points differ",
        K::TrackOrderMismatch => "The tracks are in a different order",
        K::SectorModeMismatch => "The sector formats differ",
        K::AudioMismatch => "The audio tracks differ",
        K::IncompleteEvidence => "There is not enough information to compare them",
        K::Unsupported => "This kind of disc cannot be compared",
    }
}

pub(super) fn disc_issue(issue: &OpticalLayoutIssue) -> String {
    use OpticalLayoutIssue as I;
    match issue {
        I::MissingStructuralEvidence => "The layout of one disc could not be read.".into(),
        I::TrackCountMismatch => "The discs have a different number of tracks.".into(),
        I::TrackOrderMismatch { .. } => "The tracks are in a different order.".into(),
        I::DuplicateTrackNumber(n) => format!("Track {n} appears twice."),
        I::SectorModeMismatch { track } => format!("Track {track} has a different sector format."),
        I::IndexMismatch { track } => format!("Track {track} has different index points."),
        I::PregapMismatch { track } => format!("Track {track} has a different gap before it."),
        I::PostgapMismatch { track } => format!("Track {track} has a different gap after it."),
        I::UnprovenGapEncoding { track } => {
            format!("The gap of track {track} could not be confirmed.")
        }
        I::AudioMismatch { track } => format!("Track {track} sounds different."),
        I::AudioEvidenceMissing { track } => {
            format!("The audio of track {track} could not be checked.")
        }
        I::DataMismatch { track } => format!("Track {track} holds different data."),
        I::DataEvidenceMissing { track } => {
            format!("The data of track {track} could not be checked.")
        }
        I::RepresentationUnsupported => "This kind of disc image cannot be compared.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_wording_is_a_variant_name_and_each_is_a_sentence_or_phrase() {
        for text in [
            apply_result(SharedApplyStatus::PartialFailure),
            patch_readiness(HackHashPatchReadinessStatus::ReadyToStage),
            code_reading(GameGenieDecodeStatus::Unsupported),
            provider_readiness(AlternativeLaunchReadiness::OriginalAssetsMissing),
            disc_layout(OpticalLayoutComparisonKind::PregapMismatch),
        ] {
            assert!(text.contains(' '), "{text}");
            assert!(!text.contains("::"), "{text}");
        }
    }

    #[test]
    fn a_disc_issue_names_the_track_in_words() {
        assert_eq!(
            disc_issue(&OpticalLayoutIssue::PregapMismatch { track: 3 }),
            "Track 3 has a different gap before it."
        );
        assert_eq!(
            disc_issue(&OpticalLayoutIssue::DuplicateTrackNumber(2)),
            "Track 2 appears twice."
        );
    }

    #[test]
    fn a_dry_run_says_nothing_was_changed() {
        assert!(apply_result(SharedApplyStatus::DryRun).contains("Nothing was changed"));
    }
}
