//! Backup and restore of the private copies games save into
//! ([`crate::launch::game_working_copy`]).
//!
//! One kept folder is one directory save: a backup is an ordinary snapshot of
//! it, and Restore, Undo and recovery are [`super::tree_restore`]'s. Nothing
//! here touches a game's original, and the copy's identity (its folder, its
//! receipt and the notes of which files it was played from) is inside the
//! folder, so a backup carries it.

use super::destination::{self, Destination};
use super::history::{SnapshotHistoryEntry, SnapshotListing, history_for_location, list_snapshots};
use super::tree_restore::safety::{
    DirectoryRestorePreview, DirectorySaveBinding, EmulatorQuiescence, FilesystemSpace,
    QuiescenceProvider, ResolvedSaveGame, RestoreSpaceProvider, apply_directory_restore,
    preview_directory_restore, recover_directory_restore, undo_directory_restore_marking,
};
use super::tree_restore::{
    TreeRestoreError, TreeRestoreJournal, TreeRestoreOptions, TreeRestoreRefusal,
    TreeRestoreStatus, load_tree_restore_journal,
};
use super::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshot,
    SaveSnapshotError, SaveSnapshotRequest, create_snapshot_checked, verify_snapshot,
};
use crate::launch::amiga_hdf_working_copy::KEEP_NOTE_NAME;
use crate::launch::computer_play;
use crate::launch::game_working_copy::{History, disks_in, is_note, names_in_history, played_from};
use crate::memory_card_inventory::restore_guard::{
    CardLeaseAttempt, CardWriteLease, LeasePatience,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// In the data folder, beside the copies.
const JOURNALS: &str = "kept-copy-restores";

/// Most files looked at in one kept folder.
const MAX_FILES: usize = 4_096;

/// Where this works, and what the person chose for backups.
#[derive(Clone, Debug)]
pub struct Folders {
    pub copies: PathBuf,
    /// EmuWiz's own place for snapshots.
    pub snapshots: PathBuf,
    pub journals: PathBuf,
    /// How the last backup of each copy went.
    pub status: PathBuf,
    /// Where backups go instead while it is connected.
    pub destination: Option<Destination>,
    pub automatic: bool,
    pub keep: usize,
}

impl Folders {
    pub fn in_use() -> Result<Self, String> {
        let data = crate::app_dirs::data_dir().map_err(|e| e.to_string())?;
        let settings = destination::load(&destination::settings_path()?)?;
        Ok(Self {
            copies: crate::launch::game_working_copy::root()?,
            snapshots: super::default_snapshot_root().map_err(|e| e.to_string())?,
            journals: data.join(JOURNALS),
            status: data.join("kept-copy-backups"),
            destination: settings.destination_in_use(),
            automatic: settings.automatic,
            keep: settings.keep,
        })
    }

    /// Whether `backup` is where backups are read now. One that is not is
    /// neither looked at nor restored, whoever names it.
    fn uses(&self, backup: &SaveSnapshot) -> Result<(), String> {
        let place = &backup.storage_path;
        let chosen = self.destination.as_ref();
        if place.starts_with(&self.snapshots)
            || chosen.is_some_and(|d| place.starts_with(&d.folder))
        {
            Ok(())
        } else {
            Err("it is not in EmuWiz's own folder".into())
        }
    }

    /// The connected destination, or why there is none.
    fn connected(&self) -> Result<Option<PathBuf>, String> {
        self.destination
            .as_ref()
            .map(destination::available)
            .transpose()
    }
}

/// A game's private copy, or the backups left of one.
#[derive(Clone, Debug)]
pub struct KeptCopy {
    pub folder: PathBuf,
    /// What a backup of it takes now. `None` when the copy is gone.
    pub bytes: Option<u64>,
    /// The disks of the game it holds; they are backed up and put back as one.
    pub disks: Vec<String>,
    /// Progress no backup where backups go now holds yet.
    pub unsaved: bool,
    pub last: Status,
    pub backups: Vec<SnapshotHistoryEntry>,
    /// Newest restore of it that can be undone, or that never finished.
    pub journal: Option<TreeRestoreJournal>,
    pub in_use: EmulatorQuiescence,
    /// Which emulator keeps it from being backed up or restored, and why.
    /// `None` when nothing does.
    pub in_use_why: Option<String>,
}

impl KeptCopy {
    pub fn backup_bytes(&self) -> u64 {
        let sizes = self.backups.iter().map(|b| &b.snapshot.manifest);
        sizes.map(|m| m.source_size_bytes).sum()
    }
    pub fn unfinished(&self) -> bool {
        self.journal
            .as_ref()
            .is_some_and(|j| j.status != TreeRestoreStatus::Published)
    }
}

/// How backing a copy up went.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    pub last_success: Option<Success>,
    /// What went wrong since, or is wrong with where it went.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Success {
    pub unix_seconds: u64,
    pub place: PathBuf,
    pub bytes: u64,
    pub automatic: bool,
}

fn status_path(folders: &Folders, folder: &Path) -> PathBuf {
    folders.status.join(format!("{}.json", identity(folder)))
}

