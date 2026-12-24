//! Earlier saved disks: where a game's kept disk goes when the player resets
//! the game, and how it is brought back (owner instructions 11 and 13,
//! 2026-12-05). Nothing here deletes player progress, and nothing is pruned.
//!
//! Layout, beside the kept copies and never inside one:
//!
//! ```text
//! <data>/game-working/<key>/...                      the kept folder (live)
//! <data>/game-working-earlier/<key>/<unix>-<reason>/
//!     copy/...               the whole kept folder as it was, never rewritten
//!     emuwiz-earlier.json    record: every file's size and SHA-256, the
//!                            reason, the date, the library row, and the
//!                            `kept_by_player` and `undo_needed` flags
//! ```
//!
//! `<key>` is the kept folder's own name (the first 24 hex characters of the
//! original's SHA-256), so a game's earlier disks are found by the same key
//! as its kept disk.
//!
//! A kept folder is moved aside whole, with one rename, and only when
//! - no restore or Undo of it is unfinished
//!   (`save_snapshots::kept_copies::restore_unsettled`),
//! - the check a backup or restore of a kept folder makes says nothing is
//!   using it (`save_snapshots::kept_copies::folder_in_use`: a lease on
//!   every file and the process scan for the emulator, also when the
//!   emulator runs without this disk inserted). Anything but "closed"
//!   refuses, "cannot tell" included, and
//! - nothing opens one of its files for writing meanwhile: a
//!   `CardWriteLease` is held on every file from before it is read until
//!   after the rename.
//!
//! "Use this one again" copies an earlier disk back into place after moving
//! the current one aside. The earlier copy stays where it is, unchanged, so
//! it can be used again.
//!
//! Whether an Undo still needs an earlier disk is derived on every read, never
//! stored ([`UndoHold`], VULCAN rule 2026-12-06): only the newest restore or
//! "Use this one again" of the game's disk can still be undone, and only
//! while its journal has no `<journal>.undone` marker. Such a live one holds
//! only the disk it names. A journal that cannot be read holds every disk.
//! The record's old `undo_needed` field is no longer read or set.
//!
//! A later retention setting (the existing save-management one) must skip
//! every copy with `kept_by_player` or an [`UndoHold`]. No code here removes
//! anything by itself.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::amiga_hdf_working_copy::ensure_private_dir;
use super::game_working_copy::{self, digest_of};
use super::kept_disk_turns::Turn;
use crate::memory_card_inventory::restore_guard::{
    CardLeaseAttempt, CardWriteLease, LeasePatience,
};
use crate::save_snapshots::kept_copies;
use crate::save_snapshots::tree_restore::TreeRestoreStatus;
use crate::save_snapshots::tree_restore::safety::{EmulatorQuiescence, QuiescenceProvider};

/// The folder beside the kept copies that holds every earlier saved disk.
pub const EARLIER_FOLDER: &str = "game-working-earlier";

/// Name of the record beside a moved-aside copy.
pub const RECORD_NAME: &str = "emuwiz-earlier.json";

/// The moved-aside kept folder inside its own entry folder.
const COPY: &str = "copy";

/// Most files one kept folder (or a DOS game's layer of changes) is listed
/// with; `save_snapshots::kept_copies` has the same bound.
pub const MAX_FILES: usize = 4_096;

/// The size a backup of one kept folder is bounded at. A listing over it is
/// still returned (see [`Listing::over_backup_bound`]).
pub const MAX_BACKUP_BYTES: u64 = 4 * 1024 * 1024 * 1024;

const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;

pub(super) const IN_USE: &str = "The game is running, or another program has its saved disk open. Close it \
                      and try again. Nothing was changed";

pub(super) const RUNNING: &str =
    "This game's emulator is running. Close it and try again. Nothing was changed";

pub(super) const CANNOT_TELL: &str = "EmuWiz cannot tell whether this game's emulator is running, so the \
                           saved disk was left as it is. Close the emulator and try again. \
                           Nothing was changed";

