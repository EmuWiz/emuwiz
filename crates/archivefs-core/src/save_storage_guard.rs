//! Saves on storage where EmuWiz cannot watch the file (owner 2026-12-22).
//!
//! On network drives and on drives made by a program (FUSE such as
//! mergerfs or rclone, overlayfs, ZFS), a kernel lease cannot prove that
//! nothing else is writing the save: a write through another path, a backing
//! store or another computer never breaks it. There, every save writer falls
//! back to the strict process scan, which on an ordinary desktop cannot read
//! every process and so answers "not known". Unknown is never treated as
//! closed, so the writers refuse. That protection stays exactly as it is.
//!
//! What this module adds is only:
//!
//! - [`unwatchable_save`]: asked by a page when it loads a save, so the write
//!   button can be disabled with the reason *before* the person goes through
//!   a preview and a confirmation. It answers with the writers' own closure
//!   decision ([`restore_quiescence_creating`]), so it says "cannot" exactly
//!   when the writer would refuse because of the storage, and never on a
//!   setup where the writer works today (a complete scan as root or in a
//!   container).
//! - One shared sentence, before an attempt ([`CANNOT_CHANGE_HERE`]) and when
//!   a writer refuses ([`refused_here`]); the filesystem's name goes under
//!   Advanced details. It never says "close the emulator": that would not help.
//! - [`copy_save_to_this_computer`]: the safe alternative. It only reads the
//!   original, writes a new file on a local drive, checks it by SHA-256 and
//!   never overwrites anything. The game keeps using the original; the
//!   result says so, and how the person puts the copy in place themselves.
use crate::memory_card_inventory::restore_guard::card_storage_unprotectable;
use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::SaveQuiescenceRequirement;
use crate::save_snapshots::history::{restore_quiescence_creating, snapshot_closure_supported};
use crate::save_snapshots::tree_restore::safety::QuiescenceProvider;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Shown on a disabled write button, before any attempt.
pub const CANNOT_CHANGE_HERE: &str = "EmuWiz can't change saves in this folder. It's on a network or special drive where EmuWiz can't make sure that nothing else is using the save. Copy the save to a drive in this computer first, or make the change in the emulator itself.";

/// Said with the copy: the game does not see it by itself.
pub const COPY_IS_SEPARATE: &str = "The game keeps using the original save. When you want to play with the copy, you put it in place yourself; EmuWiz never copies changes back to the original.";

/// The way out named wherever a writer refuses on such a drive.
pub const COPY_FROM_SAVES_PAGE: &str = "To keep a checked copy on this computer, use \u{201c}Copy this save to this computer\u{2026}\u{201d} on the game's Saves page.";

/// Shown with a save listed under a game only by its file name: no
/// ownership is claimed for it or for a copy of it.
pub const NOT_SURE_WHOSE: &str = "EmuWiz isn't sure this save belongs to this game, so it keeps no backups of it as this game's save. A copy made here is only a copy of this file.";

/// The same, when backups taken before Play with cheats are listed for it.
pub const BACKUPS_START_WHEN_TRACKED_SOME_KEPT: &str = "EmuWiz isn't sure this save belongs to this game, so it makes no new backups of it yet; the ones kept before Play with cheats are listed with this game's earlier saves. Play the game from EmuWiz: when EmuWiz sees the game read this save, it offers \u{201c}Track this save from now on\u{2026}\u{201d}, and backups start once you confirm.";

/// Said with every copy made from such a drive: what two matching reads
/// prove, and what they don't (as for checked copies).
pub const COPY_WHILE_UNSURE: &str = "EmuWiz couldn't tell whether the game was open while it copied. It read the save twice and both readings matched, which shows only that the contents were the same at those two moments; it doesn't prove the save was complete.";