fn read_status(folders: &Folders, folder: &Path) -> Status {
    std::fs::read(status_path(folders, folder))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

/// Only for showing: a backup counts whether or not this could be written.
fn write_status(folders: &Folders, folder: &Path, status: &Status) {
    let written = std::fs::create_dir_all(&folders.status).and_then(|()| {
        let mut file = tempfile::NamedTempFile::new_in(&folders.status)?;
        serde_json::to_writer(&mut file, status)?;
        file.persist(status_path(folders, folder))
            .map_err(|e| e.error)
    });
    drop(written);
}

fn note_problem(folders: &Folders, folder: &Path, problem: String) {
    update_problem(folders, folder, Some(problem));
}

fn update_problem(folders: &Folders, folder: &Path, problem: Option<String>) {
    let status = Status {
        problem,
        ..read_status(folders, folder)
    };
    write_status(folders, folder, &status);
}

fn binding(folder: &Path) -> DirectorySaveBinding {
    DirectorySaveBinding {
        game: ResolvedSaveGame::Unique(identity(folder)),
        emulator: "RetroArch".into(),
        profile: folder.to_string_lossy().into_owned(),
        artifact_type: SaveArtifactType::SaveDirectory,
    }
}

/// Whether anything is using the kept folder `folder` now, for the module that
/// moves a kept folder aside (`launch::game_working_earlier`): the check a
/// backup or a restore makes here, not a second one. `patience` is the job's.
pub(crate) fn folder_in_use(
    folder: &Path,
    observer: &dyn QuiescenceProvider,
    patience: &LeasePatience,
) -> EmulatorQuiescence {
    KeptCopyUse::new(observer, None)
        .check_within(&binding(folder), patience)
        .0
}

fn identity(folder: &Path) -> String {
    let id = folder.file_name().unwrap_or_default().to_string_lossy();
    format!("emuwiz-kept-copy-{id}")
}

fn location(folder: &Path) -> SaveLocation {
    let binding = binding(folder);
    SaveLocation {
        path: folder.to_path_buf(),
        emulator: Some(binding.emulator),
        profile: Some(binding.profile),
        artifact_type: binding.artifact_type,
        provenance: SaveProvenance::ConfiguredPath,
    }
}

fn is_kept_folder(copies: &Path, folder: &Path) -> bool {
    folder.parent() == Some(copies)
        && folder
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.len() == 24 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Every file under `folder`. A link or anything special is refused.
fn files(folder: &Path) -> Result<Vec<(PathBuf, u64)>, String> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let metadata = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                found.push((path, metadata.len()));
            } else {
                return Err(format!("{} is not an ordinary file", path.display()));
            }
            if found.len() + pending.len() > MAX_FILES {
                return Err("the private copy has too many files".into());
            }
        }
    }
    Ok(found)
}

/// Every backup of a kept copy, in EmuWiz's own place and at the destination.
fn snapshots(folders: &Folders, connected: Option<&Path>) -> SnapshotListing {
    let mut all = list_snapshots(&folders.snapshots);
    if let Some(root) = connected {
        let there = list_snapshots(root);
        all.snapshots.extend(there.snapshots);
        all.warnings.extend(there.warnings);
        all.unreadable.extend(there.unreadable);
    }
    all.snapshots.retain(|s| {
        is_kept_folder(&folders.copies, &s.manifest.original_save_path)
            && s.manifest.artifact_type == SaveArtifactType::SaveDirectory
            && !is_filled_up(s)
    });
    all
}

/// The files progress is in: not what EmuWiz itself keeps with them, or a
/// playlist.
fn is_progress(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    extension != "m3u"
        && name != KEEP_NOTE_NAME
        && !(extension == "json" && name.starts_with("emuwiz-"))
}

fn newest_in<'a>(
    listing: &'a SnapshotListing,
    folder: &Path,
    place: &Path,
) -> Option<&'a SaveSnapshot> {
    listing
        .snapshots
        .iter()
        .filter(|s| s.manifest.original_save_path == folder && s.storage_path.starts_with(place))
        .max_by_key(|s| (s.manifest.snapshot_unix_seconds, &s.manifest.snapshot_id))
}

/// Whether the copy holds progress its newest backup under `place` does not.
/// With no backup there, whether any file is not as it came: each is in a
/// folder named by its first bytes' digest.
fn changed(folder: &Path, listing: &SnapshotListing, place: &Path) -> Result<bool, String> {
    let mut now = BTreeMap::new();
    for (path, _) in files(folder)? {
        if is_progress(&path) {
            let digest = digest(&path).map_err(|e| e.to_string())?;
            let inside = path.strip_prefix(folder).map_err(|e| e.to_string())?;
            now.insert(inside.to_path_buf(), digest);
        }
    }
    Ok(match newest_in(listing, folder, place) {
        Some(backup) => {
            let then: BTreeMap<_, _> = backup
                .manifest
                .artifacts
                .iter()
                .filter(|a| is_progress(&a.relative_path))
                .map(|a| (a.relative_path.clone(), a.sha256.clone()))
                .collect();
            then != now
        }
        None => now.iter().any(|(path, digest)| {
            let home = folder.join(path);
            let home = home.parent().and_then(Path::file_name);
            home.and_then(|n| n.to_str()) != Some(&digest[..24])
        }),
    })
}

