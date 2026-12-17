//! Which emulators read which archives themselves, and where EmuWiz's own
//! launch path already relies on that.
//!
//! One table, read by the launch planner, the readiness cards, the exporter
//! and the Museum, so the answer to "can this zipped game start?" is the same
//! everywhere. Each row separates what the emulator can do (`reads`) from
//! what EmuWiz's launch for it does today (`wired`): only a wired route may
//! be offered, because the adapter's own preflight still checks the member.
//! Staging (a temporary extraction that never touches the original) covers
//! the rest, and `RetroArchOnly` records where nothing else is wired yet.

/// What an emulator does with an archive it is handed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveReads {
    /// Opens the archive and runs the member inside it.
    Member,
    /// Opens archives of a single kind but only as a whole set (arcade ROM
    /// sets, multi-file software).
    WholeSet,
    /// Never reads an archive; the file must be loose.
    No,
    /// Not confirmed from the emulator's own documentation. Treated as `No`.
    Unverified,
}

/// How EmuWiz starts a game that sits in an archive, for this emulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveLaunch {
    /// The emulator is handed the archive and reads it itself.
    Native,
    /// EmuWiz extracts the member to an isolated temporary place first.
    Staged,
    /// Not wired: a game inside an archive plays through RetroArch only.
    RetroArchOnly,
}

#[derive(Clone, Copy, Debug)]
pub struct ArchiveSupport {
    /// The launch adapter id (`LaunchTarget::Standalone::adapter_id`).
    pub adapter_id: &'static str,
    /// Archive extensions the emulator reads natively, lower case.
    pub formats: &'static [&'static str],
    pub reads: ArchiveReads,
    pub launch: ArchiveLaunch,
}

const fn row(
    adapter_id: &'static str,
    formats: &'static [&'static str],
    reads: ArchiveReads,
    launch: ArchiveLaunch,
) -> ArchiveSupport {
    ArchiveSupport {
        adapter_id,
        formats,
        reads,
        launch,
    }
}

use ArchiveLaunch::{Native, RetroArchOnly, Staged};
use ArchiveReads::{Member, No, Unverified, WholeSet};

/// Standalone adapters. RetroArch cores are covered by
/// [`retroarch_reads_archive`].
pub const ARCHIVE_SUPPORT: &[ArchiveSupport] = &[
    row("mame", &["zip", "7z"], WholeSet, Native),
    row("mame_software", &["zip", "7z"], Member, RetroArchOnly),
    row("mesen", &["zip", "7z"], Member, Staged),
    row("stella", &["zip"], Member, Native),
    row("hatari", &["zip"], Member, RetroArchOnly),
    row("fsuae", &["zip"], Member, RetroArchOnly),
    row("vice", &[], Unverified, RetroArchOnly),
    row("atari800", &[], Unverified, RetroArchOnly),
    row("caprice32", &["zip"], Member, RetroArchOnly),
    row("mgba", &["zip", "7z"], Member, RetroArchOnly),
    row("snes9x", &["zip", "gz"], Member, RetroArchOnly),
    row("desmume", &[], Unverified, RetroArchOnly),
    row("melonds", &[], Unverified, RetroArchOnly),
    row("sameboy", &[], No, RetroArchOnly),
    row("flycast", &[], Unverified, RetroArchOnly),
    row("dolphin", &[], No, RetroArchOnly),
    row("duckstation", &[], No, RetroArchOnly),
    row("pcsx2", &[], No, RetroArchOnly),
    row("ppsspp", &[], No, RetroArchOnly),
    row("rpcs3", &[], No, RetroArchOnly),
    row("xemu", &[], No, RetroArchOnly),
    row("cemu", &[], No, RetroArchOnly),
    row("azahar", &[], No, RetroArchOnly),
    row("tsugaru", &[], No, RetroArchOnly),
    row("dosbox", &[], No, RetroArchOnly),
    row("openmsx", &["zip", "gz"], Member, RetroArchOnly),
    row("xroar", &[], Unverified, RetroArchOnly),
    row("beebjit", &[], No, RetroArchOnly),
];

#[must_use]
pub fn support_for(adapter_id: &str) -> Option<&'static ArchiveSupport> {
    ARCHIVE_SUPPORT
        .iter()
        .find(|row| row.adapter_id.eq_ignore_ascii_case(adapter_id))
}

/// How a game inside an archive of kind `extension` starts with this adapter.
/// An adapter missing from the table, or an archive kind it does not read and
/// EmuWiz does not stage, is `RetroArchOnly`: never guessed.
#[must_use]
pub fn launch_from_archive(adapter_id: &str, extension: &str) -> ArchiveLaunch {
    let Some(row) = support_for(adapter_id) else {
        return RetroArchOnly;
    };
    match row.launch {
        Native | Staged
            if row
                .formats
                .iter()
                .any(|format| format.eq_ignore_ascii_case(extension)) =>
        {
            row.launch
        }
        _ => RetroArchOnly,
    }
}

/// RetroArch hands an archive's member to a core that does not ask for the
/// file's path (`need_fullpath = false` in its core info); cores that do ask
/// for a path need the file loose, which the launch path stages.
#[must_use]
pub fn retroarch_reads_archive(core_needs_fullpath: bool, extension: &str) -> bool {
    !core_needs_fullpath && matches!(extension.to_ascii_lowercase().as_str(), "zip" | "7z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_is_named_once_and_wired_rows_really_read_archives() {
        for (i, a) in ARCHIVE_SUPPORT.iter().enumerate() {
            assert!(
                ARCHIVE_SUPPORT[i + 1..]
                    .iter()
                    .all(|b| b.adapter_id != a.adapter_id),
                "{} appears twice",
                a.adapter_id
            );
            if matches!(a.launch, Native | Staged) {
                assert!(
                    !a.formats.is_empty(),
                    "{} is wired without a format",
                    a.adapter_id
                );
            }
            if matches!(a.reads, No | Unverified) {
                assert!(
                    a.formats.is_empty(),
                    "{} claims formats it cannot read",
                    a.adapter_id
                );
            }
        }
    }

    #[test]
    fn today_only_the_wired_routes_leave_retroarch() {
        assert_eq!(launch_from_archive("mesen", "zip"), Staged);
        assert_eq!(launch_from_archive("stella", "ZIP"), Native);
        assert_eq!(launch_from_archive("stella", "7z"), RetroArchOnly);
        assert_eq!(launch_from_archive("dolphin", "zip"), RetroArchOnly);
        assert_eq!(
            launch_from_archive("unknown-emulator", "zip"),
            RetroArchOnly
        );
    }

    #[test]
    fn retroarch_reads_an_archive_only_for_cores_that_take_content_in_memory() {
        assert!(retroarch_reads_archive(false, "zip"));
        assert!(retroarch_reads_archive(false, "7Z"));
        assert!(!retroarch_reads_archive(true, "zip"));
        assert!(!retroarch_reads_archive(false, "rar"));
    }
}
