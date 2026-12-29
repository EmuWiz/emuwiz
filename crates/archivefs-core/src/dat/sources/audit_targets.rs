//! Which files an audit verifies.
//!
//! Historically an audit walked the whole scan folder and hashed every regular
//! file in it. A real GBA library folder held ~27,000 files of which ~3,700
//! were games; the rest was artwork and PDF manuals, so verification read
//! tens of gigabytes of non-game files and took hours.
//!
//! Two layers fix that, neither special-cased to a platform or a file type
//! the platform "owns":
//!
//! 1. **Support files are never candidates** in the games-only walk
//!    ([`AuditTargets::FolderWalkGamesOnly`]). It skips files the
//!    ingestion layer already classifies as known non-game support material
//!    ([`crate::ingestion::discovery::is_known_non_game_extension`]: images,
//!    manuals, metadata sidecars, video/audio extras). That list is
//!    conservative by construction - it never contains an extension with game
//!    meaning (`md` is deliberately absent). A file passed *directly* as the
//!    scan target is always audited: that is an explicit choice.
//! 2. **A platform audit verifies the catalogue's game units.** When the
//!    caller supplies catalogue rows for the platform, the target set is those
//!    rows' files - not whatever else happens to sit beside them. A catalogued
//!    CUE or GDI contributes its descriptor *and* the track files it
//!    references (the DAT hashes the tracks), resolved by the existing CUE/GDI
//!    resolvers. A catalogued archive or CHD is one target; archive members
//!    are still enumerated by the archive pass. A catalogue row whose file is
//!    gone is counted as unavailable, never silently dropped.
//!
//! Unknown files are not discarded from health reporting - they are simply a
//! different concept from verification targets, and remain visible through
//! Library Files Check.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Where an audit's candidate files came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditPopulationBasis {
    /// A folder walk. Whether known support files were hashed is told by
    /// `support_files_skipped` (zero for the legacy full walk).
    #[default]
    FolderWalk,
    /// Exactly the catalogue's game units for the platform.
    Catalogue,
}

/// How the audit's candidate population was chosen, for honest reporting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct AuditPopulation {
    pub basis: AuditPopulationBasis,
    /// Catalogue rows that contributed a file to verify.
    pub catalogue_rows: usize,
    /// Catalogue rows whose file was not on disk. They are not verified and are
    /// reported as unavailable, never as "no match".
    pub catalogue_rows_unavailable: usize,
    /// CUE/GDI track files added because a catalogued descriptor names them.
    pub companion_files: usize,
    /// Known support files (artwork, manuals, metadata) the games-only walk did
    /// not hash. Zero for the legacy full walk and in catalogue mode.
    pub support_files_skipped: usize,
    /// Files on network or archive-mounted storage that were not read
    /// ([`RemoteFiles`]). Neither failed nor unmatched: simply not checked.
    pub remote_skipped: usize,
    /// What checking them can read ([`read_volume`]).
    pub remote_skipped_bytes: u64,
}

/// Whether an audit reads files on storage that cannot show a replaced file
/// ([`crate::identity_source::hashing::storage_is_weak`]): network shares,
/// Ratarmount and other FUSE mounts, where reading many games can mean a
/// large download. Skipped unless the person asked for exactly those reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RemoteFiles {
    #[default]
    Skip,
    /// Only these, which the person confirmed or chose one by one.
    Only(BTreeSet<PathBuf>),
    /// All of them, if they are exactly as many files and bytes as the
    /// person confirmed. Otherwise none, and the new count is reported.
    Confirmed(RemoteCount),
    /// All of them: one game the person chose.
    Read,
}

impl RemoteFiles {
    /// Whether `path` may be read.
    pub fn allows(&self, path: &Path) -> bool {
        match self {
            Self::Read => true,
            Self::Only(paths) if paths.contains(path) => true,
            Self::Skip | Self::Only(_) | Self::Confirmed(_) => {
                !crate::identity_source::hashing::is_remote(path)
            }
        }
    }

    /// Whether the disc sheet `path` may be opened to find its tracks.
    fn opens(&self, path: &Path) -> bool {
        matches!(self, Self::Confirmed(_)) || self.allows(path)
    }
}

/// How many bytes one check of a file of `len` bytes can read. An archive is
/// read as a file and again for its members, and a file or member with a
/// removable header once more without it.
pub fn read_volume(path: &Path, len: u64) -> u64 {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    len.saturating_mul(match extension.as_str() {
        "zip" | "7z" | "rar" | "lha" | "lzh" => 3,
        "nes" | "unh" | "fds" | "lnx" | "lyx" | "a78" => 2,
        _ => 1,
    })
}

/// The bytes of remote storage checking the game `path` reads, its disc
/// tracks included; `None` when it reads none. A remote disc sheet is opened
/// for its tracks only with `open_remote`.
pub fn remote_cost(path: &Path, open_remote: bool) -> Option<u64> {
    use crate::identity_source::hashing::is_remote;
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |m| read_volume(path, m.len()));
    let own = is_remote(path);
    let tracks: Vec<PathBuf> = if own && !open_remote {
        Vec::new()
    } else {
        crate::catalogue_reconciliation::descriptor_companions(path)
            .map(|(_, files)| files)
            .unwrap_or_default()
            .into_iter()
            .filter(|file| is_remote(file))
            .collect()
    };
    let read: u64 = tracks.iter().map(|file| size(file)).sum();
    (own || !tracks.is_empty()).then(|| read + if own { size(path) } else { 0 })
}