/// Why a kept disk was moved aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// "Reset this game's changes".
    Reset,
    /// "Start again from the original".
    StartAgain,
    /// It was the current disk when an earlier one was used again.
    ReplacedByEarlier,
}

impl Reason {
    /// The word in the entry folder's name.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::StartAgain => "start-again",
            Self::ReplacedByEarlier => "replaced-by-earlier",
        }
    }
}

/// One file of a folder, by its path inside the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedFile {
    pub path: PathBuf,
    pub size: u64,
}

/// The files of a kept folder, an earlier copy or a DOS game's layer of
/// changes: what a backup or a retention rule works from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Listing {
    pub files: Vec<ListedFile>,
    pub count: usize,
    pub total_bytes: u64,
}

impl Listing {
    /// Larger than one backup may be.
    #[must_use]
    pub fn over_backup_bound(&self) -> bool {
        self.total_bytes > MAX_BACKUP_BYTES
    }
}

const CHANGED_MEANWHILE: &str = "The files of this saved disk changed while EmuWiz was looking \
     at them. Nothing was changed. Close the emulator, then try again";

/// Lists every file under `folder` with its size, the count and the total.
/// Reads names and sizes only. Refuses a folder with more than [`MAX_FILES`]
/// files, or one that holds anything but files and folders (a link, a
/// device): such a folder is not one EmuWiz made.
pub fn files_of(folder: &Path) -> Result<Listing, String> {
    let mut listing = Listing::default();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("cannot look in {}: {e}", dir.display()))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("cannot look in {}: {e}", dir.display()))?
                .path();
            let metadata = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("cannot look at {}: {e}", path.display()))?;
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() {
                let inside = path
                    .strip_prefix(folder)
                    .map_err(|e| e.to_string())?
                    .to_path_buf();
                listing.total_bytes += metadata.len();
                listing.files.push(ListedFile {
                    path: inside,
                    size: metadata.len(),
                });
                if listing.files.len() > MAX_FILES {
                    return Err(format!(
                        "{} holds more than {MAX_FILES} files",
                        folder.display()
                    ));
                }
            } else {
                return Err(format!(
                    "{} is neither a file nor a folder; nothing was changed",
                    path.display()
                ));
            }
        }
    }
    listing.files.sort_by(|a, b| a.path.cmp(&b.path));
    listing.count = listing.files.len();
    Ok(listing)
}

/// One file of a moved-aside copy, as it was when it was moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedFile {
    /// Its path inside the copy.
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

/// The record beside a moved-aside copy. Only `kept_by_player` and
/// `undo_needed` are ever written again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierRecord {
    pub format_version: u32,
    /// The kept folder's name: the key the game's kept disk goes by.
    pub key: String,
    /// The library row the kept folder was last played as, when it had a
    /// row note.
    pub row: Option<PathBuf>,
    pub reason: Reason,
    pub moved_unix_seconds: u64,
    /// The player ticked "Keep": no retention rule may remove this copy.
    #[serde(default)]
    pub kept_by_player: bool,
    /// No longer read or set (always written `false`): whether an Undo needs
    /// this copy is derived on every read ([`UndoHold`]). Kept so records
    /// stay readable by the installed version.
    #[serde(default)]
    pub undo_needed: bool,
    pub files: Vec<RecordedFile>,
    pub total_bytes: u64,
}

/// One earlier saved disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earlier {
    /// Its own folder: `<data>/game-working-earlier/<key>/<unix>-<reason>`.
    pub entry: PathBuf,
    /// The kept folder as it was, inside `entry`.
    pub copy: PathBuf,
    pub record: EarlierRecord,
    /// Why an Undo may still need it, worked out when it was listed.
    pub undo_hold: Option<UndoHold>,
}

/// Why an Undo may still need an earlier saved disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoHold {
    /// The newest restore or "Use this one again" of the game's disk can
    /// still be undone, and it names this disk.
    Live,
    /// This restore journal cannot be read, so EmuWiz cannot tell which disk
    /// its Undo needs.
    Unreadable(PathBuf),
}