/// The same save on an ordinary drive: how backups can start.
pub const BACKUPS_START_WHEN_TRACKED: &str = "EmuWiz isn't sure this save belongs to this game, so it keeps no backups of it yet. Play the game from EmuWiz: when EmuWiz sees the game read this save, it offers \u{201c}Track this save from now on\u{2026}\u{201d}, and backups start once you confirm.";

/// Said when the save cannot be copied to this computer (yet): a folder
/// save, or a file over [`MAX_COPY_BYTES`].
pub const CANNOT_COPY_YET: &str = "EmuWiz can't make a working copy of this save yet: it copies single save files up to 64 MiB, and this save is a folder or a larger file.";

/// When there is no save file here to copy (it does not exist yet).
pub const NOTHING_TO_COPY: &str = "There is no save file here to copy yet.";

/// When the save is a link, or its details cannot be read.
pub const CANNOT_COPY_THIS: &str =
    "EmuWiz can't copy this save: it is a link to another file, or its details could not be read.";

/// [`CANNOT_CHANGE_HERE`] for a save that cannot be copied: it does not
/// suggest copying it first.
pub const CANNOT_CHANGE_HERE_NO_COPY: &str = "EmuWiz can't change saves in this folder. It's on a network or special drive where EmuWiz can't make sure that nothing else is using the save. Make the change in the emulator itself.";

/// The one sentence for a working copy: where it is, that the game still
/// uses the original, and how the person puts it in place themselves.
pub fn put_in_place(copy: &Path, original: &Path) -> String {
    format!(
        "Your working copy is at {}, but the game still uses the original save at {}. To play with the copy, close the emulator on every device that uses this save, keep a copy of the original, then copy the working copy over the original, using the original's file name.",
        copy.display(),
        original.display()
    )
}

/// The same sentence when a writer has refused.
pub fn refused_here() -> String {
    format!("Nothing was changed. {CANNOT_CHANGE_HERE}")
}

/// For a writer about to say it could not tell whether the emulator is
/// closed for the save at `save`: the shared sentence instead when the
/// reason is the drive the save is on (never "close the emulator", which
/// would not help there). The writer's decision is not changed.
pub fn closure_unknown_words(save: &Path, otherwise: impl Into<String>) -> String {
    if !on_unwatchable_storage(save) {
        otherwise.into()
    } else if why_not_copyable(save).is_some() {
        // A folder (kept disks) or a save EmuWiz cannot copy: never told to
        // copy it first.
        format!("Nothing was changed. {CANNOT_CHANGE_HERE_NO_COPY}")
    } else {
        format!("{} {COPY_FROM_SAVES_PAGE}", refused_here())
    }
}

/// [`closure_unknown_words`] for a writer whose save may have no
/// "Copy this save to this computer" on the Saves page (the Save Editor opens
/// any file): the shared sentence without naming that button.
pub fn closure_unknown_words_naming_no_button(save: &Path, otherwise: impl Into<String>) -> String {
    if !on_unwatchable_storage(save) {
        otherwise.into()
    } else if why_not_copyable(save).is_some() {
        format!("Nothing was changed. {CANNOT_CHANGE_HERE_NO_COPY}")
    } else {
        refused_here()
    }
}

/// Why a save cannot be changed where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwatchableSave {
    /// The filesystem the save is on, for Advanced details only.
    pub filesystem: String,
    /// Why the save cannot be copied to this computer
    /// ([`copy_save_to_this_computer`]); `None` when it can.
    pub cannot_copy: Option<&'static str>,
}

impl UnwatchableSave {
    /// The sentence: it suggests the copy only when the copy can be made.
    pub fn sentence(&self) -> &'static str {
        match self.cannot_copy {
            None => CANNOT_CHANGE_HERE,
            Some(_) => CANNOT_CHANGE_HERE_NO_COPY,
        }
    }

    /// One line for Advanced details.
    pub fn advanced(&self) -> String {
        format!(
            "Filesystem: {}. EmuWiz trusts its file-use check only on local Linux filesystems (ext4, XFS, Btrfs, F2FS, tmpfs).",
            self.filesystem
        )
    }
}

