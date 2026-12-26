//! Read-only emulator environment discovery.
//!
//! This module only discovers and reports what already exists on disk for
//! a given emulator - installation profiles, configured paths, and
//! installed cores - never matching, planning, or mutating anything. See
//! `docs/RETROARCH_ENVIRONMENT.md` for the full design record.
//!
//! Originally nothing here was imported by, or imported from,
//! `patch_manager` - each was a self-contained sibling. That changed with
//! `patch_manager::retroarch` (see `docs/RETROARCH_PATCH_PREVIEW.md`),
//! which deliberately reuses [`retroarch::discover_retroarch_environment`]
//! and this module's read-only filesystem trait rather than rediscovering
//! the same paths a second time. The reverse import still does not exist:
//! nothing in this module imports from `patch_manager`, and no type,
//! plan ID, JSON shape, or CLI output of the original PCSX2-only
//! `patch_manager` code, nor of `retroarch-environment` itself, changed to
//! allow this. The read-only filesystem abstraction below intentionally
//! duplicates the *pattern* already proven by `patch_manager::pcsx2`'s
//! `ReadOnlyFilesystem` (probe without following the final path
//! component) rather than sharing code with it - only a second
//! environment-discovery target would justify extracting a shared trait.
//!
//! Two frontends are implemented: RetroArch (in [`retroarch`]) and ES-DE
//! (in [`es_de`]). No generic `EmulatorEnvironmentAdapter` trait exists
//! yet - each module still defines its own local `Diagnostic`/severity/
//! category vocabulary rather than sharing one, since a shared trait was
//! deliberately deferred until a second implementation actually existed
//! to prove its shape - see the module doc comment on
//! `patch_manager::adapter`. [`es_de`] only reuses this module's
//! [`ReadOnlyHostFilesystem`]/[`EncodedPath`]/[`FsProbe`] primitives; it
//! does not import from, or get imported by, [`retroarch`].

pub mod es_de;
pub mod es_de_metadata;
pub mod es_de_title_match;
pub mod fbneo;
pub mod mame;
pub mod retroarch;

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use serde::Serialize;

/// A filesystem path rendered for stable JSON output. Unlike deriving
/// `Serialize` directly on `PathBuf` (which several existing types in
/// this crate do, e.g. `ArchiveStatus::archive_path` and
/// `patch_manager::adapter::InstallationCandidate::data_root`), this
/// never fails to serialize: a non-UTF-8 path renders as its lossy
/// (replacement-character) form with `lossy: true`, rather than
/// producing a `serde_json` error. No byte-preserving path JSON format
/// already existed in this codebase to reuse; this is a new, minimal one
/// introduced for this module. Ordering/equality for internal sorting
/// purposes is done on the original `PathBuf`/`OsString` before
/// conversion to this type, not on `EncodedPath` itself - see
/// `retroarch::assemble_report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EncodedPath {
    /// Lossy UTF-8 rendering of the path, always present and always
    /// valid JSON text.
    pub display: String,
    /// `true` if `display` is a lossy, non-reversible rendering (the
    /// real path contains bytes that are not valid UTF-8).
    pub lossy: bool,
}

impl EncodedPath {
    pub fn from_path(path: &Path) -> Self {
        match path.to_str() {
            Some(text) => Self {
                display: text.to_string(),
                lossy: false,
            },
            None => Self {
                display: path.to_string_lossy().into_owned(),
                lossy: true,
            },
        }
    }

    pub fn from_os_string(value: &std::ffi::OsStr) -> Self {
        Self::from_path(Path::new(value))
    }
}

/// Classification of one path's final component, without following it if
/// it is itself a symlink. Produced by `symlink_metadata`, never `metadata`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FsProbe {
    PresentFile,
    PresentDirectory,
    Missing,
    /// The final path component is itself a symlink. Never followed by
    /// this module for configured paths, core files, or `.info` files -
    /// see the module-level symlink policy note on
    /// [`ReadOnlyHostFilesystem`].
    Symlink,
    /// Exists, is not a symlink, but is neither a regular file nor a
    /// directory (FIFO, socket, device node, ...).
    WrongType,
    Inaccessible,
    IoError,
}

