//! Game files reached through symbolic links.
//!
//! A link inside a source folder that leads to a regular file becomes an
//! ordinary library row whose path is the *link*: every derived write (rename,
//! quarantine, patch output, save placement) therefore lands beside the link,
//! never in the target's folder. The target is read only to classify and
//! identify the game, exactly like a plain file.
//!
//! Resolution is done here, one path component at a time, rather than with
//! `realpath`: before any component inside a FUSE or network mount is looked
//! at, that mount must have passed a bounded availability check (see
//! [`RemoteProbe`]). A link into a mount that has not passed is reported, never
//! followed, so a stalled remote mount cannot hang a scan.
//!
//! Nothing here writes to the filesystem.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

/// The most links one path may pass through before it counts as a loop
/// (the kernel's own limit is 40).
pub const MAX_LINK_HOPS: usize = 40;

/// Why a link could not be followed to a game file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum BrokenLinkCause {
    /// Nothing exists where the link (or a folder on the way) points.
    TargetMissing,
    /// The link leads back through itself, or through more than
    /// [`MAX_LINK_HOPS`] links.
    Loop,
    /// The storage holding the target did not answer (a remote mount that
    /// failed its availability check, or an I/O error from it).
    StorageUnavailable {
        mount: Option<PathBuf>,
    },
    /// The target is on a remote mount whose availability was not checked,
    /// so it was not looked at.
    NotChecked {
        mount: PathBuf,
    },
    PermissionDenied,
    Other(String),
}

/// What became of one link met during a scan, when it did not become a row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum LinkOutcome {
    Broken {
        cause: BrokenLinkCause,
    },
    /// The link leads to a folder that was not followed: following folder
    /// links is switched off (see [`ScanLinkSettings`]).
    LinkedFolder {
        target: PathBuf,
    },
    /// The link leads to a folder that was followed: its games are listed at
    /// paths under the link, read from `target`.
    FollowedFolder {
        target: PathBuf,
    },
    /// A folder link that was not followed because its games are already
    /// listed: its folder is (or holds, or is inside) a configured source
    /// folder or a folder this scan already followed through `kept`.
    FolderAlreadyListed {
        target: PathBuf,
        kept: Option<PathBuf>,
    },
    /// The link leads to something that is neither a file nor a folder.
    NotAFile {
        target: PathBuf,
    },
    /// The target is itself inside a configured source folder, so the game is
    /// already listed from there.
    TargetInSource {
        target: PathBuf,
    },
    /// Another link to the same target was kept.
    DuplicateLink {
        target: PathBuf,
        kept: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkDiagnostic {
    pub link: PathBuf,
    /// The link text exactly as stored.
    pub stored_target: PathBuf,
    #[serde(flatten)]
    pub outcome: LinkOutcome,
}

/// What a library row's link leads to, for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkFacts {
    /// The fully resolved target, when it could be resolved.
    pub target: Option<PathBuf>,
    pub target_available: bool,
    /// Links passed through, including this one.
    pub hops: usize,
    pub cause: Option<BrokenLinkCause>,
}

/// The answer of a bounded availability check on a remote mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteVerdict {
    Available,
    Unavailable,
}

/// A bounded availability check for one path inside a remote mount. It must
/// return within a fixed time whatever the storage does (the real one runs in
/// a child process that is stopped at its deadline).
pub type RemoteProbe = dyn Fn(&Path) -> RemoteVerdict + Send + Sync;

impl BrokenLinkCause {
    /// A short plain description, for logs and refusal details. The wording
    /// people see lives in the GUI, which matches on the variant.
    pub fn label(&self) -> String {
        match self {
            Self::TargetMissing => "the link points at something that is not there".into(),
            Self::Loop => "the link leads back through itself".into(),
            Self::StorageUnavailable { mount: Some(mount) } => {
                format!("the storage at {} is not answering", mount.display())
            }
            Self::StorageUnavailable { mount: None } => "the storage is not answering".into(),
            Self::NotChecked { mount } => format!(
                "the link leads into {}, whose availability has not been checked",
                mount.display()
            ),
            Self::PermissionDenied => "permission denied on the way to the target".into(),
            Self::Other(detail) => detail.clone(),
        }
    }
}

/// Why a link target may not be read at all, even for identification or
/// launch: system settings, start-up and process folders, EmuWiz's own data, settings and
/// cache folders, and hidden folders in the home folder (keys, settings and
/// credentials live there). `None` when reading is allowed.
pub fn read_refused(target: &Path) -> Option<&'static str> {
    for system in ["/proc", "/sys", "/dev", "/run", "/etc", "/boot", "/root"] {
        if target.starts_with(system) {
            return Some("a system folder");
        }
    }
    let own = [
        crate::app_dirs::data_dir().ok(),
        crate::app_dirs::config_dir().ok(),
        std::env::var_os("EMUWIZ_CACHE_HOME").map(PathBuf::from),
        dirs_cache_home().map(|cache| cache.join("emuwiz")),
    ];
    if own
        .iter()
        .flatten()
        .any(|folder| target.starts_with(folder))
    {
        return Some("an EmuWiz data, settings or cache folder");
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && let Ok(rest) = target.strip_prefix(&home)
        && rest
            .components()
            .next()
            .is_some_and(|first| first.as_os_str().to_string_lossy().starts_with('.'))
    {
        return Some("a hidden folder in the home folder");
    }
    None
}

fn dirs_cache_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
}

/// One mount from the kernel mount table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    point: PathBuf,
    remote: bool,
}

/// Filesystem types whose lookups can stall on the network: whatever is not
/// a disk of this computer by the shared answer.
fn remote_fs_type(fs_type: &str) -> bool {
    use crate::dat::archive_mounts::{StorageKind, kind_of_type};
    matches!(
        kind_of_type(fs_type),
        StorageKind::Network | StorageKind::OtherFuse
    )
}