/// The filesystem's name, from the filesystem of the file itself (never its
/// path). `None` when it cannot be read.
pub fn filesystem_name(path: &Path) -> Option<String> {
    let magic = filesystem_magic(path)?;
    Some(
        match magic {
            0xEF53 => "ext4",
            0x5846_5342 => "XFS",
            0x9123_683E => "Btrfs",
            0xF2F5_2010 => "F2FS",
            0x0102_1994 => "tmpfs",
            0x6969 => "NFS",
            0x517B => "SMB",
            0xFF53_4D42 => "CIFS (SMB)",
            0xFE53_4D42 => "SMB2",
            0x6573_5546 => "FUSE",
            0x794C_7630 => "overlay",
            0x2FC1_2FC1 => "ZFS",
            0x7366_746E => "NTFS",
            0x2011_BAB0 => "exFAT",
            0x4D44 => "FAT",
            0x0027_e0eb => "cgroup",
            other => return Some(format!("unrecognised (0x{other:x})")),
        }
        .to_string(),
    )
}

fn filesystem_magic(path: &Path) -> Option<i64> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    // SAFETY: statfs into zeroed storage for a descriptor we own.
    let mut filesystem: libc::statfs = unsafe { std::mem::zeroed() };
    ((unsafe { libc::fstatfs(file.as_raw_fd(), &mut filesystem) }) == 0)
        .then_some(filesystem.f_type as i64)
}

/// Why the save at `path` cannot be copied, read without following a link.
fn why_not_copyable(path: &Path) -> Option<&'static str> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(NOTHING_TO_COPY),
        Err(_) => Some(CANNOT_COPY_THIS),
        Ok(metadata) if metadata.is_dir() => Some(CANNOT_COPY_YET),
        Ok(metadata) if metadata.is_file() && metadata.len() > MAX_COPY_BYTES => {
            Some(CANNOT_COPY_YET)
        }
        Ok(metadata) if metadata.is_file() => None,
        Ok(_) => Some(CANNOT_COPY_THIS),
    }
}

thread_local! {
    static STORAGE_LOOKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// For tests of the pages (any crate): how many times this thread has looked
/// at a save's storage here, so a test can show a save on a drive that does
/// not answer was not looked at.
#[doc(hidden)]
pub fn storage_looks_on_this_thread_for_tests() -> usize {
    STORAGE_LOOKS.with(std::cell::Cell::get)
}

/// The save, or for a save that does not exist yet its folder.
fn present_target(save_path: &Path) -> Option<PathBuf> {
    STORAGE_LOOKS.with(|looks| looks.set(looks.get() + 1));
    if fs::symlink_metadata(save_path).is_ok() {
        return Some(save_path.to_path_buf());
    }
    save_path.parent().map(Path::to_path_buf)
}

/// Whether the save at `save_path` sits on storage where EmuWiz's file-use
/// check is not trusted. False when that cannot be determined.
pub fn on_unwatchable_storage(save_path: &Path) -> bool {
    #[cfg(test)]
    if PRETEND_UNWATCHABLE.with(std::cell::Cell::get) {
        return true;
    }
    present_target(save_path).is_some_and(|target| card_storage_unprotectable(&target))
}

/// For a page, when it loads a save, **on a worker thread** (it scans every
/// process): `Some` when the save's writer would refuse because of where the
/// save is. That is: the storage is not lease-trusted, the emulator is one
/// whose closure EmuWiz can check at all, and the writers' own closure check
/// cannot tell right now. Running or in use is not this reason, and a setup
/// whose scan sees everything (root, a container) gets `None`.
///
/// The writers keep their own checks; this only lets the page say it first.
pub fn unwatchable_save(
    emulator: StateEmulator,
    save_path: &Path,
    observer: &dyn QuiescenceProvider,
) -> Option<UnwatchableSave> {
    if !on_unwatchable_storage(save_path) || !snapshot_closure_supported(emulator) {
        return None;
    }
    unwatchable_given(
        emulator,
        save_path,
        restore_quiescence_creating(emulator, save_path, observer)
            == SaveQuiescenceRequirement::Unknown,
    )
}

/// [`unwatchable_save`] for a caller that has just made the writers' closure
/// check itself (a page's worker that already observed the emulator for this
/// save): `closure_unknown` is whether that check answered "not known". Saves
/// a second scan of every process.
pub fn unwatchable_given(
    emulator: StateEmulator,
    save_path: &Path,
    closure_unknown: bool,
) -> Option<UnwatchableSave> {
    let target = present_target(save_path)?;
    (closure_unknown && snapshot_closure_supported(emulator) && card_storage_unprotectable(&target))
        .then(|| UnwatchableSave {
            filesystem: filesystem_name(&target).unwrap_or_else(|| "not known".to_string()),
            cannot_copy: why_not_copyable(save_path),
        })
}

/// The largest save copied. Battery saves are KiB and memory cards a few MiB;
/// this bounds a mistake (a disc image chosen by accident).
pub const MAX_COPY_BYTES: u64 = 64 * 1024 * 1024;

/// A verified copy on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCopy {
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
}

