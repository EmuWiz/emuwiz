//! What reading a CHD disc once gave, kept so an unchanged disc is not decoded
//! again by the next catalogue, the next pass or the next start.
//!
//! This is a cache and nothing else. Only the CHD audit reads it
//! ([`super::chd_track_audit`]); it is never identity evidence, never counted,
//! never offered to a rename. It is one file beside the audit's other hash
//! cache (never inside the library, so the library schema is unchanged and an
//! older EmuWiz simply does not know the file). Losing it costs a re-read.
//!
//! A line is trusted exactly as far as the audit's other hash caches trust a
//! file fingerprint: path, size, modification time, device, inode and change
//! time all equal, and the same derivation version. A file replaced by another
//! of the same size whose times were also put back keeps its path, size and
//! modification time but not its inode or change time; where a file system
//! synthesises those (some network mounts) the exposure is the same as for
//! every other cache here, not a new one.
//!
//! Writers: a save re-reads the file, merges, drops lines for files that are
//! gone, writes a temporary file and renames it over the cache, so two
//! passes (or the window and the command line) never leave half a file. A
//! damaged line is skipped and its disc is read again; nothing is shown.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::chd_redump::ObservedTrack;
use crate::identity_source::hashing::{FileFingerprint, LocalHashes};

/// Raised whenever the way the hashes are derived changes (a new file form, a
/// fix to one): every older line is then read again, never trusted.
pub const DERIVATION_VERSION: u32 = 2;

/// One disc as read: the `.chd` file's own hashes, every track, and the whole
/// disc as one image.
pub type DiscRead = (LocalHashes, Vec<ObservedTrack>, Option<String>);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Line {
    version: u32,
    container: LocalHashes,
    tracks: Vec<ObservedTrack>,
    whole_disc_sha1: Option<String>,
}

/// The cache of one audit run. Cheap to build when disabled.
#[derive(Debug, Default)]
pub struct ChdEvidenceCache {
    file: Option<PathBuf>,
    lines: BTreeMap<PathBuf, Line>,
    /// Discs whose kept line no longer holds: not taken back from the file.
    dropped: std::collections::BTreeSet<PathBuf>,
    changed: bool,
}

impl ChdEvidenceCache {
    /// No cache: every disc is read.
    pub fn disabled() -> Self {
        Self::default()
    }

    /// The cache kept in `file`, read now. An unreadable file or line is an
    /// empty cache or a skipped line.
    pub fn at(file: PathBuf) -> Self {
        let lines = read_lines(&file);
        Self {
            file: Some(file),
            lines,
            dropped: Default::default(),
            changed: false,
        }
    }

    /// What was kept for `path`, when the file is still the one that was
    /// read ([`FileFingerprint::observe`] equals the recorded one).
    pub fn lookup(&self, path: &Path) -> Option<DiscRead> {
        let line = self.lines.get(path)?;
        let now = FileFingerprint::observe(path)?;
        (line.version == DERIVATION_VERSION && line.container.fingerprint == now).then(|| {
            (
                line.container.clone(),
                line.tracks.clone(),
                line.whole_disc_sha1.clone(),
            )
        })
    }

    /// Keeps a complete read.
    pub fn insert(&mut self, read: &DiscRead) {
        if self.file.is_none() {
            return;
        }
        let (container, tracks, whole) = read;
        self.dropped.remove(&container.fingerprint.path);
        self.lines.insert(
            container.fingerprint.path.clone(),
            Line {
                version: DERIVATION_VERSION,
                container: container.clone(),
                tracks: tracks.clone(),
                whole_disc_sha1: whole.clone(),
            },
        );
        self.changed = true;
    }

    /// Forgets what was kept for `path`: a read on purpose did not get it.
    pub fn remove(&mut self, path: &Path) {
        if self.file.is_none() {
            return;
        }
        self.lines.remove(path);
        self.dropped.insert(path.to_path_buf());
        self.changed = true;
    }

    /// Writes what changed: merged with what another writer saved meanwhile,
    /// without lines for files that are gone, replacing the file whole.
    pub fn save(&mut self) {
        let Some(file) = self.file.clone() else {
            return;
        };
        if !self.changed {
            return;
        }
        let mut merged = read_lines(&file);
        for path in &self.dropped {
            merged.remove(path);
        }
        for (path, line) in &self.lines {
            merged.insert(path.clone(), line.clone());
        }
        merged.retain(|path, _| path.exists());
        let mut text = String::new();
        for line in merged.values() {
            if let Ok(json) = serde_json::to_string(line) {
                text.push_str(&json);
                text.push('\n');
            }
        }
        if write_whole(&file, &text).is_ok() {
            self.lines = merged;
            self.dropped.clear();
            self.changed = false;
        }
    }
}

fn read_lines(file: &Path) -> BTreeMap<PathBuf, Line> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return BTreeMap::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .map(|line| (line.container.fingerprint.path.clone(), line))
        .collect()
}

