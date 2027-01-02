//! Bounded platform recognition inside ZIP members. No member name is used as
//! a filesystem path, game title, or DAT claim.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::safe_read::{SafeFile, SafeReadRefusal};
use crate::scan_links::{TargetBinding, game_file_target, library_link_roots, runs_through_link};
use crate::tape_identity::{TapeInspection, ZxTapBlockKind};

const MAX_MEMBERS: usize = 2_000;
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_MEMBER_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// An incomplete pass must not withdraw a previous platform assignment.
pub(crate) enum MemberPlatformObservation {
    Complete(Option<&'static str>),
    Incomplete(String),
    /// The link leads where nothing is read, or its storage did not answer:
    /// not one byte was judged, so nothing is said about the file.
    NotReached(String),
    /// Over one of the limits above: what is inside was not looked at, and the
    /// next scan would not either. Says nothing against the file, and takes no
    /// earlier platform back.
    OverLimit(&'static str),
}

#[cfg(test)]
thread_local! {
    pub(crate) static ARCHIVE_LIMIT: std::cell::Cell<u64> =
        const { std::cell::Cell::new(MAX_ARCHIVE_BYTES) };
}

#[cfg(test)]
fn max_archive_bytes() -> u64 {
    ARCHIVE_LIMIT.get()
}

#[cfg(not(test))]
fn max_archive_bytes() -> u64 {
    MAX_ARCHIVE_BYTES
}

/// The system a NES or SNES game is really for when its folder says the other
/// one: every ROM at `path` (the file itself, or the members of a ZIP) has the
/// other system's file type. `None` for any other folder, a mixture, or a ZIP
/// that cannot be listed. Reads names only.
pub(crate) fn rom_type_against_folder(path: &Path, folder_platform: &str) -> Option<&'static str> {
    const NES: [&str; 3] = ["nes", "unf", "unh"];
    const SNES: [&str; 2] = ["sfc", "smc"];
    let (other, others, own): (&'static str, &[&str], &[&str]) = match folder_platform {
        "SNES" => ("NES", &NES, &SNES),
        "NES" => ("SNES", &SNES, &NES),
        _ => return None,
    };
    let extension = |name: &str| {
        Path::new(name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let name = path.file_name()?.to_str()?;
    let found = if extension(name) == "zip" {
        let file = crate::scan_links::open_scanned_row(path).ok()?.into_file();
        let archive = crate::zip_open::open_zip(file).ok()?;
        if archive.len() > MAX_MEMBERS {
            return None;
        }
        archive
            .file_names()
            .map(|name| name.map(|name| extension(&name)))
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?
    } else {
        vec![extension(name)]
    };
    (found.iter().any(|e| others.contains(&e.as_str()))
        && !found.iter().any(|e| own.contains(&e.as_str())))
    .then_some(other)
}

/// Opens a library row for the look inside. A row reached through a link is
/// read at its real file by the rules every other library read follows
/// ([`game_file_target`]), and what was opened is kept to compare afterwards.
fn open_row(path: &Path) -> Result<(SafeFile, Option<TargetBinding>), SafeReadRefusal> {
    if runs_through_link(path) {
        let target = game_file_target(path, &library_link_roots(path))?;
        return Ok((target.file, Some(target.binding)));
    }
    let file = crate::safe_read::open_bounded_read(path, &crate::safe_read::TrustedRoots::none())?;
    Ok((file, None))
}

/// Whether a refusal is about the way to the file, not about the file.
fn is_about_the_way(refusal: &SafeReadRefusal) -> bool {
    matches!(
        refusal,
        SafeReadRefusal::SymlinkInPath(_)
            | SafeReadRefusal::NoTrustedRoots
            | SafeReadRefusal::SymlinkOutsideTrustedRoots
            | SafeReadRefusal::TargetOutsideTrustedRoots
            | SafeReadRefusal::UnresolvableTarget(_)
    )
}

/// Storage that went away while it was read. An input/output error is not one
/// of these: a failing disk gives it for a file it cannot read.
fn storage_went_away(error: &zip::result::ZipError) -> bool {
    matches!(error, zip::result::ZipError::Io(error) if matches!(
        error.raw_os_error(),
        Some(
            libc::ENOTCONN
                | libc::ESTALE
                | libc::ETIMEDOUT
                | libc::EHOSTDOWN
                | libc::EHOSTUNREACH
                | libc::ENODEV
        )
    ))
}

pub(crate) fn observe_zip_platform(path: &Path) -> MemberPlatformObservation {
    observe_zip_platform_in_temp_dir(path, &std::env::temp_dir())
}

fn observe_zip_platform_in_temp_dir(path: &Path, temp_dir: &Path) -> MemberPlatformObservation {
    let (safe, linked) = match open_row(path) {
        Ok(opened) => opened,
        Err(refusal) if is_about_the_way(&refusal) => {
            return MemberPlatformObservation::NotReached(refusal.detail());
        }
        Err(error) => {
            return MemberPlatformObservation::Incomplete(format!(
                "archive open refused: {error:?}"
            ));
        }
    };
    let over_limit = safe.len() > max_archive_bytes();
    let file = safe.into_file();
    let opened = match file.metadata() {
        Ok(metadata) => metadata,
        Err(error) => {
            return MemberPlatformObservation::Incomplete(format!(
                "ZIP metadata unreadable: {error}"
            ));
        }
    };
    let opened_zip = if over_limit {
        crate::zip_open::open_zip_by_its_end(file)
    } else {
        crate::zip_open::open_zip(file)
    };
    let mut archive = match opened_zip {
        Ok(archive) => archive,
        Err(error) if storage_went_away(&error) => {
            return MemberPlatformObservation::NotReached(format!(
                "the storage went away: {error}"
            ));
        }
        Err(error) => {
            return MemberPlatformObservation::Incomplete(format!(
                "ZIP directory unreadable: {error}"
            ));
        }
    };
    // Only now: a cut-off or damaged file has no readable directory.
    if over_limit {
        return MemberPlatformObservation::OverLimit("the ZIP is larger than is looked into");
    }
    if archive.len() > MAX_MEMBERS {
        return MemberPlatformObservation::OverLimit("the ZIP holds more files than are looked at");
    }
    let mut platform = None;
    let mut total = 0_u64;
    let mut ambiguous = false;
    let mut shared_tape = false;
    for index in 0..archive.len() {
        let (name, size, symlink, directory, encrypted) = match archive.by_index_raw(index) {
            Ok(member) => (
                match crate::zip_member_name::owned(member.name()) {
                    Ok(name) => name,
                    Err(error) => {
                        return MemberPlatformObservation::Incomplete(format!(
                            "ZIP member name unreadable: {error}"
                        ));
                    }
                },
                member.size(),
                member
                    .unix_mode()
                    .is_some_and(|mode| mode & 0o170000 == 0o120000),
                member.is_dir(),
                member.encrypted(),
            ),
            Err(error) => {
                return MemberPlatformObservation::Incomplete(format!(
                    "ZIP member metadata unreadable: {error}"
                ));
            }
        };
        if directory {
            continue;
        }
        if symlink {
            return MemberPlatformObservation::Incomplete("ZIP contains a symlink member".into());
        }
        let extension = Path::new(&name)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            extension.as_str(),
            "tap" | "z80" | "sna" | "adf" | "tzx" | "cdt"
        ) {
            continue;
        }
        if encrypted {
            return MemberPlatformObservation::Incomplete("ZIP candidate is encrypted".into());
        }
        if size > MAX_MEMBER_BYTES || total.saturating_add(size) > MAX_TOTAL_BYTES {
            return MemberPlatformObservation::OverLimit(
                "the ZIP holds tape or disk images larger than are looked into",
            );
        }
        let mut member = match archive.by_index(index) {
            Ok(member) => member,
            Err(error) => {
                return MemberPlatformObservation::Incomplete(format!(
                    "ZIP member unreadable: {error}"
                ));
            }
        };
        let mut bytes = Vec::with_capacity(size as usize);
        if let Err(error) = (&mut member).take(size + 1).read_to_end(&mut bytes) {
            return MemberPlatformObservation::Incomplete(format!(
                "ZIP member decode failed: {error}"
            ));
        }
        if bytes.len() as u64 != size {
            return MemberPlatformObservation::Incomplete("ZIP member extent changed".into());
        }
        total += size;
        let found = match extension.as_str() {
            "tap" => match crate::tape_identity::inspect_tap(&bytes) {
                Ok(TapeInspection::ZxSpectrum(tape))
                    if tape
                        .blocks
                        .iter()
                        .any(|block| match (&block.kind, &block.header) {
                            (ZxTapBlockKind::Header, Some(header)) => header.file_type <= 3,
                            (ZxTapBlockKind::Data, _) => block.length >= 16,
                            _ => false,
                        }) =>
                {
                    Some("ZX Spectrum")
                }
                _ => None,
            },
            "z80" if crate::zx_spectrum_snapshot::parse_z80_snapshot(&bytes).is_ok() => {
                Some("ZX Spectrum")
            }
            "sna" if crate::zx_spectrum_snapshot::parse_sna_snapshot(&bytes).is_ok() => {
                Some("ZX Spectrum")
            }
            "adf" => match crate::amiga_adz::inspect_adf_member_bytes_in_temp_dir(&bytes, temp_dir)
            {
                Ok(inspection) => inspection.filesystem().map(|_| "Amiga"),
                Err(
                    crate::amiga_adz::AdzError::TempFileUnavailable(detail)
                    | crate::amiga_adz::AdzError::Io(detail),
                ) => {
                    return MemberPlatformObservation::Incomplete(format!(
                        "ADF staging failed: {detail}"
                    ));
                }
                Err(crate::amiga_adz::AdzError::NotAdf(
                    crate::amiga_disk::AmigaFloppyError::Container(
                        crate::amiga_disk::DiskError::Io(_)
                        | crate::amiga_disk::DiskError::ChangedWhileReading,
                    )
                    | crate::amiga_disk::AmigaFloppyError::Filesystem(
                        crate::amiga_disk::FilesystemError::Io(_)
                        | crate::amiga_disk::FilesystemError::Cancelled,
                    ),
                )) => {
                    return MemberPlatformObservation::Incomplete(
                        "ADF inspection stopped before validation".into(),
                    );
                }
                Err(_) => None,
            },
            "tzx" | "cdt" => {
                shared_tape |= if extension == "tzx" {
                    crate::tape_identity::parse_tzx(&bytes).is_ok()
                } else {
                    crate::tape_identity::parse_cdt(&bytes).is_ok()
                };
                None
            }
            _ => None,
        };
        if let Some(found) = found {
            if platform.is_some_and(|previous| previous != found) {
                ambiguous = true;
            }
            platform = Some(found);
        }
    }
    let file = archive.into_inner();
    // Through a link: it still leads to the same place, and the file there is
    // still the one that was read.
    let mut unchanged_target = None;
    if let Some(opened) = &linked {
        let now = match open_row(path) {
            // The storage went away after the last read: not a changed file.
            Err(refusal) if is_about_the_way(&refusal) => {
                return MemberPlatformObservation::NotReached(refusal.detail());
            }
            now => now.ok().and_then(|(_, now)| now),
        };
        unchanged_target = Some(opened.still_matches(&file) && now.as_ref() == Some(opened));
    }
    let same_file = unchanged_target.unwrap_or_else(|| {
        file.metadata()
            .ok()
            .zip(std::fs::symlink_metadata(path).ok())
            .is_some_and(|(descriptor, named)| {
                named.is_file()
                    && descriptor.dev() == opened.dev()
                    && descriptor.ino() == opened.ino()
                    && named.dev() == opened.dev()
                    && named.ino() == opened.ino()
                    && descriptor.len() == opened.len()
                    && named.len() == opened.len()
                    && descriptor.ctime() == opened.ctime()
                    && descriptor.ctime_nsec() == opened.ctime_nsec()
                    && named.ctime() == opened.ctime()
                    && named.ctime_nsec() == opened.ctime_nsec()
                    && descriptor.modified().ok() == opened.modified().ok()
                    && named.modified().ok() == opened.modified().ok()
            })
    });
    if !same_file {
        return MemberPlatformObservation::Incomplete(
            "ZIP changed during member inspection".into(),
        );
    }
    MemberPlatformObservation::Complete(if ambiguous || shared_tape {
        None
    } else {
        platform
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn adf_staging_failure_keeps_member_inspection_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("disk.zip");
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("disk.adf", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&crate::synthetic_media::amiga_adf(1, b"TEST"))
            .unwrap();
        zip.finish().unwrap();
        let unusable_temp = dir.path().join("ordinary-file");
        std::fs::write(&unusable_temp, b"not a directory").unwrap();
        assert!(matches!(
            observe_zip_platform_in_temp_dir(&archive_path, &unusable_temp),
            MemberPlatformObservation::Incomplete(_)
        ));
    }

    /// The file is replaced, or the link is turned to another one, between the
    /// opening and the end of the look: it is no longer what was opened.
    #[test]
    fn a_link_that_leads_elsewhere_afterwards_is_not_the_file_that_was_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (link, one, two) = (root.join("game.zip"), root.join("1"), root.join("2"));
        std::fs::write(&one, b"same bytes").unwrap();
        std::fs::write(&two, b"same bytes").unwrap();
        std::os::unix::fs::symlink(&one, &link).unwrap();
        let (_, opened) = open_row(&link).unwrap();
        let (_, again) = open_row(&link).unwrap();
        assert!(opened.is_some() && opened == again);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&two, &link).unwrap();
        assert!(open_row(&link).unwrap().1 != opened);
        std::fs::remove_file(&two).unwrap();
        assert!(matches!(
            observe_zip_platform(&link),
            MemberPlatformObservation::NotReached(_)
        ));
    }
}
