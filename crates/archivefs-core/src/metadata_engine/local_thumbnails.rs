//! Thumbnails that the libretro front end already keeps on this machine.
//!
//! The front end stores box art, in-game snaps, title screens and logos as
//! `<thumbnails>/<system folder>/Named_<Kind>/<catalogue name>.png`, the same
//! names the libretro thumbnail server uses. A game EmuWiz has verified
//! against a catalogue therefore has an exact key into those folders, and the
//! pictures are used where they are: nothing is copied, downloaded again or
//! written, and the front end's own files and settings are never changed.
//!
//! Only a verified catalogue name is looked up, never a title, a file name or
//! a playlist label, so a picture found here is never evidence about which
//! game a file is. A picture that vanishes is simply not offered any more.

use super::assets::{accepted_extension, max_bytes};
use super::engine::KnownFacts;
use super::evidence::GameEvidence;
use super::providers::libretro_thumbnails::{KINDS, system_folder, thumbnail_name};
use crate::emulator_environment::retroarch::{
    PathPurpose, ResolutionState, RetroArchEnvironmentReport,
};
use crate::metadata_aggregation::AssetKind;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Names read from one thumbnail root, at most. A folder larger than this
/// is read only up to it, and says so.
const MAX_INDEXED_NAMES: usize = 400_000;

/// One picture found for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalThumbnail {
    pub kind: AssetKind,
    pub path: PathBuf,
    /// Where it came from, in plain words, for the artwork's provenance.
    pub detail: String,
}

/// The thumbnail folders found on this machine, indexed by file name once so
/// a whole library can be matched without touching the disk per game.
#[derive(Debug, Default, Clone)]
pub struct LocalThumbnails {
    roots: Vec<PathBuf>,
    /// (root index, system folder, kind) -> file stems present.
    names: BTreeMap<(usize, String, AssetKind), HashSet<String>>,
    /// True when a root held more names than were read.
    pub truncated: bool,
}

/// The thumbnail folders the front end's own settings name, for every
/// installation the existing environment discovery found (native, AppImage,
/// Flatpak). An unset folder means the front end's default, `thumbnails`
/// beside its settings file.
pub fn thumbnail_roots(report: &RetroArchEnvironmentReport) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for profile in &report.profiles {
        for finding in &profile.paths {
            if finding.purpose != PathPurpose::Thumbnails {
                continue;
            }
            let root = match finding.resolution {
                ResolutionState::ConfiguredResolved => finding
                    .resolved_path
                    .as_ref()
                    .filter(|path| !path.lossy)
                    .map(|path| PathBuf::from(&path.display)),
                ResolutionState::RuntimeDefaultUnknown if !profile.config_directory.path.lossy => {
                    Some(PathBuf::from(&profile.config_directory.path.display).join("thumbnails"))
                }
                _ => None,
            };
            if let Some(root) = root
                && !roots.contains(&root)
            {
                roots.push(root);
            }
        }
    }
    roots
}

impl LocalThumbnails {
    /// The thumbnail folders of every installation the existing environment
    /// discovery finds for this user, indexed. Read-only; when discovery
    /// fails there are simply no local thumbnails.
    pub fn discover() -> Self {
        Self::discover_where(|_| true).0
    }

    /// [`Self::discover`] with only the folders `take` accepts. The flag says
    /// whether one was left out.
    pub fn discover_where(take: impl Fn(&Path) -> bool) -> (Self, bool) {
        use crate::emulator_environment::HostReadOnlyFilesystem;
        use crate::emulator_environment::retroarch::{
            DiscoveryEnvironment, discover_retroarch_environment,
        };
        let environment = DiscoveryEnvironment::from_process_environment();
        match discover_retroarch_environment(&HostReadOnlyFilesystem, &environment) {
            Ok(report) => {
                let all = thumbnail_roots(&report);
                let taken: Vec<PathBuf> = all.iter().filter(|root| take(root)).cloned().collect();
                (Self::index(&taken), taken.len() < all.len())
            }
            Err(error) => {
                log::debug!("local thumbnails: no thumbnail folders found: {error}");
                (Self::default(), false)
            }
        }
    }

    /// What the engine must not fetch for this game because the picture is
    /// already on this computer. Only a verified catalogue name counts.
    pub fn known_for(&self, evidence: &GameEvidence) -> KnownFacts {
        let (Some(platform), Some(verified)) =
            (evidence.platform.as_deref(), evidence.verified.as_ref())
        else {
            return KnownFacts::default();
        };
        KnownFacts {
            fields: BTreeSet::new(),
            assets: known_assets(&self.find(platform, std::slice::from_ref(&verified.name))),
        }
    }

