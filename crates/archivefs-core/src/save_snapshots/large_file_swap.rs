//! Replacing one large file (an emulator's hard-disk image) behind a verified
//! backup, with a journal and Undo.
//!
//! The Saves inventory does not hash files over 64 MiB
//! (`persistent_state_inventory::MAX_HASH_BYTES`), so a ~1 GB disk image has
//! no route through the ordinary single-file restore. This module is that
//! route. It adds no record format: the backup is an ordinary save snapshot
//! folder (`manifest.json` + `files/<name>`), the journal is an ordinary
//! [`SaveRestoreReceipt`], and Undo is the reviewed
//! [`undo_single_file_restore_gated`] unchanged.
//!
//! What [`swap_in`] guarantees:
//!
//! - Nothing happens without a [`ReplaceDecision`] naming the two exact
//!   images (by SHA-256) the person agreed to exchange.
//! - Every hash is streamed with a fixed buffer; memory does not grow with
//!   the file.
//! - The player's image is never without its name. Its backup is a hard
//!   link taken while it is still in place (no copy on one filesystem), or a
//!   verified copy when a link is not possible; then the new image is moved
//!   onto the name atomically. A backup folder is only ever created, never
//!   replaced or removed.
//! - The receipt is durable before the live image changes, so a crash at any
//!   point leaves either the player's image untouched or a receipt Undo
//!   accepts. Calling [`swap_in`] again with the same request recognises a
//!   backup or a finished exchange from the earlier attempt and completes.
//! - Symbolic links, special files, a changed player image, a changed
//!   staged image and too little free space for a needed copy are refused
//!   before the live image changes.

use super::tree_restore::safety::RestoreSpaceProvider;
use super::{
    SaveArtifact, SaveArtifactType, SaveProvenance, SaveQuiescenceRequirement, SaveRestoreError,
    SaveRestoreReceipt, SaveRestoreRefusal, SaveSnapshot, SaveSnapshotCompleteness,
    SaveSnapshotError, SaveSnapshotManifest, SaveTargetBinding, copy_and_verify,
    ensure_directory_durable, hex_digest, persist_receipt, remove_owned_stale_stages,
    safe_component, safe_existing_parent, safe_target_path, stage_prefix, sync_parent,
    undo_single_file_restore_gated, unique_stage_name, write_file,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// Largest image this route handles.
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// Kept free beyond the bytes a copy needs.
pub const FREE_SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;
/// Every transaction, receipt and backup of this module starts with this.
pub const TRANSACTION_PREFIX: &str = "image-swap-";

const HASH_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Size and SHA-256 of a file, read as a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LargeFileHash {
    pub size_bytes: u64,
    pub sha256: String,
}

/// What to exchange. Both hashes are the caller's: the staged image's as it
/// was checked when it was made, and the player's image as it was when the
/// session that produced the staged image started from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageSwapRequest {
    /// The new image. On the player's filesystem it is moved into place (and
    /// so leaves this path); otherwise it is copied and stays.
    pub staged_image: PathBuf,
    pub staged_sha256: String,
    /// The image the emulator uses.
    pub player_image: PathBuf,
    pub player_sha256: String,
    /// Emulator id as the Saves page names it, e.g. `xemu`.
    pub emulator: String,
    pub profile: Option<String>,
    /// Groups the backup folder; `None` files it under `unknown-game`.
    pub game_identity: Option<String>,
}

/// The person's explicit decision to replace one exact image with another.
/// It is valid only for a request with these two hashes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceDecision {
    pub replace_sha256: String,
    pub with_sha256: String,
}

impl ReplaceDecision {
    /// Build this only when the person has just confirmed this exchange.
    pub fn player_confirmed(request: &ImageSwapRequest) -> Self {
        Self {
            replace_sha256: request.player_sha256.clone(),
            with_sha256: request.staged_sha256.clone(),
        }
    }
}

pub struct ImageSwapOptions<'a> {
    /// EmuWiz-owned folder for backups
    /// ([`super::default_single_file_restore_roots`].0).
    pub backup_root: PathBuf,
    /// EmuWiz-owned folder for receipts (`.1` of the same).
    pub receipt_root: PathBuf,
    pub now_unix_seconds: u64,
    /// Must be `ConfirmedClosed`: the emulator may not have the image open.
    pub quiescence: SaveQuiescenceRequirement,
    pub space: &'a dyn RestoreSpaceProvider,
    /// Asked once more after the receipt is durable, immediately before the
    /// live image changes.
    pub still_safe: &'a dyn Fn() -> bool,
    /// Asked after the new image is in place, before anything would put the
    /// old one back: nothing has opened the new image (the caller's lease
    /// on it is intact) and the emulator is still closed. If not, nothing
    /// is reversed: the emulator may already be using the new image.
    pub after_place_safe: &'a dyn Fn() -> bool,
    /// Whether the backup may be a hard link to the player's image. A link
    /// gives the live image a second name for a moment, which stops a
    /// kernel lease being taken on it; callers that prove closure with a
    /// lease (xemu drives) pass `false` and get a verified copy.
    pub link_backup: bool,
}

