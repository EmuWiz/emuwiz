//! Finding where the games of RetroArch playlists went, read only.
//!
//! A playlist entry names a game file. When the file is no longer there (the
//! collection moved to another drive, or a game was renamed) the entry is
//! dead. This module works out, for each dead entry, where its game is now
//! and how sure that is, from what EmuWiz already knows: the rename journals,
//! the library's records of earlier files and their saved checksums. It
//! scans nothing: the only files it looks at are the named candidates.
//!
//! Nothing here writes. The result is a preview (see [`Preview`]); applying
//! the ticked lines is a separate step that keeps every other byte of a list.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub mod apply;
pub mod library;
pub mod logs;
pub mod page;
pub mod session;
#[cfg(test)]
mod tests;

/// Playlists bigger than this are not read.
const MAX_PLAYLIST_BYTES: u64 = 32 * 1024 * 1024;

/// What the library knows about one file it has (or had) a record of.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordedFile {
    pub size: Option<u64>,
    /// Saved checksums of the file's contents (upper case, 8 digits).
    pub crcs: BTreeSet<String>,
    /// A catalogue (DAT) verified what this file is.
    pub catalogued: bool,
}

/// Everything the matching goes by. Built from the journals and the library
/// records, or by hand in tests.
#[derive(Debug, Clone, Default)]
pub struct Evidence {
    /// Where a file that left this path is now, after every rename and move
    /// the journals record ([`library::where_files_went`]).
    pub renamed: BTreeMap<PathBuf, PathBuf>,
    /// The library's records, by the path the file has (or had).
    pub files: BTreeMap<PathBuf, RecordedFile>,
}

/// The ways the files are looked at: injected so tests need no drive.
pub struct Disk<'a> {
    pub exists: &'a dyn Fn(&Path) -> bool,
    pub size_of: &'a dyn Fn(&Path) -> Option<u64>,
}

/// How sure a match is. Ticked by default: all of `Proven` and `Backed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Proof {
    /// A rename journal says where the file went.
    Journal,
    /// The list's saved checksum equals a saved checksum of the file found.
    Checksum,
    /// Same system folder, same name, and the size equals the size the
    /// library recorded for the old file.
    Size,
    /// Same system folder, same name, and a catalogue verified what the file
    /// found is (it does not say the old file had the same contents).
    Catalogue,
}

impl Proof {
    /// Only a saved checksum, a rename journal or a catalogue-verified file of
    /// the same name in the same system's folder is ticked by default; a size
    /// match alone is not, and is never called verified.
    #[must_use]
    pub fn ticked_by_default(self) -> bool {
        !matches!(self, Self::Size)
    }

    /// What the page says of the proof.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Journal => "moved by a rename EmuWiz recorded",
            Self::Checksum => "same file by checksum",
            Self::Size => "same size as recorded (a size match only, not verified)",
            Self::Catalogue => "same name, verified game in this system's folder",
        }
    }
}

/// Why an entry is left exactly as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Left {
    /// A copy EmuWiz made for one launch, in a temporary folder.
    TemporaryCopy,
    /// The file found has a saved checksum that differs from the list's.
    ChecksumDiffers(PathBuf),
    /// Several files fit; none is chosen.
    Several,
    /// The only file of that name lies in another system's folder.
    OtherSystemFolder(PathBuf),
    /// Another entry of the same list would name the same file.
    SameFileAsAnotherEntry(PathBuf),
    /// Nothing known says where it went.
    NoMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Proven(Proof, PathBuf),
    /// Same system folder and name only: shown, not ticked.
    NameOnly(PathBuf),
    Left(Left),
}

impl Kind {
    /// Whether the line is ticked by default. A size match is shown and can be
    /// ticked by hand, never by default (owner 2026-01-01).
    #[must_use]
    pub fn ticked(&self) -> bool {
        matches!(self, Self::Proven(proof, _) if proof.ticked_by_default())
    }

    #[must_use]
    pub fn target(&self) -> Option<&Path> {
        match self {
            Self::Proven(_, to) | Self::NameOnly(to) => Some(to),
            Self::Left(_) => None,
        }
    }
}

/// One dead entry and what is known of where it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub playlist: PathBuf,
    /// The entry's game path as the list has it (without any `#member`).
    pub old: PathBuf,
    /// The `#member` part, when the entry names a file inside an archive.
    pub member: Option<String>,
    pub kind: Kind,
}

/// A playlist as read: its entries' game paths with their saved checksums.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistRead {
    pub path: PathBuf,
    /// SHA-256 of the file's bytes as read: an apply refuses a list that is
    /// not exactly this any more.
    pub sha256: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub file: PathBuf,
    pub member: Option<String>,
    /// The list's saved checksum of the game, when it has a real one.
    pub crc: Option<String>,
}