/// Classification used only for native executable discovery via `PATH`,
/// which conventionally *does* follow symlinks (many real `retroarch`
/// binaries on disk are symlinks, e.g. via `update-alternatives`). This
/// is a deliberate, narrowly-scoped exception to the no-follow policy
/// used everywhere else in this module - see
/// `retroarch::discover_native_executables`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutableProbe {
    RegularExecutable,
    NotExecutable,
    Missing,
    WrongType,
    Inaccessible,
    IoError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub file_name: OsString,
    pub probe: FsProbe,
    /// Final-component no-follow size from `symlink_metadata`. Present
    /// for regular files and symlinks; `None` when metadata could not be
    /// read. Callers must still use `probe` to decide whether content may
    /// be opened.
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedReadResult {
    Ok(Vec<u8>),
    NotFound,
    WrongType,
    Symlink,
    Inaccessible,
    IoError,
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedListResult {
    Ok(Vec<DirEntryInfo>),
    NotFound,
    WrongType,
    Symlink,
    Inaccessible,
    IoError,
    TooLarge,
}

/// Read-only filesystem capability this module needs. No write, create,
/// delete, rename, or execute method exists on this trait, and no
/// implementation of it may add one.
///
/// Symlink policy: [`Self::probe`], [`Self::read_bounded`], and
/// [`Self::list_dir_bounded`] never follow a symlink at the *final*
/// path component (`symlink_metadata`, not `metadata`); a bounded read
/// or listing whose target is itself a symlink returns `Symlink`/
/// `BoundedReadResult::Symlink` without opening it. This module does not
/// use `openat2`/`RESOLVE_NO_SYMLINKS` or any other race-resistant
/// primitive, so there is an inherent, unavoidable gap between a probe
/// and a subsequent read on POSIX filesystems (the same limitation
/// already documented for `patch_manager`'s retrieval/inspection code).
/// The practical exposure is small: content read through this trait is
/// bounded, never executed, and never trusted beyond parsing a handful
/// of known text fields. Ancestor directories are *not* specially
/// guarded against symlinks; the operating system resolves them
/// normally, which is the same behavior every other filesystem-reading
/// command in this codebase already has.
pub trait ReadOnlyHostFilesystem {
    fn probe(&self, path: &Path) -> FsProbe;
    /// Whether this user may create files in an existing directory, by a
    /// read-only permission check (`access(2)`); nothing is written.
    /// `None` when it cannot be determined (the default for injected test
    /// filesystems).
    fn directory_writable(&self, _path: &Path) -> Option<bool> {
        None
    }
    /// Final-component no-follow size for an existing filesystem object.
    /// Returns `None` when metadata is unavailable. Callers must pair this
    /// with [`Self::probe`] before treating the object as a regular file.
    fn size_no_follow(&self, _path: &Path) -> Option<u64> {
        None
    }
    /// Follows symlinks (`metadata`, not `symlink_metadata`) - used only
    /// for native executable discovery via `PATH`. See
    /// [`ExecutableProbe`].
    fn probe_executable(&self, path: &Path) -> ExecutableProbe;
    /// Resolves one PATH executable candidate to the exact regular file
    /// that would be executed. The default keeps injected/test filesystems
    /// source-compatible and returns the candidate itself after the same
    /// executable probe; the host implementation canonicalizes symlinks and
    /// then re-checks the resolved target as a regular executable file.
    ///
    /// RetroArch discovery records this resolved path, not a PATH symlink.
    /// That keeps readiness and launch preflight in agreement without
    /// weakening preflight's rule that the final executable path itself
    /// must not be a symlink.
    fn resolve_executable(&self, path: &Path) -> Option<std::path::PathBuf> {
        (self.probe_executable(path) == ExecutableProbe::RegularExecutable)
            .then(|| path.to_path_buf())
    }
    /// Probe for a *firmware* candidate path: like [`Self::probe`], except
    /// that a symlink is resolved (see [`HostReadOnlyFilesystem`]'s
    /// implementation for the full trust rules) and the outcome describes
    /// the RESOLVED target, so a link to a regular file is `PresentFile`
    /// (exactly as the real file would be), a link to a directory is
    /// `PresentDirectory`, and a dangling/looping/non-regular link is
    /// `Missing`/`WrongType`. Never `Symlink`.
    ///
    /// The default is the no-follow [`Self::probe`] (a symlink stays
    /// `Symlink`, which callers treat as unknown): fakes and any filesystem
    /// that has not opted in keep the fail-closed behaviour.
    fn probe_firmware_candidate(&self, path: &Path) -> FsProbe {
        self.probe(path)
    }
    /// Reads at most `max_bytes` bytes. `BoundedReadResult::TooLarge` if
    /// the file is larger; the oversized content is never partially
    /// trusted as a truncated prefix.
    fn read_bounded(&self, path: &Path, max_bytes: usize) -> BoundedReadResult;
    /// Bounded executable header, used only to distinguish native binaries
    /// from launcher scripts. An oversized script is never parsed partially.
    fn executable_header(&self, path: &Path) -> BoundedReadResult {
        self.read_bounded(path, 16 * 1024)
    }
    /// Non-recursive listing bounded to `max_entries`.
    /// `BoundedListResult::TooLarge` if the directory has more entries;
    /// no partial listing is returned in that case.
    fn list_dir_bounded(&self, path: &Path, max_entries: usize) -> BoundedListResult;
    /// Whether the executable permission bit is set on a *regular file*,
    /// checked with `symlink_metadata` (final-component no-follow) -
    /// distinct from [`Self::probe_executable`], which follows symlinks
    /// and is used only for `PATH`-based native executable lookup.
    /// Returns `None` when the final path component is not a regular
    /// file at all (missing, a symlink, a directory, or inaccessible);
    /// callers should already have `Self::probe`d the path to
    /// `FsProbe::PresentFile` before this result is meaningful.
    fn probe_regular_file_executable_bit(&self, path: &Path) -> Option<bool>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HostReadOnlyFilesystem;

impl HostReadOnlyFilesystem {
    fn probe_metadata(metadata: io::Result<fs::Metadata>) -> FsProbe {
        match metadata {
            Ok(metadata) => {
                let file_type = metadata.file_type();
                if file_type.is_symlink() {
                    FsProbe::Symlink
                } else if file_type.is_dir() {
                    FsProbe::PresentDirectory
                } else if file_type.is_file() {
                    FsProbe::PresentFile
                } else {
                    FsProbe::WrongType
                }
            }
            Err(error) => io_error_to_probe(&error),
        }
    }
}

fn io_error_to_probe(error: &io::Error) -> FsProbe {
    match error.kind() {
        io::ErrorKind::NotFound => FsProbe::Missing,
        io::ErrorKind::PermissionDenied => FsProbe::Inaccessible,
        _ => FsProbe::IoError,
    }
}

impl ReadOnlyHostFilesystem for DirectFilesystem {
    fn executable_header(&self, path: &Path) -> BoundedReadResult {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) => return bounded_read_error(&error),
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return BoundedReadResult::WrongType;
        }
        let mut bytes = Vec::new();
        match file.take(16 * 1024 + 1).read_to_end(&mut bytes) {
            Ok(_) if bytes.starts_with(b"\x7fELF") => BoundedReadResult::Ok(bytes[..4].to_vec()),
            Ok(_) if bytes.len() > 16 * 1024 => BoundedReadResult::TooLarge,
            Ok(_) => BoundedReadResult::Ok(bytes),
            Err(error) => bounded_read_error(&error),
        }
    }
    fn probe(&self, path: &Path) -> FsProbe {
        HostReadOnlyFilesystem::probe_metadata(fs::symlink_metadata(path))
    }

    fn directory_writable(&self, path: &Path) -> Option<bool> {
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `path` is a valid NUL-terminated string for the call.
        if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0 {
            return Some(true);
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EACCES | libc::EROFS | libc::EPERM) => Some(false),
            _ => None,
        }
    }

    /// Resolve-and-verify probe for firmware candidates.
    ///
    /// Trust decisions (all read-only, no bytes are read, nothing is hashed):
    /// - A non-symlink is probed exactly as [`HostReadOnlyFilesystem::probe`] does.
    /// - A symlink is resolved with `canonicalize` (follows chains and
    ///   relative links). `NotFound` (dangling) and `ELOOP` (loop) are
    ///   `Missing`: the firmware is not usable, so a required one blocks
    ///   launch exactly like an absent file. Permission errors stay
    ///   `Inaccessible`, other errors `IoError` (both read as unknown by
    ///   callers, as for real files).
    /// - The canonical target must be a regular file (or, for a parent
    ///   component, a directory). Anything else (device, FIFO, socket) is
    ///   `WrongType`. For a regular file the canonical path is then opened
    ///   `O_RDONLY|O_NOFOLLOW|O_NONBLOCK|O_NOCTTY|O_CLOEXEC` (never blocks
    ///   on a FIFO; never becomes a controlling tty) and the OPENED
    ///   descriptor is `fstat`ed, so the thing validated is the thing
    ///   opened and an unreadable target is not reported present.
    /// - The target may lie anywhere the user's account can read: the link
    ///   lives in the user's own RetroArch system directory, which the user
    ///   controls, and the probe reads zero content bytes - it only learns
    ///   "a readable regular file is there". Nothing is ever written
    ///   through a link. Authenticity is NOT inferred: the result is the
    ///   same `PresentFile` a real unhashed file gets, which callers map to
    ///   `PresentUnverified`.
    fn probe_firmware_candidate(&self, path: &Path) -> FsProbe {
        use std::os::unix::fs::OpenOptionsExt;

        let first = self.probe(path);
        if first != FsProbe::Symlink {
            return first;
        }
        let canonical = match fs::canonicalize(path) {
            Ok(canonical) => canonical,
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return FsProbe::Missing,
            Err(error) => return io_error_to_probe(&error),
        };
        let resolved = HostReadOnlyFilesystem::probe_metadata(fs::symlink_metadata(&canonical));
        match resolved {
            FsProbe::PresentDirectory => return FsProbe::PresentDirectory,
            FsProbe::PresentFile => {}
            // A canonical path is never a symlink; treat a race as unknown.
            FsProbe::Symlink => return FsProbe::IoError,
            other => return other,
        }
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(&canonical)
        {
            Ok(file) => file,
            Err(error) => return io_error_to_probe(&error),
        };
        match file.metadata() {
            Ok(metadata) if metadata.is_file() => FsProbe::PresentFile,
            Ok(_) => FsProbe::WrongType,
            Err(error) => io_error_to_probe(&error),
        }
    }

    fn size_no_follow(&self, path: &Path) -> Option<u64> {
        fs::symlink_metadata(path)
            .ok()
            .map(|metadata| metadata.len())
    }

    fn probe_executable(&self, path: &Path) -> ExecutableProbe {
        use std::os::unix::fs::PermissionsExt;

        match fs::metadata(path) {
            Ok(metadata) => {
                if !metadata.file_type().is_file() {
                    return ExecutableProbe::WrongType;
                }
                if metadata.permissions().mode() & 0o111 != 0 {
                    ExecutableProbe::RegularExecutable
                } else {
                    ExecutableProbe::NotExecutable
                }
            }
            Err(error) => match error.kind() {
                io::ErrorKind::NotFound => ExecutableProbe::Missing,
                io::ErrorKind::PermissionDenied => ExecutableProbe::Inaccessible,
                _ => ExecutableProbe::IoError,
            },
        }
    }

    fn resolve_executable(&self, path: &Path) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;

        let resolved = fs::canonicalize(path).ok()?;
        let metadata = fs::symlink_metadata(&resolved).ok()?;
        if metadata.file_type().is_file() && metadata.permissions().mode() & 0o111 != 0 {
            Some(resolved)
        } else {
            None
        }
    }

    fn read_bounded(&self, path: &Path, max_bytes: usize) -> BoundedReadResult {
        match self.probe(path) {
            FsProbe::Missing => return BoundedReadResult::NotFound,
            FsProbe::Symlink => return BoundedReadResult::Symlink,
            FsProbe::PresentDirectory | FsProbe::WrongType => return BoundedReadResult::WrongType,
            FsProbe::Inaccessible => return BoundedReadResult::Inaccessible,
            FsProbe::IoError => return BoundedReadResult::IoError,
            FsProbe::PresentFile => {}
        }
        use std::io::Read;
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) => return bounded_read_error(&error),
        };
        let mut buffer = Vec::new();
        match file.take(max_bytes as u64 + 1).read_to_end(&mut buffer) {
            Ok(_) => {
                if buffer.len() > max_bytes {
                    BoundedReadResult::TooLarge
                } else {
                    BoundedReadResult::Ok(buffer)
                }
            }
            Err(error) => bounded_read_error(&error),
        }
    }

    fn list_dir_bounded(&self, path: &Path, max_entries: usize) -> BoundedListResult {
        match self.probe(path) {
            FsProbe::Missing => return BoundedListResult::NotFound,
            FsProbe::Symlink => return BoundedListResult::Symlink,
            FsProbe::PresentFile | FsProbe::WrongType => return BoundedListResult::WrongType,
            FsProbe::Inaccessible => return BoundedListResult::Inaccessible,
            FsProbe::IoError => return BoundedListResult::IoError,
            FsProbe::PresentDirectory => {}
        }
        let read_dir = match fs::read_dir(path) {
            Ok(read_dir) => read_dir,
            Err(error) => return bounded_list_error(&error),
        };
        let mut entries = Vec::new();
        for entry in read_dir {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return bounded_list_error(&error),
            };
            if entries.len() >= max_entries {
                return BoundedListResult::TooLarge;
            }
            // `DirEntry::metadata` follows a final-component symlink.
            // The abstraction's documented contract is no-follow, so use
            // `symlink_metadata` directly and derive both fields from the
            // same observation.
            let metadata = fs::symlink_metadata(entry.path());
            let size_bytes = metadata.as_ref().ok().map(fs::Metadata::len);
            let entry_probe = HostReadOnlyFilesystem::probe_metadata(metadata);
            entries.push(DirEntryInfo {
                file_name: entry.file_name(),
                probe: entry_probe,
                size_bytes,
            });
        }
        BoundedListResult::Ok(entries)
    }

    fn probe_regular_file_executable_bit(&self, path: &Path) -> Option<bool> {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.file_type().is_file() {
            return None;
        }
        Some(metadata.permissions().mode() & 0o111 != 0)
    }
}

