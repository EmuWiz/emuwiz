//! Linux openat2 resolves all components atomically with no symlink traversal.
//! Owned probes are relative to a pinned source descriptor, forbid mount
//! crossings, and recheck the root pathname before returning any evidence.
use super::{FsProbe, PathObservation, SourceRootBinding};
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Component, Path, PathBuf};

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}
const NO_SYMLINKS: u64 = 0x04;
const BENEATH: u64 = 0x08;
const NO_XDEV: u64 = 0x01;

fn open(fd: i32, path: &Path, read: bool, owned: bool) -> io::Result<File> {
    open_resolving(
        fd,
        path,
        read,
        NO_SYMLINKS | if owned { BENEATH | NO_XDEV } else { 0 },
    )
}

fn open_resolving(fd: i32, path: &Path, read: bool, resolve: u64) -> io::Result<File> {
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name =
        CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let how = OpenHow {
        flags: (if read {
            libc::O_RDONLY | libc::O_NONBLOCK
        } else {
            libc::O_PATH
        } | libc::O_NOFOLLOW
            | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve,
    };
    // SAFETY: arguments reference live NUL terminated/path and repr(C) storage;
    // on success File takes sole ownership. ENOSYS fails closed: no fallback.
    let result = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            fd,
            name.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(result as i32) };
    Ok(file)
}

fn binding(file: &File) -> io::Result<SourceRootBinding> {
    let m = file.metadata()?;
    if !m.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    let (filesystem_type, filesystem_id) = filesystem(file)?;
    #[cfg(test)]
    let filesystem_type = if test_mounts::archive_instance_of(file).is_some() {
        super::nested_area::FUSE_SUPER_MAGIC as i64
    } else {
        filesystem_type
    };
    #[cfg(test)]
    let filesystem_id = TEST_FILESYSTEM_ID
        .get()
        .map_or(filesystem_id, |id| id.to_vec());
    Ok(SourceRootBinding {
        device: m.dev(),
        inode: m.ino(),
        filesystem_type,
        filesystem_id,
    })
}

#[cfg(test)]
thread_local! {
    /// The identity every folder's filesystem has for this test, so that a test
    /// of a proven drive does not depend on the machine (a container's overlay
    /// has none).
    pub(crate) static TEST_FILESYSTEM_ID: std::cell::Cell<Option<[u8; 8]>> =
        const { std::cell::Cell::new(None) };
}