impl LocalCopy {
    /// What to tell the person, for the save at `original`.
    /// The result for a save EmuWiz has not tied to the game: where the copy
    /// is, and that it is nobody's backup.
    pub fn untied_summary(&self, original: &Path) -> String {
        format!(
            "Copied and checked. The copy is at {}. EmuWiz isn't sure this save belongs to this game, so the copy is not kept as the game's save or backup, and nothing restores it. The original file at {} was not changed; EmuWiz never copies anything back to it. {COPY_WHILE_UNSURE}",
            self.path.display(),
            original.display()
        )
    }

    pub fn summary(&self, original: &Path) -> String {
        format!(
            "Copied and checked. {} EmuWiz never copies changes back to the original. {COPY_WHILE_UNSURE}",
            put_in_place(&self.path, original)
        )
    }
}

/// Why no copy was made. Nothing is left under the copy's name in any case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyStopped {
    /// The original is not a single regular file (a folder, a link, a device).
    NotASingleFile,
    TooLarge {
        bytes: u64,
    },
    /// The original changed while it was being copied.
    OriginalChanged,
    /// The destination is not a real folder on a drive in this computer whose
    /// file-use check EmuWiz trusts.
    DestinationNotLocal,
    /// The copy did not read back as the original.
    CopyDidNotMatch,
    /// No free name for the copy in the destination.
    NoFreeName,
    Io(String),
}

impl std::fmt::Display for CopyStopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { .. } => write!(formatter, "No copy was made. {CANNOT_COPY_YET}"),
            Self::NotASingleFile => write!(
                formatter,
                "No copy was made: this save is not a single file EmuWiz can copy (a folder, a link or a device)."
            ),
            Self::OriginalChanged => write!(
                formatter,
                "No copy was made: the original save changed while it was being copied. Something is using it now; try again once it has finished."
            ),
            Self::DestinationNotLocal => write!(
                formatter,
                "No copy was made: the chosen folder is not on a drive in this computer that EmuWiz can watch. Choose a folder on this computer's own drive."
            ),
            Self::CopyDidNotMatch => write!(
                formatter,
                "No copy was made: the copy did not read back the same as the original, so it was not kept."
            ),
            Self::NoFreeName => write!(
                formatter,
                "No copy was made: the chosen folder already has copies under every name EmuWiz tries. Nothing there was overwritten."
            ),
            Self::Io(why) => write!(formatter, "No copy was made: {why}"),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: this thread's saves count as on a drive EmuWiz cannot watch,
    /// whatever drive the test's folder is really on.
    pub(crate) static PRETEND_UNWATCHABLE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// Tests: runs after the copy is written and checked, before the original
    /// is read the second time.
    static BETWEEN_READS: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Reads the regular file at `path` without following a link, bounded.
