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

/// Whether a mount of `fs_type` whose source is named `source` was made by a
/// program that shows archives as folders.
pub(crate) fn is_archive_mount(fs_type: &str, source: &str) -> bool {
    fs_type.starts_with("fuse")
        && ARCHIVE_MOUNT_SOURCES
            .iter()
            .any(|known| source.eq_ignore_ascii_case(known))
}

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
    /// Every archive the mount serves is a file on local storage (not FUSE,
    /// not network). Decided from the mounting program's own command line,
    /// never from where the mount point sits; `false` when the archives
    /// cannot be told.
    local_backing: bool,
    /// The archives it serves, from the same command line; empty when they
    /// cannot be told.
    sources: Vec<PathBuf>,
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
    /// The archive mounts of this system now (`/proc/self/mountinfo`), and the
    /// archives each serves (from the mounting programs' command lines).
    pub fn load() -> Self {
        let processes = running_command_lines();
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|text| Self::parse_with(&text, &processes))
            .unwrap_or_default()
    }

    /// Parses mountinfo with no process information: no mount counts as
    /// locally backed.
    pub fn parse(mountinfo: &str) -> Self {
        Self::parse_with(mountinfo, &[])
    }

    /// Parses the text of a mountinfo file; `processes` are command lines
    /// (one `Vec` of arguments each).
    pub fn parse_with(mountinfo: &str, processes: &[Vec<String>]) -> Self {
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
            if is_archive_mount(fs_type, source) {
                archive.push(point);
            }
        }
        let mounts = archive
            .into_iter()
            .map(|point| {
                let sources = archives_served(&point, processes);
                let local_backing = !sources.is_empty()
                    && sources.iter().all(|source| {
                        // The filesystem holding the archive: the longest
                        // mount point above it.
                        all.iter()
                            .filter(|(other, _)| source.starts_with(other))
                            .max_by_key(|(other, _)| other.as_os_str().len())
                            .is_some_and(|(_, ty)| !is_network_or_fuse(ty))
                    });
                ArchiveMount {
                    local_backing,
                    sources,
                    point,
                    responsive: None,
                }
            })
            .collect();
        Self { mounts }
    }

    /// The archives behind `path`, when it is inside an archive mount that
    /// answered its quick look (call [`Self::probe`] first). Empty when the
    /// mounting program does not say which.
    pub fn answering_sources(&self, path: &Path) -> Option<Vec<PathBuf>> {
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.as_os_str().len())
            .filter(|mount| mount.responsive == Some(true))
            .map(|mount| mount.sources.clone())
    }

    /// Whether `path` is inside an archive mount.
    pub fn covers(&self, path: &Path) -> bool {
        self.mounts
            .iter()
            .any(|mount| path.starts_with(&mount.point))
    }

    /// Whether the archive at `path` is, or may be, shown by a mount, or lies
    /// inside one: its name must stay then. A mount that does not say which
    /// archives it serves may serve any.
    pub fn may_serve(&self, path: &Path) -> bool {
        self.mounts.iter().any(|mount| {
            path.starts_with(&mount.point)
                || mount.sources.is_empty()
                || mount.sources.iter().any(|source| path.starts_with(source))
        })
    }

    /// Whether `path` is inside an archive mount whose archives are on this
    /// computer's own disks, answering or not: when it is slow, the drive
    /// under it is busy; it is not remote storage. No probe needed.
    pub fn local(&self, path: &Path) -> bool {
        self.mounts
            .iter()
            .any(|mount| path.starts_with(&mount.point) && mount.local_backing)
    }

    /// Whether background identification may read `path`: inside an archive
    /// mount whose archives are on local storage, and the mount answered its
    /// quick look. Call [`Self::probe`] first.
    pub fn readable(&self, path: &Path) -> bool {
        self.mounts.iter().any(|mount| {
            path.starts_with(&mount.point) && mount.local_backing && mount.responsive == Some(true)
        })
    }

    /// The mount points [`Self::readable`] answers yes for.
    pub fn readable_points(&self) -> impl Iterator<Item = &Path> {
        self.mounts
            .iter()
            .filter(|mount| mount.local_backing && mount.responsive == Some(true))
            .map(|mount| mount.point.as_path())
    }

    /// Whether the archive mount holding `path` answered its quick look
    /// (`None`: not in an archive mount, or not looked at yet).
    pub fn answered(&self, path: &Path) -> Option<bool> {
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.as_os_str().len())
            .and_then(|mount| mount.responsive)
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