fn digest(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    loop {
        match file.read(&mut buffer)? {
            0 => break,
            read => hash.update(&buffer[..read]),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A backup filled up with the disks added to its game since.
const WITH_ADDED: &str = "auto-with-added-";
/// In one of those: the id of the backup it was filled up from.
const FILLED_FROM: &str = "filled-from";
/// In a backup: a restore replaced what it holds. Not told by time, as the
/// clock can be moved.
const REPLACED: &str = "replaced-by-restore";

fn note_replaced(backup: &SaveSnapshot) -> std::io::Result<()> {
    match std::fs::File::create_new(backup.storage_path.join(REPLACED)) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        made => made?.sync_all()?,
    }
    std::fs::File::open(&backup.storage_path)?.sync_all()
}

fn was_replaced(backup: &SaveSnapshot) -> bool {
    // Only a mark that is known not to be there.
    !std::fs::symlink_metadata(backup.storage_path.join(REPLACED))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn note_filled_from(made: &SaveSnapshot, backup: &SaveSnapshot) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create_new(made.storage_path.join(FILLED_FROM))?;
    file.write_all(backup.manifest.snapshot_id.as_bytes())?;
    file.sync_all()?;
    std::fs::File::open(&made.storage_path)?.sync_all()
}

/// The id of the backup `made` was filled up from, when that can be told.
fn filled_from(made: &SaveSnapshot) -> Option<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut id = String::new();
    std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(made.storage_path.join(FILLED_FROM))
        .and_then(|file| file.take(256).read_to_string(&mut id))
        .ok()?;
    (!id.is_empty()).then_some(id)
}

fn is_filled_up(snapshot: &SaveSnapshot) -> bool {
    snapshot.manifest.snapshot_id.starts_with(WITH_ADDED)
}

/// What the copy holds now of disks `backup` does not know, and its notes of
/// where the game is. A disk is in a folder of its own, or with one of the
/// same bytes under another name.
fn added_since(backup: &SaveSnapshot) -> Result<Vec<PathBuf>, String> {
    let folder = &backup.manifest.original_save_path;
    if !folder.exists() {
        return Ok(Vec::new());
    }
    let own = |path: &Path| path.components().next().map(|c| c.as_os_str().to_owned());
    let known: BTreeSet<_> = backup
        .manifest
        .artifacts
        .iter()
        .filter_map(|a| own(&a.relative_path))
        .collect();
    let mut added = Vec::new();
    for (path, _) in files(folder)? {
        let inside = path.strip_prefix(folder).map_err(|e| e.to_string())?;
        let is_disk = inside.components().count() > 1;
        let is_new = match own(inside) {
            Some(first) if known.contains(&first) => {
                let held = backup.manifest.artifacts.iter().map(|a| &a.relative_path);
                let mut beside = held.filter(|path| path.parent() == inside.parent());
                beside.clone().all(|path| path != inside)
                    && beside.any(|path| path.extension() == inside.extension())
            }
            first => first.is_some(),
        };
        if is_new && (is_disk || is_note(inside)) {
            added.push(inside.to_path_buf());
        }
    }
    Ok(added)
}

/// Disks added to the game after `backup`. Restoring it leaves them as they
/// are, with the progress they have.
pub fn left_as_they_are(backup: &SaveSnapshot) -> Vec<String> {
    added_since(backup)
        .unwrap_or_default()
        .iter()
        .filter(|inside| is_progress(inside) && inside.components().count() > 1)
        .filter_map(|inside| Some(inside.file_name()?.to_string_lossy().into_owned()))
        .collect()
}

/// What restoring `backup` puts back: the backup, with any disks added since
/// as they are now. A restore replaces the whole copy, so without them it
/// would take their progress away.
pub fn to_restore(
    folders: &Folders,
    backup: &SaveSnapshot,
    observer: &dyn QuiescenceProvider,
) -> Result<SaveSnapshot, String> {
    folders.uses(backup)?;
    let added = added_since(backup)?;
    if added.is_empty() {
        return Ok(backup.clone());
    }
    let _turn = turn(folders)?;
    let folder = &backup.manifest.original_save_path;
    // One made for an earlier preview is of no more use.
    let all = list_snapshots(&folders.snapshots).snapshots;
    let protected = protected(folders, folder, &all);
    let earlier = all
        .into_iter()
        .filter(|s| {
            s.manifest.original_save_path == *folder
                && is_filled_up(s)
                && protected
                    .as_ref()
                    .is_some_and(|p| !p.contains(&s.manifest.snapshot_id))
        })
        .collect();
    destination::prune(&folders.snapshots, earlier, 1, None);
    verify_snapshot(backup).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&folders.snapshots).map_err(|e| e.to_string())?;
    // Put together here, then kept: the space of it twice.
    let mut whole_size = backup.manifest.source_size_bytes;
    for inside in &added {
        let file = std::fs::symlink_metadata(folder.join(inside)).map_err(|e| e.to_string())?;
        whole_size = whole_size.saturating_add(file.len());
    }
    let (available, required) = (
        free_space(&folders.snapshots).map_err(said)?,
        whole_size.saturating_mul(2),
    );
    if available < required {
        return Err(said(SaveSnapshotError::InsufficientSpace {
            available,
            required,
        }));
    }
    // The added disks are copied from the live copy: nothing may be writing
    // to them before, during or after.
    let provider = KeptCopyUse::new(observer, None);
    let closed = || provider.observe(&binding(folder)) == EmulatorQuiescence::Closed;
    if !closed() {
        return Err(
            in_use_why(folder, observer).unwrap_or_else(|| "close the emulator first".into())
        );
    }
    let whole = tempfile::Builder::new()
        .prefix(".emuwiz-whole-")
        .tempdir_in(&folders.snapshots)
        .map_err(|e| e.to_string())?;
    let held = backup.storage_path.join("files");
    for inside in backup.manifest.artifacts.iter().map(|a| &a.relative_path) {
        copy_into(&held, inside, whole.path(), &|from, to| {
            std::fs::copy(from, to)
        })?;
    }
    for inside in &added {
        copy_steady(folder, inside, whole.path(), &|from, to| {
            std::fs::copy(from, to)
        })?;
    }
    if !closed() {
        return Err(
            in_use_why(folder, observer).unwrap_or_else(|| "close the emulator first".into())
        );
    }
    let id = destination::automatic_id();
    let id = id.trim_start_matches("auto-");
    let request = SaveSnapshotRequest {
        location: location(folder),
        game_identity: Some(identity(folder)),
        platform: None,
        storage_root: folders.snapshots.clone(),
        available_space_bytes: super::history::nearest_existing_directory(&folders.snapshots)
            .and_then(|dir| FilesystemSpace.available_bytes(&dir).ok()),
        snapshot_id: Some(format!("{WITH_ADDED}{id}")),
        now_unix_seconds: Some(backup.manifest.snapshot_unix_seconds),
        emulator_use: EmulatorUseStatus::NotDetected,
    };
    let made = super::create_snapshot_from(whole.path(), &request, &closed, None)
        .map_err(|e| e.to_string())?;
    verify_snapshot(&made).map_err(|e| e.to_string())?;
    note_filled_from(&made, backup).map_err(|e| e.to_string())?;
    Ok(made)
}

type Copy<'a> = &'a dyn Fn(&Path, &Path) -> std::io::Result<u64>;