/// Why a playlist is not read at all (it is left exactly as it is).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unread {
    pub playlist: PathBuf,
    pub why: String,
}

/// Reads one playlist's entries, read only.
pub fn read_playlist(path: &Path) -> Result<PlaylistRead, Unread> {
    let unread = |why: &str| Unread {
        playlist: path.to_path_buf(),
        why: why.to_string(),
    };
    let meta = std::fs::symlink_metadata(path).map_err(|_| unread("it cannot be read"))?;
    if !meta.file_type().is_file() || meta.len() > MAX_PLAYLIST_BYTES {
        return Err(unread("it is not a playlist file of a size EmuWiz reads"));
    }
    let bytes = std::fs::read(path).map_err(|_| unread("it cannot be read"))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| unread(super::retroarch_playlist_relink::NOT_UTF8_REASON))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| unread(super::retroarch_playlist_relink::LEGACY_REASON))?;
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| unread("JSON without an items list"))?;
    let entries = items
        .iter()
        .filter_map(|item| {
            let full = item.get("path")?.as_str()?;
            let (file, member) = match full.split_once('#') {
                Some((file, member)) => (file, Some(member.to_string())),
                None => (full, None),
            };
            if file.is_empty() {
                return None;
            }
            let crc = item.get("crc32").and_then(Value::as_str).and_then(real_crc);
            Some(Entry {
                file: PathBuf::from(file),
                member,
                crc,
            })
        })
        .collect();
    Ok(PlaylistRead {
        path: path.to_path_buf(),
        sha256: sha256_hex(text.as_bytes()),
        entries,
    })
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The checksum RetroArch saved in `crc32` (`"ABCD1234|crc"`), if it is a real one.
fn real_crc(saved: &str) -> Option<String> {
    let digits = saved.split('|').next()?.trim();
    (!digits.is_empty()
        && digits.len() <= 8
        && digits.chars().all(|c| c.is_ascii_hexdigit())
        && digits.chars().any(|c| c != '0'))
    .then(|| format!("{:0>8}", digits.to_ascii_uppercase()))
}

/// Where the file that was at `start` is now, as the journals record it.
fn follow(evidence: &Evidence, start: &Path) -> PathBuf {
    evidence
        .renamed
        .get(start)
        .map_or_else(|| start.to_path_buf(), Clone::clone)
}

fn folder_name(path: &Path) -> Option<&std::ffi::OsStr> {
    path.parent()?.file_name()
}

/// The library's files by file name, for the entries' names only.
fn names_wanted(
    evidence: &Evidence,
    wanted: &BTreeSet<OsString>,
) -> BTreeMap<OsString, Vec<PathBuf>> {
    let mut by_name: BTreeMap<OsString, Vec<PathBuf>> = BTreeMap::new();
    for path in evidence.files.keys() {
        if let Some(name) = path.file_name()
            && wanted.contains(name)
        {
            by_name
                .entry(name.to_os_string())
                .or_default()
                .push(path.clone());
        }
    }
    by_name
}

/// Whether `dir` has a component named like `old_dir`'s own name (ignoring case).
fn lies_in_a_folder_named_like(dir: &Path, old_dir: &Path) -> bool {
    let Some(wanted) = old_dir
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
    else {
        return false;
    };
    dir.components()
        .any(|part| part.as_os_str().to_string_lossy().to_lowercase() == wanted)
}

/// For each old folder the entries lie in, the folder their games are in now:
/// chosen only where many entries agree (at least three, and at least twice
/// as many as any other folder).
fn folder_map(
    dead: &[(&PlaylistRead, &Entry)],
    by_name: &BTreeMap<OsString, Vec<PathBuf>>,
    disk: &Disk<'_>,
) -> BTreeMap<PathBuf, PathBuf> {
    let mut votes: BTreeMap<PathBuf, BTreeMap<PathBuf, usize>> = BTreeMap::new();
    for (_, entry) in dead {
        let (Some(old_dir), Some(name)) = (entry.file.parent(), entry.file.file_name()) else {
            continue;
        };
        let mut seen = BTreeSet::new();
        for candidate in by_name.get(name).into_iter().flatten() {
            let Some(dir) = candidate.parent() else {
                continue;
            };
            // Only a folder of the same system: one that is, or lies inside,
            // a folder named as the old one was. The games of a SNES list are
            // not followed into the NES folder because the names agree.
            if !lies_in_a_folder_named_like(dir, old_dir) {
                continue;
            }
            if seen.insert(dir.to_path_buf()) && (disk.exists)(candidate) {
                *votes
                    .entry(old_dir.to_path_buf())
                    .or_default()
                    .entry(dir.to_path_buf())
                    .or_default() += 1;
            }
        }
    }
    let mut map = BTreeMap::new();
    for (old_dir, candidates) in votes {
        let mut ranked: Vec<(&PathBuf, &usize)> = candidates.iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let best = ranked[0];
        let second = ranked.get(1).map_or(0, |other| *other.1);
        if *best.1 >= 3 && *best.1 >= 2 * second {
            map.insert(old_dir, best.0.clone());
        }
    }
    map
}

