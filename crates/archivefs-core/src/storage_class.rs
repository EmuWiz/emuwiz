//! One answer to "may EmuWiz read this game now, and as what kind of work?"
//!
//! Before this, each place asked [`crate::identity_source::hashing::is_remote`],
//! which is true for every FUSE path. A Ratarmount collection whose archives
//! sit on this computer's own drives was then "network or archive-mounted
//! storage" to a check of many games, while background identification (which
//! asked [`ArchiveMounts::readable`]) read it: the same game was skipped on
//! one page and read on another (owner r9 Saturn report). This module is the
//! single classification both use.
//!
//! It also resolves a link placed in a game folder: a link that leads, with no
//! loop and within a bounded depth, to a regular file on local storage or in a
//! local archive collection is read through its target; one that leads into
//! remote storage stays remote (and names the target); one that leads to a
//! folder, a device or nowhere is unsupported, and says why. Resolving never
//! opens the target and never looks inside remote storage (it reuses the
//! scanner's [`crate::scan_links::LinkResolver`]).
use std::path::{Component, Path, PathBuf};

use crate::dat::archive_mounts::ArchiveMounts;

/// Where a game is, for the purpose of reading it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageClass {
    /// A local filesystem: read like any other game.
    LocalDisk,
    /// Inside an archive mount (Ratarmount and the like) whose archives are
    /// on local storage and which answered its quick look: local work that
    /// costs a little more than a plain file.
    LocalArchiveMount,
    /// Network storage, or FUSE that is not proven local: read only when the
    /// person asks.
    Remote,
    /// An archive mount that did not answer its quick look: not read now.
    NotAnswering,
}

impl StorageClass {
    /// Whether a check of many games reads it by itself (the person's
    /// standing setting decides for local archive collections).
    pub fn read_by_itself(&self, local_archives: bool) -> bool {
        match self {
            Self::LocalDisk => true,
            Self::LocalArchiveMount => local_archives,
            Self::Remote | Self::NotAnswering => false,
        }
    }
}

/// The class of `path`. `mounts` should have been probed
/// ([`ArchiveMounts::probe`]); an unprobed archive mount counts as not
/// answering. Looks at `path`'s own metadata only when it is outside every
/// archive mount (as `is_remote` always did).
pub fn classify(path: &Path, mounts: &ArchiveMounts) -> StorageClass {
    if mounts.covers(path) {
        if mounts.readable(path) {
            return StorageClass::LocalArchiveMount;
        }
        return if mounts.answered(path) == Some(true) {
            // Answering, but its archives are not proven local.
            StorageClass::Remote
        } else {
            StorageClass::NotAnswering
        };
    }
    if crate::identity_source::hashing::is_remote(path) {
        StorageClass::Remote
    } else {
        StorageClass::LocalDisk
    }
}

/// What a game's library path leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// Not a link, or a game folder below a linked folder: the path itself.
    Itself,
    /// A link to a regular file, or one below a linked folder, read through `target` as `class`.
    File {
        target: PathBuf,
        class: StorageClass,
    },
    /// A link EmuWiz does not follow, with the reason in plain words.
    Unsupported(String),
}

/// Follows game links for one check of many games. The link-following itself
/// is [`crate::scan_links::LinkResolver`], the one the scanner and launching
/// use: one path component at a time, a bounded number of links, and never
/// into FUSE or network storage that has not been cleared. Here only local
/// archive collections that answered their quick look are cleared, so a link
/// into any other remote mount is classed remote without a look at it.
pub struct Links {
    resolver: crate::scan_links::LinkResolver,
}

impl Links {
    pub fn new(mounts: &ArchiveMounts) -> Self {
        let mut resolver = crate::scan_links::LinkResolver::live(None);
        for point in mounts.readable_points() {
            resolver.trust_mount_of(point);
        }
        Self { resolver }
    }

    /// Resolves `path` when it is a link or lies below a linked folder (reads
    /// only the metadata of `path` and of the folders above it otherwise).
    pub fn resolve(&mut self, path: &Path, mounts: &ArchiveMounts) -> Resolved {
        if let Some(folder) = crate::scan_links::linked_folder_above(path) {
            return self.below(path, &folder, mounts);
        }
        let Ok(first) = std::fs::symlink_metadata(path) else {
            return Resolved::Itself;
        };
        if !first.file_type().is_symlink() {
            return Resolved::Itself;
        }
        match self.resolver.resolve(path) {
            Ok(found) if found.metadata.is_file() => {
                if let Some(why) = crate::scan_links::read_refused(&found.target) {
                    return Resolved::Unsupported(format!(
                        "A link into {why} ({}), which is never read",
                        found.target.display()
                    ));
                }
                Resolved::File {
                    class: classify(&found.target, mounts),
                    target: found.target,
                }
            }
            Ok(found) => {
                let what = if found.metadata.is_dir() {
                    "a folder"
                } else {
                    "a device or other special file"
                };
                Resolved::Unsupported(format!(
                    "A link to {what} ({}), not to a game file",
                    found.target.display()
                ))
            }
            Err(cause) => not_followed(written_target(path), &cause),
        }
    }