fn copy_into(from: &Path, inside: &Path, to: &Path, copy: Copy) -> Result<(), String> {
    let to = to.join(inside);
    to.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| copy(&from.join(inside), &to))
        .map(|_| ())
        .map_err(|e| format!("cannot copy {}: {e}", inside.display()))
}

/// Copies a live file and refuses when it changed while it was copied: its
/// size, change times or file are not the same after as before.
fn copy_steady(from: &Path, inside: &Path, to: &Path, copy: Copy) -> Result<(), String> {
    let stamp = || {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(from.join(inside))
            .map(|m| {
                (
                    m.dev(),
                    m.ino(),
                    m.len(),
                    m.mtime(),
                    m.mtime_nsec(),
                    m.ctime(),
                    m.ctime_nsec(),
                )
            })
            .map_err(|e| format!("cannot inspect {}: {e}", inside.display()))
    };
    let before = stamp()?;
    copy_into(from, inside, to, copy)?;
    if stamp()? != before {
        return Err(format!(
            "{} changed while it was being copied. Close the emulator and try again.",
            inside.display()
        ));
    }
    Ok(())
}

/// One backup or restore of these copies at a time. Never waited for: one that
/// hangs on a destination that stopped answering must not hold anything up.
struct Turn(PathBuf);

static TURNS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn turn(folders: &Folders) -> Result<Turn, String> {
    turn_at(&folders.copies).ok_or_else(|| "another backup or restore has not finished yet".into())
}

fn turn_at(copies: &Path) -> Option<Turn> {
    let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
    turns
        .insert(copies.to_path_buf())
        .then(|| Turn(copies.to_path_buf()))
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
        turns.remove(&self.0);
    }
}

/// Whether anything is using a kept folder: a kernel lease on every file in it
/// says no program has one open, and the process scan says no emulator runs.
pub struct KeptCopyUse<'a> {
    observer: &'a dyn QuiescenceProvider,
    /// The kept folder may be gone, or a restore of it have stopped before its
    /// first file.
    may_be_gone: bool,
}

impl<'a> KeptCopyUse<'a> {
    fn new(observer: &'a dyn QuiescenceProvider, backup: Option<&SaveSnapshot>) -> Self {
        Self {
            observer,
            may_be_gone: backup.is_some(),
        }
    }
}

/// The standalone emulator a kept disk of this kind belongs to, by the
/// file's extension: a kind only that emulator can have in a drive.
fn owner_of(disk: &Path) -> Option<&'static str> {
    const AMIGA: &[&str] = &["adf", "adz", "dms", "ipf", "hdf", "hdz"];
    const COMMODORE: &[&str] = &[
        "d64", "d71", "d80", "d81", "d82", "g64", "g71", "x64", "p64", "nib", "t64", "tap", "crt",
        "prg", "p00",
    ];
    let extension = disk.extension()?.to_str()?.to_ascii_lowercase();
    if AMIGA.contains(&extension.as_str()) {
        Some("fs-uae")
    } else if COMMODORE.contains(&extension.as_str()) {
        Some("VICE")
    } else if ["ssd", "dsd"].contains(&extension.as_str()) {
        Some("beebjit")
    } else {
        None
    }
}

/// The standalone emulators that could have these kept disks in use (owner
/// 2026-12-05): only the one every disk belongs to, so FS-UAE does not hold
/// up a Commodore disk nor VICE an Amiga one. Disks of a kind that is not
/// known, of more than one kind, or none to look at: every one of them.
fn standalone_users(disks: &[PathBuf]) -> Vec<&'static str> {
    let mut owners = disks.iter().filter(|d| is_progress(d)).map(|d| owner_of(d));
    match owners.next() {
        Some(Some(first)) if owners.all(|next| next == Some(first)) => vec![first],
        _ => vec!["VICE", "fs-uae"],
    }
}

/// The name a person knows the scanned emulator by.
fn shown(emulator: &str) -> &str {
    match emulator {
        "fs-uae" => "FS-UAE",
        other => other,
    }
}

/// What is in the way of backing up, restoring or undoing, said so that the
/// person knows what to close. `None` when nothing is.
fn explain(
    (state, emulator, whole_kind): (EmulatorQuiescence, Option<String>, bool),
) -> Option<String> {
    let name = emulator.as_deref().map(shown);
    Some(match (state, name) {
        (EmulatorQuiescence::Closed, _) => return None,
        (EmulatorQuiescence::Running, Some("RetroArch")) => "RetroArch is running. EmuWiz cannot tell which game it is playing, so this saved disk is left alone until RetroArch is closed.".into(),
        (EmulatorQuiescence::Running, Some(name)) if whole_kind => format!("{name} is running, and this is a disk only {name} plays, so it is left alone until {name} is closed. Its progress could otherwise be overwritten while the game is open."),
        (EmulatorQuiescence::Running, Some(name)) => format!("{name} is running. EmuWiz cannot tell which emulator this saved disk belongs to, so it is left alone until {name} is closed."),
        (EmulatorQuiescence::Unknown, Some(name)) => format!("EmuWiz could not check whether {name} is running, so this saved disk is left alone."),
        (EmulatorQuiescence::CardInUse, _) => "A program has this saved disk open. Close the emulator playing it first.".into(),
        (_, None) => "EmuWiz cannot tell whether an emulator is using this saved disk, so it is left alone.".into(),
    })
}

/// Why `folder` cannot be backed up, restored or undone just now, naming the
/// emulator in the way. `None` when nothing is.
pub fn in_use_why(folder: &Path, observer: &dyn QuiescenceProvider) -> Option<String> {
    let checked = KeptCopyUse::new(observer, None).check(&binding(folder));
    let unknown = checked.0 == EmulatorQuiescence::Unknown;
    explain(checked).map(|why| {
        if unknown {
            crate::save_storage_guard::closure_unknown_words(folder, why)
        } else {
            why
        }
    })
}

impl QuiescenceProvider for KeptCopyUse<'_> {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.check(binding).0
    }
}