fn parse_mount_table(table: &str) -> Vec<Mount> {
    use std::os::unix::ffi::OsStringExt;
    let mut mounts = Vec::new();
    for line in table.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = before.split(' ').collect();
        let Some(fs_type) = after.split(' ').next() else {
            continue;
        };
        if fields.len() < 5 {
            continue;
        }
        let point = PathBuf::from(OsString::from_vec(
            crate::catalogue_health::unescape_mount_field(fields[4]),
        ));
        mounts.push(Mount {
            point,
            remote: remote_fs_type(fs_type),
        });
    }
    // Longest mount point first, so the first prefix match is the mount.
    mounts.sort_by_key(|mount| std::cmp::Reverse(mount.point.as_os_str().len()));
    mounts
}

/// Follows links one component at a time, checking each remote mount before
/// entering it. One resolver is shared by a whole scan so each remote mount is
/// checked at most once.
pub struct LinkResolver {
    mounts: Vec<Mount>,
    probe: Option<Box<RemoteProbe>>,
    /// Remote mounts already decided, by mount point.
    verdicts: HashMap<PathBuf, RemoteVerdict>,
}

impl std::fmt::Debug for LinkResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkResolver")
            .field("mounts", &self.mounts.len())
            .field("probe", &self.probe.is_some())
            .field("verdicts", &self.verdicts)
            .finish()
    }
}

/// A link followed to its end.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub target: PathBuf,
    pub metadata: fs::Metadata,
    pub hops: usize,
}

fn cause_from_io(error: &io::Error, mount: Option<&Path>) -> BrokenLinkCause {
    match error.raw_os_error() {
        Some(libc::ENOENT) | Some(libc::ENOTDIR) => BrokenLinkCause::TargetMissing,
        Some(libc::ELOOP) => BrokenLinkCause::Loop,
        Some(libc::EACCES) | Some(libc::EPERM) => BrokenLinkCause::PermissionDenied,
        Some(libc::ENOTCONN)
        | Some(libc::EIO)
        | Some(libc::ESTALE)
        | Some(libc::EHOSTDOWN)
        | Some(libc::EHOSTUNREACH)
        | Some(libc::ETIMEDOUT)
        | Some(libc::ENXIO)
        | Some(libc::ENODEV) => BrokenLinkCause::StorageUnavailable {
            mount: mount.map(Path::to_path_buf),
        },
        _ => BrokenLinkCause::Other(error.to_string()),
    }
}

impl LinkResolver {
    /// A resolver over the live kernel mount table. Without a probe, links
    /// into remote mounts are reported as not checked.
    pub fn live(probe: Option<Box<RemoteProbe>>) -> Self {
        let table = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        Self::with_table(&table, probe)
    }

    pub(crate) fn with_table(table: &str, probe: Option<Box<RemoteProbe>>) -> Self {
        Self {
            mounts: parse_mount_table(table),
            probe,
            verdicts: HashMap::new(),
        }
    }

    /// Treats the mount holding `path` as already in use (a source folder's
    /// own mount is being walked anyway), so links within it need no check.
    pub fn trust_mount_of(&mut self, path: &Path) {
        if let Some(point) = self.remote_mount_of(path) {
            self.verdicts.insert(point, RemoteVerdict::Available);
        }
    }

    /// Whether `path` is on a FUSE or network mount.
    pub fn is_remote(&self, path: &Path) -> bool {
        self.remote_mount_of(path).is_some()
    }

    pub(crate) fn remote_mount_of(&self, path: &Path) -> Option<PathBuf> {
        self.mounts
            .iter()
            .find(|mount| path.starts_with(&mount.point))
            .filter(|mount| mount.remote)
            .map(|mount| mount.point.clone())
    }

    /// Refuses to look at `path` when it is inside a remote mount that has not
    /// passed its check. Returns the remote mount it is in, if any.
    fn gate(&mut self, path: &Path) -> Result<Option<PathBuf>, BrokenLinkCause> {
        let Some(point) = self.remote_mount_of(path) else {
            return Ok(None);
        };
        let verdict = match self.verdicts.get(&point) {
            Some(verdict) => *verdict,
            None => {
                let Some(probe) = &self.probe else {
                    return Err(BrokenLinkCause::NotChecked { mount: point });
                };
                let verdict = probe(&point);
                self.verdicts.insert(point.clone(), verdict);
                verdict
            }
        };
        match verdict {
            RemoteVerdict::Available => Ok(Some(point)),
            RemoteVerdict::Unavailable => {
                Err(BrokenLinkCause::StorageUnavailable { mount: Some(point) })
            }
        }
    }

    /// Follows `link` (which must itself be a symbolic link) to its end.
    pub fn resolve(&mut self, link: &Path) -> Result<Resolved, BrokenLinkCause> {
        let stored = fs::read_link(link).map_err(|error| cause_from_io(&error, None))?;
        let base = link.parent().unwrap_or(Path::new("/"));
        let mut pending: VecDeque<OsString> = VecDeque::new();
        let mut resolved = PathBuf::from("/");
        let start = if stored.is_absolute() {
            stored.clone()
        } else {
            base.join(&stored)
        };
        push_front_components(&mut pending, &start);
        let mut hops = 1;
        let mut last: Option<fs::Metadata> = None;
        while let Some(part) = pending.pop_front() {
            if part == "/" {
                resolved = PathBuf::from("/");
                last = None;
                continue;
            }
            if part == "." {
                continue;
            }
            if part == ".." {
                resolved.pop();
                last = None;
                continue;
            }
            let next = resolved.join(&part);
            let mount = self.gate(&next)?;
            let metadata = fs::symlink_metadata(&next)
                .map_err(|error| cause_from_io(&error, mount.as_deref()))?;
            if metadata.file_type().is_symlink() {
                hops += 1;
                if hops > MAX_LINK_HOPS {
                    return Err(BrokenLinkCause::Loop);
                }
                let text = fs::read_link(&next)
                    .map_err(|error| cause_from_io(&error, mount.as_deref()))?;
                let followed = if text.is_absolute() {
                    text
                } else {
                    resolved.join(text)
                };
                push_front_components(&mut pending, &followed);
                // The joined path restarts from the root.
                resolved = PathBuf::from("/");
                last = None;
                continue;
            }
            if !pending.is_empty() && !metadata.is_dir() {
                return Err(BrokenLinkCause::TargetMissing);
            }
            resolved = next;
            last = Some(metadata);
        }
        let metadata = match last {
            Some(metadata) => metadata,
            None => {
                let mount = self.gate(&resolved)?;
                fs::metadata(&resolved).map_err(|error| cause_from_io(&error, mount.as_deref()))?
            }
        };
        Ok(Resolved {
            target: resolved,
            metadata,
            hops,
        })
    }