impl UndoHold {
    /// The sentence shown where the disk cannot be removed.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::Live => "This earlier saved disk may still be needed to undo a restore, so \
                           it is not removed"
                .into(),
            Self::Unreadable(journal) => format!(
                "The restore record {} cannot be read, so EmuWiz cannot tell whether an Undo \
                 still needs this earlier saved disk. It is not removed",
                journal.display()
            ),
        }
    }
}

fn is_key(name: &str) -> bool {
    name.len() == 24 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `<data>/game-working-earlier` for the kept-copies root `root`
/// (`<data>/game-working`).
pub fn earlier_root(root: &Path) -> Result<PathBuf, String> {
    root.parent()
        .map(|data| data.join(EARLIER_FOLDER))
        .ok_or_else(|| "the kept copies have no folder to keep earlier ones beside".to_owned())
}

fn read_record(entry: &Path) -> Option<EarlierRecord> {
    let path = entry.join(RECORD_NAME);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_RECORD_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn earlier_at(entry: PathBuf) -> Option<Earlier> {
    // A hidden entry is one whose removal was interrupted: never listed.
    if entry.file_name()?.to_str()?.starts_with('.') {
        return None;
    }
    let record = read_record(&entry)?;
    let copy = entry.join(COPY);
    if !std::fs::symlink_metadata(&copy).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let undo_hold = undo_hold_of(&entry, &record);
    Some(Earlier {
        entry,
        copy,
        record,
        undo_hold,
    })
}

/// Something of the game's disk that an Undo may reverse.
struct Undoable {
    unix_seconds: u64,
    /// The earlier disks its Undo may need; empty is the disk in use now.
    names: Vec<PathBuf>,
    /// Whether it is known to be settled: a restore that was undone.
    settled: bool,
}

/// Derives, from the records beside it and the restore journals, whether an
/// Undo may still need the earlier disk at `entry` (VULCAN rule 2026-12-06).
/// Whether a restore journal's destination is the kept folder `key` under
/// `data`. Compared as written first, then as the folders really are; when
/// that cannot be told, it counts (the disk stays held), so a path spelt
/// differently never releases a disk silently (review F1 of #776).
fn restores_into(destination: &Path, data: &Path, key: &str) -> bool {
    if destination.file_name().and_then(|n| n.to_str()) != Some(key) {
        return false;
    }
    let Some(parent) = destination.parent().and_then(Path::parent) else {
        return true;
    };
    if parent == data {
        return true;
    }
    match (parent.canonicalize(), data.canonicalize()) {
        (Ok(theirs), Ok(ours)) => theirs == ours,
        _ => true,
    }
}

fn undo_hold_of(entry: &Path, record: &EarlierRecord) -> Option<UndoHold> {
    let key_folder = entry.parent()?;
    let data = key_folder.parent()?.parent()?;
    // Every earlier disk of the same kept folder, and when it was set aside.
    let siblings: Vec<(PathBuf, EarlierRecord)> = folders_in(key_folder)
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
        })
        .filter_map(|path| read_record(&path).map(|found| (path, found)))
        .filter(|(_, found)| found.key == record.key)
        .collect();
    // "Use this one again" set the disk that was in use aside: its Undo is
    // using that one again.
    let mut undoable: Vec<Undoable> = siblings
        .iter()
        .filter(|(_, found)| found.reason == Reason::ReplacedByEarlier)
        .map(|(path, found)| Undoable {
            unix_seconds: found.moved_unix_seconds,
            names: vec![path.clone()],
            settled: false,
        })
        .collect();
    // `save_snapshots::kept_copies` keeps its restore journals here.
    let mut journals: Vec<PathBuf> = std::fs::read_dir(data.join("kept-copy-restores"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|found| found.path())
        .filter(|path| path.extension().is_some_and(|x| x == "json"))
        .collect();
    journals.sort();
    for path in journals {
        let journal = match crate::save_snapshots::tree_restore::load_tree_restore_journal(&path) {
            Ok(journal) => journal,
            Err(_) => return Some(UndoHold::Unreadable(path)),
        };
        if !restores_into(&journal.destination_root, data, &record.key) {
            continue;
        }
        // The disk the restore went into was set aside after it began: the
        // first one set aside then, or the one in use now. Disks set aside
        // within the same second cannot be told apart, so every one from the
        // restore's start up to and including the first set aside strictly
        // after it is held (review R3 of #776).
        let first_after = siblings
            .iter()
            .map(|(_, found)| found.moved_unix_seconds)
            .filter(|moved| *moved > journal.started_unix_seconds)
            .min();
        let names = siblings
            .iter()
            .filter(|(_, found)| {
                found.moved_unix_seconds >= journal.started_unix_seconds
                    && first_after.is_none_or(|first| found.moved_unix_seconds <= first)
            })
            .map(|(found, _)| found.clone())
            .collect();
        // Undone: its journal says so, or its marker is there and the
        // journal had moved past Published. A marker beside a journal still
        // Published is an Undo that stopped before it began: still live
        // (review R2 of #776).
        let marker = crate::save_snapshots::tree_restore::safety::undone_marker_path(&path);
        let marked = std::fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file());
        let settled = journal.status == TreeRestoreStatus::Undone
            || (marked && journal.status != TreeRestoreStatus::Published);
        undoable.push(Undoable {
            unix_seconds: journal.started_unix_seconds,
            names,
            settled,
        });
    }
    // Only the newest can still be undone; within one second neither is
    // known to be older, so each counts.
    let newest = undoable.iter().map(|one| one.unix_seconds).max()?;
    undoable
        .iter()
        .filter(|one| one.unix_seconds == newest)
        .filter(|one| !one.settled)
        .any(|one| one.names.iter().any(|name| name == entry))
        .then_some(UndoHold::Live)
}