impl KeptCopyUse<'_> {
    /// Whether the kept folder is free, and when it is not: the emulator in
    /// the way (`None` when a lease or the folder itself is), and whether
    /// that emulator was looked for because every disk is of its kind.
    fn check(&self, binding: &DirectorySaveBinding) -> (EmulatorQuiescence, Option<String>, bool) {
        self.check_within(binding, &LeasePatience::whole_job())
    }

    /// [`Self::check`] for one of several folders: `patience` is shared by
    /// the whole job.
    fn check_within(
        &self,
        binding: &DirectorySaveBinding,
        patience: &LeasePatience,
    ) -> (EmulatorQuiescence, Option<String>, bool) {
        let state = |state| (state, None, false);
        let folder = Path::new(&binding.profile);
        let mut paths: Vec<PathBuf> = if folder.exists() {
            match files(folder) {
                Ok(found) => found.into_iter().map(|(path, _)| path).collect(),
                Err(_) => return state(EmulatorQuiescence::Unknown),
            }
        } else {
            Vec::new()
        };
        // A lease is had on something: not on a backup, whose drive may have none.
        let mut _instead = None;
        if paths.is_empty() && self.may_be_gone {
            let Some(file) = super::history::nearest_existing_directory(folder)
                .filter(|near| near != folder)
                .or_else(|| folder.parent().map(Path::to_path_buf))
                .and_then(|near| {
                    let mut named = tempfile::Builder::new();
                    named.prefix(".emuwiz-in-use-").tempfile_in(near).ok()
                })
            else {
                return state(EmulatorQuiescence::Unknown);
            };
            let file = file.into_temp_path();
            paths.push(file.to_path_buf());
            _instead = Some(file);
        }
        let mut leases = Vec::new();
        for path in &paths {
            match CardWriteLease::acquire_within(path, None, patience) {
                CardLeaseAttempt::Held(lease) => leases.push(lease),
                CardLeaseAttempt::Writers => return state(EmulatorQuiescence::CardInUse),
                CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                    return state(EmulatorQuiescence::Unknown);
                }
            }
        }
        let (Some(path), Some(lease)) = (paths.first(), leases.first()) else {
            return state(EmulatorQuiescence::Unknown);
        };
        // A kept disk that is not in a drive just now is not held open, so
        // only the scan can see its emulator (owner 2026-12-05). RetroArch
        // plays every kind and which game it has is not established here;
        // of the others, only the one the disks belong to. Every emulator
        // that has played this folder (its row note) and the binding's own
        // are asked about as well. One the scan has no identity for is
        // "unknown", never "closed".
        let standalone = standalone_users(&paths);
        let whole_kind = standalone.len() == 1;
        let mut emulators: Vec<String> = std::iter::once("RetroArch")
            .chain(standalone)
            .map(str::to_owned)
            .collect();
        let played = crate::launch::game_working_copy::read_row_note(folder)
            .map(|note| note.emulators)
            .unwrap_or_default();
        for name in played.into_iter().chain([binding.emulator.clone()]) {
            // The scan knows FS-UAE by its program name.
            let name = if name.eq_ignore_ascii_case("FS-UAE") {
                "fs-uae".to_owned()
            } else {
                name
            };
            if !name.is_empty()
                && !emulators
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(&name))
            {
                emulators.push(name);
            }
        }
        for emulator in emulators {
            let scanned = DirectorySaveBinding {
                emulator: emulator.clone(),
                profile: path.to_string_lossy().into_owned(),
                ..binding.clone()
            };
            match self.observer.observe_under_card_lease(&scanned, lease) {
                EmulatorQuiescence::Closed => {}
                other => return (other, Some(emulator), whole_kind),
            }
        }
        if leases.iter().all(CardWriteLease::intact) {
            state(EmulatorQuiescence::Closed)
        } else {
            state(EmulatorQuiescence::CardInUse)
        }
    }
}

fn is_for(folder: &Path, game: &Path, earlier: &[PathBuf]) -> bool {
    played_from(folder)
        .iter()
        .any(|path| path == game || earlier.contains(path))
}

fn kept_folders(folders: &Folders, game: &Path, earlier: &[PathBuf]) -> Vec<PathBuf> {
    std::fs::read_dir(&folders.copies)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| is_kept_folder(&folders.copies, path) && is_for(path, game, earlier))
        .collect()
}

/// The private copies of the game at `game`, which had the paths `earlier`
/// before EmuWiz renamed it. A copy that is gone is listed by its backups.
pub fn for_game(
    folders: &Folders,
    game: &Path,
    earlier: &[PathBuf],
    observer: &dyn QuiescenceProvider,
) -> Vec<KeptCopy> {
    let connected = folders.connected();
    let listing = snapshots(folders, connected.as_ref().ok().and_then(|c| c.as_deref()));
    let place = match &connected {
        Ok(Some(root)) => root,
        _ => &folders.snapshots,
    };
    let mut kept = kept_folders(folders, game, earlier);
    for snapshot in &listing.snapshots {
        let folder = &snapshot.manifest.original_save_path;
        if !kept.contains(folder) && is_for(&snapshot.storage_path.join("files"), game, earlier) {
            kept.push(folder.clone());
        }
    }
    kept.sort();
    let patience = LeasePatience::whole_job();
    kept.into_iter()
        .map(|folder| {
            let backups = history_for_location(&listing, &location(&folder), &identity(&folder));
            let mut last = read_status(folders, &folder);
            if let Err(away) = &connected {
                last.problem = Some(format!("The backup destination is not available: {away}. Backups are kept in EmuWiz's own folder meanwhile."));
            }
            let in_use = KeptCopyUse::new(observer, backups.first().map(|b| &b.snapshot))
                .check_within(&binding(&folder), &patience);
            KeptCopy {
                disks: disks_in(&folder),
                unsaved: changed(&folder, &listing, place).unwrap_or(true)
                    || backups.first().is_some_and(|newest| !newest.compatible()),
                last,
                bytes: files(&folder).ok().map(|f| f.iter().map(|(_, n)| n).sum()),
                in_use: in_use.0,
                in_use_why: explain(in_use),
                journal: newest_journal(&folders.journals, &folder),
                backups,
                folder,
            }
        })
        .collect()
}

