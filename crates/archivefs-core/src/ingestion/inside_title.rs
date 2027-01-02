//! The title a game's own file gives from inside: a WHDLoad install in an
//! Amiga hard-disk image or `.lha` archive names its game, publisher and
//! install version in its `.slave` file.
//!
//! No catalogue lists hard-disk images, and many installs are in none, so what
//! the file says about itself is the evidence there is. It is a title to show and to find artwork with,
//! never a catalogue match: nothing here makes a game verified, renames a
//! file or merges two files. Images are only ever opened for reading.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use sha1::{Digest, Sha1};

use crate::amiga_disk::{self, AmigaDisk, DiskError, FilesystemError};
use crate::amiga_whdload_archive::{self, WhdloadArchiveError};
use crate::identity_source::whdload::slave::{SlaveNames, whdload_slave_names};

/// Where a title read from inside a file came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsideTitleSource {
    /// The WHDLoad slave inside names the game.
    WhdloadSlave,
    /// An older slave names nothing: the volume's own name.
    VolumeName,
}

impl InsideTitleSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WhdloadSlave => "whdload-slave",
            Self::VolumeName => "volume-name",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "whdload-slave" => Some(Self::WhdloadSlave),
            "volume-name" => Some(Self::VolumeName),
            _ => None,
        }
    }
}

/// A game's title as the file itself gives it (owner, 2027-01-01: "distinguish
/// internally identified game titles from exact catalogue-verified
/// releases").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InsideTitle {
    pub title: String,
    /// The publisher line as written inside ("1987 Probe").
    pub publisher: Option<String>,
    /// The install's own version line ("Version 1.2 (20.08.2006)").
    pub install_version: Option<String>,
    pub source: InsideTitleSource,
    /// The install says it is the CD32 edition (its volume or file name).
    pub cd32: bool,
    /// SHA-1 of the slave the title was read from.
    pub slave_sha1: Option<String>,
    /// Size and modification time of the file when it was read: the title
    /// stands only for the file as it was then.
    pub file_key: String,
}

/// The key a title read from inside a file stands on: the file's size and
/// modification time.
pub fn inside_title_file_key(metadata: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}:{}", metadata.len(), metadata.mtime())
}

/// What looking inside one file gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum InsideRead {
    Title(Box<InsideTitle>),
    /// The file was looked through and names no one game inside; why, in
    /// plain words.
    NoTitle(&'static str),
    /// The file could not be read, or not far enough. That says nothing
    /// about what is inside: it is looked at again.
    Unreadable(String),
}

/// How far one hard-disk image is looked into for a WHDLoad install: the top
/// folder and one level below it, a few small `.slave` files, and a fixed
/// number of 512-byte reads. An install keeps its `.slave` at the top, so an
/// ordinary image costs a few dozen reads.
fn limits() -> amiga_disk::PartitionTraversalLimits {
    amiga_disk::PartitionTraversalLimits {
        max_directory_depth: 1,
        max_directory_entries: 2_000,
        max_nodes_visited: 2_000,
        max_slave_candidates: 4,
        max_individual_slave_bytes: 1024 * 1024,
        max_total_slave_bytes: 2 * 1024 * 1024,
        max_block_reads: 12_000,
    }
}

/// Whether a WHDLoad install may be inside a file of this name.
pub(crate) fn may_hold_an_install(path: &Path) -> bool {
    is_image(path) || is_install_archive(path)
}

fn named(path: &Path, endings: &[&str]) -> bool {
    path.extension()
        .is_some_and(|is| endings.iter().any(|ending| is.eq_ignore_ascii_case(ending)))
}

fn is_image(path: &Path) -> bool {
    named(path, &["hdf", "hdfx"])
}

/// A WHDLoad install as it is given out. A catalogue may list these.
pub(crate) fn is_install_archive(path: &Path) -> bool {
    named(path, &["lha", "lzh"])
}

/// Looks inside one Amiga hard-disk image or `.lha` archive for the title its
/// WHDLoad install gives. Read-only and bounded (see [`limits`]); of an
/// archive only the list of its files and its `.slave` files are read.
pub(crate) fn read_inside_title(path: &Path, stop: &AtomicBool) -> InsideRead {
    let key = |path: &Path| std::fs::metadata(path).map(|found| inside_title_file_key(&found));
    let before = match key(path) {
        Ok(before) => before,
        Err(error) => return InsideRead::Unreadable(error.to_string()),
    };
    let found = if is_install_archive(path) {
        match slaves_in_archive(path, stop) {
            Ok(found) => found,
            Err(error) => return InsideRead::Unreadable(error.to_string()),
        }
    } else {
        let disk = match amiga_disk::inspect_amiga_image(path) {
            Ok(disk) => disk,
            // Read, and not an Amiga disk: another computer's .hdf.
            Err(DiskError::NoRdb | DiskError::TooSmall) => {
                return InsideRead::NoTitle("It is not an Amiga hard-disk image.");
            }
            Err(error) => return InsideRead::Unreadable(error.to_string()),
        };
        match slaves_inside(&disk, stop) {
            Ok(found) => found,
            Err(error) => return InsideRead::Unreadable(error.to_string()),
        }
    };
    if key(path).ok().as_ref() != Some(&before) {
        return InsideRead::Unreadable("the file changed while it was read".into());
    }
    // One game's install may hold a slave for each of its editions, and they
    // name the same game.
    let differ = |(names, _): &(SlaveNames, String)| {
        let name = |names: &SlaveNames| {
            names
                .name
                .as_deref()
                .map(|name| plain_line(name).to_lowercase())
        };
        name(names) != name(&found.slaves[0].0)
    };
    if found.slaves.iter().skip(1).any(differ) {
        return InsideRead::NoTitle("It holds several WHDLoad installs, so it names no one game.");
    }
    if let Some(why) = found.not_looked_through {
        return InsideRead::Unreadable(why);
    }
    let Some((names, sha1)) = found.slaves.first() else {
        return InsideRead::NoTitle("It holds no WHDLoad install that could name the game.");
    };
    match title_from(path, names, sha1, found.volume.as_deref(), before) {
        Some(title) => InsideRead::Title(Box::new(title)),
        None => InsideRead::NoTitle("The WHDLoad install inside does not name its game."),
    }
}