/// How the backup of the player's image came to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupMethod {
    /// A hard link: no bytes copied.
    Linked,
    /// A verified copy (other filesystem, or links not possible).
    Copied,
    /// An earlier attempt's verified backup of the same image.
    Reused,
}

#[derive(Debug)]
pub struct ImageSwap {
    /// The journal entry; hand it to [`undo_swap`].
    pub receipt: SaveRestoreReceipt,
    /// The backup of the image that was replaced.
    pub backup: SaveSnapshot,
    pub backup_method: BackupMethod,
    /// The exchange had already happened in an earlier, interrupted call;
    /// this call only verified and completed its record.
    pub resumed: bool,
}

#[derive(Debug)]
pub enum ImageSwapError {
    /// No decision for exactly these two images.
    NotConfirmed,
    /// The staged image and the player's image are the same bytes.
    NothingToSwap,
    /// A hash is not 64 lowercase hexadecimal characters.
    InvalidHash,
    /// The staged image is a link, not a regular file, too large, or the
    /// player's image itself.
    StagedImageUnsafe(PathBuf),
    Restore(SaveRestoreError),
    /// The new image IS in place, but its record could not be completed
    /// (the folder could not be made durable, or the receipt not written).
    ReplacedNotRecorded(String),
    /// The new image IS in place, but a program opened it (or the emulator
    /// started) before it could be checked, so it was not reversed.
    ReplacedThenOpened,
}

impl ImageSwapError {
    /// Whether the player's image may no longer be the one it was.
    pub fn may_have_replaced(&self) -> bool {
        match self {
            Self::ReplacedNotRecorded(_) | Self::ReplacedThenOpened => true,
            Self::Restore(SaveRestoreError::Refused(refusal)) => {
                matches!(refusal, SaveRestoreRefusal::RollbackFailed)
            }
            _ => false,
        }
    }
}

impl std::fmt::Display for ImageSwapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfirmed => {
                f.write_str("replacing the image was not confirmed for these exact images")
            }
            Self::NothingToSwap => f.write_str("the new image is identical to the current one"),
            Self::InvalidHash => f.write_str("an image SHA-256 is not valid"),
            Self::StagedImageUnsafe(path) => write!(
                f,
                "the new image at {} is not a usable regular file",
                path.display()
            ),
            Self::Restore(error) => error.fmt(f),
            Self::ReplacedNotRecorded(detail) => write!(
                f,
                "the new image is in place, but its record could not be completed: {detail}"
            ),
            Self::ReplacedThenOpened => f.write_str(
                "the new image is in place, but a program opened it before it could be checked, so it was not reversed",
            ),
        }
    }
}
impl std::error::Error for ImageSwapError {}

impl From<SaveRestoreError> for ImageSwapError {
    fn from(value: SaveRestoreError) -> Self {
        Self::Restore(value)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    AfterBackup,
    AfterPlace,
}

#[cfg(test)]
thread_local! {
    /// Where a test makes this thread's next [`swap_in`] die, leaving
    /// everything as a crash there would.
    pub(crate) static STOP: std::cell::Cell<Option<Stop>> = const { std::cell::Cell::new(None) };
    /// A test pretends links and renames cross filesystems on this thread.
    pub(crate) static OTHER_FILESYSTEM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Run once right after the new image is renamed into place: a test's
    /// program opening it at that moment.
    pub(crate) static AFTER_RENAME: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn stop_at(point: Stop) -> Result<(), SaveRestoreError> {
    if STOP.get() == Some(point) {
        STOP.set(None);
        return Err(SaveRestoreError::Io {
            path: PathBuf::new(),
            detail: format!("test stop {point:?}"),
        });
    }
    Ok(())
}

fn pretend_other_filesystem() -> bool {
    #[cfg(test)]
    return OTHER_FILESYSTEM.get();
    #[cfg(not(test))]
    false
}

fn io_at(path: &Path, error: impl std::fmt::Display) -> SaveRestoreError {
    SaveRestoreError::Io {
        path: path.to_path_buf(),
        detail: error.to_string(),
    }
}

fn refused(refusal: SaveRestoreRefusal) -> SaveRestoreError {
    SaveRestoreError::Refused(refusal)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// What identifies the bytes behind an open file between two looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

impl Stamp {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }

    /// The name still leads to the same, unmodified regular file.
    fn still_at(&self, path: &Path) -> bool {
        fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && Self::of(&metadata) == *self)
    }
}

/// A regular file opened without following a link at its name.
struct Opened {
    file: File,
    stamp: Stamp,
    mode: u32,
}

fn open_regular(path: &Path) -> io::Result<Opened> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(io::Error::other("larger than the image size limit"));
    }
    Ok(Opened {
        stamp: Stamp::of(&metadata),
        mode: metadata.mode() & 0o777,
        file,
    })
}

