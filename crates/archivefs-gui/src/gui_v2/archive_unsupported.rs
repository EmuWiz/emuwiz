//! One plain-English explanation, with a next step, for a game inside an
//! archive that EmuWiz cannot open for this purpose. The launch code names
//! the category; the wording lives here so every page says it the same way
//! and nobody sees a technical error.
#![allow(dead_code)]

/// Why an archived game cannot be used for this purpose, as the launch code
/// knows it today.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ArchiveLimit {
    /// RAR, TAR or GZ where only ZIP (and 7z) are read in place.
    FormatNotSupported,
    /// No single game file, or several candidates; names what was found.
    NoSingleGame { found: Vec<String> },
    /// An incomplete disc or disk set (cue/bin, multi-disc).
    CompanionMissing,
    /// A disc track too large to read smoothly from a ZIP.
    TooLargeForZip,
    /// The archive changed or could not be read while opening.
    ChangedOrUnreadable,
    /// 7z needs the archive mounter, which is not installed.
    MounterMissing,
    /// The member is not the version the cheat or discovery was made for.
    WrongVersion,
}

/// The one-line message: the reason, then what to do. Plain words only.
pub(super) fn archive_unsupported_message(limit: &ArchiveLimit) -> String {
    let (reason, next) = parts(limit);
    format!("{reason} {next}")
}

pub(super) fn parts(limit: &ArchiveLimit) -> (String, String) {
    let (reason, next): (String, &str) = match limit {
        ArchiveLimit::FormatNotSupported => (
            "EmuWiz can't open this kind of archive in place yet.".into(),
            "Extract it next to the archive and EmuWiz will use the extracted game.",
        ),
        ArchiveLimit::NoSingleGame { found } if found.is_empty() => (
            "EmuWiz can't find one game file in this archive.".into(),
            "Extract the game you want and use that.",
        ),
        ArchiveLimit::NoSingleGame { found } => {
            let shown: Vec<&str> = found.iter().take(3).map(String::as_str).collect();
            let more = found.len().saturating_sub(shown.len());
            let mut list = shown.join(", ");
            if more > 0 {
                list.push_str(&format!(" and {more} more"));
            }
            (
                format!(
                    "This archive holds several games ({list}), so EmuWiz can't tell which you mean."
                ),
                "Extract the one you want and use that.",
            )
        }
        ArchiveLimit::CompanionMissing => (
            "Part of this disc or disk set is missing from the archive.".into(),
            "Use the complete set, or an unpacked copy of it.",
        ),
        ArchiveLimit::TooLargeForZip => (
            "This disc is too big to play smoothly from inside a ZIP.".into(),
            "Convert it to CHD, which EmuWiz can then play in place.",
        ),
        ArchiveLimit::ChangedOrUnreadable => (
            "The archive changed or could not be read while opening it.".into(),
            "Try again, and check that the drive it is on is connected.",
        ),
        ArchiveLimit::MounterMissing => (
            "Opening 7z archives in place needs a small helper that is not installed.".into(),
            "Install it from Setup, then try again.",
        ),
        ArchiveLimit::WrongVersion => (
            "This copy is not the exact version this cheat or discovery was made for.".into(),
            "Use the matching copy of the game.",
        ),
    };
    (reason, next.to_string())
}

/// What the activity area says while a member is being prepared.
pub(super) const PREPARING: &str = "Preparing the game from its archive\u{2026}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_limit_gives_a_reason_and_a_next_step_without_jargon() {
        let all = [
            ArchiveLimit::FormatNotSupported,
            ArchiveLimit::NoSingleGame { found: vec![] },
            ArchiveLimit::NoSingleGame {
                found: vec![
                    "a.sfc".into(),
                    "b.sfc".into(),
                    "c.sfc".into(),
                    "d.sfc".into(),
                ],
            },
            ArchiveLimit::CompanionMissing,
            ArchiveLimit::TooLargeForZip,
            ArchiveLimit::ChangedOrUnreadable,
            ArchiveLimit::MounterMissing,
            ArchiveLimit::WrongVersion,
        ];
        for limit in all {
            let (reason, next) = parts(&limit);
            assert!(reason.ends_with('.') && next.ends_with('.'), "{limit:?}");
            let text = archive_unsupported_message(&limit);
            for bad in ["error", "Error", "errno", "0x", "ratarmount"] {
                assert!(!text.contains(bad), "{text}");
            }
        }
        let many = archive_unsupported_message(&ArchiveLimit::NoSingleGame {
            found: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        });
        assert!(many.contains("and 1 more"), "{many}");
    }
}