fn folders_in(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn newest_first(mut found: Vec<Earlier>) -> Vec<Earlier> {
    found.sort_by(|a, b| {
        (b.record.moved_unix_seconds, &b.entry).cmp(&(a.record.moved_unix_seconds, &a.entry))
    });
    found
}

/// The earlier saved disks of the kept folder named `key`, newest first.
#[must_use]
pub fn earlier(root: &Path, key: &str) -> Vec<Earlier> {
    if !is_key(key) {
        return Vec::new();
    }
    let Ok(all) = earlier_root(root) else {
        return Vec::new();
    };
    newest_first(
        folders_in(&all.join(key))
            .into_iter()
            .filter_map(earlier_at)
            .collect(),
    )
}

/// Every earlier saved disk of the game at the library row `row`, whichever
/// original each was made from, newest first.
#[must_use]
pub fn earlier_of_row(root: &Path, row: &Path) -> Vec<Earlier> {
    let Ok(all) = earlier_root(root) else {
        return Vec::new();
    };
    newest_first(
        folders_in(&all)
            .iter()
            .flat_map(|key| folders_in(key))
            .filter_map(earlier_at)
            .filter(|earlier| earlier.record.row.as_deref() == Some(row))
            .collect(),
    )
}

fn now_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// A folder of its own for one moved-aside copy.
fn new_entry(all: &Path, key: &str, reason: Reason, now: u64) -> Result<PathBuf, String> {
    ensure_private_dir(all)?;
    let of_key = all.join(key);
    ensure_private_dir(&of_key)?;
    for attempt in 1..=1000u32 {
        let name = if attempt == 1 {
            format!("{now}-{}", reason.word())
        } else {
            format!("{now}-{}-{attempt}", reason.word())
        };
        let entry = of_key.join(name);
        match std::fs::create_dir(&entry) {
            Ok(()) => return Ok(entry),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("cannot create {}: {e}", entry.display())),
        }
    }
    Err("cannot name a folder for the earlier saved disk".into())
}