/// The host filesystem as it is, every look made directly. [`HostReadOnlyFilesystem`]
/// sends each look here through the reading check's gate, when one runs.
#[derive(Debug, Clone, Copy, Default)]
struct DirectFilesystem;

/// Every look of [`HostReadOnlyFilesystem`] goes through the gate of the
/// reading check running on this thread ([`crate::bounded_paths::with_gate`]);
/// outside a check it is made directly, as before. A look that gets no answer
/// is an I/O error at once (never "missing").
impl ReadOnlyHostFilesystem for HostReadOnlyFilesystem {
    fn probe(&self, path: &Path) -> FsProbe {
        gated(path, |path| DirectFilesystem.probe(path), FsProbe::IoError)
    }
    fn directory_writable(&self, path: &Path) -> Option<bool> {
        gated(path, |path| DirectFilesystem.directory_writable(path), None)
    }
    fn size_no_follow(&self, path: &Path) -> Option<u64> {
        gated(path, |path| DirectFilesystem.size_no_follow(path), None)
    }
    fn probe_executable(&self, path: &Path) -> ExecutableProbe {
        gated(
            path,
            |path| DirectFilesystem.probe_executable(path),
            ExecutableProbe::IoError,
        )
    }
    fn resolve_executable(&self, path: &Path) -> Option<std::path::PathBuf> {
        gated(path, |path| DirectFilesystem.resolve_executable(path), None)
    }
    fn probe_firmware_candidate(&self, path: &Path) -> FsProbe {
        gated(
            path,
            |path| DirectFilesystem.probe_firmware_candidate(path),
            FsProbe::IoError,
        )
    }
    fn read_bounded(&self, path: &Path, max_bytes: usize) -> BoundedReadResult {
        gated(
            path,
            move |path| DirectFilesystem.read_bounded(path, max_bytes),
            BoundedReadResult::IoError,
        )
    }
    fn executable_header(&self, path: &Path) -> BoundedReadResult {
        gated(
            path,
            |path| DirectFilesystem.executable_header(path),
            BoundedReadResult::IoError,
        )
    }
    fn list_dir_bounded(&self, path: &Path, max_entries: usize) -> BoundedListResult {
        gated(
            path,
            move |path| DirectFilesystem.list_dir_bounded(path, max_entries),
            BoundedListResult::IoError,
        )
    }
    fn probe_regular_file_executable_bit(&self, path: &Path) -> Option<bool> {
        gated(
            path,
            |path| DirectFilesystem.probe_regular_file_executable_bit(path),
            None,
        )
    }
}