/// The type and the own identity of the filesystem `file` is on. The identity
/// is all zeros where the filesystem has none.
pub(crate) fn filesystem(file: &File) -> io::Result<(i64, Vec<u8>)> {
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::zeroed();
    // SAFETY: a live descriptor and writable correctly sized statfs storage.
    if unsafe { libc::fstatfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stats = unsafe { stats.assume_init() };
    // fsid_t is opaque. Preserve its initialized bytes, not a guessed layout.
    let fsid = unsafe {
        std::slice::from_raw_parts(
            (&stats.f_fsid as *const libc::fsid_t).cast::<u8>(),
            std::mem::size_of::<libc::fsid_t>(),
        )
    }
    .to_vec();
    Ok((stats.f_type as i64, fsid))
}

fn observation(file: io::Result<File>, directory: bool) -> PathObservation {
    let mut result = unsafe_observation();
    match file.and_then(|f| f.metadata()) {
        Ok(m) => {
            result.probe = if m.file_type().is_symlink() {
                FsProbe::Symlink
            } else if directory && m.is_dir() {
                FsProbe::PresentDirectory
            } else if !directory && m.is_file() {
                FsProbe::PresentFile
            } else {
                FsProbe::WrongType
            };
            result.size = Some(m.len());
            result.modified = Some(m.mtime());
            result.modified_ns = Some(m.mtime_nsec());
            result.binding.push((m.dev(), m.ino()));
        }
        Err(e) => {
            result.probe = match e.raw_os_error() {
                Some(libc::ELOOP) => FsProbe::Symlink,
                Some(libc::ENOENT) => FsProbe::Missing,
                Some(libc::ENOTDIR) => FsProbe::WrongType,
                Some(libc::EACCES | libc::EPERM) => FsProbe::Inaccessible,
                _ => FsProbe::IoError,
            }
        }
    }
    result
}

pub(super) fn probe(path: &Path, directory: bool) -> PathObservation {
    if !path.is_absolute() {
        return unsafe_observation();
    }
    let first = observation(open(libc::AT_FDCWD, path, false, false), directory);
    let second = observation(open(libc::AT_FDCWD, path, false, false), directory);
    if first == second {
        first
    } else {
        unsafe_observation()
    }
}

/// Kernel mount identity of one directory. IDs are unique per mount instance
/// (`STATX_MNT_ID_UNIQUE`) where supported, so a bind mount on the same device
/// differs from the directory beneath which it is mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MountObservation {
    pub(crate) mount_id: u64,
    pub(crate) device: u64,
    pub(crate) inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NestedState {
    pub(crate) binding: SourceRootBinding,
    pub(crate) mount_id: u64,
    pub(crate) parent_mount_id: u64,
}
impl NestedState {
    pub(crate) fn is_mount_root(&self) -> bool {
        self.mount_id != self.parent_mount_id
    }
}

const STATX_INO: u32 = 0x100;
const STATX_MNT_ID: u32 = 0x1000;
const STATX_MNT_ID_UNIQUE: u32 = 0x4000;

fn statx_mount(fd: i32, path: &std::ffi::CStr, flags: i32) -> io::Result<MountObservation> {
    let mut out = std::mem::MaybeUninit::<libc::statx>::zeroed();
    // SAFETY: valid NUL-terminated path and writable statx storage.
    let rc = unsafe {
        libc::statx(
            fd,
            path.as_ptr(),
            flags,
            STATX_INO | STATX_MNT_ID | STATX_MNT_ID_UNIQUE,
            out.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let out = unsafe { out.assume_init() };
    // A kernel without mount IDs must fail closed, never guess "no boundary".
    if out.stx_mask & (STATX_MNT_ID | STATX_MNT_ID_UNIQUE) == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "kernel does not report mount IDs",
        ));
    }
    Ok(MountObservation {
        mount_id: out.stx_mnt_id,
        device: libc::makedev(out.stx_dev_major, out.stx_dev_minor),
        inode: out.stx_ino,
    })
}

fn mount_of(file: &File) -> io::Result<MountObservation> {
    let observed = statx_mount(
        file.as_raw_fd(),
        c"",
        libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
    );
    #[cfg(test)]
    let observed = observed.map(|mut mount| {
        if let Some(instance) = test_mounts::archive_instance_of(file) {
            mount.mount_id = mount
                .mount_id
                .wrapping_add(test_mounts::OFFSET * (1 + instance));
        }
        mount
    });
    observed
}

/// Whether this kernel reports mount IDs that are never reused
/// (`STATX_MNT_ID_UNIQUE`, Linux 6.8+). Older IDs can be reused after an
/// unmount, so they cannot tell one mount instance from the next.
pub(crate) fn mount_ids_are_unique() -> bool {
    // The stand-ins' IDs are, whatever the kernel of the test machine does.
    #[cfg(test)]
    if test_mounts::table().is_some() {
        return true;
    }
    static UNIQUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *UNIQUE.get_or_init(|| {
        let mut out = std::mem::MaybeUninit::<libc::statx>::zeroed();
        // SAFETY: static NUL-terminated path and writable statx storage.
        let rc = unsafe {
            libc::statx(
                libc::AT_FDCWD,
                c"/".as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
                STATX_MNT_ID_UNIQUE,
                out.as_mut_ptr(),
            )
        };
        rc == 0 && unsafe { out.assume_init() }.stx_mask & STATX_MNT_ID_UNIQUE != 0
    })
}

/// `fstatfs` filesystem type of a directory reached by pathname without
/// following any symlink. Discovery uses it only to decide whether to walk a
/// nested mount; persistence re-verifies through a pinned root.
pub(crate) fn directory_filesystem_type(path: &Path) -> io::Result<i64> {
    binding(&open(libc::AT_FDCWD, path, false, false)?).map(|binding| binding.filesystem_type)
}

