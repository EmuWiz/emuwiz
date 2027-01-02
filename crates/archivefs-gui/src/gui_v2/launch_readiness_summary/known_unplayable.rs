//! Files that no check can make playable, said at once on Blue's readiness card.
//!
//! A large Xbox ZIP sat on "Checking", then on "File check needed - rescan",
//! and a PS3 `.pkg` on "System needed - Try anyway". None of that is the
//! reason: xemu cannot start a disc image from inside an archive, an Xbox 360
//! disc is not an original Xbox game at all, and a `.pkg` is an installer.
//! Hashing or rescanning the file changes none of it.
//!
//! This reads only the file's own cheap evidence: a ZIP's index (never its
//! contents) and the first bytes of a `.pkg`. It is applied only to a game
//! that is not ready, so a launchable file keeps every normal check, and it
//! never offers a rescan or a launch.

use super::diagnosis::{Cause, Finding};
use super::{GameReadinessSummary, ReadinessAction, ReadinessPresentationState as State};
use crate::emulator_setup::media_checks::{self, Checked};
use archivefs_core::zipped_disc::{MAX_ONE_DISC_ENTRIES, XboxDisc, xbox_disc_of_size};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// A disc kept as a CUE sheet and its tracks can have many audio tracks; the
/// index is still bounded (this many entries).
const MAX_DISC_SET_ENTRIES: usize = 200;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KnownUnplayable {
    /// An original Xbox disc image inside a ZIP.
    XboxDiscInZip,
    /// A disc image the size of an Xbox 360 disc, inside a ZIP.
    Xbox360DiscInZip,
    /// The same disc once the game is filed as Xbox 360.
    Xbox360DiscInZipFiled,
    /// A ZIP holding a disc as a CUE sheet and its tracks. Only a PlayStation
    /// game is played from it (the game must be filed as PlayStation).
    DiscSetInZip,
    /// A ZIP holding one disc image (.iso). Only a PlayStation 2, PSP, GameCube
    /// or Wii game is played from it (the game must be filed as one of those).
    IsoInZip,
    /// A ZIP holding one disc image in another form Dolphin is started with
    /// (the game must be filed as GameCube or Wii).
    DolphinDiscInZip,
    /// A 7z or RAR holding one disc image, for a system whose emulator cannot
    /// open an archive. EmuWiz unpacks the one image to a temporary copy.
    DiscInArchive,
    /// A ZIP whose file list could not be used to decide (more files than are
    /// looked at, or unreadable). Said only for a PlayStation or PlayStation 2
    /// game, so the person knows why no "Play from ZIP" is offered.
    ZipNotLookedAt,
    /// A Nintendo DS game inside a ZIP, 7z or RAR. melonDS and DeSmuME keep a
    /// game's save next to the game file, so a copy removed at the end would
    /// take the save with it: nothing is started.
    NintendoDsInArchive,
    /// A PlayStation 3 install package.
    Ps3Package,
    /// A PSP or PS Vita install package.
    PspVitaPackage,
    /// The same, listed under the Vita.
    VitaPackage,
    /// The same, listed under the PSP.
    PspPackage,
    /// A Wii U game packed into one file (.wua).
    WiiUArchive,
}

fn disc_kind(bytes: u64) -> Option<KnownUnplayable> {
    xbox_disc_of_size(bytes).map(|disc| match disc {
        XboxDisc::Xbox => KnownUnplayable::XboxDiscInZip,
        XboxDisc::Xbox360 => KnownUnplayable::Xbox360DiscInZip,
    })
}

fn has_extension(path: &Path, wanted: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
}

/// Each member's name and uncompressed size, from the ZIP's index alone.
#[cfg(test)]
fn zip_index(path: &Path) -> Option<Vec<(String, u64)>> {
    zip_index_up_to(path, MAX_ONE_DISC_ENTRIES)
}

/// The same for an archive of up to `max_entries` members. The general ZIP
/// reader took about fifty seconds on an 8 GB archive on a USB drive.
fn zip_index_up_to(path: &Path, max_entries: usize) -> Option<Vec<(String, u64)>> {
    archivefs_core::zipped_disc::zip_index(&mut File::open(path).ok()?, max_entries)
}