    /// Resolves a path that may or may not be a link (a source root, say)
    /// without entering unchecked remote mounts. A path that is not a link is
    /// resolved component by component too, since a folder on the way may be.
    pub fn resolve_path(&mut self, path: &Path) -> Option<PathBuf> {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().ok()?.join(path)
        };
        let mut resolved = PathBuf::from("/");
        let mut hops = 0;
        let mut pending: VecDeque<OsString> = VecDeque::new();
        push_front_components(&mut pending, &absolute);
        while let Some(part) = pending.pop_front() {
            match part.to_str() {
                Some("/") => {
                    resolved = PathBuf::from("/");
                    continue;
                }
                Some(".") => continue,
                Some("..") => {
                    resolved.pop();
                    continue;
                }
                _ => {}
            }
            let next = resolved.join(&part);
            self.gate(&next).ok()?;
            let metadata = fs::symlink_metadata(&next).ok()?;
            if metadata.file_type().is_symlink() {
                hops += 1;
                if hops > MAX_LINK_HOPS {
                    return None;
                }
                let text = fs::read_link(&next).ok()?;
                let followed = if text.is_absolute() {
                    text
                } else {
                    resolved.join(text)
                };
                push_front_components(&mut pending, &followed);
                resolved = PathBuf::from("/");
                continue;
            }
            resolved = next;
        }
        Some(resolved)
    }

    /// What a library row's path leads to, when it is a link. `None` for a
    /// path that is not a link (or cannot be looked at).
    pub fn facts(&mut self, path: &Path) -> Option<LinkFacts> {
        if self.gate(path).is_err() {
            return None;
        }
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.file_type().is_symlink() {
            return None;
        }
        Some(match self.resolve(path) {
            Ok(resolved) => LinkFacts {
                target: Some(resolved.target),
                target_available: resolved.metadata.is_file(),
                hops: resolved.hops,
                cause: None,
            },
            Err(cause) => LinkFacts {
                target: None,
                target_available: false,
                hops: 1,
                cause: Some(cause),
            },
        })
    }
}

fn push_front_components(pending: &mut VecDeque<OsString>, path: &Path) {
    let parts: Vec<OsString> = path
        .components()
        .map(|component| match component {
            Component::RootDir | Component::Prefix(_) => OsString::from("/"),
            Component::CurDir => OsString::from("."),
            Component::ParentDir => OsString::from(".."),
            Component::Normal(name) => name.to_os_string(),
        })
        .collect();
    for part in parts.into_iter().rev() {
        pending.push_front(part);
    }
}

/// What a launch or identification bound itself to: the game file's bytes as
/// opened, so a re-check just before use compares the same object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetBinding {
    /// The resolved target (the row path itself when it is not a link).
    pub target: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_ns: i128,
    /// Status-change time, local targets only.
    pub changed: Option<std::time::SystemTime>,
    /// On a FUSE or network mount inodes can be synthetic or unstable, so
    /// the binding there is the target path plus size and time only.
    pub remote: bool,
}

impl TargetBinding {
    fn of(target: PathBuf, metadata: &fs::Metadata, remote: bool) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            target,
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                + i128::from(metadata.mtime_nsec()),
            changed: (!remote)
                .then(|| crate::launch::process_spawn::status_change_time(metadata))
                .flatten(),
            remote,
        }
    }

    /// Whether an open handle is still the bound game file. Checks the
    /// handle, never a path.
    pub fn still_matches(&self, file: &fs::File) -> bool {
        let Ok(metadata) = file.metadata() else {
            return false;
        };
        let now = Self::of(self.target.clone(), &metadata, self.remote);
        now.size == self.size
            && now.modified_ns == self.modified_ns
            && (self.remote || (now.device == self.device && now.inode == self.inode))
    }
}

/// A game file opened for reading, through its link when the row is one.
#[derive(Debug)]
pub struct GameFileTarget {
    pub file: crate::safe_read::SafeFile,
    pub binding: TargetBinding,
    pub via_link: bool,
    /// The target is outside every configured source folder (read-only use
    /// only; it never widens where anything is written).
    pub outside_sources: bool,
}

/// Opens a library row's game file for reading. A plain file is opened under
/// the usual rules; a link is followed to a regular, non-empty file wherever
/// it leads, except the places [`read_refused`] names, and never into a
/// remote mount that has not been checked. The row path (the link) is what a
/// caller passes on to an emulator and derives every write from.
pub fn game_file_target(
    row_path: &Path,
    roots: &crate::safe_read::TrustedRoots,
) -> Result<GameFileTarget, crate::safe_read::SafeReadRefusal> {
    use crate::safe_read::SafeReadRefusal;
    let mut resolver = LinkResolver::live(None);
    for root in roots.roots() {
        resolver.trust_mount_of(root);
    }
    let trusted = roots.clone().with_library_links();
    // A folder above the file is a link (a followed folder link): every
    // component is resolved first, with the remote gate and the refusal
    // list, and the real file is then opened by the strict rules.
    let through_folder = parent_runs_through_link(row_path);
    let (file, target, via_link) = if through_folder {
        let real = resolver.resolve_path(row_path).ok_or_else(|| {
            SafeReadRefusal::UnresolvableTarget(
                "a linked folder on the way cannot be reached (or is on an unchecked remote mount)"
                    .into(),
            )
        })?;
        if let Some(why) = read_refused(&real) {
            return Err(SafeReadRefusal::UnresolvableTarget(format!(
                "the linked folder leads into {why}"
            )));
        }
        let inner = crate::safe_read::TrustedRoots::from_paths(real.parent());
        let file = crate::safe_read::open_bounded_read(&real, &inner)?;
        (file, real, true)
    } else {
        let file = crate::safe_read::open_bounded_read(row_path, &trusted)?;
        let via_link = file.resolved_via_symlink();
        let target = if via_link {
            resolver
                .resolve(row_path)
                .map_err(|cause| SafeReadRefusal::UnresolvableTarget(cause.label()))?
                .target
        } else {
            row_path.to_path_buf()
        };
        (file, target, via_link)
    };
    let metadata = file
        .metadata()
        .map_err(|error| SafeReadRefusal::Unreadable(error.to_string()))?;
    let binding = TargetBinding::of(target.clone(), &metadata, resolver.is_remote(&target));
    // The path re-resolved after opening must still be the object opened.
    if !binding.still_matches_metadata_of(&target) {
        return Err(SafeReadRefusal::ChangedWhileOpening);
    }
    Ok(GameFileTarget {
        outside_sources: via_link && !roots.contains_canonical(&target),
        file,
        binding,
        via_link,
    })
}