/// Streams `file` from its start through SHA-256, optionally into `copy`.
fn hash_stream(file: &mut File, mut copy: Option<&mut File>) -> io::Result<LargeFileHash> {
    file.seek(SeekFrom::Start(0))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    let mut size_bytes = 0u64;
    loop {
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if let Some(copy) = copy.as_deref_mut() {
            copy.write_all(&buffer[..count])?;
        }
        digest.update(&buffer[..count]);
        size_bytes += count as u64;
        if size_bytes > MAX_IMAGE_BYTES {
            return Err(io::Error::other("larger than the image size limit"));
        }
    }
    Ok(LargeFileHash {
        size_bytes,
        sha256: hex_digest(digest),
    })
}

/// SHA-256 and size of a regular file of any size up to
/// [`MAX_IMAGE_BYTES`], with bounded memory. A symbolic link at `path` is
/// refused, and so is a file that changed while it was read.
pub fn hash_large_file(path: &Path) -> Result<LargeFileHash, SaveRestoreError> {
    let mut opened = open_regular(path).map_err(|error| io_at(path, error))?;
    let hash = hash_stream(&mut opened.file, None).map_err(|error| io_at(path, error))?;
    let after = opened.file.metadata().map_err(|error| io_at(path, error))?;
    if Stamp::of(&after) != opened.stamp || hash.size_bytes != opened.stamp.size {
        return Err(refused(SaveRestoreRefusal::DestinationChanged));
    }
    Ok(hash)
}

fn require_space(
    space: &dyn RestoreSpaceProvider,
    directory: &Path,
    bytes: u64,
) -> Result<(), SaveRestoreError> {
    let available = space
        .available_bytes(directory)
        .map_err(|error| io_at(directory, error))?;
    let required = bytes.saturating_add(FREE_SPACE_MARGIN_BYTES);
    if available < required {
        return Err(SaveRestoreError::Snapshot(
            SaveSnapshotError::InsufficientSpace {
                available,
                required,
            },
        ));
    }
    Ok(())
}

