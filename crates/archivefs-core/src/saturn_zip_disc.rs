//! A Saturn disc kept inside one ZIP, unpacked into a private working folder
//! so the reviewed CUE patch workflow can read it.
//!
//! The ZIP is only read. The working folder belongs to this value and is
//! removed with it; it is never published. Its name uses the patch staging
//! prefix, so a folder left behind by a crash is listed as an unfinished copy.
use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::zip::{ZipExtractError, extract_zip_members_to};
use crate::dat::archive::zip_preflight::{ZipPreflightError, preflight_zip, reads_to_its_end};
use crate::optical_patch_tree::{Content, file_content, refuse, require_free_space};
use crate::patch_output_recovery::tree::staging_in;
use crate::safe_read::TrustedRoots;
use crate::saturn_patch_apply::{MAX_COMPONENT_BYTES, MAX_SOURCE_BYTES};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Debug)]
pub struct UnpackedSaturnZip {
    zip: PathBuf,
    content: Content,
    cue: PathBuf,
    work: tempfile::TempDir,
}

impl UnpackedSaturnZip {
    /// Unpacks `zip` into a new working folder inside `work_parent`. It must hold exactly
    /// one CUE sheet. Every member is checked against the ZIP's own size and CRC-32 while it is written.
    pub fn unpack(zip: &Path, work_parent: &Path, cancel: &AtomicBool) -> io::Result<Self> {
        let parent = zip
            .parent()
            .ok_or_else(|| refuse("the ZIP has no folder"))?;
        // The review binds the ZIP by its library path and Undo looks for that
        // path, neither through a link: said before anything is unpacked.
        if crate::scan_links::runs_through_link(zip) {
            return Err(refuse(LINKED));
        }
        let content = file_content(zip, MAX_SOURCE_BYTES).map_err(|error| {
            if error.raw_os_error().is_some() {
                refuse(UNREADABLE)
            } else {
                error
            }
        })?;
        let explain = |error| explain(error, zip, content.size);
        let limits = ArchiveLimits {
            max_member_logical_bytes: MAX_COMPONENT_BYTES,
            max_archive_logical_bytes: MAX_SOURCE_BYTES,
            // Silent audio tracks reach Deflate's own ceiling of about 1032:1;
            // the size bounds above are what limit this ZIP.
            max_compression_ratio: 1100,
            ..ArchiveLimits::default()
        };
        let listed = preflight_zip(&mut File::open(zip)?, content.size, &limits, cancel)
            .map_err(|error| explain(ZipExtractError::Preflight(error)))?;
        let unpacked = listed.entries.iter().fold(0u64, |total, entry| {
            total.saturating_add(entry.logical_size)
        });
        // The working folder and the patched copy exist at the same time.
        require_free_space(work_parent, unpacked.saturating_mul(2))?;
        let work = staging_in(work_parent)?;
        let members = extract_zip_members_to(
            zip,
            &TrustedRoots::from_paths([parent.to_owned()]),
            &limits,
            cancel,
            work.path(),
        )
        .map_err(explain)?;
        let mut cues = members.iter().map(|m| &m.relative_path).filter(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"))
        });
        let (Some(cue), None) = (cues.next(), cues.next()) else {
            return Err(refuse("this ZIP must hold exactly one CUE sheet"));
        };
        let cue = work.path().join(cue);
        let unpacked = Self {
            zip: zip.to_owned(),
            content,
            cue,
            work,
        };
        unpacked.require_unchanged()?;
        Ok(unpacked)
    }

    pub fn zip(&self) -> &Path {
        &self.zip
    }
    pub fn cue(&self) -> &Path {
        &self.cue
    }
    /// The private working folder, removed when this value is dropped.
    pub fn work_folder(&self) -> &Path {
        self.work.path()
    }

    /// The ZIP still holds the bytes that were unpacked.
    pub(crate) fn require_unchanged(&self) -> io::Result<()> {
        if fs::symlink_metadata(&self.zip)?.len() != self.content.size
            || file_content(&self.zip, MAX_SOURCE_BYTES)? != self.content
        {
            return Err(refuse("the ZIP changed while it was being read"));
        }
        Ok(())
    }
}

const LINKED: &str = "This game is a link to a ZIP kept somewhere else, and EmuWiz cannot patch \
     a linked disc yet. The ZIP is not damaged";

const UNREADABLE: &str =
    "This ZIP could not be read. Check that its drive is connected, then try again";

