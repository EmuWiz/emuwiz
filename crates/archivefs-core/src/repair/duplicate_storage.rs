//! Where a duplicate candidate's bytes actually live.
//!
//! A same-looking file inside a FUSE mount (an archive view, or remote content
//! presented as a folder) is not a second local copy: reading it may download
//! it, and it can disappear without warning. This module tells local storage,
//! network shares, virtual mounts, symlinks and hard links apart, from the
//! kernel mount table and `lstat` only. A path on a virtual mount is classified
//! from the mount table alone, without touching that mount. Anything that
//! cannot be proven is `Unknown`, which is never read in bulk, never a keeper
//! and never moved.

use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::catalogue_health::unescape_mount_field;

/// Storage classes, strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StorageClass {
    /// A disk filesystem of this computer.
    Local,
    /// A network share or a pooled filesystem: usable, never preferred to a
    /// local copy.
    Network,
    /// A FUSE mount: an archive view or remote content. Not a real local copy.
    Virtual,
    /// Not provable.
    Unknown,
}

impl StorageClass {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "on this computer",
            Self::Network => "on a network share",
            Self::Virtual => "in a mounted archive or remote folder",
            Self::Unknown => "on storage EmuWiz cannot identify",
        }
    }
    /// Read in a bulk duplicate check, offered as a keeper or moved.
    pub fn is_comparable(self) -> bool {
        matches!(self, Self::Local | Self::Network)
    }
}

/// `lstat` facts about one candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStorage {
    pub class: StorageClass,
    pub device: u64,
    pub inode: u64,
    /// Names this file has on its filesystem; above 1 it is hard-linked.
    pub links: u64,
    pub size_bytes: u64,
    /// Disk blocks actually allocated.
    pub allocated_bytes: u64,
}

impl FileStorage {
    pub fn object(&self) -> (u64, u64) {
        (self.device, self.inode)
    }
}

/// Why a path is not a comparable regular file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageRefusal {
    Virtual,
    Unknown,
    Symlink,
    NotRegular,
    Unreadable(String),
}

impl std::fmt::Display for StorageRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Virtual => {
                f.write_str("is in a mounted archive or remote folder, so it was not read")
            }
            Self::Unknown => f.write_str("is on storage that could not be identified"),
            Self::Symlink => f.write_str("is a symlink, not a regular file"),
            Self::NotRegular => f.write_str("is not a regular file"),
            Self::Unreadable(detail) => write!(f, "could not be read: {detail}"),
        }
    }
}

#[derive(Debug, Clone)]
struct Mount {
    point: PathBuf,
    device: u64,
    fstype: String,
    id: u64,
    parent: u64,
    /// Its parent is not in the table: where the walk starts.
    top: bool,
}

/// The kernel mount table, read once per check.
#[derive(Debug, Clone, Default)]
pub struct StorageMap {
    /// In mount order: for equal mount points the last one is on top.
    mounts: Vec<Mount>,
}

const LOCAL_TYPES: &[&str] = &[
    "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "f2fs", "jfs", "reiserfs", "bcachefs", "nilfs2",
    "vfat", "msdos", "exfat", "ntfs", "ntfs3", "fuseblk", "hfs", "hfsplus", "apfs", "tmpfs",
    "ramfs", "overlay", "iso9660", "udf", "squashfs", "erofs",
];
/// Never a FUSE type: a pool (mergerfs) may hold remote branches, or show a
/// local file under a second name.
const NETWORK_TYPES: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "ceph",
    "9p",
    "virtiofs",
    "afs",
    "glusterfs",
];
/// Filesystems whose files do not report the mount's own device number.
const PER_FILE_DEVICE_TYPES: &[&str] = &["btrfs", "overlay", "zfs", "bcachefs"];