/// The file's own answer, or `None` when it proves nothing. Reads a ZIP's
/// index or eight bytes of a package; never the game data.
pub(crate) fn inspect(path: &Path) -> Option<KnownUnplayable> {
    if has_extension(path, "zip") {
        // A single zipped disc image is a small ZIP; a disc set (CUE sheet and
        // tracks) may hold many tracks, so its index is read with a wider bound.
        let Some(members) = zip_index_up_to(path, MAX_DISC_SET_ENTRIES) else {
            return Some(KnownUnplayable::ZipNotLookedAt);
        };
        let discs: Vec<u64> = members
            .iter()
            .filter(|(name, _)| has_extension(Path::new(name), "iso"))
            .map(|(_, bytes)| *bytes)
            .collect();
        match discs.as_slice() {
            [bytes] if members.len() <= MAX_ONE_DISC_ENTRIES => {
                disc_kind(*bytes).or(Some(KnownUnplayable::IsoInZip))
            }
            [_] => Some(KnownUnplayable::IsoInZip),
            [] if members
                .iter()
                .any(|(name, _)| has_extension(Path::new(name), "cue")) =>
            {
                Some(KnownUnplayable::DiscSetInZip)
            }
            [] => {
                let forms = archivefs_core::disc_zip_stage::disc_forms("GameCube");
                let mut discs = members.iter().filter(|(name, _)| {
                    forms
                        .iter()
                        .any(|form| has_extension(Path::new(name), form))
                });
                let one = discs.next().is_some() && discs.next().is_none();
                one.then_some(KnownUnplayable::DolphinDiscInZip)
            }
            _ => None,
        }
    } else if has_extension(path, "7z") || has_extension(path, "rar") {
        // A link into storage that has not been agreed to is never opened to
        // look inside: that would download it.
        archivefs_core::disc_archive_stage::local_disc_in_archive(path)
            .map(|_| KnownUnplayable::DiscInArchive)
    } else if has_extension(path, "pkg") {
        let mut header = [0_u8; 8];
        File::open(path).ok()?.read_exact(&mut header).ok()?;
        if header[..4] != [0x7f, b'P', b'K', b'G'] {
            return None;
        }
        match u16::from_be_bytes([header[6], header[7]]) {
            1 => Some(KnownUnplayable::Ps3Package),
            2 => Some(KnownUnplayable::PspVitaPackage),
            _ => None,
        }
    } else {
        None
    }
}

fn words(kind: KnownUnplayable) -> (Cause, &'static str, &'static str) {
    match kind {
        KnownUnplayable::XboxDiscInZip => (
            Cause::FormatUnsupported,
            "xemu needs this disc image taken out of its ZIP",
            "This ZIP holds an original Xbox disc image (.iso). xemu cannot open a ZIP, so EmuWiz unpacks the disc to a temporary copy (about 7 GB, about two minutes from a local drive), plays it, and removes it when you close xemu. Settings can keep the copy instead. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::Xbox360DiscInZip => (
            Cause::PlatformUnsupported,
            "This appears to be an Xbox 360 disc, which xemu cannot run",
            "The disc image in this ZIP is the size of an Xbox 360 disc, not an original Xbox one. xemu only emulates the original Xbox, so extracting, converting or rescanning it will not help. To file it as Xbox 360, press Choose system, then Change system permanently. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::Xbox360DiscInZipFiled => (
            Cause::FormatUnsupported,
            "Play this disc from its ZIP",
            "The disc image in this ZIP is an Xbox 360 one. Xenia cannot open a ZIP, so EmuWiz makes the disc inside it openable first. A compressed disc is unpacked to a temporary copy (about 8 GB, about two minutes from a local drive), played, and removed when you close Xenia. Settings can keep the copy instead. An uncompressed one is played in place and can take several minutes to appear. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::DiscSetInZip => (
            Cause::FormatUnsupported,
            "Play this disc from its ZIP",
            "DuckStation cannot open a ZIP, so EmuWiz unpacks the disc (its .cue sheet and track files) to a temporary copy, plays it, and removes the copy when you close DuckStation. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::IsoInZip | KnownUnplayable::DolphinDiscInZip => (
            Cause::FormatUnsupported,
            "Play this disc from its ZIP",
            "The emulator cannot open a ZIP, so EmuWiz unpacks the disc image to a temporary copy (several GB; the space needed and free is checked first), plays it, and removes the copy when you close the emulator. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::DiscInArchive => (
            Cause::FormatUnsupported,
            "Play this disc from its archive",
            "The emulator cannot open a 7z or RAR, so EmuWiz unpacks the one disc image to a temporary copy in its cache (the size is shown first and the space needed and free is checked), plays it, and removes the copy when you close the emulator. Your archive is never changed, and saves and save states follow the game, not the copy. You can cancel while it unpacks.",
        ),
        KnownUnplayable::ZipNotLookedAt => (
            Cause::FormatUnsupported,
            "This ZIP cannot be played from directly",
            "This ZIP holds more files than EmuWiz looks at for playing from a ZIP, or its file list could not be read. Unpack it to play. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::NintendoDsInArchive => (
            Cause::FormatUnsupported,
            "A Nintendo DS game inside a ZIP, 7z or RAR is not started from there",
            "melonDS and DeSmuME keep a game's save next to the game file. A temporary copy of the game would be removed when you close the emulator, and your save would go with it, so EmuWiz does not start it. Unpack the game yourself and play the unpacked .nds file. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::Ps3Package => (
            Cause::FormatUnsupported,
            "RPCS3 can't start an install package (.pkg) directly",
            "A .pkg file is an installer, not the game itself. Install it once inside RPCS3 (File > Install Packages/Raps/Edats), or from the \"PS3 package game\" box on this game's page when it offers that. Once the game is installed, that box starts it. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::VitaPackage => (
            Cause::FormatUnsupported,
            "Install this Vita package in Vita3K first",
            "A .pkg file is an installer, not the game itself. EmuWiz does not install it: open Vita3K, choose File > Install .pkg and pick this file. Vita3K asks for the package's licence, which you supply. Once installed, start the game from All Tools > PlayStation Vita (Vita3K) titles. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::PspPackage => (
            Cause::FormatUnsupported,
            "A PSP package (.pkg) can't be started",
            "PPSSPP plays disc images (.iso, .cso) and EBOOT.PBP files, not packages. The game inside has to be unpacked first, and EmuWiz does not do that. Your file is fine and nothing was changed.",
        ),
        KnownUnplayable::WiiUArchive => (
            Cause::FormatUnsupported,
            "This .wua file cannot be played from here yet",
            "It is a Wii U game packed into one file. EmuWiz starts Wii U games only from an unpacked game folder so far. Cemu can open a .wua file itself: start Cemu and load the file there. Your file was not looked into and nothing was changed.",
        ),
        KnownUnplayable::PspVitaPackage => (
            Cause::FormatUnsupported,
            "This package (.pkg) can't be started directly",
            "A .pkg file is an installer, not the game itself. This one is marked for the PSP or PS Vita in its own header, and EmuWiz does not install those from here. It stays listed where you have it. Your file is fine and nothing was changed.",
        ),
    }
}