fn move_aside(
    root: &Path,
    folder: &Path,
    reason: Reason,
    observer: &dyn QuiescenceProvider,
) -> Result<Earlier, String> {
    let key = folder
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| is_key(n) && folder.parent() == Some(root))
        .ok_or("this is not a game's kept folder; nothing was changed")?
        .to_owned();
    if !std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir()) {
        return Err("this game has no saved disk to move aside".into());
    }
    if kept_copies::restore_unsettled(folder) {
        return Err(
            "A restore of this game's saved disk has not finished. Open the game's Saves page \
             to finish or undo it. Nothing was changed"
                .into(),
        );
    }
    // One job: the check and the leases below share what may be waited.
    let patience = LeasePatience::whole_job();
    match kept_copies::folder_in_use(folder, observer, &patience) {
        EmulatorQuiescence::Closed => {}
        EmulatorQuiescence::Running => return Err(RUNNING.into()),
        EmulatorQuiescence::CardInUse => return Err(IN_USE.into()),
        EmulatorQuiescence::Unknown => return Err(CANNOT_TELL.into()),
    }
    let listing = files_of(folder)?;
    // Held from before the files are read until after the folder has moved.
    let mut leases = Vec::with_capacity(listing.count);
    for file in &listing.files {
        match CardWriteLease::acquire_within(&folder.join(&file.path), None, &patience) {
            CardLeaseAttempt::Held(lease) => leases.push(lease),
            CardLeaseAttempt::Writers => return Err(IN_USE.into()),
            CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                return Err(
                    "EmuWiz cannot make sure the saved disk is not in use. Nothing was changed"
                        .into(),
                );
            }
        }
    }
    let mut files = Vec::with_capacity(listing.count);
    for file in &listing.files {
        files.push(RecordedFile {
            path: file.path.clone(),
            size: file.size,
            sha256: digest_of(&folder.join(&file.path))?,
        });
    }
    let record = EarlierRecord {
        format_version: 1,
        key: key.clone(),
        row: game_working_copy::read_row_note(folder).map(|note| note.row),
        reason,
        moved_unix_seconds: now_unix_seconds(),
        kept_by_player: false,
        // Derived on every read instead (`UndoHold`).
        undo_needed: false,
        files,
        total_bytes: listing.total_bytes,
    };
    let text = serde_json::to_vec_pretty(&record)
        .map_err(|e| format!("cannot record the earlier saved disk: {e}"))?;
    let entry = new_entry(
        &earlier_root(root)?,
        &key,
        reason,
        record.moved_unix_seconds,
    )?;
    let record_path = entry.join(RECORD_NAME);
    let copy = entry.join(COPY);
    // The entry folder and the record are this call's own; they are taken
    // away again when the saved disk did not move.
    let give_up = |why: String| {
        let _ = std::fs::remove_file(&record_path);
        let _ = std::fs::remove_dir(&entry);
        why
    };
    game_working_copy::create_whole(&record_path, &text).map_err(|e| {
        give_up(format!(
            "cannot record the earlier saved disk: {e}. Nothing was changed"
        ))
    })?;
    #[cfg(test)]
    tests::before_second_look(folder);
    // Waiting for the leases takes time, and a lease covers only a file that
    // was listed: one added or removed since would move without its record.
    // One replaced by another of the same size is not the file that is held.
    let still_held = |(file, lease): (&ListedFile, &CardWriteLease)| {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(folder.join(&file.path))
            .is_ok_and(|now| lease.inode() == Some((now.dev(), now.ino())))
    };
    if files_of(folder).map_err(&give_up)? != listing
        || !listing.files.iter().zip(&leases).all(still_held)
    {
        return Err(give_up(CHANGED_MEANWHILE.into()));
    }
    if !leases.iter().all(CardWriteLease::intact) {
        return Err(give_up(IN_USE.into()));
    }
    std::fs::rename(folder, &copy).map_err(|e| {
        give_up(format!(
            "cannot move the saved disk aside: {e}. Nothing was changed"
        ))
    })?;
    drop(leases);
    let undo_hold = undo_hold_of(&entry, &record);
    Ok(Earlier {
        entry,
        copy,
        record,
        undo_hold,
    })
}