/// Returns its content and its identity (device, inode, size, mtime).
/// Which file was read, as (device, inode, size, mtime seconds, mtime ns).
pub type FileIdentity = (u64, u64, u64, i64, i64);

fn read_original(path: &Path) -> Result<(Vec<u8>, FileIdentity), CopyStopped> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| match error.raw_os_error() {
            Some(libc::ELOOP) => CopyStopped::NotASingleFile,
            _ => CopyStopped::Io(format!("the save could not be read ({error})")),
        })?;
    let metadata = file
        .metadata()
        .map_err(|error| CopyStopped::Io(error.to_string()))?;
    if !metadata.is_file() {
        return Err(CopyStopped::NotASingleFile);
    }
    if metadata.len() > MAX_COPY_BYTES {
        return Err(CopyStopped::TooLarge {
            bytes: metadata.len(),
        });
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    (&mut file)
        .take(MAX_COPY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| CopyStopped::Io(format!("the save could not be read ({error})")))?;
    if bytes.len() as u64 > MAX_COPY_BYTES {
        return Err(CopyStopped::TooLarge {
            bytes: bytes.len() as u64,
        });
    }
    let identity = (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    );
    Ok((bytes, identity))
}

/// One file of a save as EmuWiz read it: where it is within the save, which
/// file it is (device, inode), its size and modification time, and a SHA-256
/// of what was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    pub relative: PathBuf,
    pub identity: FileIdentity,
    pub sha256: String,
}

/// A whole save (one file or a folder of them), file by file in name order.
/// Two readings are equal only if the same files are there, none added or
/// missing, each the same file with the same size, time and content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFingerprint(pub Vec<FileFingerprint>);

impl SaveFingerprint {
    /// The SHA-256 read for `relative`, if the save has that file.
    pub fn sha256_of(&self, relative: &Path) -> Option<&str> {
        self.0
            .iter()
            .find(|file| file.relative == relative)
            .map(|file| file.sha256.as_str())
    }
}

/// Reads the whole save at `path` without following links and without
/// changing it. A save on a drive EmuWiz cannot watch is read this way twice
/// (by the working copy and by a snapshot made while EmuWiz could not tell
/// whether the game was open): anything different between the two readings
/// means the save was being changed, and nothing is kept.
pub fn fingerprint_save(path: &Path) -> Result<SaveFingerprint, String> {
    let files = crate::save_snapshots::collect_files(path).map_err(|error| error.to_string())?;
    let total = files
        .iter()
        .map(|(_, metadata)| metadata.len())
        .sum::<u64>();
    if total > crate::save_snapshots::MAX_SNAPSHOT_BYTES {
        return Err("the save is too large".into());
    }
    let single = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file());
    let mut read = Vec::with_capacity(files.len());
    for (relative, _) in files {
        let file_path = if single {
            path.to_path_buf()
        } else {
            path.join(&relative)
        };
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(&file_path)
            .map_err(|error| format!("{} could not be read ({error})", file_path.display()))?;
        let metadata = file
            .metadata()
            .map_err(|error| format!("{} could not be read ({error})", file_path.display()))?;
        if !metadata.is_file() {
            return Err(format!("{} is not a file", file_path.display()));
        }
        let mut digest = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let count = file
                .read(&mut buffer)
                .map_err(|error| format!("{} could not be read ({error})", file_path.display()))?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
            size = size.saturating_add(count as u64);
            if size > crate::save_snapshots::MAX_SNAPSHOT_BYTES {
                return Err("the save is too large".into());
            }
        }
        read.push(FileFingerprint {
            relative,
            identity: (
                metadata.dev(),
                metadata.ino(),
                size,
                metadata.mtime(),
                metadata.mtime_nsec(),
            ),
            sha256: hex(&digest.finalize()),
        });
    }
    Ok(SaveFingerprint(read))
}