/// Mount identity of a directory by pathname (no final symlink follow).
pub(crate) fn directory_mount(path: &Path) -> io::Result<MountObservation> {
    let name =
        CString::new(path.as_os_str().as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let observed = statx_mount(libc::AT_FDCWD, &name, libc::AT_SYMLINK_NOFOLLOW);
    #[cfg(test)]
    let observed = observed.map(|mut mount| {
        if test_mounts::is_simulated(path) {
            mount.mount_id = mount.mount_id.wrapping_add(test_mounts::OFFSET);
        } else if let Some(instance) = test_mounts::archive_instance(path) {
            mount.mount_id = mount
                .mount_id
                .wrapping_add(test_mounts::OFFSET * (1 + instance));
        }
        mount
    });
    observed
}

/// Unprivileged tests cannot mount a filesystem, so a test can mark
/// directories (and everything beneath them) as a separate mount for
/// `directory_mount` on the current thread only.
#[cfg(test)]
pub(crate) mod test_mounts {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    pub(super) const OFFSET: u64 = 1 << 40;
    thread_local!(static SIMULATED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) });

    pub(crate) fn simulate(path: &Path) {
        SIMULATED.with(|paths| paths.borrow_mut().push(path.to_path_buf()));
    }
    /// A folder that stands in for a running archive mount.
    struct Archive {
        point: PathBuf,
        source: PathBuf,
        instance: u64,
        started: i64,
    }
    thread_local!(static ARCHIVES: RefCell<Vec<Archive>> = const { RefCell::new(Vec::new()) });

    /// From here on `point` is an archive mount of `source` on this thread;
    /// again with another `instance` is a restart of it.
    /// It started long after every file here was made.
    pub(crate) fn simulate_archive(point: &Path, source: &Path, instance: u64) {
        simulate_archive_since(point, source, instance, i64::MAX / 2);
    }
    pub(crate) fn simulate_archive_since(point: &Path, source: &Path, instance: u64, started: i64) {
        ARCHIVES.with(|all| {
            let mut all = all.borrow_mut();
            all.retain(|one| one.point != point);
            all.push(Archive {
                point: point.to_path_buf(),
                source: source.to_path_buf(),
                instance,
                started,
            });
        });
    }
    /// No archive mount is running any more.
    pub(crate) fn forget_archives() {
        ARCHIVES.with(|all| all.borrow_mut().clear());
    }
    pub(crate) fn started(point: &Path) -> Option<i64> {
        ARCHIVES.with(|all| {
            let all = all.borrow();
            let one = all.iter().find(|one| one.point == point)?;
            Some(one.started)
        })
    }
    pub(super) fn archive_instance(path: &Path) -> Option<u64> {
        ARCHIVES.with(|all| {
            all.borrow()
                .iter()
                .find(|one| path.starts_with(&one.point))
                .map(|one| one.instance)
        })
    }
    pub(super) fn archive_instance_of(file: &std::fs::File) -> Option<u64> {
        use std::os::fd::AsRawFd;
        if ARCHIVES.with(|all| all.borrow().is_empty()) {
            return None;
        }
        let path = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
        archive_instance(&path)
    }
    /// The mount table with the stand-ins in it, and the command lines that
    /// "mounted" them; `None` when this test has none.
    pub(crate) fn table() -> Option<(String, Vec<Vec<String>>)> {
        use std::os::unix::fs::MetadataExt;
        ARCHIVES.with(|all| {
            let all = all.borrow();
            if all.is_empty() {
                return None;
            }
            let mut table = String::from("1 0 0:1 / / rw - ext4 /dev/test rw\n");
            let mut processes = Vec::new();
            for (at, one) in all.iter().enumerate() {
                let device = std::fs::metadata(&one.point).ok()?.dev();
                let point = one.point.display();
                table += &format!(
                    "{} 1 {}:{} / {point} ro - fuse FuseMount ro\n",
                    at + 2,
                    libc::major(device),
                    libc::minor(device)
                );
                processes.push(vec![
                    "ratarmount".to_string(),
                    one.source.display().to_string(),
                    point.to_string(),
                ]);
            }
            Some((table, processes))
        })
    }
    pub(super) fn is_simulated(path: &Path) -> bool {
        SIMULATED.with(|paths| paths.borrow().iter().any(|root| path.starts_with(root)))
    }
}