/// "Reset this game's changes" (after the player confirmed) and "Start again
/// from the original" where a disk is set aside: moves the kept folder
/// `folder` aside whole. The next start makes a new copy of the original.
/// The saved disk is kept, not deleted; [`use_again`] brings it back.
///
/// `observer` is the process scan (`save_snapshots::default_closure_observer`
/// outside tests).
pub fn reset(
    root: &Path,
    folder: &Path,
    reason: Reason,
    observer: &dyn QuiescenceProvider,
) -> Result<Earlier, String> {
    let _turn = Turn::action(root)?;
    move_aside(root, folder, reason, observer)
}

/// Sets or clears the player's "Keep" tick on an earlier saved disk. Only
/// the record is written; the copy is not touched.
pub fn set_kept_by_player(entry: &Path, kept: bool) -> Result<(), String> {
    let mut record = read_record(entry).ok_or("this earlier saved disk has no record")?;
    if record.kept_by_player == kept {
        return Ok(());
    }
    record.kept_by_player = kept;
    let text = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    game_working_copy::replace(&entry.join(RECORD_NAME), &text)
        .map_err(|e| format!("cannot record the choice: {e}"))
}

/// What [`use_again`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedAgain {
    /// The kept folder, holding the earlier disk again.
    pub folder: PathBuf,
    /// The disk that was current until now, moved aside (when there was
    /// one). Its Undo hold lasts while this is the game's newest restore or
    /// "Use this one again".
    pub replaced: Option<Earlier>,
}

/// "Use this one again": makes the earlier saved disk in `entry` the game's
/// kept disk. The current kept disk is moved aside first, never deleted, and
/// the earlier copy stays where it is, unchanged.
///
/// Refuses, changing nothing, when the earlier copy is no longer exactly
/// what its record says.
///
/// The copy is read back and compared with the record before anything is
/// moved, so a disk that did not arrive whole never becomes the one played.
pub fn use_again(
    root: &Path,
    entry: &Path,
    observer: &dyn QuiescenceProvider,
) -> Result<UsedAgain, String> {
    use_again_copying(root, entry, observer, &|from, to| std::fs::copy(from, to))
}

/// [`use_again`] with the way one file is copied, so that a test can have a
/// copy go wrong.
fn use_again_copying(
    root: &Path,
    entry: &Path,
    observer: &dyn QuiescenceProvider,
    copy: &dyn Fn(&Path, &Path) -> std::io::Result<u64>,
) -> Result<UsedAgain, String> {
    let chosen = earlier_at(entry.to_path_buf())
        .filter(|chosen| {
            is_key(&chosen.record.key)
                && earlier_root(root)
                    .is_ok_and(|all| entry.parent() == Some(all.join(&chosen.record.key).as_path()))
        })
        .ok_or("this is not an earlier saved disk; nothing was changed")?;
    // Until the chosen disk is in its place: a game started in between would
    // make a new copy of the original there.
    let _turn = Turn::action(root)?;
    let listing = files_of(&chosen.copy)?;
    let recorded: Vec<ListedFile> = chosen
        .record
        .files
        .iter()
        .map(|file| ListedFile {
            path: file.path.clone(),
            size: file.size,
        })
        .collect();
    let mut unchanged = listing.files == recorded;
    for file in &chosen.record.files {
        unchanged = unchanged && digest_of(&chosen.copy.join(&file.path))? == file.sha256;
    }
    if !unchanged {
        return Err(format!(
            "This earlier saved disk is no longer what was recorded when it was set aside, so \
             it was not used. Nothing was changed. It is still in {}",
            chosen.copy.display()
        ));
    }
    ensure_private_dir(root)?;
    // Copied to one side first, so the kept folder appears whole or not at all.
    let stage = root.join(format!(
        ".emuwiz-returning-{}-{}-{}",
        chosen.record.key,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.subsec_nanos())
    ));
    std::fs::create_dir(&stage).map_err(|e| format!("cannot bring the saved disk back: {e}"))?;
    // The staging folder is this call's own.
    let give_up = |why: String| {
        let _ = std::fs::remove_dir_all(&stage);
        why
    };
    for file in &chosen.record.files {
        let to = stage.join(&file.path);
        let copied = to
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| copy(&chosen.copy.join(&file.path), &to));
        if let Err(e) = copied {
            let why = if e.raw_os_error() == Some(libc::ENOSPC) {
                format!(
                    "There is not enough free space to bring this saved disk back ({} bytes are \
                     needed). Nothing was changed",
                    chosen.record.total_bytes
                )
            } else {
                format!("cannot bring the saved disk back: {e}. Nothing was changed")
            };
            return Err(give_up(why));
        }
        if digest_of(&to).map_err(&give_up)? != file.sha256 {
            return Err(give_up(
                "The copy of this saved disk did not come out as it was recorded, so it was not \
                 used. Nothing was changed"
                    .into(),
            ));
        }
    }
    let folder = root.join(&chosen.record.key);
    let replaced = if std::fs::symlink_metadata(&folder).is_ok() {
        Some(move_aside(root, &folder, Reason::ReplacedByEarlier, observer).map_err(&give_up)?)
    } else {
        None
    };
    std::fs::rename(&stage, &folder).map_err(|e| {
        give_up(format!(
            "cannot bring the saved disk back: {e}. Your current saved disk was kept{}",
            replaced
                .as_ref()
                .map_or_else(String::new, |aside| format!(" in {}", aside.copy.display()))
        ))
    })?;
    Ok(UsedAgain { folder, replaced })
}