impl TargetBinding {
    /// The binding as the identity launchers already compare
    /// ([`crate::launch::process_spawn::CapturedFileIdentity`]). On a FUSE or
    /// network target the device is 0 and the inode slot carries a truncated
    /// SHA-256 of the resolved target path, and the change time is left out, so
    /// two captures compare canonical path + size + time only (inodes there
    /// can be synthetic or unstable).
    pub fn captured_identity(&self) -> crate::launch::process_spawn::CapturedFileIdentity {
        let modified = u64::try_from(self.modified_ns)
            .ok()
            .map(|ns| std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns));
        if self.remote {
            use sha2::{Digest, Sha256};
            use std::os::unix::ffi::OsStrExt;
            // A stable label for the resolved path: the first 8 bytes of its
            // SHA-256 (not forgeable the way a short checksum is).
            let digest = Sha256::digest(self.target.as_os_str().as_bytes());
            let mut label = [0_u8; 8];
            label.copy_from_slice(&digest[..8]);
            let hash = u64::from_le_bytes(label);
            crate::launch::process_spawn::CapturedFileIdentity {
                device: 0,
                inode: hash,
                size: self.size,
                modified,
                changed: None,
            }
        } else {
            crate::launch::process_spawn::CapturedFileIdentity {
                device: self.device,
                inode: self.inode,
                size: self.size,
                modified,
                changed: self.changed,
            }
        }
    }

    fn still_matches_metadata_of(&self, path: &Path) -> bool {
        fs::metadata(path).is_ok_and(|metadata| {
            let now = Self::of(path.to_path_buf(), &metadata, self.remote);
            now.size == self.size
                && now.modified_ns == self.modified_ns
                && (self.remote || (now.device == self.device && now.inode == self.inode))
        })
    }
}

/// The roots a library link at `path` is read under: its own folder, which
/// the library already owns (the row came from a scan of it). The target may
/// be anywhere [`game_file_target`] allows.
pub fn library_link_roots(path: &Path) -> crate::safe_read::TrustedRoots {
    crate::safe_read::TrustedRoots::from_paths(path.parent()).with_library_links()
}

/// For the scanner's own content checks (a header, a cartridge's size and
/// bytes): opens a library row for reading. A plain file keeps the strict
/// rule; a row reached through a link is read at its real file by the same
/// rules as every other library read ([`game_file_target`]: refused places
/// and unchecked remote storage stay unread).
pub(crate) fn open_scanned_row(
    path: &Path,
) -> Result<crate::safe_read::SafeFile, crate::safe_read::SafeReadRefusal> {
    if runs_through_link(path) {
        game_file_target(path, &library_link_roots(path)).map(|target| target.file)
    } else {
        crate::safe_read::open_bounded_read(path, &crate::safe_read::TrustedRoots::none())
    }
}

/// For launchers and click-time checks: opens a linked game file through
/// [`game_file_target`] and returns what to bind to. Capture it at preview
/// and compare [`TargetBinding::captured_identity`] again just before start;
/// pass the LINK path to the emulator. `Err` carries a plain refusal reason.
pub fn linked_game_binding(path: &Path) -> Result<TargetBinding, String> {
    game_file_target(path, &library_link_roots(path))
        .map(|target| target.binding)
        .map_err(|refusal| format!("linked game file cannot be used: {}", refusal.detail()))
}

/// Whether any component of `path` (the file itself or a folder above it)
/// is a symbolic link: a row reached through a file link or a followed
/// folder link. Such rows are read through [`game_file_target`] /
/// [`linked_game_binding`], which resolve every component.
pub fn runs_through_link(path: &Path) -> bool {
    path.ancestors()
        .take_while(|ancestor| ancestor.parent().is_some())
        .any(is_link)
}

/// The first linked folder above `path`, from the top down: nothing behind it
/// is looked at, so storage it leads to is not touched.
pub(crate) fn linked_folder_above(path: &Path) -> Option<PathBuf> {
    let mut folders: Vec<&Path> = path.ancestors().skip(1).collect();
    folders.pop();
    let first = folders.into_iter().rev().find(|folder| is_link(folder));
    first.map(Path::to_path_buf)
}

pub(crate) fn parent_runs_through_link(path: &Path) -> bool {
    path.parent().is_some_and(runs_through_link)
}

/// A game that is a folder (an extracted PS3 or PS4 game, an Xbox 360 game
/// folder) reached through a link: the row is a folder link itself, or a
/// real folder below a followed folder link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedFolder {
    /// The row path as given.
    pub link: PathBuf,
    /// The real folder, every link resolved: for read-only sandbox grants and
    /// emulators that need the real path.
    pub real: PathBuf,
    /// Binding of the resolved folder itself (not of its contents).
    pub binding: TargetBinding,
    pub remote: bool,
}