/// The same request always gets the same transaction, which is how a
/// repeated call finds what an interrupted one left.
fn transaction_id(request: &ImageSwapRequest) -> String {
    let mut digest = Sha256::new();
    digest.update(request.player_image.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(request.player_sha256.as_bytes());
    digest.update([0]);
    digest.update(request.staged_sha256.as_bytes());
    format!("{TRANSACTION_PREFIX}{}", &hex_digest(digest)[..24])
}

struct BackupPlace {
    game_folder: PathBuf,
    folder: PathBuf,
    file: PathBuf,
    snapshot_id: String,
}

fn backup_place(
    request: &ImageSwapRequest,
    backup_root: &Path,
    transaction: &str,
) -> Result<BackupPlace, SaveRestoreError> {
    let name = request
        .player_image
        .file_name()
        .ok_or(refused(SaveRestoreRefusal::TargetPathUnsafe))?;
    let game_folder = backup_root.join(
        request
            .game_identity
            .as_deref()
            .map(safe_component)
            .unwrap_or_else(|| "unknown-game".into()),
    );
    let snapshot_id = format!("{transaction}-preimage");
    let folder = game_folder.join(&snapshot_id);
    Ok(BackupPlace {
        file: folder.join("files").join(name),
        game_folder,
        folder,
        snapshot_id,
    })
}

/// The backup at `place`, if it is a complete, real folder holding exactly
/// the player's image (`sha256`); hashed again here.
fn verified_backup(
    request: &ImageSwapRequest,
    place: &BackupPlace,
) -> Result<SaveSnapshot, SaveRestoreError> {
    let failed = || refused(SaveRestoreRefusal::BackupFailed);
    let real_folder = |path: &Path| {
        fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    };
    if !real_folder(&place.folder) || !real_folder(&place.folder.join("files")) {
        return Err(failed());
    }
    let manifest_path = place.folder.join("manifest.json");
    let mut manifest_file = open_regular(&manifest_path).map_err(|_| failed())?;
    if manifest_file.stamp.size > MAX_MANIFEST_BYTES {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    manifest_file
        .file
        .read_to_end(&mut bytes)
        .map_err(|_| failed())?;
    let manifest: SaveSnapshotManifest = serde_json::from_slice(&bytes).map_err(|_| failed())?;
    let name = request.player_image.file_name().ok_or_else(failed)?;
    let described = manifest.snapshot_id == place.snapshot_id
        && manifest.completeness == SaveSnapshotCompleteness::Complete
        && manifest.original_save_path == request.player_image
        && manifest.artifacts.len() == 1
        && manifest.artifacts[0].relative_path.as_os_str() == name
        && manifest.artifacts[0].sha256 == request.player_sha256;
    if !described {
        return Err(failed());
    }
    let actual = hash_large_file(&place.file).map_err(|_| failed())?;
    if actual.sha256 != request.player_sha256
        || actual.size_bytes != manifest.artifacts[0].size_bytes
    {
        return Err(failed());
    }
    Ok(SaveSnapshot {
        manifest,
        storage_path: place.folder.clone(),
    })
}

/// Removes this transaction's unfinished backup folders from earlier
/// attempts: real folders in the game's backup folder whose name is the
/// private partial name of this very backup. The finished backup has a
/// different name and is never touched.
fn remove_stale_partials(place: &BackupPlace) {
    let prefix = format!(".{}.partial-", place.snapshot_id);
    let Ok(entries) = fs::read_dir(&place.game_folder) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Makes the backup of the player's image under a private partial name and
/// gives it its final name only when it is complete and verified.
fn make_backup(
    request: &ImageSwapRequest,
    options: &ImageSwapOptions<'_>,
    place: &BackupPlace,
    player: &mut Opened,
) -> Result<(SaveSnapshot, BackupMethod), SaveRestoreError> {
    let failed = || refused(SaveRestoreRefusal::BackupFailed);
    ensure_directory_durable(&place.game_folder).map_err(|_| failed())?;
    remove_stale_partials(place);
    let partial = place.game_folder.join(unique_stage_name(&format!(
        ".{}.partial",
        place.snapshot_id
    )));
    let name = request.player_image.file_name().ok_or_else(failed)?;
    fs::create_dir(&partial).map_err(|error| io_at(&partial, error))?;
    let result = (|| {
        let files = partial.join("files");
        fs::create_dir(&files).map_err(|error| io_at(&files, error))?;
        let copy_path = files.join(name);
        // A hard link keeps the old image's bytes under a second name
        // without copying them. It refuses an existing name.
        let linked = options.link_backup
            && !pretend_other_filesystem()
            && match fs::hard_link(&request.player_image, &copy_path) {
                Ok(()) => true,
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(
                            libc::EXDEV
                                | libc::EPERM
                                | libc::EACCES
                                | libc::EOPNOTSUPP
                                | libc::EMLINK
                                | libc::ENOSYS
                        )
                    ) =>
                {
                    false
                }
                Err(error) => return Err(io_at(&copy_path, error)),
            };
        if linked {
            // The link must be the very file that was hashed.
            let same = fs::symlink_metadata(&copy_path).is_ok_and(|metadata| {
                metadata.dev() == player.stamp.device && metadata.ino() == player.stamp.inode
            });
            if !same {
                return Err(refused(SaveRestoreRefusal::DestinationChanged));
            }
        } else {
            require_space(options.space, &place.game_folder, player.stamp.size)?;
            let mut output = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&copy_path)
                .map_err(|error| io_at(&copy_path, error))?;
            hash_stream(&mut player.file, Some(&mut output))
                .map_err(|error| io_at(&copy_path, error))?;
            output
                .sync_all()
                .map_err(|error| io_at(&copy_path, error))?;
        }
        // Verified by reading the backup itself, whichever way it was made.
        let actual = hash_large_file(&copy_path)?;
        if actual.sha256 != request.player_sha256 {
            return Err(refused(SaveRestoreRefusal::DestinationChanged));
        }
        let manifest = SaveSnapshotManifest {
            format_version: 1,
            snapshot_id: place.snapshot_id.clone(),
            game_identity: request.game_identity.clone(),
            platform: None,
            emulator: Some(request.emulator.clone()),
            emulator_profile: request.profile.clone(),
            original_save_path: request.player_image.clone(),
            artifact_type: SaveArtifactType::Other,
            provenance: SaveProvenance::ConfiguredPath,
            snapshot_unix_seconds: options.now_unix_seconds,
            source_size_bytes: actual.size_bytes,
            artifacts: vec![SaveArtifact {
                relative_path: PathBuf::from(name),
                size_bytes: actual.size_bytes,
                sha256: actual.sha256,
                modified_unix_seconds: u64::try_from(player.stamp.modified.0).ok(),
            }],
            completeness: SaveSnapshotCompleteness::Complete,
            made_while_unsure: false,
        };
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| io_at(&partial, error))?;
        write_file(&partial.join("manifest.json"), &bytes).map_err(SaveRestoreError::Snapshot)?;
        // Only ever created: the name must be free, and a rename onto a
        // folder that appeared meanwhile fails unless that folder is empty.
        if fs::symlink_metadata(&place.folder).is_ok() {
            return Err(failed());
        }
        fs::rename(&partial, &place.folder).map_err(|error| io_at(&place.folder, error))?;
        for folder in [
            place.folder.join("files"),
            place.folder.clone(),
            place.game_folder.clone(),
            options.backup_root.clone(),
        ] {
            sync_parent(&folder).map_err(|detail| io_at(&folder, detail))?;
        }
        Ok((
            SaveSnapshot {
                manifest,
                storage_path: place.folder.clone(),
            },
            if linked {
                BackupMethod::Linked
            } else {
                BackupMethod::Copied
            },
        ))
    })();
    if result.is_err() {
        // Only the private partial folder of this attempt; if it was
        // already renamed there is nothing at this name to remove.
        let _ = fs::remove_dir_all(&partial);
    }
    result
}