/// What a removal freed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub bytes: u64,
}

/// Why this earlier saved disk may not be removed, or `None`. Reads its
/// record, the records beside it and the restore journals only; the Undo hold
/// is worked out again here, never taken from when it was listed.
#[must_use]
pub fn removal_refusal(root: &Path, earlier: &Earlier) -> Option<String> {
    if earlier.record.kept_by_player {
        return Some(
            "You marked this earlier saved disk to keep. Untick Keep first if you want to \
             remove it"
                .into(),
        );
    }
    let current = root.join(&earlier.record.key);
    if kept_copies::restore_unsettled(&current) {
        return Some(UndoHold::Live.sentence());
    }
    undo_hold_of(&earlier.entry, &earlier.record).map(|hold| hold.sentence())
}

/// "Remove this earlier saved disk": the player's own, confirmed, permanent
/// removal of one moved-aside copy. Nothing calls this by itself and nothing
/// is ever removed automatically.
///
/// Refused for a copy with the player's Keep mark, one a restore's Undo may
/// need, and while anything has it open or the game's emulator is not known
/// to be closed. The entry must be exactly a recorded entry under
/// `<data>/game-working-earlier/<key>/`. It is renamed to a hidden
/// `.<name>.removing` sibling first and deleted from there, and one line goes
/// into that key's `journal.log`. There is no Undo. Backups of the kept
/// folder are not touched.
pub fn remove_earlier(
    root: &Path,
    entry: &Path,
    observer: &dyn QuiescenceProvider,
) -> Result<Removed, String> {
    let all = earlier_root(root)?;
    let key_folder = entry
        .parent()
        .filter(|parent| parent.parent() == Some(all.as_path()))
        .filter(|parent| {
            parent
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_key)
        })
        .ok_or("that is not an earlier saved disk EmuWiz keeps")?;
    let name = entry
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|name| !name.starts_with('.'))
        .ok_or("that is not an earlier saved disk EmuWiz keeps")?;
    let earlier = std::fs::symlink_metadata(entry)
        .is_ok_and(|about| about.is_dir())
        .then(|| earlier_at(entry.to_path_buf()))
        .flatten()
        .ok_or("that earlier saved disk is no longer there, or its record cannot be read")?;
    if let Some(reason) = removal_refusal(root, &earlier) {
        return Err(reason);
    }
    let current = root.join(&earlier.record.key);
    let patience = LeasePatience::whole_job();
    for folder in [earlier.copy.as_path(), current.as_path()] {
        if !folder.exists() {
            continue;
        }
        match kept_copies::folder_in_use(folder, observer, &patience) {
            EmulatorQuiescence::Closed => {}
            EmulatorQuiescence::Running => return Err(RUNNING.into()),
            EmulatorQuiescence::CardInUse => return Err(IN_USE.into()),
            EmulatorQuiescence::Unknown => return Err(CANNOT_TELL.into()),
        }
    }
    let removing = key_folder.join(format!(".{name}.removing"));
    crate::dat::rename_apply::rename_noreplace(entry, &removing)
        .map_err(|error| format!("it could not be removed: {error}. Nothing was changed"))?;
    let files: Vec<String> = earlier
        .record
        .files
        .iter()
        .map(|file| {
            format!(
                "{} {} bytes sha256 {}",
                file.path.display(),
                file.size,
                file.sha256
            )
        })
        .collect();
    // Nothing is deleted unless the removal was written down first: if the
    // journal line cannot be written, the earlier disk is put back.
    if let Err(error) = super::dosbox_overlay::journal(
        key_folder,
        &format!(
            "removed by the player: earlier saved disk {name} ({} bytes; {})",
            earlier.record.total_bytes,
            files.join("; ")
        ),
    ) {
        return Err(super::dosbox_overlay::put_back(&removing, entry, &error));
    }
    super::dosbox_overlay::delete_removed(&removing)?;
    Ok(Removed {
        bytes: earlier.record.total_bytes,
    })
}