fn write_whole(file: &Path, text: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = file.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let temporary = parent.join(name);
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut out = options.open(&temporary)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        std::fs::rename(&temporary, file)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chd_redump::{SubchannelState, TrackHashes};

    fn disc_of(path: &Path) -> DiscRead {
        let fingerprint = FileFingerprint::observe(path).unwrap();
        (
            LocalHashes {
                fingerprint,
                crc32: "00000000".into(),
                md5: "11".repeat(16),
                sha1: "22".repeat(20),
                bytes_hashed: 4,
            },
            vec![ObservedTrack {
                number: 1,
                track_type: "MODE1_RAW".into(),
                mode: "MODE1_RAW".into(),
                form: None,
                frames: 2,
                pregap: Some(0),
                subchannel: SubchannelState::Absent,
                hashes: Some(TrackHashes::default()),
                file_sha1s: vec!["33".repeat(20)],
                unsupported_reason: None,
            }],
            Some("44".repeat(20)),
        )
    }

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let disc = dir.path().join("Example Disc.chd");
        std::fs::write(&disc, b"abcd").unwrap();
        let cache = dir.path().join("cache").join("chd.jsonl");
        (dir, disc, cache)
    }

    #[test]
    fn an_unchanged_disc_is_found_again_by_the_next_run() {
        let (_dir, disc, file) = setup();
        let mut first = ChdEvidenceCache::at(file.clone());
        assert!(first.lookup(&disc).is_none());
        first.insert(&disc_of(&disc));
        first.save();
        let second = ChdEvidenceCache::at(file);
        assert_eq!(second.lookup(&disc), Some(disc_of(&disc)));
    }

    #[test]
    fn a_changed_size_time_or_replaced_file_is_read_again() {
        let (dir, disc, file) = setup();
        let mut cache = ChdEvidenceCache::at(file);
        cache.insert(&disc_of(&disc));
        // Another size.
        std::fs::write(&disc, b"abcdef").unwrap();
        assert!(cache.lookup(&disc).is_none(), "size");
        // The same size again is not the same file (change time moved).
        cache.insert(&disc_of(&disc));
        assert!(cache.lookup(&disc).is_some());
        let file_time = std::fs::OpenOptions::new().write(true).open(&disc).unwrap();
        file_time
            .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(5))
            .unwrap();
        drop(file_time);
        assert!(cache.lookup(&disc).is_none(), "modification time");
        // A new file under the same name has another inode.
        cache.insert(&disc_of(&disc));
        let other = dir.path().join("other.chd");
        std::fs::write(&other, b"abcdef").unwrap();
        std::fs::rename(&other, &disc).unwrap();
        assert!(cache.lookup(&disc).is_none(), "replaced file");
    }

    #[test]
    fn a_new_derivation_version_is_read_again() {
        let (_dir, disc, file) = setup();
        let mut cache = ChdEvidenceCache::at(file);
        cache.insert(&disc_of(&disc));
        assert!(cache.lookup(&disc).is_some());
        cache.lines.get_mut(&disc).unwrap().version = DERIVATION_VERSION + 1;
        assert!(cache.lookup(&disc).is_none());
    }

    #[test]
    fn a_damaged_line_is_skipped_and_lines_for_gone_files_are_dropped_on_save() {
        let (dir, disc, file) = setup();
        let gone = dir.path().join("Gone.chd");
        std::fs::write(&gone, b"abcd").unwrap();
        let mut cache = ChdEvidenceCache::at(file.clone());
        cache.insert(&disc_of(&disc));
        cache.insert(&disc_of(&gone));
        cache.save();
        std::fs::remove_file(&gone).unwrap();
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"version\":1,\"half a line\n");
        std::fs::write(&file, text).unwrap();
        let mut again = ChdEvidenceCache::at(file.clone());
        assert!(again.lookup(&disc).is_some());
        again.insert(&disc_of(&disc));
        again.save();
        let kept = std::fs::read_to_string(&file).unwrap();
        assert_eq!(kept.lines().count(), 1, "{kept}");
        assert!(!kept.contains("Gone.chd"));
    }

    #[test]
    fn two_writers_do_not_lose_each_others_lines() {
        let (dir, disc, file) = setup();
        let other = dir.path().join("Other.chd");
        std::fs::write(&other, b"wxyz").unwrap();
        let mut one = ChdEvidenceCache::at(file.clone());
        let mut two = ChdEvidenceCache::at(file.clone());
        one.insert(&disc_of(&disc));
        two.insert(&disc_of(&other));
        one.save();
        two.save();
        let both = ChdEvidenceCache::at(file);
        assert!(both.lookup(&disc).is_some() && both.lookup(&other).is_some());
    }

    #[test]
    fn a_disabled_cache_keeps_nothing() {
        let (_dir, disc, _) = setup();
        let mut cache = ChdEvidenceCache::disabled();
        cache.insert(&disc_of(&disc));
        cache.save();
        assert!(cache.lookup(&disc).is_none());
    }
}