fn receipt_for(
    request: &ImageSwapRequest,
    options: &ImageSwapOptions<'_>,
    transaction: &str,
    backup: &SaveSnapshot,
) -> SaveRestoreReceipt {
    let staged_id = format!("{transaction}-staged");
    SaveRestoreReceipt {
        transaction_id: transaction.to_string(),
        snapshot_id: staged_id.clone(),
        snapshot_sha256: request.staged_sha256.clone(),
        target_binding: SaveTargetBinding {
            target_path: request.player_image.clone(),
            artifact_type: SaveArtifactType::Other,
            emulator: Some(request.emulator.clone()),
            profile: request.profile.clone(),
            game_identity: request.game_identity.clone(),
            snapshot_id: staged_id,
        },
        pre_restore_target_sha256: Some(request.player_sha256.clone()),
        backup_snapshot_id: Some(backup.manifest.snapshot_id.clone()),
        backup_snapshot_path: Some(backup.storage_path.clone()),
        post_restore_expected_sha256: request.staged_sha256.clone(),
        post_restore_actual_sha256: request.staged_sha256.clone(),
        quiescence: options.quiescence,
        applied_unix_seconds: options.now_unix_seconds,
        target_was_missing: false,
        rollback_eligible: true,
        receipt_path: options.receipt_root.join(format!("{transaction}.json")),
        // Only a restore that created a missing file records its identity; this
        // swap always replaces an existing image.
        post_restore_identity: None,
    }
}

/// The receipt an earlier call of this very request made durable.
fn earlier_receipt(
    request: &ImageSwapRequest,
    options: &ImageSwapOptions<'_>,
    transaction: &str,
    place: &BackupPlace,
) -> Option<SaveRestoreReceipt> {
    let path = options.receipt_root.join(format!("{transaction}.json"));
    let mut opened = open_regular(&path).ok()?;
    if opened.stamp.size > MAX_MANIFEST_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    opened.file.read_to_end(&mut bytes).ok()?;
    let mut receipt: SaveRestoreReceipt = serde_json::from_slice(&bytes).ok()?;
    let same = receipt.transaction_id == transaction
        && receipt.target_binding.target_path == request.player_image
        && receipt.pre_restore_target_sha256.as_deref() == Some(request.player_sha256.as_str())
        && receipt.post_restore_expected_sha256 == request.staged_sha256
        && receipt.backup_snapshot_path.as_deref() == Some(place.folder.as_path())
        && !receipt.target_was_missing;
    receipt.receipt_path = path;
    same.then_some(receipt)
}

/// Puts the backup's bytes back after a failed exchange. `Ok(false)` when
/// the image was opened during the long copy: then it is left as it is.
fn roll_back(
    request: &ImageSwapRequest,
    parent: &Path,
    place: &BackupPlace,
    transaction: &str,
    after_place_safe: &dyn Fn() -> bool,
) -> Result<bool, SaveRestoreError> {
    let prefix = stage_prefix(&request.player_image, "swap-rollback", transaction);
    remove_owned_stale_stages(parent, &prefix);
    let stage = parent.join(unique_stage_name(&prefix));
    copy_and_verify(&place.file, &stage, &request.player_sha256)?;
    // Checked again after the long copy, just before the rename.
    if !after_place_safe() {
        let _ = fs::remove_file(&stage);
        return Ok(false);
    }
    if let Err(error) = fs::rename(&stage, &request.player_image) {
        let _ = fs::remove_file(&stage);
        return Err(io_at(&request.player_image, error));
    }
    sync_parent(parent).map_err(|detail| io_at(parent, detail))?;
    Ok(true)
}