/// Resolves a linked game folder through the same gate as
/// [`game_file_target`]: no unchecked remote mount is entered, a broken or
/// looping link is refused, and the places [`read_refused`] names are never
/// used. Nothing is written and nothing inside the folder is read.
pub fn linked_game_folder(path: &Path) -> Result<LinkedFolder, String> {
    let refuse = |cause: String| format!("linked game folder cannot be used: {cause}");
    if !path.is_absolute() {
        return Err(refuse("the path is not absolute".into()));
    }
    let mut resolver = LinkResolver::live(None);
    if let Some(parent) = path.parent() {
        resolver.trust_mount_of(parent);
    }
    let real = if is_link(path) && !parent_runs_through_link(path) {
        resolver
            .resolve(path)
            .map_err(|cause| refuse(cause.label()))?
            .target
    } else {
        resolver.resolve_path(path).ok_or_else(|| {
            refuse(
                "it is not there, leads back through itself, or is on an unchecked remote mount"
                    .into(),
            )
        })?
    };
    if let Some(why) = read_refused(&real) {
        return Err(refuse(format!("it is in {why}")));
    }
    let metadata = fs::symlink_metadata(&real).map_err(|error| refuse(error.to_string()))?;
    if !metadata.is_dir() {
        return Err(refuse("it is not a folder".into()));
    }
    let remote = resolver.is_remote(&real);
    Ok(LinkedFolder {
        link: path.to_path_buf(),
        binding: TargetBinding::of(real.clone(), &metadata, remote),
        real,
        remote,
    })
}

/// Opens one regular file inside a linked game folder, read-only, through
/// [`game_file_target`]. `relative` must stay inside the folder: an absolute
/// path, a `..`, or a link inside the folder that leads out of it is refused.
pub fn linked_folder_member(
    folder: &LinkedFolder,
    relative: &Path,
) -> Result<GameFileTarget, crate::safe_read::SafeReadRefusal> {
    use crate::safe_read::SafeReadRefusal;
    use std::path::Component;
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(SafeReadRefusal::UnresolvableTarget(
            "the file is not inside the game folder".into(),
        ));
    }
    let member = folder.real.join(relative);
    let target = game_file_target(&member, &library_link_roots(&member))?;
    if !target.binding.target.starts_with(&folder.real) {
        return Err(SafeReadRefusal::UnresolvableTarget(
            "the file leads outside the game folder".into(),
        ));
    }
    Ok(target)
}

/// The one question every online lookup asks before it sends anything about
/// a library row (a fingerprint, a serial, a title, a file name or a size):
/// is the game's REAL file or folder inside one of the configured game
/// folders? Decided on the resolved target, every link followed (a link
/// reached through another link, or through a linked folder, included). A
/// row that is not reached through any link is inside by definition of being
/// a row of that source. Anything that cannot be resolved is not allowed.
pub fn may_go_online(row_path: &Path, configured_sources: &[PathBuf]) -> bool {
    if !row_path.is_absolute() {
        return false;
    }
    let inside = |real: &Path| {
        configured_sources.iter().any(|source| {
            // A source folder may itself be configured through a link.
            let source = LinkResolver::live(None)
                .resolve_path(source)
                .unwrap_or_else(|| source.clone());
            real.starts_with(&source)
        })
    };
    if !runs_through_link(row_path) {
        return inside(row_path);
    }
    LinkResolver::live(None)
        .resolve_path(row_path)
        .is_some_and(|real| !runs_through_link(&real) && inside(&real))
        || OnlineLinkGrants::load().allows(row_path)
}

/// The single check an online lookup (identification, metadata, artwork,
/// cheats) makes before it sends ANYTHING about a library row: a
/// fingerprint, a serial, a title, a file name or a size. `Ok` for an
/// ordinary library game. For a game reached through a link: `Ok` when its
/// real place is inside a game folder or the link is authorised for online
/// lookups; otherwise the reason, in words for the person. Without readable
/// settings a linked game is refused.
pub fn online_lookup_allowed(row_path: &Path) -> Result<(), String> {
    if !runs_through_link(row_path) {
        return Ok(());
    }
    let sources = crate::Config::load_default()
        .map(|config| config.source_folders)
        .unwrap_or_default();
    let grants = OnlineLinkGrants::load();
    if may_go_online_with(row_path, &sources, &grants) {
        Ok(())
    } else if grants.needs_renewal(row_path) {
        Err("This game's link now leads somewhere else than when you allowed online lookups for it, so EmuWiz does not look it up online. Allow it again to continue.".into())
    } else {
        Err("This game is a link to a file outside your game folders, so EmuWiz does not look it up online unless you allow it for this link. It can still be played, and anything already on this computer still works.".into())
    }
}

/// [`may_go_online`] against a given set of authorised links (for a caller
/// that asks about many rows, and for tests).
pub fn may_go_online_with(
    row_path: &Path,
    configured_sources: &[PathBuf],
    grants: &OnlineLinkGrants,
) -> bool {
    if !runs_through_link(row_path) {
        return may_go_online(row_path, configured_sources);
    }
    let inside = LinkResolver::live(None)
        .resolve_path(row_path)
        .is_some_and(|real| {
            !runs_through_link(&real)
                && configured_sources.iter().any(|source| {
                    real.starts_with(
                        LinkResolver::live(None)
                            .resolve_path(source)
                            .unwrap_or_else(|| source.clone()),
                    )
                })
        });
    inside || grants.allows(row_path)
}

/// The roots a file read that feeds an ONLINE lookup may use for `row_path`:
/// the configured game folders, and reading through the row's link only when
/// that link is authorised for online lookups ([`OnlineLinkGrants`]).
pub fn online_read_roots(
    row_path: &Path,
    config: &crate::Config,
) -> crate::safe_read::TrustedRoots {
    if runs_through_link(row_path) && OnlineLinkGrants::load().allows(row_path) {
        library_link_roots(row_path)
    } else {
        crate::safe_read::TrustedRoots::from_config(config)
    }
}