impl StorageMap {
    /// An unreadable mount table proves nothing, so everything is `Unknown`.
    pub fn load() -> Self {
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|table| Self::from_mountinfo(&table))
            .unwrap_or_default()
    }

    pub fn from_mountinfo(table: &str) -> Self {
        let mut mounts: Vec<Mount> = Vec::new();
        for line in table.lines() {
            let Some((before, after)) = line.split_once(" - ") else {
                continue;
            };
            let fields: Vec<&str> = before.split(' ').collect();
            let Some(fstype) = after.split(' ').next() else {
                continue;
            };
            if fields.len() < 5 {
                continue;
            }
            let Some((major, minor)) = fields[2].split_once(':') else {
                continue;
            };
            let (Ok(major), Ok(minor)) = (major.parse(), minor.parse()) else {
                continue;
            };
            let (Ok(id), Ok(parent)) = (fields[0].parse(), fields[1].parse()) else {
                continue;
            };
            let point = unescape_mount_field(fields[4]);
            mounts.push(Mount {
                point: PathBuf::from(std::ffi::OsStr::from_bytes(&point)),
                device: libc::makedev(major, minor),
                fstype: fstype.to_string(),
                id,
                parent,
                top: false,
            });
        }
        let ids: std::collections::BTreeSet<u64> = mounts.iter().map(|mount| mount.id).collect();
        for mount in &mut mounts {
            mount.top = mount.parent == mount.id || !ids.contains(&mount.parent);
        }
        Self { mounts }
    }

    /// The device number of the mount at `point`.
    pub(crate) fn device_of_mount(&self, point: &Path) -> Option<u64> {
        self.mount_of(point).map(|mount| mount.device)
    }

    /// The mount a path is on, by name alone: from the root down, as the kernel
    /// walks, so a mount covered by a later one above it is never reached.
    fn mount_of(&self, path: &Path) -> Option<&Mount> {
        let on_path: Vec<&Mount> = self
            .mounts
            .iter()
            .rev()
            .filter(|mount| path.starts_with(&mount.point))
            .collect();
        let next = |current: Option<&Mount>| {
            on_path
                .iter()
                .copied()
                .filter(|mount| match current {
                    Some(current) => mount.parent == current.id && mount.id != current.id,
                    None => mount.top,
                })
                .min_by_key(|mount| mount.point.components().count())
        };
        let mut found = next(None)?;
        for _ in 0..on_path.len() {
            let Some(deeper) = next(Some(found)) else {
                break;
            };
            found = deeper;
        }
        Some(found)
    }

    pub fn mount_points(&self) -> impl Iterator<Item = &Path> {
        self.mounts.iter().map(|mount| mount.point.as_path())
    }

    /// Where the mount a path is on is mounted, by name alone.
    pub fn mount_point_of(&self, path: &Path) -> Option<&Path> {
        self.mount_of(path).map(|mount| mount.point.as_path())
    }

    /// The storage class of a path, by name alone: nothing is opened.
    pub fn class_of(&self, path: &Path) -> StorageClass {
        match self.mount_of(path) {
            None => StorageClass::Unknown,
            Some(mount) => {
                let kind = mount.fstype.as_str();
                if LOCAL_TYPES.contains(&kind) {
                    StorageClass::Local
                } else if NETWORK_TYPES.contains(&kind) {
                    StorageClass::Network
                } else if kind == "fuse" || kind.starts_with("fuse.") {
                    StorageClass::Virtual
                } else {
                    StorageClass::Unknown
                }
            }
        }
    }

    /// Whether the mount may show a file of another local disk under a second
    /// path: a pool or a bind filesystem. Archive and cloud mounts do not.
    pub(super) fn may_show_local_files(&self, path: &Path) -> bool {
        self.mount_of(path).is_none_or(|mount| {
            [
                "merger", "union", "mhdd", "bind", "gluster", "overlay", "snapraid",
            ]
            .iter()
            .any(|kind| mount.fstype.contains(kind))
        })
    }

    /// Facts about one regular file on comparable storage. A virtual mount is
    /// refused from its name, before any filesystem call reaches it.
    pub fn observe(&self, path: &Path) -> Result<FileStorage, StorageRefusal> {
        match self.class_of(path) {
            StorageClass::Virtual => return Err(StorageRefusal::Virtual),
            StorageClass::Unknown => return Err(StorageRefusal::Unknown),
            StorageClass::Local | StorageClass::Network => {}
        }
        let metadata = std::fs::symlink_metadata(path)
            .map_err(|error| StorageRefusal::Unreadable(error.to_string()))?;
        if metadata.file_type().is_symlink() {
            return Err(StorageRefusal::Symlink);
        }
        if !metadata.is_file() {
            return Err(StorageRefusal::NotRegular);
        }
        let mount = self.mount_of(path).ok_or(StorageRefusal::Unknown)?;
        // A linked parent folder leads onto another filesystem than the name
        // says: the name then proves nothing.
        if metadata.dev() != mount.device && !PER_FILE_DEVICE_TYPES.contains(&mount.fstype.as_str())
        {
            return Err(StorageRefusal::Unknown);
        }
        Ok(FileStorage {
            class: self.class_of(path),
            device: metadata.dev(),
            inode: metadata.ino(),
            links: metadata.nlink(),
            size_bytes: metadata.len(),
            allocated_bytes: metadata.blocks().saturating_mul(512),
        })
    }
}