/// The record of a finished exchange: the backup made read-only (it is no
/// longer the live image) and the receipt written with the verified hash.
fn finish(
    mut receipt: SaveRestoreReceipt,
    backup: SaveSnapshot,
    backup_method: BackupMethod,
    place: &BackupPlace,
    actual_sha256: String,
    resumed: bool,
) -> Result<ImageSwap, SaveRestoreError> {
    // Best effort: Undo only reads it.
    let _ = fs::set_permissions(&place.file, fs::Permissions::from_mode(0o444));
    receipt.post_restore_actual_sha256 = actual_sha256;
    persist_receipt(&receipt)?;
    Ok(ImageSwap {
        receipt,
        backup,
        backup_method,
        resumed,
    })
}

/// Replaces the player's image with the staged one behind a verified backup
/// and a durable receipt. See the module documentation for the guarantees.
///
/// Calling it again with the same request after an interruption is safe: it
/// reuses the verified backup, or, when the new image is already in place
/// and the receipt and backup of that attempt verify, completes the record
/// and returns `resumed`.
pub fn swap_in(
    request: &ImageSwapRequest,
    decision: &ReplaceDecision,
    options: &ImageSwapOptions<'_>,
) -> Result<ImageSwap, ImageSwapError> {
    if !valid_sha256(&request.staged_sha256) || !valid_sha256(&request.player_sha256) {
        return Err(ImageSwapError::InvalidHash);
    }
    if decision.replace_sha256 != request.player_sha256
        || decision.with_sha256 != request.staged_sha256
    {
        return Err(ImageSwapError::NotConfirmed);
    }
    if request.staged_sha256 == request.player_sha256 {
        return Err(ImageSwapError::NothingToSwap);
    }
    match options.quiescence {
        SaveQuiescenceRequirement::ConfirmedClosed => {}
        SaveQuiescenceRequirement::Running => {
            return Err(refused(SaveRestoreRefusal::EmulatorRunning).into());
        }
        SaveQuiescenceRequirement::InUse => {
            return Err(refused(SaveRestoreRefusal::SaveInUse).into());
        }
        SaveQuiescenceRequirement::Unknown => {
            return Err(refused(SaveRestoreRefusal::EmulatorStateUnknown).into());
        }
    }
    let target = &request.player_image;
    let parent = target
        .parent()
        .filter(|parent| safe_target_path(target) && safe_existing_parent(parent))
        .ok_or(refused(SaveRestoreRefusal::TargetPathUnsafe))?;
    if !fs::symlink_metadata(target)
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
    {
        return Err(refused(SaveRestoreRefusal::TargetSymlinkOrSpecial).into());
    }
    let mut player =
        open_regular(target).map_err(|_| refused(SaveRestoreRefusal::TargetSymlinkOrSpecial))?;
    let transaction = transaction_id(request);
    let place = backup_place(request, &options.backup_root, &transaction)?;
    let current = hash_stream(&mut player.file, None).map_err(|error| io_at(target, error))?;

    if current.sha256 == request.staged_sha256 {
        // Already exchanged by an interrupted call of this request, or not
        // ours at all: only the first has a receipt and a verified backup.
        let receipt = earlier_receipt(request, options, &transaction, &place)
            .ok_or(refused(SaveRestoreRefusal::DestinationChanged))?;
        let backup = verified_backup(request, &place)?;
        if !player.stamp.still_at(target) {
            return Err(refused(SaveRestoreRefusal::DestinationChanged).into());
        }
        sync_parent(parent).map_err(|detail| io_at(parent, detail))?;
        return Ok(finish(
            receipt,
            backup,
            BackupMethod::Reused,
            &place,
            current.sha256,
            true,
        )?);
    }
    if current.sha256 != request.player_sha256 {
        return Err(refused(SaveRestoreRefusal::DestinationChanged).into());
    }

    let staged_unsafe = || ImageSwapError::StagedImageUnsafe(request.staged_image.clone());
    if !safe_target_path(&request.staged_image)
        || !fs::symlink_metadata(&request.staged_image)
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
    {
        return Err(staged_unsafe());
    }
    let mut staged = open_regular(&request.staged_image).map_err(|_| staged_unsafe())?;
    if (staged.stamp.device, staged.stamp.inode) == (player.stamp.device, player.stamp.inode) {
        return Err(staged_unsafe());
    }
    let staged_hash =
        hash_stream(&mut staged.file, None).map_err(|error| io_at(&request.staged_image, error))?;
    if staged_hash.sha256 != request.staged_sha256 {
        return Err(refused(SaveRestoreRefusal::StagedHashMismatch).into());
    }
    // The new image is moved when it is on the player's filesystem and
    // copied otherwise; the copy's space is checked before anything is made.
    let move_staged = staged.stamp.device == player.stamp.device && !pretend_other_filesystem();
    if !move_staged {
        require_space(options.space, parent, staged.stamp.size)?;
    }

    ensure_directory_durable(&options.backup_root)
        .map_err(|_| refused(SaveRestoreRefusal::BackupFailed))?;
    ensure_directory_durable(&options.receipt_root)
        .map_err(|_| refused(SaveRestoreRefusal::ReceiptWriteFailed))?;
    let (backup, backup_method) = if fs::symlink_metadata(&place.folder).is_ok() {
        // Never replaced: it is this image's backup, verified again, or the
        // exchange does not happen.
        (verified_backup(request, &place)?, BackupMethod::Reused)
    } else {
        make_backup(request, options, &place, &mut player)?
    };
    #[cfg(test)]
    stop_at(Stop::AfterBackup)?;

    // Journal first: durable before the live image changes. Undo re-hashes
    // the image and refuses unless the new bytes are really there, so a
    // receipt for an exchange that never happened can only be refused.
    let receipt = receipt_for(request, options, &transaction, &backup);
    // A backup made as a hard link by this call gives the live image a
    // second name; on any refusal before the exchange it is removed again,
    // so the image is left exactly as it was (one name, leasable).
    let discard_link = || {
        if backup_method == BackupMethod::Linked {
            let _ = fs::remove_dir_all(&place.folder);
            let _ = sync_parent(&place.folder);
        }
    };
    if let Err(error) = persist_receipt(&receipt) {
        discard_link();
        return Err(error.into());
    }
    let discard_journal = || {
        let _ = fs::remove_file(&receipt.receipt_path);
        discard_link();
    };
    if !player.stamp.still_at(target) {
        discard_journal();
        return Err(refused(SaveRestoreRefusal::DestinationChanged).into());
    }
    if !staged.stamp.still_at(&request.staged_image) {
        discard_journal();
        return Err(refused(SaveRestoreRefusal::StagedHashMismatch).into());
    }
    if !(options.still_safe)() {
        discard_journal();
        return Err(refused(SaveRestoreRefusal::SaveInUse).into());
    }

    let mut late_refusal: Option<SaveRestoreRefusal> = None;
    let placed = if move_staged {
        staged
            .file
            .set_permissions(fs::Permissions::from_mode(player.mode))
            .and_then(|()| staged.file.sync_all())
            .and_then(|()| fs::rename(&request.staged_image, target))
            .map_err(|error| io_at(target, format!("atomic publication failed: {error}")))
    } else {
        let prefix = stage_prefix(target, "swap", &transaction);
        remove_owned_stale_stages(parent, &prefix);
        let stage = parent.join(unique_stage_name(&prefix));
        copy_and_verify(&request.staged_image, &stage, &request.staged_sha256).and_then(|()| {
            // A copy of a multi-gigabyte image takes a while: the player's
            // image may have changed, or the emulator may have started, since
            // the checks above. Look again just before publishing.
            if !player.stamp.still_at(target) {
                let _ = fs::remove_file(&stage);
                late_refusal = Some(SaveRestoreRefusal::DestinationChanged);
                return Err(io_at(target, "the image changed while it was being copied"));
            }
            if !(options.still_safe)() {
                let _ = fs::remove_file(&stage);
                late_refusal = Some(SaveRestoreRefusal::SaveInUse);
                return Err(io_at(
                    target,
                    "the emulator started while it was being copied",
                ));
            }
            fs::set_permissions(&stage, fs::Permissions::from_mode(player.mode))
                .and_then(|()| fs::rename(&stage, target))
                .map_err(|error| {
                    let _ = fs::remove_file(&stage);
                    io_at(target, format!("atomic publication failed: {error}"))
                })
        })
    };
    if let Err(error) = placed {
        discard_journal();
        if let Some(refusal) = late_refusal {
            return Err(refused(refusal).into());
        }
        return Err(error.into());
    }
    #[cfg(test)]
    if let Some(hook) = AFTER_RENAME.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
    // From here on the new image is in place: no error may claim otherwise.
    sync_parent(parent)
        .map_err(|detail| ImageSwapError::ReplacedNotRecorded(detail.to_string()))?;
    #[cfg(test)]
    stop_at(Stop::AfterPlace).map_err(|e| ImageSwapError::ReplacedNotRecorded(e.to_string()))?;

    match hash_large_file(target) {
        Ok(actual) if actual.sha256 == request.staged_sha256 => {
            finish(receipt, backup, backup_method, &place, actual.sha256, false)
                .map_err(|error| ImageSwapError::ReplacedNotRecorded(error.to_string()))
        }
        // Never put the old image back over one the emulator may be using.
        _ if !(options.after_place_safe)() => Err(ImageSwapError::ReplacedThenOpened),
        _ => Err(
            match roll_back(
                request,
                parent,
                &place,
                &transaction,
                options.after_place_safe,
            ) {
                Ok(true) => {
                    discard_journal();
                    refused(SaveRestoreRefusal::PostWriteVerificationFailed).into()
                }
                Ok(false) => ImageSwapError::ReplacedThenOpened,
                Err(_) => refused(SaveRestoreRefusal::RollbackFailed).into(),
            },
        ),
    }
}