/// How many links one row path may run through.
pub(crate) const LINKED_ROOT_BUDGET: u8 = 8;

/// Whether following folder links is switched on (read when a row with a
/// link above it is looked at, which is rare).
fn folder_links_followed() -> bool {
    crate::scan_links::ScanLinkSettings::load().follow_folder_links
}

pub(crate) struct BoundRoot {
    file: File,
    path: PathBuf,
    /// Opened on a nested mount inside a game folder, not on the game folder
    /// itself: a link directly in it is not a system folder link (the scan
    /// follows those only directly in a configured game folder).
    nested: bool,
    pub(crate) identity: (u64, u64),
    pub(crate) binding: SourceRootBinding,
}
impl BoundRoot {
    pub(crate) fn open(path: &Path) -> Option<Self> {
        Self::try_open(path).ok()
    }
    /// [`Self::open`], saying why not.
    pub(crate) fn try_open(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = open(libc::AT_FDCWD, path, false, false)?;
        let binding = binding(&file)?;
        let id = (binding.device, binding.inode);
        Ok(Self {
            file,
            path: path.to_path_buf(),
            nested: false,
            identity: id,
            binding,
        })
    }
    /// This root is a nested mount inside a game folder (see `nested`).
    pub(crate) fn nested_mount(mut self) -> Self {
        self.nested = true;
        self
    }
    /// The root's own path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn current(&self) -> bool {
        open(libc::AT_FDCWD, &self.path, false, false)
            .and_then(|f| binding(&f))
            .ok()
            == Some(self.binding.clone())
    }
    fn target(&self, path: &Path, read: bool) -> io::Result<File> {
        let relative = path
            .strip_prefix(&self.path)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        // Empty relative path is the source root itself.
        open(
            self.file.as_raw_fd(),
            if relative.as_os_str().is_empty() {
                Path::new(".")
            } else {
                relative
            },
            read,
            true,
        )
    }
    /// Like [`Self::probe`], but a row whose path runs through a library link
    /// counts as present when every link on the way is followed safely (see
    /// [`Self::linked_metadata`]): a file link, or a game inside a followed
    /// folder link. Size, time and identity are then the real file's. A link
    /// that does not lead to the expected kind of object, or whose storage is
    /// unavailable, stays a `Symlink` observation: never evidence that the
    /// game is gone. Remote targets are looked at only through `links`, which
    /// refuses unchecked mounts.
    pub(crate) fn probe_row(
        &self,
        path: &Path,
        directory: bool,
        links: &mut crate::scan_links::LinkResolver,
    ) -> PathObservation {
        let observed = self.probe(path, directory);
        if observed.probe != FsProbe::Symlink {
            return observed;
        }
        self.linked_probe(path, directory, links, LINKED_ROOT_BUDGET)
            .unwrap_or(observed)
    }

    /// The observation of a row path that runs through library links, by the
    /// rules of [`Self::linked_metadata`]. Inside a followed folder the game
    /// is observed with the ordinary strict probe of that folder, so a game
    /// deleted there is `Missing`. A file link whose target is gone, or a
    /// link that cannot be followed (unavailable storage included), gives
    /// `None`: the caller keeps the `Symlink` observation.
    fn linked_probe(
        &self,
        path: &Path,
        directory: bool,
        links: &mut crate::scan_links::LinkResolver,
        budget: u8,
    ) -> Option<PathObservation> {
        if budget == 0 {
            return None;
        }
        let relative = path.strip_prefix(&self.path).ok()?;
        let mut prefix = self.path.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            let parent = prefix.clone();
            prefix.push(name);
            let object = std::fs::symlink_metadata(&prefix).ok()?;
            if !object.file_type().is_symlink() {
                continue;
            }
            if parent != self.path && !self.probe(&parent, true).is_present() {
                return None;
            }
            if self.probe(&prefix, false).probe != FsProbe::Symlink {
                return None;
            }
            let resolved = links.resolve(&prefix).ok()?;
            if prefix == path {
                let m = &resolved.metadata;
                if (directory && !m.is_dir()) || (!directory && !m.is_file()) {
                    return None;
                }
                let mut present = unsafe_observation();
                present.probe = if directory {
                    FsProbe::PresentDirectory
                } else {
                    FsProbe::PresentFile
                };
                present.size = Some(m.len());
                present.modified = Some(m.mtime());
                present.modified_ns = Some(m.mtime_nsec());
                present.binding.push((m.dev(), m.ino()));
                return Some(present);
            }
            // A link above the row is a followed folder link only while the
            // person has following switched on, or when it is a system folder
            // directly in the source folder (always followed by the scan);
            // otherwise a folder that has become a link proves nothing about
            // the games recorded under it.
            let system_folder = budget == LINKED_ROOT_BUDGET
                && !self.nested
                && crate::scan_links::is_system_folder_link(&prefix, &self.path);
            if !resolved.metadata.is_dir() || !(system_folder || folder_links_followed()) {
                return None;
            }
            let inner = BoundRoot::open(&resolved.target)?;
            let rest = resolved.target.join(path.strip_prefix(&prefix).ok()?);
            let observed = inner.probe(&rest, directory);
            return if observed.probe == FsProbe::Symlink {
                inner.linked_probe(&rest, directory, links, budget - 1)
            } else {
                Some(observed)
            };
        }
        None
    }

    /// The real object's metadata for a row path that runs through library
    /// links. The first link on the way must itself be reached from this root
    /// with no link before it (the strict owned lookup) and is followed
    /// through `links`. A link at the end is the row (a file link). A link in
    /// the middle must lead to a folder (a followed folder link); the rest of
    /// the path is then looked up from that folder as a root of its own, with
    /// the same strict rules, and any further link there is followed the same
    /// way, at most `budget` times. `None` when anything does not hold.
    pub(crate) fn linked_metadata(
        &self,
        path: &Path,
        links: &mut crate::scan_links::LinkResolver,
        budget: u8,
    ) -> Option<std::fs::Metadata> {
        if budget == 0 {
            return None;
        }
        let relative = path.strip_prefix(&self.path).ok()?;
        let mut prefix = self.path.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            let parent = prefix.clone();
            prefix.push(name);
            let object = std::fs::symlink_metadata(&prefix).ok()?;
            if !object.file_type().is_symlink() {
                continue;
            }
            if parent != self.path && !self.probe(&parent, true).is_present() {
                return None;
            }
            if self.probe(&prefix, false).probe != FsProbe::Symlink {
                return None;
            }
            let resolved = links.resolve(&prefix).ok()?;
            if prefix == path {
                return Some(resolved.metadata);
            }
            // A link above the row is a followed folder link only while the
            // person has following switched on, or when it is a system folder
            // directly in the source folder (always followed by the scan);
            // otherwise a folder that has become a link proves nothing about
            // the games recorded under it.
            let system_folder = budget == LINKED_ROOT_BUDGET
                && !self.nested
                && crate::scan_links::is_system_folder_link(&prefix, &self.path);
            if !resolved.metadata.is_dir() || !(system_folder || folder_links_followed()) {
                return None;
            }
            let inner = BoundRoot::open(&resolved.target)?;
            let rest = resolved.target.join(path.strip_prefix(&prefix).ok()?);
            return match inner.metadata(&rest) {
                Ok(m) if !m.file_type().is_symlink() => Some(m),
                _ => inner.linked_metadata(&rest, links, budget - 1),
            };
        }
        None
    }

    pub(crate) fn probe(&self, path: &Path, directory: bool) -> PathObservation {
        let first = observation(self.target(path, false), directory);
        let second = observation(self.target(path, false), directory);
        if first == second && self.current() {
            first
        } else {
            unsafe_observation()
        }
    }
    /// Metadata of one atomically resolved, no-symlink target. A final
    /// symlink yields link metadata, never its target's.
    /// Identity of a directory beneath this root, resolved without symlinks but
    /// *allowing* mount crossings, plus whether it is a mount root of its own
    /// (its mount ID differs from its parent directory's). The mount ID is
    /// what recognises same-device bind mounts, which share `st_dev`.
    pub(crate) fn nested_state(&self, path: &Path) -> io::Result<NestedState> {
        let relative = path
            .strip_prefix(&self.path)
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        let resolve = NO_SYMLINKS | BENEATH;
        let file = open_resolving(self.file.as_raw_fd(), relative, false, resolve)?;
        let binding = binding(&file)?;
        let mount = mount_of(&file)?;
        let parent = match relative.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => mount_of(&open_resolving(
                self.file.as_raw_fd(),
                parent,
                false,
                resolve,
            )?)?,
            _ => mount_of(&self.file)?,
        };
        if self.current() {
            Ok(NestedState {
                binding,
                mount_id: mount.mount_id,
                parent_mount_id: parent.mount_id,
            })
        } else {
            Err(io::ErrorKind::Other.into())
        }
    }
    /// Create one new evidence file relative to this pinned directory. No
    /// parent pathname is followed during creation; stale roots fail closed.
    pub(crate) fn create_new_child(&self, name: &std::ffi::OsStr) -> io::Result<File> {
        if Path::new(name).components().count() != 1
            || !matches!(
                Path::new(name).components().next(),
                Some(Component::Normal(_))
            )
            || !self.current()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let name = CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: live bound descriptor and NUL-terminated single-component name;
        // O_EXCL forbids replacement and File takes sole ownership on success.
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        if !self.current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(file)
    }
    pub(crate) fn root_path(&self) -> &Path {
        &self.path
    }
    /// Kernel mount ID of the pinned root descriptor itself.
    pub(crate) fn mount_id(&self) -> io::Result<u64> {
        mount_of(&self.file).map(|mount| mount.mount_id)
    }
    pub(crate) fn metadata(&self, path: &Path) -> io::Result<std::fs::Metadata> {
        self.target(path, false)?.metadata()
    }
    /// Names in one directory beneath this root. The directory itself is
    /// resolved with the owned rules (beneath, no symlinks, no mount
    /// crossing) and listed through that descriptor, never by pathname.
    pub(crate) fn list_dir(&self, path: &Path) -> io::Result<Vec<std::ffi::OsString>> {
        let directory = self.target(path, true)?;
        if !directory.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let mut names = std::fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        if !self.current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        names.sort();
        Ok(names)
    }
    pub(crate) fn read_file(&self, path: &Path, expected: &PathObservation) -> Option<File> {
        let file = self.target(path, true).ok()?;
        let current = observation(file.try_clone().map_err(io::Error::other), false);
        (current == *expected && self.current()).then_some(file)
    }
}