/// The recheck made immediately before a duplicate may be moved: the kept copy
/// must be there now, be a separate real file, and be on storage at least as
/// dependable as the copy being moved. A local copy is never given up for a
/// remote or virtual one.
pub fn check_keeper_before_move(
    map: &StorageMap,
    keeper: &Path,
    redundant: &Path,
) -> Result<(), String> {
    let kept = map.observe(keeper).map_err(|refusal| {
        format!(
            "the copy to keep, '{}', {refusal}; nothing may be moved in its favour",
            keeper.display()
        )
    })?;
    let moved = map
        .observe(redundant)
        .map_err(|refusal| format!("'{}' {refusal}", redundant.display()))?;
    if kept.object() == moved.object() {
        return Err(format!(
            "'{}' and the copy to keep are the same file on disk (a hard link)",
            redundant.display()
        ));
    }
    if kept.class > moved.class {
        return Err(format!(
            "the copy to keep is {} but '{}' is {}; EmuWiz never gives up the more dependable copy",
            kept.class.label(),
            redundant.display(),
            moved.class.label()
        ));
    }
    Ok(())
}

/// Space the extra copies occupy that would be free if they were all gone.
/// Each disk object counts once, and one with a name outside `paths` (another
/// hard link) counts nothing: removing these names would not free it.
pub fn physically_recoverable<'a>(files: impl IntoIterator<Item = &'a FileStorage>) -> u64 {
    let files: Vec<&FileStorage> = files.into_iter().collect();
    let objects: BTreeSet<(u64, u64)> = files.iter().map(|file| file.object()).collect();
    objects
        .into_iter()
        .filter_map(|object| {
            let mut names = files.iter().filter(|file| file.object() == object);
            let first = names.next()?;
            let held = 1 + names.count() as u64;
            (held >= first.links).then_some(first.allocated_bytes)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
21 1 8:2 / / rw - ext4 /dev/sda2 rw
36 21 8:49 / /mnt/usb rw - ext4 /dev/sdd1 rw
61 36 0:63 / /mnt/usb/games/psx/ratarmount rw - fuse FuseMount rw
62 36 0:64 / /mnt/usb/my\\040games rw - fuse.sshfs host: rw
63 21 0:65 / /mnt/nas rw - nfs4 nas:/ rw
64 21 8:65 / /mnt/ntfs rw - fuseblk /dev/sde1 rw
65 21 0:66 / /mnt/pool rw - fuse.mergerfs a:b rw
66 21 0:67 / /proc rw - proc proc rw
67 21 0:68 / /mnt/stack rw - ext4 /dev/sdf1 rw
68 67 0:69 / /mnt/stack rw - fuse.rclone remote: rw
69 21 8:97 / /mnt/cover/inner rw - ext4 /dev/sdg1 rw
70 21 0:70 / /mnt/cover rw - fuse.rclone remote: rw
";

    #[test]
    fn storage_is_classified_from_the_deepest_topmost_mount() {
        let map = StorageMap::from_mountinfo(TABLE);
        for (path, class) in [
            ("/mnt/usb/games/psx/a.chd", StorageClass::Local),
            ("/mnt/usb/games/psx/ratarmount/a.chd", StorageClass::Virtual),
            (
                "/mnt/usb/games/psx/ratarmount-other/a.chd",
                StorageClass::Local,
            ),
            ("/mnt/usb/my games/a.chd", StorageClass::Virtual),
            ("/mnt/nas/a", StorageClass::Network),
            ("/mnt/ntfs/a", StorageClass::Local),
            ("/mnt/pool/a", StorageClass::Virtual),
            ("/proc/a", StorageClass::Unknown),
            ("/mnt/stack/a", StorageClass::Virtual),
            // A mount covered by a later one above it is not what is seen.
            ("/mnt/cover/inner/a", StorageClass::Virtual),
        ] {
            assert_eq!(map.class_of(Path::new(path)), class, "{path}");
        }
        assert_eq!(
            StorageMap::default().class_of(Path::new("/mnt/usb/a")),
            StorageClass::Unknown,
            "no mount table proves nothing"
        );
    }

    #[test]
    fn links_are_told_apart_and_a_virtual_path_is_refused_without_being_read() {
        let temp = tempfile::tempdir().unwrap();
        let map = StorageMap::load();
        let file = temp.path().join("a");
        std::fs::write(&file, vec![7_u8; 9000]).unwrap();
        let hard = temp.path().join("hard");
        std::fs::hard_link(&file, &hard).unwrap();
        let soft = temp.path().join("soft");
        std::os::unix::fs::symlink(&file, &soft).unwrap();
        let seen = map.observe(&file).unwrap();
        assert_eq!(seen.class, StorageClass::Local);
        assert_eq!(seen.links, 2);
        assert_eq!(seen.object(), map.observe(&hard).unwrap().object());
        assert_eq!(map.observe(&soft), Err(StorageRefusal::Symlink));
        assert_eq!(map.observe(temp.path()), Err(StorageRefusal::NotRegular));
        // The path does not exist: the refusal comes from the table alone.
        assert_eq!(
            StorageMap::from_mountinfo(TABLE)
                .observe(Path::new("/mnt/usb/games/psx/ratarmount/none")),
            Err(StorageRefusal::Virtual)
        );
    }

    #[test]
    fn a_folder_link_onto_another_filesystem_is_not_believed() {
        // The table claims /tmp-like storage with a device no file has.
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("a");
        std::fs::write(&file, b"x").unwrap();
        let map = StorageMap::from_mountinfo("1 0 250:250 / / rw - ext4 /dev/x rw\n");
        assert_eq!(map.observe(&file), Err(StorageRefusal::Unknown));
    }

    #[test]
    fn recoverable_space_counts_each_object_once_and_never_an_outside_hard_link() {
        let file = |inode, links| FileStorage {
            class: StorageClass::Local,
            device: 1,
            inode,
            links,
            size_bytes: 100,
            allocated_bytes: 4096,
        };
        assert_eq!(physically_recoverable(&[file(1, 1), file(2, 1)]), 8192);
        assert_eq!(physically_recoverable(&[file(1, 2), file(1, 2)]), 4096);
        assert_eq!(physically_recoverable(&[file(1, 2)]), 0, "kept elsewhere");
    }

    #[test]
    fn a_missing_linked_or_weaker_keeper_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let map = StorageMap::load();
        let (a, b, hard, soft) = (
            temp.path().join("a"),
            temp.path().join("b"),
            temp.path().join("h"),
            temp.path().join("s"),
        );
        std::fs::write(&a, b"same").unwrap();
        std::fs::write(&b, b"same").unwrap();
        std::fs::hard_link(&a, &hard).unwrap();
        std::os::unix::fs::symlink(&a, &soft).unwrap();
        assert_eq!(check_keeper_before_move(&map, &a, &b), Ok(()));
        assert!(check_keeper_before_move(&map, &hard, &a).is_err());
        assert!(check_keeper_before_move(&map, &soft, &b).is_err());
        assert!(check_keeper_before_move(&map, &temp.path().join("gone"), &b).is_err());

        // The same two real files, with the keeper's folder called a network
        // share or a virtual mount.
        let dev = std::fs::metadata(&a).unwrap().dev();
        let sub = temp.path().join("share");
        std::fs::create_dir(&sub).unwrap();
        let far = sub.join("far");
        std::fs::write(&far, b"same").unwrap();
        let table = |kind: &str| {
            StorageMap::from_mountinfo(&format!(
                "1 0 {0}:{1} / / rw - ext4 /dev/x rw\n2 1 {0}:{1} / {2} rw - {kind} src rw\n",
                libc::major(dev),
                libc::minor(dev),
                sub.display()
            ))
        };
        for kind in ["nfs4", "fuse.rclone", "fuse", "something-new"] {
            assert!(
                check_keeper_before_move(&table(kind), &far, &a).is_err(),
                "{kind} keeper must never replace a local copy"
            );
        }
        assert_eq!(check_keeper_before_move(&table("nfs4"), &a, &far), Ok(()));
        assert!(
            check_keeper_before_move(&table("fuse"), &a, &far).is_err(),
            "virtual files are never moved"
        );
    }
}
