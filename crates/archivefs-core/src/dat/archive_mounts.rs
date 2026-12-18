//! Which folders are archives mounted in place (Ratarmount and the like).
//!
//! EmuWiz's own way of reaching games inside archives is to mount the archive
//! (Ratarmount, a FUSE filesystem) and read the games where they are. Those
//! mounts are backed by archive files on local storage, so reading them is
//! ordinary local work that costs a little more than a plain file. They are
//! not network storage, and background identification may read them in its
//! small bounded batches. Any other FUSE or network mount stays out: its
//! cost and reliability are unknown, so only a person includes it.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The `source` names archive-mounting programs give their FUSE mounts.
const ARCHIVE_MOUNT_SOURCES: &[&str] = &["ratarmount", "fusemount", "archivemount", "fuse-zip"];

/// Filesystems the archives behind a mount must not live on.
fn is_network_or_fuse(fs_type: &str) -> bool {
    fs_type.starts_with("fuse")
        || matches!(
            fs_type,
            "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs" | "coda" | "sshfs"
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ArchiveMount {
    point: PathBuf,
    /// The folder that holds the mount sits on local storage, where its
    /// archives are kept beside it (a network or other FUSE parent is not).
    local_backing: bool,
    /// Whether the mount answered a quick look; `None` until probed.
    responsive: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveMounts {
    mounts: Vec<ArchiveMount>,
}

/// Mount points whose quick look has not come back: never looked at again
/// until it does, so a stalled mount costs one parked thread, not one per
/// pass.
static STUCK: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

impl ArchiveMounts {
    /// The archive mounts of this system now (`/proc/self/mountinfo`).
    pub fn load() -> Self {
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// Parses the text of a mountinfo file.
    pub fn parse(mountinfo: &str) -> Self {
        let mut all: Vec<(PathBuf, String)> = Vec::new();
        let mut archive: Vec<PathBuf> = Vec::new();
        for line in mountinfo.lines() {
            let fields: Vec<&str> = line.split(' ').collect();
            let Some(dash) = fields.iter().position(|field| *field == "-") else {
                continue;
            };
            let (Some(mount_point), Some(fs_type), Some(source)) =
                (fields.get(4), fields.get(dash + 1), fields.get(dash + 2))
            else {
                continue;
            };
            let point = PathBuf::from(unescape(mount_point));
            all.push((point.clone(), (*fs_type).to_string()));
            if fs_type.starts_with("fuse")
                && ARCHIVE_MOUNT_SOURCES
                    .iter()
                    .any(|known| source.eq_ignore_ascii_case(known))
            {
                archive.push(point);
            }
        }
        let mounts = archive
            .into_iter()
            .map(|point| {
                // The filesystem holding the folder the mount sits in: the
                // longest mount point above it.
                let parent = point.parent().unwrap_or(Path::new("/")).to_path_buf();
                let holder = all
                    .iter()
                    .filter(|(other, _)| *other != point && parent.starts_with(other))
                    .max_by_key(|(other, _)| other.as_os_str().len());
                ArchiveMount {
                    local_backing: holder.is_some_and(|(_, ty)| !is_network_or_fuse(ty)),
                    point,
                    responsive: None,
                }
            })
            .collect();
        Self { mounts }
    }

    /// Whether `path` is inside an archive mount.
    pub fn covers(&self, path: &Path) -> bool {
        self.mounts
            .iter()
            .any(|mount| path.starts_with(&mount.point))
    }

    /// Whether background identification may read `path`: inside an archive
    /// mount whose archives are on local storage, and the mount answered its
    /// quick look. Call [`Self::probe`] first.
    pub fn readable(&self, path: &Path) -> bool {
        self.mounts.iter().any(|mount| {
            path.starts_with(&mount.point) && mount.local_backing && mount.responsive == Some(true)
        })
    }

    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }

    /// Looks at each mount once, off this thread, and waits at most `wait`
    /// for each. A mount that does not answer (a stalled drive) is marked
    /// unresponsive and never read from.
    pub fn probe(&mut self, wait: Duration) {
        for mount in &mut self.mounts {
            mount.responsive = Some(responds(&mount.point, wait));
        }
    }
}

fn responds(point: &Path, wait: Duration) -> bool {
    {
        let mut guard = STUCK.lock().unwrap_or_else(|e| e.into_inner());
        if guard.get_or_insert_with(HashSet::new).contains(point) {
            return false;
        }
        guard
            .get_or_insert_with(HashSet::new)
            .insert(point.to_path_buf());
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let owned = point.to_path_buf();
    std::thread::spawn(move || {
        let ok = std::fs::read_dir(&owned).is_ok_and(|mut entries| {
            // One entry is enough to show the mount is serving.
            let _ = entries.next();
            true
        });
        // Answered: no longer stuck, whatever the receiver is doing.
        STUCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashSet::new)
            .remove(&owned);
        let _ = sender.send(ok);
    });
    receiver.recv_timeout(wait).unwrap_or(false)
}

/// mountinfo writes a space, tab, newline or backslash as `\040` and so on.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len() + 0
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "\
36 35 98:0 / / rw,noatime - ext4 /dev/sda1 rw
77 36 0:50 / /mnt/usbdrive/games/gba/ratarmount rw,nosuid,nodev - fuse FuseMount rw,user_id=1000
78 36 0:51 / /mnt/with\\040space/ratarmount rw - fuse.ratarmount ratarmount rw
79 36 0:52 / /mnt/cloud rw - fuse rclone rw
80 36 0:53 / /mnt/share rw - cifs //nas/share rw
";

    #[test]
    fn only_archive_mounts_are_recognised() {
        let mounts = ArchiveMounts::parse(INFO);
        assert!(mounts.covers(Path::new("/mnt/usbdrive/games/gba/ratarmount/Game.gba")));
        assert!(mounts.covers(Path::new("/mnt/with space/ratarmount/x/y.zip")));
        assert!(
            !mounts.covers(Path::new("/mnt/cloud/Game.gba")),
            "other FUSE stays out"
        );
        assert!(
            !mounts.covers(Path::new("/mnt/share/Game.gba")),
            "network stays out"
        );
        assert!(!mounts.covers(Path::new("/home/me/Game.gba")));
    }

    #[test]
    fn only_mounts_whose_archives_are_local_can_be_read() {
        let info = "\
36 35 98:0 / / rw - ext4 /dev/sda1 rw
40 36 0:60 / /mnt/nas rw - cifs //nas/share rw
41 40 0:61 / /mnt/nas/games/ratarmount rw - fuse FuseMount rw
42 36 0:62 / /mnt/usb/ratarmount rw - fuse FuseMount rw
";
        let mut mounts = ArchiveMounts::parse(info);
        mounts.probe(Duration::from_secs(5));
        // The test machine may not have these folders, so judge the backing
        // only: the NAS-backed one is refused, the local one is not.
        let nas = mounts
            .mounts
            .iter()
            .find(|m| m.point.starts_with("/mnt/nas"))
            .unwrap();
        let usb = mounts
            .mounts
            .iter()
            .find(|m| m.point.starts_with("/mnt/usb"))
            .unwrap();
        assert!(!nas.local_backing);
        assert!(usb.local_backing);
        assert!(!mounts.readable(Path::new("/mnt/nas/games/ratarmount/a.gba")));
    }

    #[test]
    fn a_mount_that_does_not_answer_is_never_read() {
        let mut mounts = ArchiveMounts::parse(INFO);
        // Not present on this machine, so the quick look fails: not readable.
        mounts.probe(Duration::from_secs(5));
        assert!(!mounts.readable(Path::new("/mnt/usbdrive/games/gba/ratarmount/Game.gba")));
    }

    #[test]
    fn a_neighbouring_folder_is_not_inside_the_mount() {
        let mounts = ArchiveMounts::parse(INFO);
        assert!(!mounts.covers(Path::new("/mnt/usbdrive/games/gba/ratarmount-old/a.gba")));
    }
}
