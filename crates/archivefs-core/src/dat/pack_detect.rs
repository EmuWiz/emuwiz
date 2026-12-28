//! Finds catalogue packs the person has just downloaded by hand.
//!
//! TOSEC and No-Intro only publish their packs as browser downloads, so the
//! most EmuWiz can do is notice the ZIP and carry on from there. A ZIP is
//! identified by what is inside it (its directory, never a file name):
//!
//! - a TOSEC release pack holds many `.dat` files under a `TOSEC/` folder;
//! - a No-Intro pack holds many `.dat` files under a `No-Intro/` folder.
//!
//! Redump is never touched here: a ZIP of Redump DATs is not recognised (the
//! libretro mirror's Redump lists are fetched by the automatic catalogue run,
//! [`crate::dat::auto_catalogues`]; redump.org itself is never fetched). Detection reads only the
//! ZIP directory of top-level `.zip` files, opens nothing it does not need,
//! and changes nothing.
use crate::dat::tosec_release_pack::PersistedTosecPack;
use crate::zip_open::{NameReader, ZipNames};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// A pack needs at least this many catalogues to count as a pack and not as
/// a stray ZIP that happens to hold a DAT.
const MIN_PACK_DATS: usize = 50;
/// Largest ZIP looked into. Larger files are skipped, never opened.
const MAX_ZIP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Most ZIPs looked into in one folder.
const MAX_ZIPS: usize = 64;
/// The time all the ZIPs of the folder together may take.
const DETECT_TIME: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedPackKind {
    Tosec,
    NoIntro,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedPack {
    pub path: PathBuf,
    pub kind: DetectedPackKind,
    pub dat_count: usize,
    /// The file names of its catalogues, without their folders.
    pub dat_names: BTreeSet<String>,
    /// Size and modification time make a stable "have I seen this one" key
    /// without reading the file again.
    pub size_bytes: u64,
    pub modified_unix_seconds: u64,
}

impl DetectedPack {
    /// Whether every one of its catalogues is in `pack`, by file name; the
    /// names carry the release.
    pub fn is_in(&self, pack: &PersistedTosecPack) -> bool {
        let have: BTreeSet<&str> = pack
            .dats
            .iter()
            .filter_map(|dat| dat.relative_path.file_name()?.to_str())
            .collect();
        !self.dat_names.is_empty() && self.dat_names.iter().all(|name| have.contains(&**name))
    }

    pub fn seen_key(&self) -> String {
        format!(
            "{}|{}|{}",
            self.path.display(),
            self.size_bytes,
            self.modified_unix_seconds
        )
    }
}

/// Classifies a ZIP from its entry names alone.
pub fn classify_entries<'a>(
    names: impl IntoIterator<Item = &'a str>,
) -> Option<(DetectedPackKind, usize)> {
    let (mut tosec, mut no_intro) = (0_usize, 0_usize);
    for name in names {
        let lower = name.to_ascii_lowercase();
        if !lower.ends_with(".dat") {
            continue;
        }
        let mut parts = lower.split('/').filter(|part| !part.is_empty());
        let first = parts.next().unwrap_or("");
        // A release has `TOSEC`, `TOSEC-ISO` and `TOSEC-PIX` side by side.
        let tosec_folder = first
            .strip_prefix("tosec")
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()));
        if tosec_folder {
            tosec += 1;
        } else if first == "no-intro" {
            no_intro += 1;
        }
    }
    if tosec >= MIN_PACK_DATS && tosec >= no_intro {
        Some((DetectedPackKind::Tosec, tosec))
    } else if no_intro >= MIN_PACK_DATS {
        Some((DetectedPackKind::NoIntro, no_intro))
    } else {
        None
    }
}

/// Looks at the top-level `.zip` files of `folder` (for example Downloads)
/// and returns the ones that are catalogue packs, newest first.
pub fn detect_packs(folder: &Path) -> Vec<DetectedPack> {
    let Ok(read) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let reader = NameReader::new(DETECT_TIME, std::sync::Arc::default());
    let mut found = Vec::new();
    for entry in read.flatten().take(4096) {
        if found.len() >= MAX_ZIPS {
            break;
        }
        let path = entry.path();
        let is_zip = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
        let Ok(meta) = entry.metadata() else { continue };
        if !is_zip || !meta.is_file() || meta.len() > MAX_ZIP_BYTES || meta.len() < 1024 * 1024 {
            continue;
        }
        // Only the end of the file is read: most ZIPs here are no pack.
        let ZipNames::Listed(names) = reader.names(&path) else {
            continue;
        };
        if names.len() > 100_000 {
            continue;
        }
        let Some((kind, dat_count)) = classify_entries(names.iter().map(String::as_str)) else {
            continue;
        };
        let modified_unix_seconds = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        found.push(DetectedPack {
            path,
            kind,
            dat_count,
            dat_names: names
                .iter()
                .filter(|name| name.to_ascii_lowercase().ends_with(".dat"))
                .filter_map(|name| name.rsplit('/').next())
                .map(str::to_string)
                .collect(),
            size_bytes: meta.len(),
            modified_unix_seconds,
        });
    }
    found.sort_by_key(|pack| std::cmp::Reverse(pack.modified_unix_seconds));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn names(prefix: &str, count: usize) -> Vec<String> {
        (0..count)
            .map(|n| format!("{prefix}/Sys {n}/Sys {n}.dat"))
            .collect()
    }

    #[test]
    fn packs_are_told_apart_by_their_contents_not_their_names() {
        let tosec = names("TOSEC", 60);
        let no_intro = names("No-Intro", 60);
        assert_eq!(
            classify_entries(tosec.iter().map(String::as_str)),
            Some((DetectedPackKind::Tosec, 60))
        );
        assert_eq!(
            classify_entries(no_intro.iter().map(String::as_str)),
            Some((DetectedPackKind::NoIntro, 60))
        );
        // Every part of a release is counted, not only its largest folder.
        let mut release = names("TOSEC", 60);
        release.extend(names("TOSEC-ISO", 30));
        release.extend(names("TOSEC-PIX", 13));
        release.extend(names("Tosecond", 9));
        assert_eq!(
            classify_entries(release.iter().map(String::as_str)),
            Some((DetectedPackKind::Tosec, 103))
        );
        // Redump-looking, too small, or not a pack at all.
        let redump = names("Redump", 80);
        assert_eq!(classify_entries(redump.iter().map(String::as_str)), None);
        let few = names("TOSEC", 3);
        assert_eq!(classify_entries(few.iter().map(String::as_str)), None);
        assert_eq!(classify_entries(["notes.txt", "TOSEC/readme.txt"]), None);
    }

    #[test]
    fn a_folder_scan_finds_the_pack_zip_whatever_it_is_called() {
        let temp = tempfile::tempdir().unwrap();
        let zip_path = temp.path().join("download (3).zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        // Stored with padding so the file clears the minimum-size filter.
        for name in names("TOSEC", 55) {
            writer
                .start_file(
                    name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(&vec![b'x'; 24 * 1024]).unwrap();
        }
        writer.finish().unwrap();
        let other = temp.path().join("TOSEC-pack-lookalike.zip");
        std::fs::write(&other, vec![0_u8; 2 * 1024 * 1024]).unwrap();
        let found = detect_packs(temp.path());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].kind, DetectedPackKind::Tosec);
        assert_eq!(found[0].dat_count, 55);
        assert_eq!(found[0].path, zip_path);
    }
}