/// The destination must be a real folder (not a link) on a drive whose
/// file-use check EmuWiz trusts.
fn local_folder(folder: &Path) -> Result<(), CopyStopped> {
    let metadata = fs::symlink_metadata(folder).map_err(|_| CopyStopped::DestinationNotLocal)?;
    if !metadata.is_dir()
        || filesystem_magic(folder).is_none()
        || card_storage_unprotectable(folder)
    {
        return Err(CopyStopped::DestinationNotLocal);
    }
    Ok(())
}

/// Candidate names: the original name, then "name (copy 2).ext" and so on.
fn candidate_names(file_name: &std::ffi::OsStr) -> impl Iterator<Item = std::ffi::OsString> + '_ {
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "save".to_string());
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    std::iter::once(file_name.to_os_string()).chain(
        (2..=99).map(move |n| std::ffi::OsString::from(format!("{stem} (copy {n}){extension}"))),
    )
}

/// Copies the save at `original` into `folder` on this computer.
///
/// - The original is only read: before and after the copy, and the copy
///   counts only if both reads are the same file with the same content.
/// - The copy is written to a private name, fsynced and read back, then
///   given its name with a hard link, which never replaces an existing file.
///   The private name is removed whatever happens.
/// - Nothing is written anywhere else, and no emulator setting is changed.
pub fn copy_save_to_this_computer(
    original: &Path,
    folder: &Path,
) -> Result<LocalCopy, CopyStopped> {
    let file_name = original
        .file_name()
        .ok_or(CopyStopped::NotASingleFile)?
        .to_os_string();
    local_folder(folder)?;
    let (bytes, before) = read_original(original)?;
    let sha256 = hex(&Sha256::digest(&bytes));

    // A private name of our own, created new: never anyone else's file.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let private = folder.join(format!(
        ".emuwiz-save-copy-{}-{}.partial",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    struct Private<'a>(&'a Path);
    impl Drop for Private<'_> {
        fn drop(&mut self) {
            // Only ever the private file this call created.
            let _ = fs::remove_file(self.0);
        }
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&private)
        .map_err(|error| CopyStopped::Io(format!("the copy could not be written ({error})")))?;
    let _private = Private(&private);
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| CopyStopped::Io(format!("the copy could not be written ({error})")))?;
    drop(file);
    let written = fs::read(&private)
        .map_err(|error| CopyStopped::Io(format!("the copy could not be read back ({error})")))?;
    if hex(&Sha256::digest(&written)) != sha256 {
        return Err(CopyStopped::CopyDidNotMatch);
    }

    #[cfg(test)]
    BETWEEN_READS.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    // The original once more, read the same way a snapshot made without a
    // closure check reads it: the same file, unchanged, the same content.
    let first = SaveFingerprint(vec![FileFingerprint {
        relative: PathBuf::from(&file_name),
        identity: before,
        sha256: sha256.clone(),
    }]);
    if fingerprint_save(original).as_ref() != Ok(&first) {
        return Err(CopyStopped::OriginalChanged);
    }

    for name in candidate_names(&file_name) {
        let destination = folder.join(&name);
        match fs::hard_link(&private, &destination) {
            Ok(()) => {
                if let Ok(directory) = fs::File::open(folder) {
                    let _ = directory.sync_all();
                }
                return Ok(LocalCopy {
                    path: destination,
                    sha256,
                    bytes: bytes.len() as u64,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(CopyStopped::Io(format!(
                    "the copy could not be named ({error})"
                )));
            }
        }
    }
    Err(CopyStopped::NoFreeName)
}

/// A verified copy EmuWiz made, remembered so the page can show it beside
/// the original and Restore and the Save Editor can work on it. It is only
/// ever written by EmuWiz on a local drive; nothing ever goes back to the
/// original from it, and no emulator setting points at it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkingCopy {
    /// The save the game uses (left exactly as it was).
    pub original: PathBuf,
    /// The copy on this computer.
    pub copy: PathBuf,
    /// The copy as it was made (it may have been edited since).
    pub sha256: String,
    pub bytes: u64,
    pub made_unix_seconds: u64,
}