/// The WHDLoad slaves in a `.lha` archive.
fn slaves_in_archive(path: &Path, stop: &AtomicBool) -> Result<SlavesFound, WhdloadArchiveError> {
    let limits = limits();
    let members = amiga_whdload_archive::slave_members(
        path,
        ARCHIVE_SLAVES,
        limits.max_individual_slave_bytes,
        stop,
    )?;
    let mut found = SlavesFound::default();
    for bytes in &members {
        found.add(bytes);
    }
    Ok(found)
}

/// More `.slave` files than this are a collection, not one game's install.
const ARCHIVE_SLAVES: usize = 16;

#[derive(Default)]
struct SlavesFound {
    /// The texts of each slave, with its SHA-1.
    slaves: Vec<(SlaveNames, String)>,
    /// The name of the first volume that holds one.
    volume: Option<String>,
    /// Why part of the image was not looked through, if it was not: then a
    /// slave may have been missed.
    not_looked_through: Option<String>,
}

impl SlavesFound {
    /// Adds the slave in `bytes`; `false` when it is none.
    fn add(&mut self, bytes: &[u8]) -> bool {
        let Some(names) = whdload_slave_names(bytes) else {
            return false;
        };
        let sha1 = Sha1::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.slaves.push((names, sha1));
        true
    }
}

/// The WHDLoad slaves inside the first few partitions.
fn slaves_inside(disk: &AmigaDisk, stop: &AtomicBool) -> Result<SlavesFound, FilesystemError> {
    let mut found = SlavesFound::default();
    for partition in disk.rdb.partitions.iter().take(4) {
        let files = match amiga_disk::read_slave_files(disk, partition, &limits(), Some(stop)) {
            Ok(files) => files,
            // Another Amiga filesystem: this reader looks in none of those.
            Err(
                FilesystemError::UnsupportedFilesystem(_)
                | FilesystemError::UnsupportedBlockSize { .. },
            ) => continue,
            Err(error) => return Err(error),
        };
        if found.not_looked_through.is_none() {
            found.not_looked_through = files.not_looked_through;
        }
        for bytes in &files.slaves {
            if found.add(bytes) && found.volume.is_none() {
                found.volume = files.volume_label.clone();
            }
        }
    }
    Ok(found)
}

fn title_from(
    path: &Path,
    names: &SlaveNames,
    slave_sha1: &str,
    volume: Option<&str>,
    file_key: String,
) -> Option<InsideTitle> {
    let line = |text: Option<&str>| text.map(plain_line).filter(|line| !line.is_empty());
    let (title, source) = match line(names.name.as_deref()) {
        Some(name) => (name, InsideTitleSource::WhdloadSlave),
        None => (line(volume)?, InsideTitleSource::VolumeName),
    };
    Some(InsideTitle {
        title,
        publisher: line(names.copyright.as_deref()),
        install_version: names.info.as_deref().and_then(install_version_line),
        source,
        cd32: volume.is_some_and(says_cd32)
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(says_cd32),
        slave_sha1: Some(slave_sha1.to_string()),
        file_key,
    })
}

fn says_cd32(text: &str) -> bool {
    text.to_ascii_lowercase().contains("cd32")
}

/// One line of readable text: control characters become spaces, runs of
/// spaces and dashes used as decoration go.
fn plain_line(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The line of a slave's information text that gives the install version
/// ("Version 1.2 (20.08.2006)", "V1.1 (09-Jul-2006)"), if it has one.
fn install_version_line(info: &str) -> Option<String> {
    info.split(['\n', '\r']).map(plain_line).find_map(|line| {
        let lower = line.to_ascii_lowercase();
        let at = lower.find("version ").or_else(|| {
            lower.match_indices('v').map(|(at, _)| at).find(|&at| {
                (at == 0 || lower.as_bytes()[at - 1] == b' ')
                    && lower.as_bytes().get(at + 1).is_some_and(u8::is_ascii_digit)
            })
        })?;
        let version = line[at..].trim();
        version
            .chars()
            .any(|c| c.is_ascii_digit())
            .then(|| version.to_string())
    })
}

#[cfg(test)]
#[path = "inside_title_tests.rs"]
mod tests;