pub(super) fn unsafe_observation() -> PathObservation {
    PathObservation {
        probe: FsProbe::IoError,
        size: None,
        modified: None,
        binding: Vec::new(),
        modified_ns: None,
    }
}

#[cfg(test)]
mod evidence_write_tests {
    use super::*;
    #[test]
    fn evidence_child_creation_refuses_replaced_parent_and_symlink_destination() {
        let t = tempfile::tempdir().unwrap();
        let parent = t.path().join("evidence");
        let rom = t.path().join("roms");
        std::fs::create_dir(&parent).unwrap();
        std::fs::create_dir(&rom).unwrap();
        let bound = BoundRoot::open(&parent).unwrap();
        std::fs::rename(&parent, t.path().join("old-evidence")).unwrap();
        std::os::unix::fs::symlink(&rom, &parent).unwrap();
        assert!(
            bound
                .create_new_child(std::ffi::OsStr::new("review.json"))
                .is_err()
        );
        assert!(!rom.join("review.json").exists());
        let root = BoundRoot::open(&rom).unwrap();
        std::fs::write(rom.join("keep"), b"ROM").unwrap();
        std::os::unix::fs::symlink(rom.join("keep"), rom.join("review.json")).unwrap();
        assert!(
            root.create_new_child(std::ffi::OsStr::new("review.json"))
                .is_err()
        );
        assert_eq!(std::fs::read(rom.join("keep")).unwrap(), b"ROM");
        assert!(
            root.create_new_child(std::ffi::OsStr::new("../escape"))
                .is_err()
        );
    }
}