/// Command lines of the processes this user can read, as argument lists.
fn running_command_lines() -> Vec<Vec<String>> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_digit())
        })
        .filter_map(|entry| std::fs::read(entry.path().join("cmdline")).ok())
        .filter(|bytes| !bytes.is_empty())
        .map(|bytes| {
            bytes
                .split(|b| *b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect()
        })
        .collect()
}

/// The archives `point` serves, from the command line of the program that
/// mounted it: `ratarmount [options] <archive>... <mount point>`. Only
/// absolute-path arguments before the mount point count, and an option's
/// value (`-o allow_other`) is skipped. Empty when no such program is seen.
fn archives_served(point: &Path, processes: &[Vec<String>]) -> Vec<PathBuf> {
    for args in processes {
        let (Some(last), Some(at)) = (
            args.last(),
            args.iter()
                .take(3)
                .position(|a| a.rsplit('/').next() == Some("ratarmount")),
        ) else {
            continue;
        };
        if Path::new(last) != point {
            continue;
        }
        let mut sources = Vec::new();
        let mut skip_value = false;
        for arg in &args[at + 1..args.len() - 1] {
            if skip_value {
                skip_value = false;
            } else if arg == "-o" || arg == "--fuse" {
                skip_value = true;
            } else if arg.starts_with('/') {
                sources.push(PathBuf::from(arg));
            }
        }
        return sources;
    }
    Vec::new()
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
            && i + 3 < bytes.len()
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

    fn cmd(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    /// The real shapes: archives under /mnt/remote/decypharr (a local ext4
    /// disk here) are local; under the decypharr or rclone FUSE mounts, or
    /// not told at all, they are not.
    #[test]
    fn the_archive_decides_not_the_folder_the_mount_sits_in() {
        let info = "\
36 35 98:0 / / rw - ext4 /dev/sda1 rw
40 36 0:60 / /mnt/remote/decypharr rw - ext4 /dev/sdc1 rw
41 36 0:61 / /mnt/decypharr rw - fuse.decypharr decypharr rw
42 36 0:62 / /mnt/remote/google rw - fuse.rclone google rw
50 36 0:70 / /mnt/usbdrive rw - ext4 /dev/sdd1 rw
51 50 0:71 / /mnt/usbdrive/games/x68000/ratarmount rw - fuse FuseMount rw
52 50 0:72 / /mnt/usbdrive/games/debrid/ratarmount rw - fuse FuseMount rw
53 50 0:73 / /mnt/usbdrive/games/cloud/ratarmount rw - fuse FuseMount rw
54 50 0:74 / /mnt/usbdrive/games/unknown/ratarmount rw - fuse FuseMount rw
";
        let processes = vec![
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                "-o",
                "allow_other",
                "/mnt/remote/decypharr/games/Sharp_X68000_Collection.zip/Sharp_X68000_Collection.zip",
                "/mnt/usbdrive/games/x68000/ratarmount",
            ]),
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                "-o",
                "allow_other",
                "/mnt/decypharr/games/Pack.zip",
                "/mnt/usbdrive/games/debrid/ratarmount",
            ]),
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                "-o",
                "allow_other",
                "/mnt/remote/google/Pack.zip",
                "/mnt/usbdrive/games/cloud/ratarmount",
            ]),
        ];
        let mounts = ArchiveMounts::parse_with(info, &processes);
        let backed = |name: &str| {
            mounts
                .mounts
                .iter()
                .find(|m| m.point.ends_with(name))
                .unwrap()
                .local_backing
        };
        assert!(
            backed("x68000/ratarmount"),
            "ext4 under /mnt/remote/decypharr is local"
        );
        assert!(
            !backed("debrid/ratarmount"),
            "the decypharr FUSE is not local"
        );
        assert!(!backed("cloud/ratarmount"), "rclone is not local");
        assert!(
            !backed("unknown/ratarmount"),
            "unknown archives are not local"
        );
    }

    #[test]
    fn with_no_process_information_nothing_is_called_local() {
        let info = "\
36 35 98:0 / / rw - ext4 /dev/sda1 rw
42 36 0:62 / /mnt/usb/ratarmount rw - fuse FuseMount rw
";
        let mut mounts = ArchiveMounts::parse(info);
        mounts.probe(Duration::from_secs(5));
        assert!(mounts.mounts.iter().all(|m| !m.local_backing));
        assert!(!mounts.readable(Path::new("/mnt/usb/ratarmount/a.gba")));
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