    /// A game below the linked folder `folder`, by its real place. A game that
    /// is a folder itself is no file to read: it stays what it is.
    fn below(&mut self, path: &Path, folder: &Path, mounts: &ArchiveMounts) -> Resolved {
        if let Err(cause) = self.resolver.resolve(folder) {
            let rest = path.strip_prefix(folder).unwrap_or(Path::new(""));
            return not_followed(written_target(folder).join(rest), &cause);
        }
        let found = self
            .resolver
            .resolve_path(path)
            .and_then(|real| Some((std::fs::symlink_metadata(&real).ok()?, real)));
        let Some((metadata, real)) = found else {
            return Resolved::Unsupported(format!(
                "It cannot be reached through the linked folder {}",
                folder.display()
            ));
        };
        if let Some(why) = crate::scan_links::read_refused(&real) {
            return Resolved::Unsupported(format!(
                "A linked folder into {why} ({}), which is never read",
                real.display()
            ));
        }
        if metadata.is_dir() {
            return Resolved::Itself;
        }
        if !metadata.is_file() {
            return Resolved::Unsupported(format!(
                "A device or other special file ({}), not a game file",
                real.display()
            ));
        }
        Resolved::File {
            class: classify(&real, mounts),
            target: real,
        }
    }
}

/// What a link that could not be followed to `target` counts as.
fn not_followed(target: PathBuf, cause: &crate::scan_links::BrokenLinkCause) -> Resolved {
    use crate::scan_links::BrokenLinkCause;
    let class = match cause {
        BrokenLinkCause::NotChecked { .. } => StorageClass::Remote,
        BrokenLinkCause::StorageUnavailable { .. } => StorageClass::NotAnswering,
        _ => {
            return Resolved::Unsupported(format!(
                "A link that cannot be followed: {} ({})",
                cause.label(),
                target.display()
            ));
        }
    };
    Resolved::File { target, class }
}

/// Where the link at `path` points as written, made absolute without asking
/// the filesystem: names the target of a link that was not followed.
fn written_target(path: &Path) -> PathBuf {
    let Ok(stored) = std::fs::read_link(path) else {
        return path.to_path_buf();
    };
    let joined = path.parent().unwrap_or(Path::new("/")).join(stored);
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> ArchiveMounts {
        ArchiveMounts::default()
    }

    #[test]
    fn a_plain_file_is_itself_and_local() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("game.zip");
        std::fs::write(&game, b"x").unwrap();
        assert_eq!(
            Links::new(&none()).resolve(&game, &none()),
            Resolved::Itself
        );
        assert_eq!(classify(&game, &none()), StorageClass::LocalDisk);
    }

    #[test]
    fn a_link_to_a_local_file_is_read_through_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let target = elsewhere.join("game.zip");
        std::fs::write(&target, b"x").unwrap();
        let link = dir.path().join("game.zip");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A chain of two links, the second relative.
        let second = dir.path().join("again.zip");
        std::os::unix::fs::symlink("game.zip", &second).unwrap();
        for path in [&link, &second] {
            assert_eq!(
                Links::new(&none()).resolve(path, &none()),
                Resolved::File {
                    target: target.clone(),
                    class: StorageClass::LocalDisk
                }
            );
        }
    }

    #[test]
    fn loops_folders_and_missing_targets_are_unsupported_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.zip");
        let b = dir.path().join("b.zip");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let Resolved::Unsupported(why) = Links::new(&none()).resolve(&a, &none()) else {
            panic!("a loop is not followed");
        };
        assert!(why.contains("back through itself"), "{why}");
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let to_folder = dir.path().join("f.zip");
        std::os::unix::fs::symlink(&folder, &to_folder).unwrap();
        let Resolved::Unsupported(why) = Links::new(&none()).resolve(&to_folder, &none()) else {
            panic!("a link to a folder is not a game file");
        };
        assert!(why.contains("a folder"), "{why}");
        let gone = dir.path().join("gone.zip");
        std::os::unix::fs::symlink(dir.path().join("nothing"), &gone).unwrap();
        let Resolved::Unsupported(why) = Links::new(&none()).resolve(&gone, &none()) else {
            panic!("a dangling link is not followed");
        };
        assert!(why.contains("not there"), "{why}");
    }

    /// A link into network storage is classed remote, names its target and
    /// looks at nothing there (the resolver refuses an uncleared remote
    /// mount before touching it; the path need not even exist).
    #[test]
    fn a_link_into_remote_storage_stays_remote_and_names_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let point = dir.path().join("remote");
        let target = point.join("Collection").join("game.zip");
        let link = dir.path().join("game.zip");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let table = format!(
            "36 25 0:44 / {} rw,relatime - fuse.rclone remote: rw\n",
            point.display()
        );
        let mut links = Links {
            resolver: crate::scan_links::LinkResolver::with_table(&table, None),
        };
        assert_eq!(
            links.resolve(&link, &none()),
            Resolved::File {
                target,
                class: StorageClass::Remote
            }
        );
    }

    /// The same for a game below a linked folder: nothing behind the link is
    /// looked at.
    #[test]
    fn a_linked_folder_into_remote_storage_is_not_looked_into() {
        let dir = tempfile::tempdir().unwrap();
        let point = dir.path().join("remote");
        std::os::unix::fs::symlink(point.join("Collection"), dir.path().join("system")).unwrap();
        let table = format!(
            "36 25 0:44 / {} rw,relatime - fuse.rclone remote: rw\n",
            point.display()
        );
        let mut links = Links {
            resolver: crate::scan_links::LinkResolver::with_table(&table, None),
        };
        assert_eq!(
            links.resolve(&dir.path().join("system/game.zip"), &none()),
            Resolved::File {
                target: point.join("Collection/game.zip"),
                class: StorageClass::Remote
            }
        );
    }

    #[test]
    fn local_archive_collections_are_read_by_the_setting() {
        assert!(StorageClass::LocalDisk.read_by_itself(false));
        assert!(StorageClass::LocalArchiveMount.read_by_itself(true));
        assert!(!StorageClass::LocalArchiveMount.read_by_itself(false));
        assert!(!StorageClass::Remote.read_by_itself(true));
        assert!(!StorageClass::NotAnswering.read_by_itself(true));
    }
}