/// Replaces a not-ready answer with the file's own reason. A ready game is
/// never touched, but an install package is never ready: that answer only
/// means the emulator is.
pub(crate) fn apply(summary: &mut GameReadinessSummary, kind: KnownUnplayable) {
    let package = matches!(
        kind,
        KnownUnplayable::Ps3Package
            | KnownUnplayable::PspVitaPackage
            | KnownUnplayable::VitaPackage
            | KnownUnplayable::PspPackage
    );
    if !package && matches!(summary.status, State::Ready | State::ReadyWithWarnings) {
        return;
    }
    let (cause, title, why) = words(kind);
    summary.status = State::Blocked;
    summary.headline = title.to_string();
    summary.explanation = why.to_string();
    // A 360 disc filed as something else can be put right from here: the same
    // Review identity page that holds "Change system permanently".
    summary.primary_action = match kind {
        KnownUnplayable::Xbox360DiscInZip => Some(super::ReadinessAction::ChooseSystem),
        KnownUnplayable::XboxDiscInZip
        | KnownUnplayable::Xbox360DiscInZipFiled
        | KnownUnplayable::DiscSetInZip
        | KnownUnplayable::IsoInZip
        | KnownUnplayable::DolphinDiscInZip
        | KnownUnplayable::DiscInArchive => Some(super::ReadinessAction::PlayFromZip),
        _ => None,
    };
    if summary.primary_action == Some(ReadinessAction::PlayFromZip) {
        summary.status = State::InArchive;
    }
    summary.warnings.clear();
    summary.findings = vec![Finding {
        cause,
        title,
        why,
        fix: None,
        missing: None,
        technical: vec![format!("File evidence: {kind:?}")],
    }];
}