/// The per-list result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preview {
    pub lines: Vec<Line>,
    /// Lists that are not read, with why.
    pub unread: Vec<Unread>,
    /// The folder mapping the matching derived (old folder, folder now).
    pub folders: BTreeMap<PathBuf, PathBuf>,
    /// Entries whose file is there: nothing to do.
    pub fine: usize,
}

/// Works out where each dead entry's game went.
pub fn preview(lists: &[PlaylistRead], evidence: &Evidence, disk: &Disk<'_>) -> Preview {
    let mut out = Preview::default();
    let mut dead: Vec<(&PlaylistRead, &Entry)> = Vec::new();
    let mut working: BTreeSet<(&Path, &Path)> = BTreeSet::new();
    for list in lists {
        for entry in &list.entries {
            if (disk.exists)(&entry.file) {
                out.fine += 1;
                working.insert((&list.path, &entry.file));
            } else {
                dead.push((list, entry));
            }
        }
    }
    let wanted: BTreeSet<OsString> = dead
        .iter()
        .filter_map(|(_, entry)| entry.file.file_name().map(OsString::from))
        .collect();
    let by_name = names_wanted(evidence, &wanted);
    let map = folder_map(&dead, &by_name, disk);
    for (list, entry) in &dead {
        let kind = classify(entry, evidence, &by_name, &map, disk);
        out.lines.push(Line {
            playlist: list.path.clone(),
            old: entry.file.clone(),
            member: entry.member.clone(),
            kind,
        });
    }
    two_entries_one_file(&mut out.lines, &working);
    out.folders = map;
    out
}

fn classify(
    entry: &Entry,
    evidence: &Evidence,
    by_name: &BTreeMap<OsString, Vec<PathBuf>>,
    map: &BTreeMap<PathBuf, PathBuf>,
    disk: &Disk<'_>,
) -> Kind {
    let old = &entry.file;
    if old.starts_with("/tmp") || old.starts_with("/var/tmp") {
        return Kind::Left(Left::TemporaryCopy);
    }
    // 1. A journal says where it went.
    let moved = follow(evidence, old);
    if moved != *old && (disk.exists)(&moved) {
        return Kind::Proven(Proof::Journal, moved);
    }
    let (Some(old_dir), Some(name)) = (old.parent(), old.file_name()) else {
        return Kind::Left(Left::NoMatch);
    };
    let recorded_old = evidence.files.get(old);
    let existing: Vec<&PathBuf> = by_name
        .get(name)
        .into_iter()
        .flatten()
        .filter(|path| **path != *old && (disk.exists)(path))
        .collect();
    // 2. The same system's folder, where the old folder's games went.
    let mapped = map.get(old_dir).map(|dir| dir.join(name)).or_else(|| {
        // A single file of that name in a folder of the same name as the old
        // one is the same system's folder, though too few entries agree.
        let mut same_folder = existing
            .iter()
            .filter(|path| folder_name(path) == old_dir.file_name());
        let first = same_folder.next()?;
        same_folder.next().is_none().then(|| (*first).clone())
    });
    if let Some(candidate) = mapped {
        let candidate = follow(evidence, &candidate);
        if (disk.exists)(&candidate) {
            let now = evidence.files.get(&candidate);
            if let (Some(saved), Some(now)) = (&entry.crc, now)
                && !now.crcs.is_empty()
            {
                return if now.crcs.contains(saved) {
                    Kind::Proven(Proof::Checksum, candidate)
                } else {
                    Kind::Left(Left::ChecksumDiffers(candidate))
                };
            }
            let then = recorded_old.and_then(|record| record.size);
            if then.is_some() && then == (disk.size_of)(&candidate) {
                return Kind::Proven(Proof::Size, candidate);
            }
            if now.is_some_and(|record| record.catalogued) {
                return Kind::Proven(Proof::Catalogue, candidate);
            }
            return Kind::NameOnly(candidate);
        }
    }
    // 3. The saved checksum names exactly one file, wherever it is.
    if let Some(saved) = &entry.crc {
        let same: Vec<&PathBuf> = evidence
            .files
            .iter()
            .filter(|(path, record)| record.crcs.contains(saved) && (disk.exists)(path))
            .map(|(path, _)| path)
            .collect();
        match same.as_slice() {
            [one] => return Kind::Proven(Proof::Checksum, (*one).clone()),
            [] => {}
            _ => return Kind::Left(Left::Several),
        }
    }
    // 4. Only a file of that name in another folder: said, not used.
    match existing.as_slice() {
        [] => Kind::Left(Left::NoMatch),
        [one] => Kind::Left(Left::OtherSystemFolder((*one).clone())),
        _ => Kind::Left(Left::Several),
    }
}