/// Whether [`new_entry`] gives a folder this name.
fn is_entry_name(name: &str) -> bool {
    let Some((time, reason)) = name.split_once('-') else {
        return false;
    };
    !time.is_empty()
        && time.bytes().all(|b| b.is_ascii_digit())
        && [Reason::Reset, Reason::StartAgain, Reason::ReplacedByEarlier]
            .into_iter()
            .filter_map(|known| reason.strip_prefix(known.word()))
            .any(|rest| {
                rest.is_empty()
                    || rest.strip_prefix('-').is_some_and(|attempt| {
                        !attempt.is_empty() && attempt.bytes().all(|b| b.is_ascii_digit())
                    })
            })
}

/// Removals the player confirmed for the game at the library row `row` (or
/// for the kept folder named `key`) that did not end, with the space what is
/// left uses. Nothing is deleted before the player asks for it.
#[must_use]
pub fn unfinished_removals(root: &Path, row: &Path, key: Option<&str>) -> Vec<(PathBuf, u64)> {
    let Ok(all) = earlier_root(root) else {
        return Vec::new();
    };
    folders_in(&all)
        .iter()
        .filter_map(|folder| Some((folder, folder.file_name()?.to_str()?)))
        .filter(|(_, name)| is_key(name))
        .flat_map(|(folder, name)| {
            let this_disk = Some(name) == key;
            super::dosbox_overlay::unfinished_removals_in(folder, is_entry_name)
                .into_iter()
                .filter(move |left| {
                    this_disk
                        || read_record(left)
                            .is_some_and(|record| record.row.as_deref() == Some(row))
                })
        })
        .map(|left| {
            let bytes = super::dosbox_overlay::bytes_in(&left);
            (left, bytes)
        })
        .collect()
}

/// Deletes what is left of exactly this one of [`unfinished_removals`], after
/// the player confirmed it.
pub fn finish_removal(root: &Path, removing: &Path) -> Result<Removed, String> {
    let all = earlier_root(root)?;
    let key_folder = removing
        .parent()
        .filter(|parent| parent.parent() == Some(all.as_path()))
        .filter(|parent| {
            parent
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_key)
        })
        .ok_or("that is not an unfinished removal of EmuWiz")?;
    super::dosbox_overlay::finish_removal_in(key_folder, removing, is_entry_name)
        .map(|(_, bytes)| Removed { bytes })
}

#[cfg(test)]
#[path = "game_working_earlier_tests.rs"]
mod tests;