/// Adds the file's own reason to a not-ready answer. While drawing, the file
/// is read on a background worker: until it has answered, a launch is neither
/// offered nor started, because the answer may be that none is possible.
/// `filed_system` is the system the library lists this game under.
pub(crate) fn note_known_unplayable(
    summary: &mut GameReadinessSummary,
    path: &Path,
    filed_system: Option<&str>,
) {
    if matches!(summary.status, State::Ready | State::ReadyWithWarnings)
        && !has_extension(path, "pkg")
    {
        return;
    }
    // Decided from the system and the extension alone: nothing is read.
    if filed_system.is_some_and(|system| system.eq_ignore_ascii_case("Nintendo DS"))
        && ["zip", "7z", "rar"]
            .iter()
            .any(|extension| has_extension(path, extension))
    {
        apply(summary, KnownUnplayable::NintendoDsInArchive);
        return;
    }
    if has_extension(path, "wua") {
        apply(summary, KnownUnplayable::WiiUArchive);
        return;
    }
    let archive_disc_system = filed_system.is_some_and(|system| {
        ["GameCube", "Wii", "PS2", "PSP"]
            .iter()
            .any(|known| system.eq_ignore_ascii_case(known))
    });
    let archived = has_extension(path, "7z") || has_extension(path, "rar");
    if !has_extension(path, "zip")
        && !has_extension(path, "pkg")
        && !(archived && archive_disc_system)
    {
        return;
    }
    let filed_360 = filed_system.is_some_and(|system| system.eq_ignore_ascii_case("Xbox360"));
    let filed_ps1 = filed_system.is_some_and(|system| {
        system.eq_ignore_ascii_case(archivefs_core::launch::DUCKSTATION_SUPPORTED_PLATFORM_ID)
    });
    let filed_ps2 = filed_system.is_some_and(|system| {
        system.eq_ignore_ascii_case(
            archivefs_core::launch::pcsx2_command::PCSX2_SUPPORTED_PLATFORM_ID,
        )
    });
    let filed_psp = filed_system.is_some_and(|system| {
        system.eq_ignore_ascii_case(
            archivefs_core::launch::ppsspp_command::PPSSPP_SUPPORTED_PLATFORM_ID,
        )
    });
    let filed_vita =
        filed_system.is_some_and(|system| system.eq_ignore_ascii_case("PlayStation Vita"));
    let filed_nintendo = filed_system.is_some_and(|system| {
        ["GameCube", "Wii"]
            .iter()
            .any(|known| system.eq_ignore_ascii_case(known))
    });
    let answer = match media_checks::unplayable(path) {
        // The size of an Xbox disc says nothing about a game filed as Wii.
        Checked::Known(Some(
            KnownUnplayable::XboxDiscInZip | KnownUnplayable::Xbox360DiscInZip,
        )) if filed_nintendo => Checked::Known(Some(KnownUnplayable::IsoInZip)),
        Checked::Known(Some(KnownUnplayable::DolphinDiscInZip)) if !filed_nintendo => {
            Checked::Known(None)
        }
        // A CUE-and-tracks ZIP is a PlayStation game only when it is filed as one.
        Checked::Known(Some(KnownUnplayable::DiscSetInZip)) if !filed_ps1 => Checked::Known(None),
        // A single .iso is played from its ZIP for these systems only.
        Checked::Known(Some(KnownUnplayable::IsoInZip))
            if !filed_ps2 && !filed_psp && !filed_nintendo =>
        {
            Checked::Known(None)
        }
        // A ZIP that was not looked at is only a reason for a game of these systems.
        Checked::Known(Some(KnownUnplayable::ZipNotLookedAt))
            if !filed_ps1 && !filed_ps2 && !filed_psp && !filed_nintendo =>
        {
            Checked::Known(None)
        }
        Checked::Known(Some(KnownUnplayable::Xbox360DiscInZip)) if filed_360 => {
            Checked::Known(Some(KnownUnplayable::Xbox360DiscInZipFiled))
        }
        Checked::Known(Some(KnownUnplayable::PspVitaPackage)) if filed_psp => {
            Checked::Known(Some(KnownUnplayable::PspPackage))
        }
        Checked::Known(Some(KnownUnplayable::PspVitaPackage)) if filed_vita => {
            Checked::Known(Some(KnownUnplayable::VitaPackage))
        }
        answer => answer,
    };
    note_answer(summary, answer);
}