/// Entries of one list that would end up naming one file are not ticked: the
/// list would then show that game twice. That is where an entry of the same
/// list that works (`working`: list, file) already names the file, or where
/// another dead one is sent to it.
fn two_entries_one_file(lines: &mut [Line], working: &BTreeSet<(&Path, &Path)>) {
    let mut first: BTreeMap<(PathBuf, PathBuf), usize> = BTreeMap::new();
    let mut clashes: Vec<(usize, PathBuf)> = Vec::new();
    for (number, line) in lines.iter().enumerate() {
        let Some(to) = line.kind.target() else {
            continue;
        };
        if working.contains(&(line.playlist.as_path(), to)) {
            clashes.push((number, to.to_path_buf()));
        }
        let key = (line.playlist.clone(), to.to_path_buf());
        match first.get(&key) {
            Some(&earlier) => {
                clashes.push((earlier, to.to_path_buf()));
                clashes.push((number, to.to_path_buf()));
            }
            None => {
                first.insert(key, number);
            }
        }
    }
    for (number, to) in clashes {
        lines[number].kind = Kind::Left(Left::SameFileAsAnotherEntry(to));
    }
}

/// Counts of a preview by kind, per list and in all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counts {
    pub journal: usize,
    pub checksum: usize,
    pub size: usize,
    pub catalogue: usize,
    pub name_only: usize,
    pub temporary: usize,
    pub checksum_differs: usize,
    pub several: usize,
    pub other_system_folder: usize,
    pub same_file_twice: usize,
    pub no_match: usize,
}

impl Counts {
    fn add(&mut self, kind: &Kind) {
        match kind {
            Kind::Proven(Proof::Journal, _) => self.journal += 1,
            Kind::Proven(Proof::Checksum, _) => self.checksum += 1,
            Kind::Proven(Proof::Size, _) => self.size += 1,
            Kind::Proven(Proof::Catalogue, _) => self.catalogue += 1,
            Kind::NameOnly(_) => self.name_only += 1,
            Kind::Left(Left::TemporaryCopy) => self.temporary += 1,
            Kind::Left(Left::ChecksumDiffers(_)) => self.checksum_differs += 1,
            Kind::Left(Left::Several) => self.several += 1,
            Kind::Left(Left::OtherSystemFolder(_)) => self.other_system_folder += 1,
            Kind::Left(Left::SameFileAsAnotherEntry(_)) => self.same_file_twice += 1,
            Kind::Left(Left::NoMatch) => self.no_match += 1,
        }
    }

    /// Lines ticked by default.
    #[must_use]
    pub fn ticked(&self) -> usize {
        self.journal + self.checksum + self.catalogue
    }

    #[must_use]
    pub fn all(&self) -> usize {
        self.ticked()
            + self.size
            + self.name_only
            + self.temporary
            + self.checksum_differs
            + self.several
            + self.other_system_folder
            + self.same_file_twice
            + self.no_match
    }
}

impl Preview {
    /// Counts per playlist, in path order.
    #[must_use]
    pub fn by_list(&self) -> BTreeMap<PathBuf, Counts> {
        let mut out: BTreeMap<PathBuf, Counts> = BTreeMap::new();
        for line in &self.lines {
            out.entry(line.playlist.clone())
                .or_default()
                .add(&line.kind);
        }
        out
    }

    #[must_use]
    pub fn total(&self) -> Counts {
        let mut all = Counts::default();
        for line in &self.lines {
            all.add(&line.kind);
        }
        all
    }

    /// The ticked moves of one playlist, old game path to new: what an apply
    /// would write into that list (a line left in another list is not used).
    #[must_use]
    pub fn ticked_moves_for(&self, playlist: &Path) -> BTreeMap<PathBuf, PathBuf> {
        self.chosen_moves_for(playlist, &BTreeSet::from([Proof::Size]))
    }

    /// [`Self::ticked_moves_for`] with whole tiers of proof unticked.
    #[must_use]
    pub fn chosen_moves_for(
        &self,
        playlist: &Path,
        unticked: &BTreeSet<Proof>,
    ) -> BTreeMap<PathBuf, PathBuf> {
        self.lines
            .iter()
            .filter(|line| {
                line.playlist == playlist
                    && match &line.kind {
                        Kind::Proven(proof, _) => !unticked.contains(proof),
                        _ => false,
                    }
            })
            .filter_map(|line| Some((line.old.clone(), line.kind.target()?.to_path_buf())))
            .collect()
    }
}