fn newest_journal(journals: &Path, folder: &Path) -> Option<TreeRestoreJournal> {
    let mut found: Vec<TreeRestoreJournal> = std::fs::read_dir(journals)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| load_tree_restore_journal(&e.path()).ok())
        .filter(|j| {
            j.destination_root == folder
                && !matches!(
                    j.status,
                    TreeRestoreStatus::Undone | TreeRestoreStatus::RolledBack
                )
        })
        .collect();
    found.sort_by(|a, b| {
        (a.started_unix_seconds, &a.transaction_id)
            .cmp(&(b.started_unix_seconds, &b.transaction_id))
    });
    // One that never finished is settled before anything else.
    let unfinished = found
        .iter()
        .position(|j| j.status != TreeRestoreStatus::Published);
    match unfinished {
        Some(at) => Some(found.swap_remove(at)),
        None => found.pop(),
    }
}

/// A backup that was made and reads back whole.
#[derive(Clone, Debug)]
pub struct Made {
    pub snapshot: SaveSnapshot,
    /// Why it is in EmuWiz's own place and not at the destination.
    pub instead: Option<String>,
    /// It was there already: nothing has changed since.
    pub unchanged: bool,
}

/// Backups that restores which were not undone have to do with: each one that
/// was restored, the one it was filled up from, and the one of what it replaced. Undoing the last offers the
/// one before it, so that is true of them all. They are never dropped, and
/// nothing is (`None`) while it cannot be told which they are.
fn protected(
    folders: &Folders,
    folder: &Path,
    listing: &[SaveSnapshot],
) -> Option<BTreeSet<String>> {
    let mut kept = BTreeSet::new();
    // A list that was cut short does not show every backup.
    if listing.len() >= super::history::MAX_LISTED_SNAPSHOTS {
        return None;
    }
    let entries = match std::fs::read_dir(&folders.journals) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(kept),
        entries => entries.ok()?,
    };
    for entry in entries {
        let path = entry.ok()?.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let journal = load_tree_restore_journal(&path).ok()?;
        if journal.destination_root != folder
            || matches!(
                journal.status,
                TreeRestoreStatus::Undone | TreeRestoreStatus::RolledBack
            )
        {
            continue;
        }
        if journal.snapshot_id.starts_with(WITH_ADDED) {
            // The backup the person chose is what it was filled up from.
            let restored = listing
                .iter()
                .find(|s| s.manifest.snapshot_id == journal.snapshot_id)?;
            let chosen = filled_from(restored)?;
            let known = |s: &SaveSnapshot| {
                s.manifest.snapshot_id == chosen && s.manifest.original_save_path == folder
            };
            if !listing.iter().any(known) {
                return None;
            }
            kept.insert(chosen);
        }
        kept.insert(journal.snapshot_id);
    }
    if !kept.is_empty() {
        let replaced = listing
            .iter()
            .filter(|s| s.manifest.original_save_path == folder && was_replaced(s));
        kept.extend(replaced.map(|s| s.manifest.snapshot_id.clone()));
    }
    Some(kept)
}

#[cfg(test)]
thread_local! {
    static FREE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn free_space(root: &Path) -> Result<u64, SaveSnapshotError> {
    #[cfg(test)]
    if let Some(free) = FREE.get() {
        return Ok(free);
    }
    super::history::nearest_existing_directory(root)
        .and_then(|dir| FilesystemSpace.available_bytes(&dir).ok())
        .ok_or_else(|| SaveSnapshotError::Io {
            path: root.to_path_buf(),
            detail: "the free space there could not be read".into(),
        })
}

/// What a backup that was not made is said to be.
fn said(error: SaveSnapshotError) -> String {
    let mib = |bytes: u64| format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20));
    match error {
        SaveSnapshotError::InsufficientSpace {
            available,
            required,
        } => format!(
            "there is not enough free space where backups are kept: {} needed, {} free. Earlier backups are as they were. Free some space and try again",
            mib(required),
            mib(available)
        ),
        other => other.to_string(),
    }
}

/// What the game at `game` is played with. Makes no copy.
pub fn play_of(folders: &Folders, game: &Path) -> Result<computer_play::Play, String> {
    crate::launch::game_working_copy::play_of(&folders.copies, game)
}

/// Keeps what the player chose for the game at `game`, from its next launch on.
pub fn choose_play(
    folders: &Folders,
    game: &Path,
    choice: computer_play::Choice,
) -> Result<(), String> {
    crate::launch::game_working_copy::choose_play(&folders.copies, game, choice)
}

/// Adds a blank disk called `name` for the game at `game` to save onto, among
/// its private disks. Nothing of the game's is changed.
pub fn add_save_disk(
    folders: &Folders,
    game: &Path,
    platform_id: &str,
    name: &str,
    observer: &dyn QuiescenceProvider,
) -> Result<PathBuf, String> {
    add_save_disk_with(
        folders,
        game,
        platform_id,
        name,
        &names_in_history,
        observer,
    )
}

fn add_save_disk_with(
    folders: &Folders,
    game: &Path,
    platform_id: &str,
    name: &str,
    history: History,
    observer: &dyn QuiescenceProvider,
) -> Result<PathBuf, String> {
    let _turn = turn(folders)?;
    let earlier = history(game).unwrap_or_default();
    for folder in kept_folders(folders, game, &earlier) {
        if let Some(why) = in_use_why(&folder, observer) {
            return Err(why);
        }
    }
    crate::launch::game_working_copy::add_save_disk(
        &folders.copies,
        platform_id,
        game,
        name,
        history,
    )
}

