//! Which system a check of games was cut off in, for the next start.
//!
//! Owner, 2027-01-02: "Resume outstanding work automatically when background
//! identification is enabled." What a check has read is in the library, but
//! nothing said which system it had been on: after a restart the automatic
//! pass counts every game first and then begins where it expects the most
//! names, which can be any other system.
//!
//! One line beside the library, written when a check has saved a block and
//! has more to read, and removed when the system is done or a person stops it.
//! Closing EmuWiz and a crash leave it. A start that takes it up removes it
//! first, so a game that brings EmuWiz down is not gone back to again and
//! again. It is a hint about what comes first and never
//! evidence: a missing, old or unreadable one means nothing was cut off.
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Older than this it says nothing about what the person is doing now.
const TOO_OLD: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const LONGEST: u64 = 200;

fn place(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push(".unfinished-check");
    PathBuf::from(name)
}

/// The check of `platform` waits for other work: should EmuWiz end before it
/// goes on, the next start takes it up.
pub fn note(database: &Path, platform: &str) {
    if let Err(error) = write(database, platform) {
        log::warn!("which system is being checked was not noted: {error}");
    }
}

fn write(database: &Path, platform: &str) -> std::io::Result<()> {
    use std::io::Write;
    let place = place(database);
    let folder = place.parent().ok_or(std::io::ErrorKind::NotFound)?;
    // Put in place whole: never half a name, and never through a link.
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    writeln!(file, "{platform}")?;
    file.persist(&place)?;
    Ok(())
}

/// The system that was being checked when EmuWiz last ended, if any.
pub fn cut_off(database: &Path) -> Option<&'static str> {
    let place = place(database);
    let seen = std::fs::symlink_metadata(&place).ok()?;
    if !seen.is_file() || seen.len() > LONGEST || seen.modified().ok()?.elapsed().ok()? > TOO_OLD {
        return None;
    }
    crate::canonical_platform_for_alias(std::fs::read_to_string(&place).ok()?.trim())
}

/// Nothing is left to take up again.
pub fn forget(database: &Path) {
    let place = place(database);
    if let Err(error) = std::fs::remove_file(&place)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("the note of an unfinished check was not removed: {error}");
    }
}

/// One system of a running check. The note goes when this does, unless
/// EmuWiz is closing; a process that is killed does not get here.
pub(super) struct Underway<'a> {
    database: &'a Path,
    platform: &'a str,
    noted: bool,
}

impl<'a> Underway<'a> {
    pub(super) fn new(database: &'a Path, platform: &'a str) -> Self {
        Self {
            database,
            platform,
            noted: false,
        }
    }

    /// A block was saved, and games are left.
    pub(super) fn more_to_come(&mut self) {
        if self.noted {
            return;
        }
        self.noted = true;
        note(self.database, self.platform);
    }
}

impl Drop for Underway<'_> {
    fn drop(&mut self) {
        if self.noted && !super::reaudit::closing() {
            forget(self.database);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_recent_whole_note_about_a_known_system_counts() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        assert_eq!(cut_off(&database), None);
        write(&database, "ZX Spectrum").unwrap();
        assert_eq!(cut_off(&database), Some("ZX Spectrum"));

        write(&database, "No Such System").unwrap();
        assert_eq!(cut_off(&database), None);
        std::fs::write(place(&database), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(cut_off(&database), None);
        std::fs::write(place(&database), "ZX Spectrum\n".repeat(100)).unwrap();
        assert_eq!(cut_off(&database), None);

        write(&database, "ZX Spectrum").unwrap();
        let old = std::time::SystemTime::now() - TOO_OLD - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(place(&database))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(cut_off(&database), None);

        forget(&database);
        forget(&database);
        assert!(!place(&database).exists());
    }

    #[test]
    fn a_link_in_its_place_is_neither_read_nor_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("library.sqlite3");
        let other = dir.path().join("other");
        std::fs::write(&other, "ZX Spectrum").unwrap();
        std::os::unix::fs::symlink(&other, place(&database)).unwrap();
        assert_eq!(cut_off(&database), None);
        write(&database, "NES").unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "ZX Spectrum");
        assert_eq!(cut_off(&database), Some("NES"));
    }
}
