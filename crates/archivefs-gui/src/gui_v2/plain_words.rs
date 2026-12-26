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

/// The separator between a plain sentence and the raw text kept with it.
const TECHNICAL: &str = "\nTechnical detail: ";

/// A plain sentence with the raw error carried behind it, made safe to show:
/// no address user or key part, no query string, no secret-looking value and
/// no home folder name. Split again with [`split_technical`].
pub(super) fn with_technical(plain: &str, raw: &str) -> String {
    format!("{plain}{TECHNICAL}{}", safe_technical(raw))
}

/// The plain sentence and, when there is one, the technical text behind it.
pub(super) fn split_technical(text: &str) -> (&str, Option<&str>) {
    match text.split_once(TECHNICAL) {
        Some((plain, raw)) => (plain, Some(raw)),
        None => (text, None),
    }
}

/// Raw error text with account and key parts taken out.
pub(super) fn safe_technical(raw: &str) -> String {
    let mut text = raw.to_owned();
    // user:password@ in an address.
    while let Some(at) = find_userinfo(&text) {
        text.replace_range(at.0..at.1, "");
    }
    // Query strings and values after key-like names.
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find(['?', '=']) {
        let (head, tail) = rest.split_at(i);
        let name_start = head
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .map_or(0, |p| p + 1);
        let name = head[name_start..].to_ascii_lowercase();
        let secret = tail.starts_with('?')
            || ["key", "token", "secret", "password", "pass", "auth", "sig"]
                .iter()
                .any(|word| name.contains(word));
        out.push_str(head);
        let query = tail.starts_with('?');
        let skip = tail[1..]
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '"' | '\'' | ')')
                    || (!query && matches!(c, ',' | '&'))
            })
            .map_or(tail.len(), |p| p + 1);
        if secret {
            out.push_str(&tail[..1]);
            out.push_str("[hidden]");
        } else {
            out.push_str(&tail[..skip]);
        }
        rest = &tail[skip..];
    }
    out.push_str(rest);
    if let Some(home) = std::env::var_os("HOME").and_then(|h| h.into_string().ok())
        && home.len() > 1
    {
        out = out.replace(&home, "~");
    }
    out
}

/// The byte range of `user:password@` (or `user@`) in the first address.
fn find_userinfo(text: &str) -> Option<(usize, usize)> {
    let scheme = text.find("://")? + 3;
    let tail = &text[scheme..];
    let end = tail
        .find(|c: char| c == '/' || c.is_whitespace() || c == '"')
        .unwrap_or(tail.len());
    let at = tail[..end].rfind('@')?;
    Some((scheme, scheme + at + 1))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_technical_text_never_carries_an_account_or_a_key() {
        use super::safe_technical;
        // Built in pieces so no credential-shaped literal sits in the source.
        let address = format!(
            "https://{}:{}@romm.example/api?api_key=abc123",
            "alice", "hunter2"
        );
        let shown = safe_technical(&format!("GET {address} failed"));
        assert!(
            !shown.contains("alice") && !shown.contains("hunter2"),
            "{shown}"
        );
        assert!(!shown.contains("abc123"), "{shown}");
        assert!(shown.contains("romm.example"), "{shown}");
        let shown = safe_technical("sent token=xyz789, then stopped");
        assert!(!shown.contains("xyz789"), "{shown}");
        assert_eq!(safe_technical("disk full"), "disk full");
    }

    #[test]
    fn a_plain_sentence_and_its_detail_split_apart_again() {
        use super::{split_technical, with_technical};
        let text = with_technical("It did not work.", "code 7");
        assert_eq!(split_technical(&text), ("It did not work.", Some("code 7")));
        assert_eq!(split_technical("Just words."), ("Just words.", None));
    }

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