/// Backs the whole kept folder up. The copy is only read.
pub fn back_up(
    folders: &Folders,
    folder: &Path,
    observer: &dyn QuiescenceProvider,
) -> Result<Made, String> {
    let _turn = turn(folders)?;
    let made = match unchanged(folders, folder, observer) {
        Some(made) => Ok(made),
        None => make(folders, folder, None, observer),
    };
    if let Err(error) = &made {
        note_problem(folders, folder, error.clone());
    }
    made
}

/// The newest backup, when it is whole and the copy is as it was then. It is
/// kept like one made now, which would hold nothing else.
fn unchanged(folders: &Folders, folder: &Path, observer: &dyn QuiescenceProvider) -> Option<Made> {
    let connected = folders.connected().ok()?;
    let place = connected.as_deref().unwrap_or(&folders.snapshots);
    let listing = snapshots(folders, connected.as_deref());
    let newest = newest_in(&listing, folder, place)?;
    let closed =
        || KeptCopyUse::new(observer, None).observe(&binding(folder)) == EmulatorQuiescence::Closed;
    let same = closed()
        && verify_snapshot(newest).is_ok()
        && !changed(folder, &listing, place).unwrap_or(true)
        && added_since(newest).is_ok_and(|added| added.is_empty())
        && closed()
        && destination::ask_for(newest).is_ok();
    same.then(|| {
        update_problem(folders, folder, None);
        Made {
            snapshot: newest.clone(),
            instead: None,
            unchanged: true,
        }
    })
}

fn make(
    folders: &Folders,
    folder: &Path,
    id: Option<String>,
    observer: &dyn QuiescenceProvider,
) -> Result<Made, String> {
    // Said with the emulator's name; the checked snapshot below still
    // refuses by itself if one starts meanwhile.
    if let Some(why) = in_use_why(folder, observer) {
        return Err(why);
    }
    let automatic = id.is_some();
    let mut instead = None;
    let mut root = folders.snapshots.clone();
    match folders.connected() {
        Ok(Some(connected)) => root = connected,
        Ok(None) => {}
        Err(away) => instead = Some(away),
    }
    let mut made = make_in(folders, &root, folder, id.clone(), observer);
    if let Err(error) = &made
        && root != folders.snapshots
        && matches!(
            error,
            SaveSnapshotError::Io { .. }
                | SaveSnapshotError::InvalidPath { .. }
                | SaveSnapshotError::InsufficientSpace { .. }
        )
    {
        // The destination is the trouble: the progress is still backed up here.
        instead = Some(format!("{}: {error}", root.display()));
        root.clone_from(&folders.snapshots);
        made = make_in(folders, &root, folder, id, observer);
    }
    let snapshot = made.map_err(said)?;
    let status = Status {
        last_success: Some(Success {
            unix_seconds: snapshot.manifest.snapshot_unix_seconds,
            place: root,
            bytes: snapshot.manifest.source_size_bytes,
            automatic,
        }),
        problem: instead
            .as_ref()
            .map(|why| format!("The last backup is in EmuWiz's own folder: {why}.")),
    };
    write_status(folders, folder, &status);
    Ok(Made {
        snapshot,
        instead,
        unchanged: false,
    })
}

fn make_in(
    folders: &Folders,
    root: &Path,
    folder: &Path,
    id: Option<String>,
    observer: &dyn QuiescenceProvider,
) -> Result<SaveSnapshot, SaveSnapshotError> {
    if !is_kept_folder(&folders.copies, folder) {
        return Err(SaveSnapshotError::InvalidPath {
            path: folder.to_path_buf(),
            detail: "not a private game copy".into(),
        });
    }
    let provider = KeptCopyUse::new(observer, None);
    let closed = || provider.observe(&binding(folder)) == EmulatorQuiescence::Closed;
    let snapshot = create_snapshot_checked(
        &SaveSnapshotRequest {
            location: location(folder),
            game_identity: Some(identity(folder)),
            platform: None,
            storage_root: root.to_path_buf(),
            available_space_bytes: Some(free_space(root)?),
            snapshot_id: id,
            now_unix_seconds: None,
            emulator_use: match provider.observe(&binding(folder)) {
                EmulatorQuiescence::Closed => EmulatorUseStatus::NotDetected,
                EmulatorQuiescence::Running => EmulatorUseStatus::Running,
                EmulatorQuiescence::CardInUse => EmulatorUseStatus::CardInUse,
                EmulatorQuiescence::Unknown => EmulatorUseStatus::Unknown,
            },
        },
        &closed,
    )?;
    if let Err(error) = verify_snapshot(&snapshot) {
        // It must not count as a backup. Out of the list first.
        let id = &snapshot.manifest.snapshot_id;
        let hidden = snapshot
            .storage_path
            .with_file_name(format!(".{id}.damaged"));
        if std::fs::rename(&snapshot.storage_path, &hidden).is_ok() {
            let _ = std::fs::remove_dir_all(&hidden);
        }
        return Err(SaveSnapshotError::Io {
            path: snapshot.storage_path,
            detail: format!("the backup did not read back as it was written: {error}"),
        });
    }
    Ok(snapshot)
}

/// Makes one backup by itself when the copy holds progress none has yet, and
/// drops the oldest such backups beyond what is kept. `Ok(None)`: no need.
/// `to_restore`: what is there is about to be replaced, so the backup that
/// holds it is marked, and none is dropped.
fn make_automatic(
    folders: &Folders,
    folder: &Path,
    to_restore: bool,
    observer: &dyn QuiescenceProvider,
) -> Result<Option<Made>, String> {
    let _turn = turn(folders)?;
    make_automatic_held(folders, folder, to_restore, observer)
}