/// Links the person has explicitly authorised for online lookups
/// (identification, metadata, artwork, cheats) although their real file or
/// folder is outside the configured game folders. One mechanism for both
/// kinds of link:
///
/// * a FILE link authorises exactly that one game file, nothing else in the
///   folder it sits in;
/// * a FOLDER link authorises the games listed below that link.
///
/// An authorisation is the pair (link, the real place it led to when it was
/// authorised). If the link later leads anywhere else, or a link below an
/// authorised folder leads out of it, the authorisation does not apply and
/// must be given again. Nothing is authorised by default; a missing or
/// unreadable file means no authorisations. Kept in `online_links.json` in
/// EmuWiz's config folder. Authorising never adds a scanned folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnlineLinkGrants {
    links: std::collections::BTreeMap<PathBuf, PathBuf>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredOnlineLinks {
    version: u32,
    links: Vec<StoredOnlineLink>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredOnlineLink {
    link: PathBuf,
    target: PathBuf,
}

#[cfg(test)]
thread_local! {
    static TEST_GRANTS: std::cell::RefCell<Option<OnlineLinkGrants>> =
        const { std::cell::RefCell::new(None) };
}

/// Unit tests: the authorisations [`OnlineLinkGrants::load`] returns on this
/// thread, so a test never reads or writes a settings file.
#[cfg(test)]
pub(crate) fn set_test_grants(grants: Option<OnlineLinkGrants>) {
    TEST_GRANTS.with(|cell| *cell.borrow_mut() = grants);
}

impl OnlineLinkGrants {
    pub const FILE: &'static str = "online_links.json";

    pub fn load() -> Self {
        #[cfg(test)]
        if let Some(grants) = TEST_GRANTS.with(|cell| cell.borrow().clone()) {
            return grants;
        }
        // Fail closed: anything but a private regular file of this user
        // (not a link, not readable or writable by others) is no grants.
        let stored = crate::app_dirs::config_path(Self::FILE)
            .ok()
            .filter(|path| {
                use std::os::unix::fs::MetadataExt;
                fs::symlink_metadata(path).is_ok_and(|metadata| {
                    metadata.file_type().is_file()
                        && metadata.uid() == unsafe { libc::geteuid() }
                        && metadata.mode() & 0o077 == 0
                })
            })
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<StoredOnlineLinks>(&bytes).ok())
            .filter(|stored| stored.version == 1);
        Self {
            links: stored
                .map(|stored| {
                    stored
                        .links
                        .into_iter()
                        .filter(|entry| entry.link.is_absolute() && entry.target.is_absolute())
                        .map(|entry| (entry.link, entry.target))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Writes the authorisations (a private file renamed into place).
    pub fn save(&self) -> io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let path = crate::app_dirs::config_path(Self::FILE)
            .map_err(|error| io::Error::other(error.to_string()))?;
        if let Some(folder) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)?;
        }
        let stored = StoredOnlineLinks {
            version: 1,
            links: self
                .links
                .iter()
                .map(|(link, target)| StoredOnlineLink {
                    link: link.clone(),
                    target: target.clone(),
                })
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&stored).map_err(io::Error::other)?;
        let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temp, &path)
    }

    /// Authorises `link` (a file link or a folder link, itself a link) as it
    /// leads NOW. Returns the real place authorised. Refused for anything
    /// that is not a link, cannot be resolved (broken, a loop, storage not
    /// checked), or leads to a place EmuWiz never reads.
    pub fn authorise(&mut self, link: &Path) -> Result<PathBuf, String> {
        if !link.is_absolute() || !is_link(link) {
            return Err("only a link can be authorised for online lookups".into());
        }
        let real = LinkResolver::live(None)
            .resolve_path(link)
            .filter(|real| !runs_through_link(real))
            .ok_or("the link does not lead to a file or folder that can be read now")?;
        if let Some(reason) = read_refused(&real) {
            return Err(format!("EmuWiz does not read {reason}"));
        }
        self.links.insert(link.to_path_buf(), real.clone());
        Ok(real)
    }

    /// Withdraws an authorisation. Returns whether there was one.
    pub fn withdraw(&mut self, link: &Path) -> bool {
        self.links.remove(link).is_some()
    }

    /// The authorised links and the real places they were authorised for.
    pub fn entries(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.links
            .iter()
            .map(|(link, target)| (link.as_path(), target.as_path()))
    }

    /// The authorised link `row_path` is, or is listed below, if any (whether
    /// or not it still leads where it was authorised).
    pub fn link_for(&self, row_path: &Path) -> Option<(&Path, &Path)> {
        row_path.ancestors().find_map(|ancestor| {
            self.links
                .get_key_value(ancestor)
                .map(|(link, target)| (link.as_path(), target.as_path()))
        })
    }

    /// Whether `row_path` is covered NOW: it is an authorised link, or is
    /// below an authorised folder link, and its real place today is exactly
    /// the authorised place (plus the same path below it). A retargeted
    /// link, or a further link that leads out of an authorised folder, is
    /// not covered.
    pub fn allows(&self, row_path: &Path) -> bool {
        let Some((link, target)) = self.link_for(row_path) else {
            return false;
        };
        let Ok(below) = row_path.strip_prefix(link) else {
            return false;
        };
        LinkResolver::live(None)
            .resolve_path(row_path)
            .is_some_and(|real| !runs_through_link(&real) && real == target.join(below))
    }

    /// Whether an authorisation exists for `row_path` but no longer applies
    /// (the link now leads somewhere else): it must be given again.
    pub fn needs_renewal(&self, row_path: &Path) -> bool {
        self.link_for(row_path).is_some() && !self.allows(row_path)
    }
}

/// Whether `path` itself is a symbolic link (not followed).
pub fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

/// Whether `link` is a system folder directly inside the source folder
/// `source`: its name names a system ("ps3", "xbox360", "Sony -
/// PlayStation 3"...) and it sits directly in the game folder. Such a folder
/// link is always followed (a person moving one system to a faster drive
/// leaves a link in its place). Any other folder link (another name, or found
/// deeper) is followed only when [`ScanLinkSettings::follow_folder_links`] is
/// on, and is otherwise reported. Only the link decides here: what it leads to
/// is checked by the ordinary rules (already listed, loops, the same folder
/// twice).
pub fn is_system_folder_link(link: &Path, source: &Path) -> bool {
    link.parent() == Some(source)
        && link.file_name().is_some_and(|name| {
            crate::platform::detect::platform_for_folder_name(&name.to_string_lossy()).is_some()
        })
}

/// Scanning options for links, kept in `scan_links.toml` in EmuWiz's config
/// folder (`follow_folder_links = true`). A missing or unreadable file means
/// the defaults: file links are always followed; folder links are followed
/// only when switched on, except a system folder link directly inside a
/// source folder ([`is_system_folder_link`]), which always is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanLinkSettings {
    pub follow_folder_links: bool,
}

impl ScanLinkSettings {
    pub const FILE: &'static str = "scan_links.toml";