fn note_answer(summary: &mut GameReadinessSummary, answer: Checked<Option<KnownUnplayable>>) {
    let launches = matches!(
        summary.primary_action,
        Some(ReadinessAction::Play | ReadinessAction::TryAnyway)
    );
    match answer {
        Checked::Known(Some(kind)) => apply(summary, kind),
        Checked::Known(None) => {}
        Checked::Checking if launches => {
            summary.status = State::Checking;
            summary.headline = "Checking this game's file".into();
            summary.explanation =
                "EmuWiz is checking this game's file. Play is offered when the check has finished."
                    .into();
            summary.primary_action = None;
        }
        Checked::Failed(why) if launches => {
            summary.status = State::Blocked;
            summary.headline = "Could not check this game's file".into();
            summary.explanation = format!(
                "EmuWiz could not check this game's file: {why}. Press Retry readiness check to try again."
            );
            summary.primary_action = Some(ReadinessAction::RecheckReadiness);
        }
        Checked::Checking | Checked::Failed(_) => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    #[test]
    fn a_launch_waits_for_the_file_and_a_failed_check_offers_only_a_retry() {
        for action in [ReadinessAction::Play, ReadinessAction::TryAnyway] {
            let offered = || GameReadinessSummary {
                status: State::NeedsIdentityReview,
                primary_action: Some(action),
                ..super::super::not_started_summary()
            };
            let mut pending = offered();
            note_answer(&mut pending, Checked::Checking);
            assert_eq!(pending.status, State::Checking);
            assert_eq!(pending.primary_action, None);
            let mut failed = offered();
            note_answer(
                &mut failed,
                Checked::Failed("the disk has not answered yet"),
            );
            assert_eq!(failed.status, State::Blocked);
            assert_eq!(
                failed.primary_action,
                Some(ReadinessAction::RecheckReadiness)
            );
            assert!(failed.explanation.contains("the disk has not answered yet"));
            let mut fine = offered();
            note_answer(&mut fine, Checked::Known(None));
            assert_eq!(fine.primary_action, Some(action));
            let mut never = offered();
            note_answer(
                &mut never,
                Checked::Known(Some(KnownUnplayable::Ps3Package)),
            );
            assert_eq!(never.primary_action, None);
        }
        // Other actions do not launch, so they stay available meanwhile.
        let mut setup = GameReadinessSummary {
            primary_action: Some(ReadinessAction::SetUpEmulator),
            ..super::super::not_started_summary()
        };
        note_answer(&mut setup, Checked::Checking);
        assert_eq!(setup.primary_action, Some(ReadinessAction::SetUpEmulator));
    }

    fn package(dir: &Path, name: &str, header: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, header).unwrap();
        path
    }

    #[test]
    fn disc_sizes_tell_original_xbox_from_xbox_360() {
        assert_eq!(
            disc_kind(7_825_162_240),
            Some(KnownUnplayable::XboxDiscInZip)
        );
        // Fable Anniversary, Fable III and the Fable II bonus disc.
        for bytes in [8_738_846_720, 7_838_695_424, 7_835_492_352] {
            assert_eq!(disc_kind(bytes), Some(KnownUnplayable::Xbox360DiscInZip));
        }
        assert_eq!(disc_kind(700_000_000), None);
    }

    #[test]
    fn a_package_is_read_by_its_own_header() {
        let dir = tempfile::tempdir().unwrap();
        let ps3 = package(
            dir.path(),
            "a.pkg",
            &[0x7f, b'P', b'K', b'G', 0x80, 0, 0, 1],
        );
        let vita = package(
            dir.path(),
            "b.PKG",
            &[0x7f, b'P', b'K', b'G', 0x80, 0, 0, 2],
        );
        let other = package(dir.path(), "c.pkg", b"not a package");
        let short = package(dir.path(), "d.pkg", &[0x7f, b'P']);
        assert_eq!(inspect(&ps3), Some(KnownUnplayable::Ps3Package));
        assert_eq!(inspect(&vita), Some(KnownUnplayable::PspVitaPackage));
        assert_eq!(inspect(&other), None);
        assert_eq!(inspect(&short), None);
        assert_eq!(inspect(&dir.path().join("missing.pkg")), None);
    }

    #[test]
    fn an_ordinary_zip_proves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        writer
            .start_file("game.iso", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"small").unwrap();
        writer.finish().unwrap();
        assert_eq!(zip_index(&path), Some(vec![("game.iso".to_string(), 5)]));
        // One small disc image is recognised as a zipped disc (it is only a
        // reason for a game filed as PlayStation 2 or PSP), but says nothing
        // about a game that is not filed.
        assert_eq!(inspect(&path), Some(KnownUnplayable::IsoInZip));
        let mut summary = super::super::not_started_summary();
        let before = summary.clone();
        note_known_unplayable(&mut summary, &path, None);
        assert_eq!(summary, before);
    }

    /// The index of an archive like the maintainer's 8 GB ones: one `.iso`
    /// whose size only fits in the ZIP64 fields.
    pub(crate) fn zip64_with_one_disc(path: &Path, disc_bytes: u64) {
        let name = b"Game (Europe).iso";
        let mut extra = vec![0x01, 0x00, 16, 0];
        extra.extend(disc_bytes.to_le_bytes());
        extra.extend(1_000_u64.to_le_bytes());
        let mut entry = b"PK\x01\x02".to_vec();
        entry.extend([0_u8; 16]);
        entry.extend(0xffff_ffff_u32.to_le_bytes());
        entry.extend(0xffff_ffff_u32.to_le_bytes());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend((extra.len() as u16).to_le_bytes());
        entry.extend([0_u8; 14]);
        entry.extend(name);
        entry.extend(&extra);
        let data = vec![0_u8; 1_000];
        let index_offset = data.len() as u64;
        let mut record = b"PK\x06\x06".to_vec();
        record.extend(44_u64.to_le_bytes());
        record.extend([0_u8; 12]);
        record.extend(1_u64.to_le_bytes());
        record.extend(1_u64.to_le_bytes());
        record.extend((entry.len() as u64).to_le_bytes());
        record.extend(index_offset.to_le_bytes());
        let mut locator = b"PK\x06\x07".to_vec();
        locator.extend(0_u32.to_le_bytes());
        locator.extend((index_offset + entry.len() as u64).to_le_bytes());
        locator.extend(1_u32.to_le_bytes());
        let mut end = b"PK\x05\x06".to_vec();
        end.extend([0_u8; 4]);
        end.extend(0xffff_u16.to_le_bytes());
        end.extend(0xffff_u16.to_le_bytes());
        end.extend(0xffff_ffff_u32.to_le_bytes());
        end.extend(0xffff_ffff_u32.to_le_bytes());
        end.extend(0_u16.to_le_bytes());
        std::fs::write(path, [data, entry, record, locator, end].concat()).unwrap();
    }

    #[test]
    fn a_zipped_disc_is_recognised_from_the_index_alone() {
        let dir = tempfile::tempdir().unwrap();
        let x360 = dir.path().join("Fable Anniversary.zip");
        zip64_with_one_disc(&x360, 8_738_846_720);
        assert_eq!(
            zip_index(&x360),
            Some(vec![("Game (Europe).iso".to_string(), 8_738_846_720)])
        );
        assert_eq!(inspect(&x360), Some(KnownUnplayable::Xbox360DiscInZip));
        let xbox = dir.path().join("Final Fight.ZIP");
        zip64_with_one_disc(&xbox, 7_825_162_240);
        assert_eq!(inspect(&xbox), Some(KnownUnplayable::XboxDiscInZip));

        let mut summary = super::super::not_started_summary();
        note_known_unplayable(&mut summary, &x360, None);
        assert_eq!(summary.status, State::Blocked);
        assert!(summary.headline.contains("Xbox 360 disc"));
        // Once filed as Xbox 360 it neither blames xemu nor asks again.
        let mut filed = super::super::not_started_summary();
        note_known_unplayable(&mut filed, &x360, Some("Xbox360"));
        assert_eq!(filed.headline, "Play this disc from its ZIP");
        assert_eq!(
            filed.primary_action,
            Some(super::super::ReadinessAction::PlayFromZip)
        );
        // Damaged or cut-off archives are never read further...
        std::fs::write(dir.path().join("cut.zip"), b"PK\x05\x06 short").unwrap();
        // ...but are named as a ZIP EmuWiz could not look into.
        assert_eq!(
            inspect(&dir.path().join("cut.zip")),
            Some(KnownUnplayable::ZipNotLookedAt)
        );
    }

    /// Seen in the window: a red "Needs attention" beside a working
    /// "Play from archive".
    #[test]
    fn a_disc_that_plays_from_its_archive_is_no_problem_and_not_called_ready() {
        use crate::gui_v2::library::CheckedReadiness;
        for kind in [
            KnownUnplayable::XboxDiscInZip,
            KnownUnplayable::Xbox360DiscInZipFiled,
            KnownUnplayable::DiscSetInZip,
            KnownUnplayable::IsoInZip,
            KnownUnplayable::DolphinDiscInZip,
            KnownUnplayable::DiscInArchive,
        ] {
            let mut summary = super::super::not_started_summary();
            apply(&mut summary, kind);
            assert_eq!(summary.primary_action, Some(ReadinessAction::PlayFromZip));
            let card = super::super::compact(&summary, false);
            assert_eq!(card.badge, "In an archive", "{kind:?}");
            assert_eq!(
                super::super::blue_status_tone(card.tone),
                crate::ui::components::StatusTone::Info
            );
            assert!(!card.play_enabled, "{kind:?}");
            assert_eq!(CheckedReadiness::from_compact(&card), None, "{kind:?}");
        }
        // One that cannot be played from there still is a problem.
        for kind in [
            KnownUnplayable::ZipNotLookedAt,
            KnownUnplayable::NintendoDsInArchive,
            KnownUnplayable::Xbox360DiscInZip,
        ] {
            let mut summary = super::super::not_started_summary();
            apply(&mut summary, kind);
            let card = super::super::compact(&summary, false);
            assert_eq!(card.badge, "Needs attention", "{kind:?}");
            assert_eq!(
                CheckedReadiness::from_compact(&card),
                Some(CheckedReadiness::NotReady("Needs attention"))
            );
        }
    }

    #[test]
    fn a_nintendo_ds_game_in_an_archive_says_why_its_save_is_the_reason() {
        for name in ["Made Up.zip", "Made Up.7z", "Made Up.rar"] {
            let path = std::path::PathBuf::from(format!("/made-up/{name}"));
            let mut summary = super::super::not_started_summary();
            note_known_unplayable(&mut summary, &path, Some("Nintendo DS"));
            assert_eq!(summary.status, State::Blocked, "{name}");
            assert!(summary.explanation.contains("save"), "{name}");
            assert!(summary.explanation.contains("Unpack the game yourself"));
            assert_eq!(summary.primary_action, None);
        }
        // A loose game, or another system's archive, is not touched.
        let mut loose = super::super::not_started_summary();
        let before = loose.clone();
        note_known_unplayable(
            &mut loose,
            std::path::Path::new("/made-up/Made Up.nds"),
            Some("Nintendo DS"),
        );
        assert_eq!(loose, before);
        let mut other = super::super::not_started_summary();
        let before = other.clone();
        note_known_unplayable(
            &mut other,
            std::path::Path::new("/made-up/Made Up.7z"),
            Some("Sega Saturn"),
        );
        assert_eq!(other, before);
    }

    #[test]
    fn a_wua_file_says_that_it_cannot_be_played_from_here_yet() {
        let mut summary = super::super::not_started_summary();
        let path = std::path::Path::new("/made-up/Made Up.WUA");
        note_known_unplayable(&mut summary, path, Some("WiiU"));
        assert_eq!(summary.status, State::Blocked);
        assert!(summary.headline.contains("cannot be played from here yet"));
        assert!(summary.explanation.contains("Cemu can open a .wua file"));
        assert_eq!(summary.primary_action, None);
    }

    #[test]
    fn the_reason_replaces_a_rescan_or_try_anyway_and_never_a_ready_game() {
        for kind in [
            KnownUnplayable::XboxDiscInZip,
            KnownUnplayable::Xbox360DiscInZip,
            KnownUnplayable::Ps3Package,
            KnownUnplayable::PspVitaPackage,
            KnownUnplayable::VitaPackage,
            KnownUnplayable::PspPackage,
        ] {
            let mut summary = super::super::not_started_summary();
            summary.status = State::NeedsIdentityReview;
            summary.primary_action = Some(super::super::ReadinessAction::CheckGamesFolder);
            apply(&mut summary, kind);
            let status = match kind {
                KnownUnplayable::XboxDiscInZip => State::InArchive,
                _ => State::Blocked,
            };
            assert_eq!(summary.status, status, "{kind:?}");
            let fix = match kind {
                KnownUnplayable::XboxDiscInZip => Some(super::super::ReadinessAction::PlayFromZip),
                KnownUnplayable::Xbox360DiscInZip => {
                    Some(super::super::ReadinessAction::ChooseSystem)
                }
                _ => None,
            };
            assert_eq!(summary.primary_action, fix, "{kind:?}");
            assert_eq!(summary.findings.len(), 1);
            assert_eq!(summary.findings[0].fix, None);
            assert_eq!(summary.headline, summary.findings[0].title);
            assert!(summary.explanation.contains("nothing was changed"));

            let mut ready = super::super::not_started_summary();
            ready.status = State::Ready;
            let before = ready.clone();
            apply(&mut ready, kind);
            let package = matches!(
                kind,
                KnownUnplayable::Ps3Package
                    | KnownUnplayable::PspVitaPackage
                    | KnownUnplayable::VitaPackage
                    | KnownUnplayable::PspPackage
            );
            if package {
                assert_eq!(ready.status, State::Blocked, "{kind:?}");
            } else {
                assert_eq!(ready, before, "{kind:?}");
            }
        }
        let (_, title, why) = words(KnownUnplayable::Xbox360DiscInZip);
        assert!(title.contains("Xbox 360"));
        assert!(why.contains("extracting, converting or rescanning it will not help"));
        let (_, _, why) = words(KnownUnplayable::XboxDiscInZip);
        assert!(why.contains("temporary copy"));
    }

    #[test]
    fn a_package_on_disk_is_explained_through_the_cached_note() {
        let dir = tempfile::tempdir().unwrap();
        let ps3 = package(
            dir.path(),
            "game.pkg",
            &[0x7f, b'P', b'K', b'G', 0, 0, 0, 1],
        );
        let mut summary = super::super::not_started_summary();
        summary.status = State::NeedsSystem;
        note_known_unplayable(&mut summary, &ps3, None);
        assert_eq!(
            summary.headline,
            "RPCS3 can't start an install package (.pkg) directly"
        );
        assert!(summary.explanation.contains("Install Packages/Raps/Edats"));
    }

    /// Seen in a real window: with the emulator set up, a package that was
    /// not installed said "You can play".
    #[test]
    fn a_package_never_offers_play_and_names_the_emulator_of_its_own_system() {
        let dir = tempfile::tempdir().unwrap();
        for (made_for, filed, said, never) in [
            (1, "PS3", "RPCS3", "Vita3K"),
            (2, "PlayStation Vita", "Vita3K", "RPCS3"),
            (2, "PSP", "PPSSPP", "RPCS3"),
        ] {
            let path = package(
                dir.path(),
                &format!("{filed}.pkg"),
                &[0x7f, b'P', b'K', b'G', 0x80, 0, 0, made_for],
            );
            for status in [State::Ready, State::ReadyWithWarnings] {
                let mut summary = super::super::not_started_summary();
                summary.status = status;
                summary.primary_action = Some(super::super::ReadinessAction::Play);
                note_known_unplayable(&mut summary, &path, Some(filed));
                assert_eq!(summary.status, State::Blocked, "{filed}");
                assert_eq!(summary.primary_action, None, "{filed}");
                let text = format!("{} {}", summary.headline, summary.explanation);
                assert!(text.contains(said) && !text.contains(never), "{text}");
            }
        }
    }

    #[test]
    fn a_disc_with_many_audio_tracks_is_offered_too_and_a_huge_index_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, tracks: usize| {
            let path = dir.path().join(name);
            let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
            let mut cue = String::new();
            for track in 1..=tracks {
                cue.push_str(&format!("FILE \"Made Up ({track}).bin\" BINARY\n"));
            }
            writer
                .start_file("Made Up.cue", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(cue.as_bytes()).unwrap();
            for track in 1..=tracks {
                writer
                    .start_file(
                        format!("Made Up ({track}).bin"),
                        zip::write::SimpleFileOptions::default(),
                    )
                    .unwrap();
                writer.write_all(&[1; 16]).unwrap();
            }
            writer.finish().unwrap();
            path
        };
        assert_eq!(
            inspect(&make("many.zip", 40)),
            Some(KnownUnplayable::DiscSetInZip)
        );
        let too_many = make("too-many.zip", MAX_DISC_SET_ENTRIES);
        assert_eq!(inspect(&too_many), Some(KnownUnplayable::ZipNotLookedAt));
        // Said, in plain words, for a PlayStation game; silent for other systems.
        let mut said = super::super::not_started_summary();
        note_known_unplayable(&mut said, &too_many, Some("PSX"));
        assert_eq!(said.headline, "This ZIP cannot be played from directly");
        assert!(said.explanation.contains("Unpack it to play"));
        let mut other = super::super::not_started_summary();
        let before = other.clone();
        note_known_unplayable(&mut other, &too_many, Some("Sega Saturn"));
        assert_eq!(other, before);
    }

    #[test]
    fn a_zip_with_one_iso_is_played_from_its_zip_only_when_filed_as_playstation_2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Made Up.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        writer
            .start_file("Made Up.iso", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&[1_u8; 64]).unwrap();
        writer.finish().unwrap();
        assert_eq!(inspect(&path), Some(KnownUnplayable::IsoInZip));
        let mut ps2 = super::super::not_started_summary();
        note_known_unplayable(&mut ps2, &path, Some("PS2"));
        assert_eq!(
            ps2.primary_action,
            Some(super::super::ReadinessAction::PlayFromZip)
        );
        let mut other = super::super::not_started_summary();
        let before = other.clone();
        note_known_unplayable(&mut other, &path, Some("PSX"));
        assert_eq!(other, before);
        // A PSP game is played from its ZIP the same way.
        let mut psp = super::super::not_started_summary();
        note_known_unplayable(&mut psp, &path, Some("PSP"));
        assert_eq!(
            psp.primary_action,
            Some(super::super::ReadinessAction::PlayFromZip)
        );
    }

    #[test]
    fn a_gamecube_or_wii_disc_is_played_from_its_zip() {
        let dir = tempfile::tempdir().unwrap();
        let zipped = |file: &str, names: &[&str]| {
            let path = dir.path().join(file);
            let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
            for name in names {
                writer
                    .start_file(*name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(&[1_u8; 64]).unwrap();
            }
            writer.finish().unwrap();
            path
        };
        let action = |path: &Path, system| {
            let mut summary = super::super::not_started_summary();
            let before = summary.clone();
            note_known_unplayable(&mut summary, path, Some(system));
            (summary != before).then_some(summary.primary_action)
        };
        let play = Some(Some(super::super::ReadinessAction::PlayFromZip));
        let iso = zipped("iso.zip", &["Made Up.iso", "readme.txt"]);
        let rvz = zipped("rvz.zip", &["Made Up.rvz"]);
        // A two-layer Wii disc may be as large as an Xbox 360 one.
        let large = dir.path().join("large.zip");
        zip64_with_one_disc(&large, 8_738_846_720);
        for system in ["GameCube", "Wii"] {
            for path in [&iso, &rvz, &large] {
                assert_eq!(action(path, system), play, "{system} {path:?}");
            }
            let two = zipped("two.zip", &["Disc 1.rvz", "Disc 2.rvz"]);
            assert_eq!(action(&two, system), None, "never a guess between two");
        }
        // The other systems keep what they had.
        assert_eq!(action(&rvz, "PS2"), None);
        assert_eq!(action(&rvz, "Sega Saturn"), None);
        assert_eq!(action(&iso, "Sega Saturn"), None);
        assert_ne!(action(&large, "Xbox"), None);
    }

    #[test]
    fn a_zip_with_a_cue_sheet_is_played_from_its_zip_only_when_filed_as_playstation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Made Up.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, bytes) in [
            ("Made Up.cue", &b"FILE \"Made Up.bin\" BINARY\n"[..]),
            ("Made Up.bin", &[1_u8; 64][..]),
        ] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        assert_eq!(inspect(&path), Some(KnownUnplayable::DiscSetInZip));
        let mut summary = super::super::not_started_summary();
        note_known_unplayable(&mut summary, &path, Some("PSX"));
        assert_eq!(
            summary.primary_action,
            Some(super::super::ReadinessAction::PlayFromZip)
        );
        assert_eq!(summary.headline, "Play this disc from its ZIP");
        // Another system's CUE-and-tracks ZIP is not claimed.
        let mut other = super::super::not_started_summary();
        let before = other.clone();
        note_known_unplayable(&mut other, &path, Some("Sega Saturn"));
        assert_eq!(other, before);
    }
}

#[cfg(test)]
mod by_hand {
    /// Read-only and run by hand: `EMUWIZ_PROBE_FILE=/path/to/file scripts/cargo-iso test -p archivefs-gui
    /// --lib known_unplayable::by_hand -- --ignored --nocapture` prints what one real file proves.
    #[test]
    #[ignore = "reads the file named in EMUWIZ_PROBE_FILE; run by hand"]
    fn this_file() {
        let path = std::env::var_os("EMUWIZ_PROBE_FILE").expect("set EMUWIZ_PROBE_FILE");
        let path = std::path::Path::new(&path);
        println!("{:?}", super::inspect(path));
        println!("{:?}", super::zip_index(path));
    }
}