pub(super) fn is_swap_receipt(receipt: &SaveRestoreReceipt) -> bool {
    receipt.transaction_id.starts_with(TRANSACTION_PREFIX)
        && receipt.target_binding.artifact_type == SaveArtifactType::Other
        && !receipt.target_was_missing
}

/// Undoes [`swap_in`]: puts back exactly the image that was replaced, from
/// the backup, through the reviewed single-file Undo. It refuses unless the
/// image is still the one the exchange put there and the backup still has
/// the recorded hash. The backup is copied (it stays), so the free space
/// for that copy is checked first. The image that is undone is not kept.
pub fn undo_swap(
    receipt: &SaveRestoreReceipt,
    quiescence: SaveQuiescenceRequirement,
    space: &dyn RestoreSpaceProvider,
    still_safe: &dyn Fn() -> bool,
) -> Result<(), SaveRestoreError> {
    if !is_swap_receipt(receipt) {
        return Err(refused(SaveRestoreRefusal::TargetBindingMismatch));
    }
    let target = &receipt.target_binding.target_path;
    let (Some(parent), Some(name), Some(backup)) = (
        target.parent(),
        target.file_name(),
        receipt.backup_snapshot_path.as_deref(),
    ) else {
        return Err(refused(SaveRestoreRefusal::BackupFailed));
    };
    let backup_file = backup.join("files").join(name);
    let size = fs::symlink_metadata(&backup_file)
        .ok()
        .filter(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .map(|metadata| metadata.len())
        .ok_or(refused(SaveRestoreRefusal::BackupFailed))?;
    require_space(space, parent, size)?;
    undo_single_file_restore_gated(receipt, quiescence, still_safe)
}

/// Receipts of image exchanges under `receipt_root`, newest first. Only
/// receipts this module could have written are returned: named after their
/// transaction, with a backup that is a real folder under `backup_root`.
/// Nothing is repaired or removed.
pub fn list_swaps(receipt_root: &Path, backup_root: &Path) -> Vec<SaveRestoreReceipt> {
    let Ok(entries) = fs::read_dir(receipt_root) else {
        return Vec::new();
    };
    let mut receipts = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .filter_map(|path| {
            let mut opened = open_regular(&path).ok()?;
            if opened.stamp.size > MAX_MANIFEST_BYTES {
                return None;
            }
            let mut bytes = Vec::new();
            opened.file.read_to_end(&mut bytes).ok()?;
            let mut receipt: SaveRestoreReceipt = serde_json::from_slice(&bytes).ok()?;
            let named_for_itself = path.file_stem().and_then(|stem| stem.to_str())
                == Some(receipt.transaction_id.as_str());
            let backup_ok = receipt
                .backup_snapshot_path
                .as_deref()
                .is_some_and(|backup| {
                    backup.is_absolute()
                        && backup.starts_with(backup_root)
                        && backup
                            .components()
                            .all(|part| !matches!(part, Component::ParentDir))
                        && fs::symlink_metadata(backup).is_ok_and(|metadata| {
                            metadata.is_dir() && !metadata.file_type().is_symlink()
                        })
                });
            if !named_for_itself || !backup_ok || !is_swap_receipt(&receipt) {
                return None;
            }
            receipt.receipt_path = path;
            Some(receipt)
        })
        .collect::<Vec<_>>();
    receipts.sort_by(|a, b| {
        b.applied_unix_seconds
            .cmp(&a.applied_unix_seconds)
            .then_with(|| b.transaction_id.cmp(&a.transaction_id))
    });
    receipts
}

#[cfg(test)]
mod tests;