    pub fn load() -> Self {
        crate::app_dirs::config_path(Self::FILE)
            .ok()
            .and_then(|path| fs::read_to_string(path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// Reads `follow_folder_links = true|false`; anything else is ignored.
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            if let Some((key, value)) = line.split_once('=')
                && key.trim() == "follow_folder_links"
            {
                settings.follow_folder_links = value.trim() == "true";
            }
        }
        settings
    }

    /// Writes the settings (owner-only file, replaced atomically).
    pub fn save(&self) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let path = crate::app_dirs::config_path(Self::FILE)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        if let Some(folder) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)?;
        }
        let temp = path.with_extension(format!("toml.tmp-{}", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        writeln!(
            file,
            "# Follow links to game folders while scanning (their games are listed\n\
             # under the link; removing the link never touches the folder).\n\
             follow_folder_links = {}",
            self.follow_folder_links
        )?;
        file.sync_all()?;
        fs::rename(&temp, &path)
    }
}

/// A followed folder link being walked: its games are read from `target` and
/// listed under `link`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderWalk {
    pub link: PathBuf,
    pub stored_target: PathBuf,
    pub target: PathBuf,
    /// The folder is on a FUSE or network mount: its files are always
    /// inspected afresh (inodes and times there are not reliable).
    pub remote: bool,
}

impl FolderWalk {
    /// The library path of a real path under the walked folder.
    pub fn alias(&self, real: &Path) -> PathBuf {
        match real.strip_prefix(&self.target) {
            Ok(rest) if rest.as_os_str().is_empty() => self.link.clone(),
            Ok(rest) => self.link.join(rest),
            Err(_) => real.to_path_buf(),
        }
    }
}

/// One link that became (or would become) a library row, for the
/// deduplication pass at the end of a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedRow {
    pub link: PathBuf,
    pub stored_target: PathBuf,
    pub target: PathBuf,
    /// The link already had a library row before this scan.
    pub existing_row: bool,
}