impl WorkingCopy {
    /// How the page and the Save Editor name it, original and copy apart.
    pub fn explanation(&self) -> String {
        format!(
            "{} EmuWiz never copies changes back to the original.",
            put_in_place(&self.copy, &self.original)
        )
    }
}

/// Where EmuWiz remembers its working copies: beside its snapshot folder
/// (`<data>/snapshots` → `<data>/save-working-copies`).
pub fn working_copy_root_beside(snapshot_root: &Path) -> PathBuf {
    snapshot_root.with_file_name("save-working-copies")
}

/// Remembers a copy just made. One new file per copy, never replacing one.
pub fn record_working_copy(
    root: &Path,
    original: &Path,
    copy: &LocalCopy,
) -> std::io::Result<WorkingCopy> {
    let made_unix_seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let record = WorkingCopy {
        original: original.to_path_buf(),
        copy: copy.path.clone(),
        sha256: copy.sha256.clone(),
        bytes: copy.bytes,
        made_unix_seconds,
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)?;
    let key = hex(&Sha256::digest(copy.path.as_os_str().as_encoded_bytes()));
    let body = serde_json::to_vec_pretty(&record).map_err(std::io::Error::other)?;
    for attempt in 0..100u32 {
        let name = format!("{}-{made_unix_seconds}-{attempt}.json", &key[..16]);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(root.join(name))
        {
            Ok(mut file) => {
                file.write_all(&body)?;
                file.sync_all()?;
                return Ok(record);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free record name",
    ))
}

/// Every remembered copy whose file is still a regular file, newest first.
/// Only the newest record for each copy path counts (a path reused for
/// another save's copy is that save's copy now). Unreadable records are
/// skipped (they are EmuWiz's own notes, not saves).
pub fn working_copies(root: &Path) -> Vec<WorkingCopy> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut records: Vec<(WorkingCopy, u32)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|entry| {
            // `<key>-<seconds>-<attempt>.json`: the attempt orders records
            // made in the same second.
            let attempt = entry
                .path()
                .file_stem()
                .and_then(|stem| stem.to_str()?.rsplit('-').next()?.parse().ok())
                .unwrap_or(0);
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
                .open(entry.path())
                .ok()?;
            let mut body = Vec::new();
            file.take(64 * 1024).read_to_end(&mut body).ok()?;
            Some((serde_json::from_slice::<WorkingCopy>(&body).ok()?, attempt))
        })
        .collect();
    records.sort_by(|(a, a_attempt), (b, b_attempt)| {
        b.made_unix_seconds
            .cmp(&a.made_unix_seconds)
            .then_with(|| b_attempt.cmp(a_attempt))
            .then_with(|| a.copy.cmp(&b.copy))
    });
    let mut seen = std::collections::HashSet::new();
    records
        .into_iter()
        .map(|(record, _)| record)
        .filter(|record| seen.insert(record.copy.clone()))
        .filter(|record| {
            fs::symlink_metadata(&record.copy).is_ok_and(|metadata| metadata.is_file())
        })
        .collect()
}

/// The remembered copies of one original save, newest first.
pub fn working_copies_of(root: &Path, original: &Path) -> Vec<WorkingCopy> {
    working_copies(root)
        .into_iter()
        .filter(|record| record.original == original)
        .collect()
}

/// The record for a file that is one of EmuWiz's working copies.
pub fn working_copy_at(root: &Path, copy: &Path) -> Option<WorkingCopy> {
    working_copies(root)
        .into_iter()
        .find(|record| record.copy == copy)
}

#[cfg(test)]
#[path = "save_storage_guard/tests.rs"]
mod tests;