/// [`make_automatic`] while this already has the turn.
fn make_automatic_held(
    folders: &Folders,
    folder: &Path,
    to_restore: bool,
    observer: &dyn QuiescenceProvider,
) -> Result<Option<Made>, String> {
    let connected = folders.connected().ok().flatten();
    let listing = snapshots(folders, connected.as_deref());
    let place = connected.as_deref().unwrap_or(&folders.snapshots);
    let damaged = newest_in(&listing, folder, place).is_some_and(|s| verify_snapshot(s).is_err());
    if !damaged && !changed(folder, &listing, place)? {
        if let Some(same) = newest_in(&listing, folder, place).filter(|_| to_restore) {
            note_replaced(same).map_err(|e| e.to_string())?;
        }
        return Ok(None);
    }
    let made = make(folders, folder, Some(destination::automatic_id()), observer)?;
    if to_restore {
        note_replaced(&made.snapshot).map_err(|e| e.to_string())?;
    } else {
        let root = made.snapshot.storage_path.parent().and_then(Path::parent);
        if let Some(root) = root {
            let all = list_snapshots(root).snapshots;
            let protected = protected(folders, folder, &all);
            let own = all
                .into_iter()
                .filter(|s| {
                    s.manifest.original_save_path == folder
                        && !is_filled_up(s)
                        && protected
                            .as_ref()
                            .is_some_and(|p| !p.contains(&s.manifest.snapshot_id))
                        // One that is damaged takes no whole one's place.
                        && verify_snapshot(s).is_ok()
                })
                .collect();
            let made = Some(made.snapshot.manifest.snapshot_id.as_str());
            destination::prune(root, own, folders.keep, made);
        }
    }
    Ok(Some(made))
}

/// Called when a game has ended: backs up what it changed, once nothing has
/// its copies open any more. Returns what was made and what went wrong.
pub fn session_ended(
    folders: &Folders,
    game: &Path,
    earlier: &[PathBuf],
    observer: &dyn QuiescenceProvider,
    wait: Duration,
) -> Vec<Result<Made, String>> {
    if !folders.automatic {
        return Vec::new();
    }
    let until = Instant::now() + wait;
    let mut done = Vec::new();
    for folder in kept_folders(folders, game, earlier) {
        let provider = KeptCopyUse::new(observer, None);
        while provider.observe(&binding(&folder)) != EmulatorQuiescence::Closed
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(500));
        }
        match make_automatic(folders, &folder, false, observer) {
            Ok(None) => {}
            Ok(Some(made)) => done.push(Ok(made)),
            Err(error) => {
                note_problem(
                    folders,
                    &folder,
                    format!("The automatic backup was not made: {error}."),
                );
                done.push(Err(error));
            }
        }
    }
    done
}

/// What restoring `backup` would do. Nothing is changed.
pub fn preview(
    folders: &Folders,
    backup: &SaveSnapshot,
    observer: &dyn QuiescenceProvider,
) -> Result<DirectoryRestorePreview, TreeRestoreError> {
    let folder = &backup.manifest.original_save_path;
    if !is_kept_folder(&folders.copies, folder) || folders.uses(backup).is_err() {
        return Err(TreeRestoreError::Refused(vec![
            TreeRestoreRefusal::MissingBinding,
        ]));
    }
    // Only [`to_restore`] knows what becomes of disks added since.
    if !added_since(backup).is_ok_and(|added| added.is_empty()) {
        return Err(TreeRestoreError::Refused(vec![
            TreeRestoreRefusal::DestinationChanged,
        ]));
    }
    preview_directory_restore(
        backup,
        Some(&binding(folder)),
        folder,
        &KeptCopyUse::new(observer, Some(backup)),
        &FilesystemSpace,
    )
}

/// Restores exactly what was previewed, after backing up progress no backup
/// holds yet. The copy as it was is also kept for Undo.
pub fn restore(
    folders: &Folders,
    backup: &SaveSnapshot,
    preview: &DirectoryRestorePreview,
    observer: &dyn QuiescenceProvider,
) -> Result<TreeRestoreJournal, String> {
    folders.uses(backup)?;
    let folder = &backup.manifest.original_save_path;
    if is_kept_folder(&folders.copies, folder) && folder.exists() {
        make_automatic(folders, folder, true, observer)
            .map_err(|why| format!("the progress there now could not be backed up first: {why}"))?;
    }
    let _turn = turn(folders)?;
    // The lock of one that finished is in nobody's way.
    super::tree_restore::unsettled(folder, &folders.journals);
    apply_directory_restore(
        backup,
        preview,
        &KeptCopyUse::new(observer, Some(backup)),
        &FilesystemSpace,
        &TreeRestoreOptions {
            journal_root: folders.journals.clone(),
            now_unix_seconds: super::now_unix_seconds(),
        },
    )
    .map_err(|e| e.to_string())
}

/// Puts back the copy as it was before `journal`'s restore, or finishes
/// settling one that was interrupted.
pub fn undo(
    journal: &TreeRestoreJournal,
    observer: &dyn QuiescenceProvider,
) -> Result<TreeRestoreJournal, TreeRestoreError> {
    let provider = KeptCopyUse {
        observer,
        may_be_gone: true,
    };
    let now = super::now_unix_seconds();
    // No backup is made of a copy that is half put back.
    let copies = journal.destination_root.parent().unwrap_or(Path::new("/"));
    let Some(_turn) = turn_at(copies) else {
        return Err(TreeRestoreError::Refused(vec![
            TreeRestoreRefusal::TransactionInProgress,
        ]));
    };
    if let Some(journals) = journal.journal_path.parent() {
        super::tree_restore::unsettled(&journal.destination_root, journals);
    }
    if journal.status == TreeRestoreStatus::Published {
        // `<journal>.undone` first: an earlier saved disk this restore kept
        // for its Undo is released by it (game_working_earlier::undo_hold).
        undo_directory_restore_marking(&journal.journal_path, &provider, now, true)
    } else {
        recover_directory_restore(&journal.journal_path, &provider, now)
    }
}

/// Whether a restore of the copy `folder` is under way or never finished.
pub(crate) fn restore_unsettled(folder: &Path) -> bool {
    let data = folder.parent().and_then(Path::parent);
    data.is_none_or(|data| super::tree_restore::unsettled(folder, &data.join(JOURNALS)))
}

mod added_disks;
pub use added_disks::*;

#[cfg(test)]
mod tests;