/// `look` at `path` through this thread's gate; `no_answer` when the storage
/// did not answer.
fn gated<T: Send + 'static>(
    path: &Path,
    look: impl FnOnce(&Path) -> T + Send + 'static,
    no_answer: T,
) -> T {
    let asked = path.to_path_buf();
    crate::bounded_paths::look(path, move || look(&asked))
        .answered()
        .unwrap_or(no_answer)
}

fn bounded_read_error(error: &io::Error) -> BoundedReadResult {
    match error.kind() {
        io::ErrorKind::NotFound => BoundedReadResult::NotFound,
        io::ErrorKind::PermissionDenied => BoundedReadResult::Inaccessible,
        _ => BoundedReadResult::IoError,
    }
}

fn bounded_list_error(error: &io::Error) -> BoundedListResult {
    match error.kind() {
        io::ErrorKind::NotFound => BoundedListResult::NotFound,
        io::ErrorKind::PermissionDenied => BoundedListResult::Inaccessible,
        _ => BoundedListResult::IoError,
    }
}

/// Raw-byte comparison matching `PathBuf`/`OsStr`'s own `Ord` on Unix
/// (component-wise byte comparison) - used as the single sorting
/// primitive throughout `retroarch` so "sort by raw filename/path bytes"
/// never needs a bespoke comparator.
pub(crate) fn os_str_bytes(value: &std::ffi::OsStr) -> &[u8] {
    value.as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn encoded_path_is_not_lossy_for_valid_utf8() {
        let encoded = EncodedPath::from_path(Path::new("/home/dave/.config/retroarch"));
        assert_eq!(encoded.display, "/home/dave/.config/retroarch");
        assert!(!encoded.lossy);
    }

    #[test]
    fn encoded_path_never_fails_for_non_utf8_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let raw = std::ffi::OsString::from_vec(b"/tmp/bad-\x80-name".to_vec());
        let encoded = EncodedPath::from_path(&PathBuf::from(raw));
        assert!(encoded.lossy);
        assert!(encoded.display.contains('\u{FFFD}'));
        // Must serialize successfully - the whole point of this type.
        let json = serde_json::to_string(&encoded).unwrap();
        assert!(json.contains("\"lossy\":true"));
    }

    #[test]
    fn host_filesystem_probe_distinguishes_file_directory_and_missing() {
        let root = std::env::temp_dir().join(format!(
            "archivefs-emulator-env-probe-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("dir")).unwrap();
        fs::write(root.join("file.txt"), b"hi").unwrap();

        let fs_probe = HostReadOnlyFilesystem;
        assert_eq!(fs_probe.probe(&root.join("dir")), FsProbe::PresentDirectory);
        assert_eq!(fs_probe.probe(&root.join("file.txt")), FsProbe::PresentFile);
        assert_eq!(fs_probe.probe(&root.join("missing")), FsProbe::Missing);

        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn bounded_directory_listing_does_not_follow_final_component_symlinks() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "archivefs-emulator-env-list-symlink-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("real-directory")).unwrap();
        fs::write(root.join("real-file"), b"payload").unwrap();
        symlink(root.join("real-directory"), root.join("directory-link")).unwrap();
        symlink(root.join("real-file"), root.join("file-link")).unwrap();

        let entries = match HostReadOnlyFilesystem.list_dir_bounded(&root, 16) {
            BoundedListResult::Ok(entries) => entries,
            other => panic!("unexpected listing result: {other:?}"),
        };
        let probes = entries
            .into_iter()
            .map(|entry| (entry.file_name, entry.probe))
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            probes.get(std::ffi::OsStr::new("directory-link")),
            Some(&FsProbe::Symlink)
        );
        assert_eq!(
            probes.get(std::ffi::OsStr::new("file-link")),
            Some(&FsProbe::Symlink)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn host_filesystem_probe_reports_symlink_without_following() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!(
            "archivefs-emulator-env-symlink-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("real.txt"), b"hi").unwrap();
        symlink(root.join("real.txt"), root.join("link.txt")).unwrap();

        let fs_probe = HostReadOnlyFilesystem;
        assert_eq!(fs_probe.probe(&root.join("link.txt")), FsProbe::Symlink);
        assert_eq!(
            fs_probe.read_bounded(&root.join("link.txt"), 1024),
            BoundedReadResult::Symlink
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn host_filesystem_read_bounded_reports_too_large_without_trusting_prefix() {
        let root = std::env::temp_dir().join(format!(
            "archivefs-emulator-env-toolarge-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("big.txt"), vec![b'x'; 10]).unwrap();

        let fs_probe = HostReadOnlyFilesystem;
        assert_eq!(
            fs_probe.read_bounded(&root.join("big.txt"), 5),
            BoundedReadResult::TooLarge
        );
        assert_eq!(
            fs_probe.read_bounded(&root.join("big.txt"), 10),
            BoundedReadResult::Ok(vec![b'x'; 10])
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn host_filesystem_list_dir_bounded_reports_too_large() {
        let root = std::env::temp_dir().join(format!(
            "archivefs-emulator-env-listtoolarge-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for index in 0..5 {
            fs::write(root.join(format!("entry-{index}")), b"x").unwrap();
        }

        let fs_probe = HostReadOnlyFilesystem;
        assert_eq!(
            fs_probe.list_dir_bounded(&root, 3),
            BoundedListResult::TooLarge
        );
        match fs_probe.list_dir_bounded(&root, 5) {
            BoundedListResult::Ok(entries) => assert_eq!(entries.len(), 5),
            other => panic!("expected Ok, got {other:?}"),
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn host_filesystem_does_not_create_or_modify_anything() {
        let root = std::env::temp_dir().join(format!(
            "archivefs-emulator-env-readonly-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let fs_probe = HostReadOnlyFilesystem;
        let _ = fs_probe.probe(&root.join("nonexistent"));
        let _ = fs_probe.list_dir_bounded(&root.join("nonexistent-dir"), 10);
        let _ = fs_probe.read_bounded(&root.join("nonexistent-file"), 10);

        let entries: Vec<_> = fs::read_dir(&root).unwrap().collect();
        assert!(
            entries.is_empty(),
            "no file or directory should have been created"
        );

        let _ = fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod gated_host_filesystem_tests {
    use super::*;
    use crate::bounded_paths::{PathGate, with_gate};
    use crate::repair::duplicate_storage::StorageMap;
    use std::time::{Duration, Instant};

    /// Review (replaces the removed RetroArch-settings test): inside a
    /// reading check every look of the host filesystem, which RetroArch's
    /// settings discovery reads through, goes through the check's gate. On
    /// a drive set aside as not answering each comes back at once as an I/O
    /// error, never as "missing"; outside a check the same look is direct.
    #[test]
    fn host_filesystem_looks_in_a_check_go_only_through_the_gate() {
        let table =
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:91 / /net-ra-settings-test rw - nfs4 s:/x rw\n";
        let gate = || {
            std::sync::Arc::new(PathGate::with(
                StorageMap::from_mountinfo(table),
                Duration::from_millis(100),
                Duration::MAX,
            ))
        };
        let settings = Path::new("/net-ra-settings-test/.config/retroarch/retroarch.cfg");
        let folder = Path::new("/net-ra-settings-test/.config/retroarch");
        // Outside a check: direct (the path is simply not there).
        assert_eq!(HostReadOnlyFilesystem.probe(settings), FsProbe::Missing);
        // The drive stops answering.
        let (release, held) = std::sync::mpsc::channel::<()>();
        assert_eq!(gate().ask(settings, move || held.recv().is_ok()), None);
        let started = Instant::now();
        with_gate(&gate(), || {
            let fs = HostReadOnlyFilesystem;
            assert_eq!(fs.probe(settings), FsProbe::IoError);
            assert!(matches!(
                fs.read_bounded(settings, 4096),
                BoundedReadResult::IoError
            ));
            assert!(matches!(
                fs.list_dir_bounded(folder, 64),
                BoundedListResult::IoError
            ));
            assert_eq!(fs.size_no_follow(settings), None);
        });
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        let _ = release.send(());
    }
}