    /// Reads the file names under each root's system folders. Folders that
    /// are missing or unreadable are skipped; nothing is opened or changed.
    pub fn index(roots: &[PathBuf]) -> Self {
        let mut found = Self::default();
        for root in roots {
            let Ok(systems) = std::fs::read_dir(root) else {
                continue;
            };
            let root_index = found.roots.len();
            found.roots.push(root.clone());
            let mut read = 0usize;
            'systems: for system in systems.flatten() {
                let Ok(kind_of_entry) = system.file_type() else {
                    continue;
                };
                // Entries are followed only as real folders: a link inside
                // the thumbnail folder could point anywhere.
                if !kind_of_entry.is_dir() {
                    continue;
                }
                let Some(system_name) = system.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                for (kind, folder) in KINDS {
                    let Ok(files) = std::fs::read_dir(system.path().join(folder)) else {
                        continue;
                    };
                    let set = found
                        .names
                        .entry((root_index, system_name.clone(), *kind))
                        .or_default();
                    for file in files.flatten() {
                        if read >= MAX_INDEXED_NAMES {
                            found.truncated = true;
                            break 'systems;
                        }
                        read += 1;
                        if let Some(stem) = file
                            .file_name()
                            .to_str()
                            .and_then(|name| name.strip_suffix(".png"))
                        {
                            set.insert(stem.to_string());
                        }
                    }
                }
            }
        }
        found
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The pictures for a game on `platform` (EmuWiz's platform id) whose
    /// verified catalogue names are `verified_names`. One picture per kind,
    /// from the first root and the first name that has it. Each file is
    /// checked to be a real file, within the size limit, and a PNG by its
    /// first bytes, at the moment it is offered.
    pub fn find(&self, platform: &str, verified_names: &[String]) -> Vec<LocalThumbnail> {
        let Some(system) = system_folder(platform) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (kind, folder) in KINDS {
            'kind: for (root_index, root) in self.roots.iter().enumerate() {
                let Some(names) = self.names.get(&(root_index, system.to_string(), *kind)) else {
                    continue;
                };
                for name in verified_names {
                    let name = thumbnail_name(name.trim());
                    if name.is_empty() || !names.contains(&name) {
                        continue;
                    }
                    let kind_folder = root.join(system).join(folder);
                    let path = kind_folder.join(format!("{name}.png"));
                    if let Some(path) = usable_picture(&path, &kind_folder, *kind) {
                        out.push(LocalThumbnail {
                            kind: *kind,
                            path,
                            detail: format!(
                                "Thumbnail already on this computer ({system}, {folder}), matched by the verified catalogue name"
                            ),
                        });
                        break 'kind;
                    }
                }
            }
        }
        out
    }
}

/// The kinds of artwork in `found`, for [`super::engine::KnownFacts`]: a
/// picture already on this computer is never downloaded again.
pub fn known_assets(found: &[LocalThumbnail]) -> BTreeSet<AssetKind> {
    found.iter().map(|thumbnail| thumbnail.kind).collect()
}

/// The file to show for `path`, if it is a usable picture. The thumbnail
/// sets name regional variants with links to another picture in the same
/// folder; such a link is followed only when its target is a regular file in
/// that same folder, and the target itself is returned, so nothing outside
/// the folder is ever read and a later change of the link is not followed.
fn usable_picture(path: &Path, kind_folder: &Path, kind: AssetKind) -> Option<PathBuf> {
    let link = std::fs::symlink_metadata(path).ok()?;
    let path = if link.file_type().is_symlink() {
        let folder = std::fs::canonicalize(kind_folder).ok()?;
        let target = std::fs::canonicalize(path).ok()?;
        if target.parent() != Some(folder.as_path()) {
            return None;
        }
        target
    } else {
        path.to_path_buf()
    };
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() == 0 || metadata.len() > max_bytes(kind) {
        return None;
    }
    let mut head = [0u8; 16];
    let read = std::fs::File::open(&path).ok()?.read(&mut head).ok()?;
    (accepted_extension(kind, &head[..read]) == Some("png")).then_some(path)
}

#[cfg(test)]
#[path = "local_thumbnails_tests.rs"]
mod tests;