/// Games on network or archive-mounted storage, and how many bytes checking
/// them can read ([`read_volume`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RemoteCount {
    pub games: usize,
    pub bytes: u64,
}

impl RemoteCount {
    pub fn add(&mut self, bytes: u64) {
        self.games += 1;
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// The size as shown to a person.
    pub fn size_text(&self) -> String {
        const MIB: f64 = (1u64 << 20) as f64;
        let mib = self.bytes as f64 / MIB;
        if mib >= 1024.0 {
            format!("{:.2} GiB", mib / 1024.0)
        } else if mib >= 1.0 {
            format!("{mib:.1} MiB")
        } else {
            format!("{} bytes", self.bytes)
        }
    }
}

/// The catalogue-derived verification targets for one platform.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueAuditTargets {
    /// Sorted, de-duplicated physical files to verify.
    pub files: Vec<PathBuf>,
    pub catalogue_rows: usize,
    pub catalogue_rows_unavailable: usize,
    pub companion_files: usize,
    /// Which of `files` on remote storage are read.
    pub remote: RemoteFiles,
}

/// What an audit run verifies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AuditTargets {
    /// Every regular file under the scan folder. This is the long-standing
    /// behaviour and stays the default for callers that account for
    /// ancillary files themselves (the repair report counts artwork and
    /// manuals as "ignored ancillary" and needs to see them).
    #[default]
    FolderWalk,
    /// As [`Self::FolderWalk`], but known support files (artwork, manuals,
    /// metadata, video/audio extras) are counted and not hashed. Verification
    /// paths that only care about games choose this.
    FolderWalkGamesOnly,
    /// As [`Self::FolderWalkGamesOnly`], reading files on network and
    /// archive-mounted storage too. Only after the person confirmed how many
    /// files and how much data that is.
    FolderWalkGamesOnlyWithRemote(RemoteCount),
    /// Verify exactly these catalogue game units.
    Catalogue(CatalogueAuditTargets),
}

/// Builds the target set from catalogue row paths. Only rows inside
/// `scan_root` count (the whole folder, or exactly the file when `scan_root`
/// is a file). Reads at most the CUE/GDI descriptors; no game content, and
/// nothing on remote storage ([`RemoteFiles::Skip`]).
pub fn catalogue_audit_targets(
    row_paths: impl IntoIterator<Item = PathBuf>,
    scan_root: &Path,
) -> CatalogueAuditTargets {
    catalogue_audit_targets_with(row_paths, scan_root, RemoteFiles::Skip)
}

/// [`catalogue_audit_targets`], reading what `remote` allows.
pub fn catalogue_audit_targets_with(
    row_paths: impl IntoIterator<Item = PathBuf>,
    scan_root: &Path,
    remote: RemoteFiles,
) -> CatalogueAuditTargets {
    catalogue_audit_targets_following(row_paths, scan_root, remote, &BTreeSet::new())
}

/// [`catalogue_audit_targets_with`], also taking the game links in `links`:
/// rows that are links a check has already followed to a game file it may
/// read (see `crate::storage_class::Links`). Any other link is still not a
/// target.
pub fn catalogue_audit_targets_following(
    row_paths: impl IntoIterator<Item = PathBuf>,
    scan_root: &Path,
    remote: RemoteFiles,
    links: &BTreeSet<PathBuf>,
) -> CatalogueAuditTargets {
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut rows = 0usize;
    let mut unavailable = 0usize;
    let mut companions: BTreeSet<PathBuf> = BTreeSet::new();
    // Two catalogue rows for one path are one game unit on disk.
    let row_paths: BTreeSet<PathBuf> = row_paths.into_iter().collect();
    for path in row_paths {
        if !path.starts_with(scan_root) {
            continue;
        }
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(own) if own.file_type().is_symlink() && links.contains(&path) => {
                std::fs::metadata(&path)
            }
            own => own,
        };
        match metadata {
            Ok(metadata) if metadata.is_file() => {
                rows += 1;
                // A remote descriptor is not opened either: that is a read.
                if remote.opens(&path)
                    && let Some((_, referenced)) =
                        crate::catalogue_reconciliation::descriptor_companions(&path)
                {
                    for companion in referenced {
                        if std::fs::symlink_metadata(&companion).is_ok_and(|m| m.is_file()) {
                            companions.insert(companion);
                        }
                    }
                }
                files.insert(path);
            }
            // Gone, or no longer readable: not verifiable, and said so.
            Err(_) => unavailable += 1,
            // A directory or other object is not a loose verification target
            // (arcade sets and similar keep their own folder-walk audit).
            Ok(_) => {}
        }
    }
    let companion_files = companions.difference(&files).count();
    files.extend(companions);
    CatalogueAuditTargets {
        files: files.into_iter().collect(),
        catalogue_rows: rows,
        catalogue_rows_unavailable: unavailable,
        companion_files,
        remote,
    }
}

/// Whether the folder walk should skip `path` as a known support file.
pub(crate) fn is_support_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            crate::ingestion::discovery::is_known_non_game_extension(
                &extension.to_ascii_lowercase(),
            )
        })
}

#[cfg(test)]
mod tests;