/// Plain words for the person. A ZIP is called damaged only when the whole
/// file can still be read.
fn explain(error: ZipExtractError, zip: &Path, size: u64) -> io::Error {
    let readable = || File::open(zip).is_ok_and(|mut file| reads_to_its_end(&mut file, size));
    match error {
        ZipExtractError::Corrupt(_) | ZipExtractError::Preflight(ZipPreflightError::Corrupt(_))
            if !readable() =>
        {
            refuse(UNREADABLE)
        }
        ZipExtractError::Corrupt(_) | ZipExtractError::Preflight(ZipPreflightError::Corrupt(_)) => {
            refuse(format!(
                "This ZIP is damaged or incomplete: {}",
                zip.file_name().unwrap_or_default().to_string_lossy()
            ))
        }
        ZipExtractError::Refused(reason)
        | ZipExtractError::Preflight(ZipPreflightError::Refused(reason)) => refuse(format!(
            "EmuWiz does not unpack this ZIP because it is not safe or not supported ({reason})"
        )),
        other => refuse(format!("This ZIP could not be unpacked: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    static GO: AtomicBool = AtomicBool::new(false);

    fn zip(path: &Path, members: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in members {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn a_zip_is_unpacked_privately_and_its_working_folder_goes_away() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Game.zip");
        zip(&path, &[("game.cue", b"cue"), ("game.bin", b"data")]);
        let before = fs::read(&path).unwrap();
        let unpacked = UnpackedSaturnZip::unpack(&path, temp.path(), &GO).unwrap();
        let work = unpacked.work_folder().to_owned();
        assert_eq!(work.parent(), Some(temp.path()));
        assert_eq!(fs::read(unpacked.cue()).unwrap(), b"cue");
        assert_eq!(fs::read(work.join("game.bin")).unwrap(), b"data");
        drop(unpacked);
        assert!(!work.exists());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_linked_zip_is_refused_before_it_is_unpacked_and_not_called_damaged() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for folder in ["elsewhere", "library", "work"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        let (real, link) = (root.join("elsewhere/g.zip"), root.join("library/g.zip"));
        zip(&real, &[("game.cue", b"cue"), ("game.bin", b"data")]);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let work = root.join("work");
        let error = UnpackedSaturnZip::unpack(&link, &work, &GO).unwrap_err();
        assert_eq!(error.to_string(), LINKED);
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
        assert!(UnpackedSaturnZip::unpack(&real, &work, &GO).is_ok());
    }

    #[test]
    fn a_damaged_zip_or_one_without_a_single_cue_leaves_nothing_behind() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("Game.zip");
        zip(&path, &[("a.cue", b"1"), ("b.cue", b"2")]);
        assert!(UnpackedSaturnZip::unpack(&path, temp.path(), &GO).is_err());
        zip(&path, &[("game.bin", b"data")]);
        assert!(UnpackedSaturnZip::unpack(&path, temp.path(), &GO).is_err());
        zip(&path, &[("game.cue", b"cue"), ("game.bin", &[7; 4096])]);
        let whole = fs::read(&path).unwrap();
        fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let cut = UnpackedSaturnZip::unpack(&path, temp.path(), &GO).unwrap_err();
        assert_eq!(
            cut.to_string(),
            "This ZIP is damaged or incomplete: Game.zip"
        );
        zip(&path, &[("../game.cue", b"cue")]);
        let escape = UnpackedSaturnZip::unpack(&path, temp.path(), &GO).unwrap_err();
        assert!(escape.to_string().contains("not safe"), "{escape}");
        assert!(!temp.path().parent().unwrap().join("game.cue").exists());
        // It promises 100 bytes and unpacks 4096: stopped at what it promised.
        zip(&path, &[("game.cue", b"cue"), ("game.bin", &[7; 4096])]);
        let mut lying = fs::read(&path).unwrap();
        let real = 4096u32.to_le_bytes();
        let sizes: Vec<_> = (0..lying.len() - 4)
            .filter(|&at| lying[at..at + 4] == real)
            .collect();
        assert_eq!(sizes.len(), 2, "local and central header");
        for at in sizes {
            lying[at..at + 4].copy_from_slice(&100u32.to_le_bytes());
        }
        fs::write(&path, lying).unwrap();
        let lie = UnpackedSaturnZip::unpack(&path, temp.path(), &GO).unwrap_err();
        assert!(lie.to_string().contains("member size"), "{lie}");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    /// A drive that goes away part-way: reads start failing.
    struct Lost(std::io::Cursor<Vec<u8>>);
    impl io::Read for Lost {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.0.position() >= 16 {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            let room = buffer.len().min(16);
            self.0.read(&mut buffer[..room])
        }
    }
    impl io::Seek for Lost {
        fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn a_zip_that_cannot_be_read_is_not_called_damaged() {
        let temp = tempfile::tempdir().unwrap();
        // Cancel stops the unpacking and leaves nothing behind.
        let path = temp.path().join("Game.zip");
        zip(&path, &[("game.cue", b"cue")]);
        assert!(UnpackedSaturnZip::unpack(&path, temp.path(), &AtomicBool::new(true)).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        let gone = UnpackedSaturnZip::unpack(&temp.path().join("Gone.zip"), temp.path(), &GO);
        assert_eq!(gone.unwrap_err().to_string(), UNREADABLE);
        // Gone after it was first read.
        let late = explain(
            ZipExtractError::Corrupt("read".into()),
            &temp.path().join("Gone.zip"),
            64,
        );
        assert_eq!(late.to_string(), UNREADABLE);
        let bytes = std::io::Cursor::new(vec![0; 64]);
        assert!(reads_to_its_end(&mut bytes.clone(), 64));
        assert!(!reads_to_its_end(&mut bytes.clone(), 65));
        assert!(!reads_to_its_end(&mut Lost(bytes), 64));
    }
}