/// Decides which linked rows stay. A link whose target lies inside a
/// configured source folder is folded only when that target really became a
/// library row (`listed`: the real paths of the rows this scan found in the
/// source folders); a target the scan did not list (an extensionless object,
/// a file of a kind the scan skips) keeps its link's own row, so the game is
/// never lost from the library. Of
/// several links to one target only one stays: every link that already had a
/// row stays (state beats the tie-break), otherwise the smallest link path.
/// Returns the folded links with why.
pub fn fold_linked_rows(
    rows: &[LinkedRow],
    resolved_sources: &[PathBuf],
    listed: &std::collections::HashSet<PathBuf>,
) -> Vec<LinkDiagnostic> {
    let mut folded = Vec::new();
    let mut by_target: HashMap<&Path, Vec<&LinkedRow>> = HashMap::new();
    for row in rows {
        if !row.existing_row
            && resolved_sources
                .iter()
                .any(|source| row.target.starts_with(source))
            && listed.contains(&row.target)
        {
            folded.push(LinkDiagnostic {
                link: row.link.clone(),
                stored_target: row.stored_target.clone(),
                outcome: LinkOutcome::TargetInSource {
                    target: row.target.clone(),
                },
            });
            continue;
        }
        by_target.entry(row.target.as_path()).or_default().push(row);
    }
    for (target, mut group) in by_target {
        if group.len() < 2 {
            continue;
        }
        group.sort_by(|a, b| {
            b.existing_row
                .cmp(&a.existing_row)
                .then_with(|| a.link.cmp(&b.link))
        });
        let kept = group[0].link.clone();
        for row in &group[1..] {
            if row.existing_row {
                continue;
            }
            folded.push(LinkDiagnostic {
                link: row.link.clone(),
                stored_target: row.stored_target.clone(),
                outcome: LinkOutcome::DuplicateLink {
                    target: target.to_path_buf(),
                    kept: kept.clone(),
                },
            });
        }
    }
    folded.sort_by(|a, b| a.link.cmp(&b.link));
    folded
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const TABLE: &str = "\
22 1 8:1 / / rw - ext4 /dev/sda1 rw
40 22 0:50 / /mnt/remote rw - fuse.rclone remote: rw
41 22 8:2 / /mnt/local rw - ext4 /dev/sdb1 rw
";

    #[test]
    fn mount_table_marks_fuse_and_network_as_remote_and_matches_longest_prefix() {
        let resolver = LinkResolver::with_table(TABLE, None);
        assert_eq!(
            resolver.remote_mount_of(Path::new("/mnt/remote/a/b")),
            Some(PathBuf::from("/mnt/remote"))
        );
        assert_eq!(resolver.remote_mount_of(Path::new("/mnt/local/x")), None);
        assert_eq!(resolver.remote_mount_of(Path::new("/mnt/remotely")), None);
    }

    #[test]
    fn an_unchecked_remote_mount_is_never_entered_and_a_probe_runs_once_per_mount() {
        let mut resolver = LinkResolver::with_table(TABLE, None);
        assert_eq!(
            resolver.gate(Path::new("/mnt/remote/game.zip")),
            Err(BrokenLinkCause::NotChecked {
                mount: PathBuf::from("/mnt/remote")
            })
        );
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = calls.clone();
        let mut resolver = LinkResolver::with_table(
            TABLE,
            Some(Box::new(move |_| {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                RemoteVerdict::Unavailable
            })),
        );
        for _ in 0..3 {
            assert!(matches!(
                resolver.gate(Path::new("/mnt/remote/game.zip")),
                Err(BrokenLinkCause::StorageUnavailable { .. })
            ));
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        resolver.trust_mount_of(Path::new("/mnt/remote/source"));
        assert!(resolver.gate(Path::new("/mnt/remote/game.zip")).is_ok());
    }

    #[test]
    fn links_resolve_through_hops_and_relative_parents_and_report_loops_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("real/sub")).unwrap();
        fs::write(root.join("real/sub/game.sfc"), b"game").unwrap();
        fs::create_dir(root.join("src")).unwrap();
        symlink("../real/sub/game.sfc", root.join("src/one")).unwrap();
        symlink(root.join("src/one"), root.join("src/two")).unwrap();
        symlink(root.join("real"), root.join("dirlink")).unwrap();
        symlink("../dirlink/sub/../sub/game.sfc", root.join("src/three")).unwrap();
        symlink(root.join("src/loop_b"), root.join("src/loop_a")).unwrap();
        symlink(root.join("src/loop_a"), root.join("src/loop_b")).unwrap();
        symlink(root.join("nowhere/game.sfc"), root.join("src/broken")).unwrap();
        symlink(
            root.join("real/sub/game.sfc/x"),
            root.join("src/through_file"),
        )
        .unwrap();

        let mut resolver = LinkResolver::with_table("", None);
        let want = root.join("real/sub/game.sfc");
        let one = resolver.resolve(&root.join("src/one")).unwrap();
        assert_eq!((one.target.clone(), one.hops), (want.clone(), 1));
        assert!(one.metadata.is_file());
        let two = resolver.resolve(&root.join("src/two")).unwrap();
        assert_eq!((two.target, two.hops), (want.clone(), 2));
        let three = resolver.resolve(&root.join("src/three")).unwrap();
        assert_eq!(three.target, want);
        assert_eq!(
            resolver.resolve(&root.join("src/loop_a")).unwrap_err(),
            BrokenLinkCause::Loop
        );
        assert_eq!(
            resolver.resolve(&root.join("src/broken")).unwrap_err(),
            BrokenLinkCause::TargetMissing
        );
        assert_eq!(
            resolver
                .resolve(&root.join("src/through_file"))
                .unwrap_err(),
            BrokenLinkCause::TargetMissing
        );
        let facts = resolver.facts(&root.join("src/two")).unwrap();
        assert!(facts.target_available);
        assert_eq!(facts.hops, 2);
        assert_eq!(resolver.facts(&want), None);
        assert_eq!(
            resolver.resolve_path(&root.join("dirlink/sub")),
            Some(root.join("real/sub"))
        );
    }

    #[test]
    fn game_file_target_reads_through_a_library_link_and_binds_the_opened_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("library")).unwrap();
        fs::create_dir_all(root.join("other-drive")).unwrap();
        fs::write(root.join("other-drive/game.gb"), b"bytes").unwrap();
        fs::write(root.join("other-drive/empty.gb"), b"").unwrap();
        symlink(
            root.join("other-drive/game.gb"),
            root.join("library/game.gb"),
        )
        .unwrap();
        symlink(
            root.join("other-drive/empty.gb"),
            root.join("library/empty.gb"),
        )
        .unwrap();
        fs::write(root.join("library/plain.gb"), b"plain").unwrap();
        let roots = crate::safe_read::TrustedRoots::from_paths([root.join("library")]);

        let linked = game_file_target(&root.join("library/game.gb"), &roots).unwrap();
        assert!(linked.via_link && linked.outside_sources);
        assert_eq!(linked.binding.target, root.join("other-drive/game.gb"));
        assert_eq!(linked.binding.size, 5);
        let file = linked.file.into_file();
        assert!(linked.binding.still_matches(&file));

        let plain = game_file_target(&root.join("library/plain.gb"), &roots).unwrap();
        assert!(!plain.via_link && !plain.outside_sources);
        assert!(game_file_target(&root.join("library/empty.gb"), &roots).is_err());
        // Without trusted roots a link is still refused, as before.
        assert!(
            game_file_target(
                &root.join("library/game.gb"),
                &crate::safe_read::TrustedRoots::none()
            )
            .is_err()
        );
        // A replaced target no longer matches the binding taken earlier.
        fs::remove_file(root.join("other-drive/game.gb")).unwrap();
        fs::write(root.join("other-drive/game.gb"), b"other bytes").unwrap();
        let again = fs::File::open(root.join("other-drive/game.gb")).unwrap();
        assert!(!linked.binding.still_matches(&again));
    }

    #[test]
    fn system_and_private_places_are_never_read_through_a_link() {
        assert!(read_refused(Path::new("/proc/self/environ")).is_some());
        assert!(read_refused(Path::new("/dev/sda")).is_some());
        assert!(read_refused(Path::new("/run/user/1000/x")).is_some());
        for system in ["/etc/shadow", "/boot/vmlinuz", "/root/game.gb"] {
            assert!(read_refused(Path::new(system)).is_some(), "{system}");
        }
        for games in [
            "/opt/games/g.gb",
            "/srv/g.gb",
            "/var/games/g.gb",
            "/rootfs/g.gb",
        ] {
            assert!(read_refused(Path::new(games)).is_none(), "{games}");
        }
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            assert!(read_refused(&home.join(".ssh/id_ed25519")).is_some());
            assert!(read_refused(&home.join("Games/game.gb")).is_none());
        }
        assert!(read_refused(Path::new("/mnt/games/game.gb")).is_none());
    }

    fn row(link: &str, target: &str, existing: bool) -> LinkedRow {
        LinkedRow {
            link: PathBuf::from(link),
            stored_target: PathBuf::from(target),
            target: PathBuf::from(target),
            existing_row: existing,
        }
    }

    #[test]
    fn folding_keeps_one_row_per_target_prefers_existing_rows_and_drops_links_into_sources() {
        let folded = fold_linked_rows(
            &[
                row("/s/b", "/x/game", false),
                row("/s/a", "/x/game", false),
                row("/s/in_source", "/lib/game", false),
                row("/s/old_in_source", "/lib/other", true),
                row("/s/z_existing", "/x/two", true),
                row("/s/a_new", "/x/two", false),
                row("/s/solo", "/x/solo", false),
                row("/s/unlisted", "/lib/not-a-row", false),
            ],
            &[PathBuf::from("/lib")],
            &["/lib/game", "/lib/other"].map(PathBuf::from).into(),
        );
        let summary: Vec<(String, String)> = folded
            .iter()
            .map(|d| {
                let what = match &d.outcome {
                    LinkOutcome::TargetInSource { .. } => "in_source".to_string(),
                    LinkOutcome::DuplicateLink { kept, .. } => {
                        format!("kept {}", kept.display())
                    }
                    other => format!("{other:?}"),
                };
                (d.link.display().to_string(), what)
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("/s/a_new".into(), "kept /s/z_existing".into()),
                ("/s/b".into(), "kept /s/a".into()),
                ("/s/in_source".into(), "in_source".into()),
            ]
        );
    }
}
