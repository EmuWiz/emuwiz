//! Disks found beside a game after its private copy was made.
//!
//! A game's private copy is never rebuilt by itself: a disk that turns up
//! beside the game later (`Game (Side C).d64` next to Sides A and B) is not
//! taken in at launch. It is listed on the game's Saves page instead, and
//! added only when the player confirms: a backup of the copy first, then each
//! disk copied in as a new file, never over one, with a journal of every file
//! made, so Undo can take back exactly those, and only while they are as they
//! were made.
//!
//! A disk is *verified* to be the game's when a DAT matches it and the disk
//! the game is played by to the same game of the same catalogue (the shared
//! [`crate::game_identity_view::GameIdentityView`]). One grouped with the game
//! by its file name alone is only *found by its name*: a hint, never called
//! verified, and offered only while [`OFFER_DISKS_FOUND_BY_NAME`] says so.

use super::{
    Folders, KeptCopyUse, binding, is_kept_folder, kept_folders, make_automatic_held, turn,
};
use crate::game_identity_view::ViewDatMatch;
use crate::launch::game_working_copy::{self, History, names_in_history};
use crate::memory_card_inventory::restore_guard::{
    CardLeaseAttempt, CardWriteLease, LeasePatience,
};
use crate::save_snapshots::tree_restore::safety::{EmulatorQuiescence, QuiescenceProvider};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Whether a disk found beside a game by its file name alone, which no DAT
/// matches to the game, is offered to be added to its private copy. Owner
/// decision 2026-12-03 (B16): offered, as a clearly labelled, unverified
/// suggestion the player confirms disk by disk; never added by itself.
pub const OFFER_DISKS_FOUND_BY_NAME: bool = true;

/// Why a disk is thought to be the game's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FoundBy {
    /// A DAT matches it and the game's disk to the same game.
    Dat { game: String, catalogue: String },
    /// Only its file name groups it with the game's disks.
    Name,
}

impl FoundBy {
    /// What the player is told. Only a DAT match is ever called verified.
    pub fn said(&self) -> String {
        match self {
            Self::Dat { game, catalogue } => {
                format!("verified: {catalogue} lists it as a disk of {game}")
            }
            Self::Name => "found beside the game by its name".into(),
        }
    }
}

/// A disk found beside a game that is not in its private copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundDisk {
    pub disk: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub found_by: FoundBy,
    /// Whether it may be added: verified, or found by name while those are offered.
    pub offered: bool,
    /// Its name makes it one of the game's disks; otherwise it is added to
    /// the copy like a save disk.
    pub named_with_game: bool,
}

/// Why `disk` is thought to be a disk of the game played by `started`, from
/// each one's current DAT matches.
pub fn found_by(started: &[ViewDatMatch], disk: &[ViewDatMatch]) -> FoundBy {
    for game in started {
        for other in disk {
            if let (Some(name), Some(other_name)) = (&game.canonical_name, &other.canonical_name)
                && game.source_id == other.source_id
                && name == other_name
            {
                return FoundBy::Dat {
                    game: name.clone(),
                    catalogue: game.source_id.clone(),
                };
            }
        }
    }
    FoundBy::Name
}

/// The current DAT matches of a file, as the library has them.
pub type DatMatches<'a> = &'a dyn Fn(&Path) -> Vec<ViewDatMatch>;

/// The disks found beside the game at `game` that are not in its private copy.
pub fn disks_found(
    folders: &Folders,
    game: &Path,
    platform_id: &str,
    dat: DatMatches,
    offer_by_name: bool,
) -> Result<Vec<FoundDisk>, String> {
    disks_found_with(
        folders,
        game,
        platform_id,
        dat,
        offer_by_name,
        &names_in_history,
    )
}

fn disks_found_with(
    folders: &Folders,
    game: &Path,
    platform_id: &str,
    dat: DatMatches,
    offer_by_name: bool,
    history: History,
) -> Result<Vec<FoundDisk>, String> {
    let copies = &folders.copies;
    let Some(named) = game_working_copy::disks_not_in_copy(copies, platform_id, game, history)?
    else {
        return Ok(Vec::new());
    };
    let started = dat(game);
    let about = |disk: PathBuf, found_by: FoundBy, named_with_game: bool| FoundDisk {
        name: disk
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        bytes: std::fs::metadata(&disk).map_or(0, |m| m.len()),
        offered: offer_by_name || matches!(found_by, FoundBy::Dat { .. }),
        named_with_game,
        found_by,
        disk,
    };
    let mut found: Vec<FoundDisk> = named
        .into_iter()
        .map(|(disk, _)| {
            let found_by = found_by(&started, &dat(&disk));
            about(disk, found_by, true)
        })
        .collect();
    // A disk its name does not group with the game is one only by a DAT.
    if !started.is_empty() {
        for disk in game_working_copy::other_disks_beside(copies, platform_id, game, history)? {
            let found_by = found_by(&started, &dat(&disk));
            if matches!(found_by, FoundBy::Dat { .. }) {
                found.push(about(disk, found_by, false));
            }
        }
    }
    Ok(found)
}

/// Where the journals of added disks are kept, beside the restore journals.
fn journals(folders: &Folders) -> PathBuf {
    folders.journals.with_file_name("kept-copy-added-disks")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AddedStatus {
    /// Written before anything was copied; still so if it never finished.
    Started,
    Added,
    /// Taken back, by Undo or because adding failed.
    Undone,
}

/// One file the add made, as it was made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedFile {
    pub path: PathBuf,
    pub sha256: String,
    pub device: u64,
    pub inode: u64,
}

/// What adding found disks to a private copy did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddedDisks {
    pub format_version: u32,
    pub game: PathBuf,
    pub unix_seconds: u64,
    /// Order among adds: one more than any journal before it, given under
    /// the turn lock. Undo and "unfinished" go by it, never by the name.
    #[serde(default)]
    pub sequence: u64,
    pub status: AddedStatus,
    /// The disks added, by name, and the SHA-256 each was read with.
    pub disks: Vec<(String, String)>,
    /// The kept folders, and every file and folder in them before.
    pub folders: Vec<PathBuf>,
    pub before: BTreeSet<PathBuf>,
    /// What was made: the files, and the folders made for them.
    pub files: Vec<AddedFile>,
    pub made_folders: Vec<PathBuf>,
    #[serde(skip)]
    pub journal: PathBuf,
}

impl AddedDisks {
    pub fn names(&self) -> Vec<String> {
        self.disks.iter().map(|(name, _)| name.clone()).collect()
    }
}

/// Backs up the private copy of the game at `game`, then copies `disks` into
/// it, each found beside the game ([`disks_found`]) and offered. Nothing that
/// was in the copy changes.
pub fn add_found_disks(
    folders: &Folders,
    game: &Path,
    platform_id: &str,
    disks: &[PathBuf],
    dat: DatMatches,
    offer_by_name: bool,
    observer: &dyn QuiescenceProvider,
) -> Result<AddedDisks, String> {
    add_found_disks_with(
        folders,
        game,
        platform_id,
        disks,
        dat,
        offer_by_name,
        &names_in_history,
        observer,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn add_found_disks_with(
    folders: &Folders,
    game: &Path,
    platform_id: &str,
    disks: &[PathBuf],
    dat: DatMatches,
    offer_by_name: bool,
    history: History,
    observer: &dyn QuiescenceProvider,
) -> Result<AddedDisks, String> {
    let _turn = turn(folders)?;
    if let Some(open) = unfinished(folders, game, history) {
        return Err(format!(
            "adding disks to this game's copy did not finish before ({}). Undo it first",
            open.journal.display()
        ));
    }
    let offered = disks_found_with(folders, game, platform_id, dat, offer_by_name, history)?;
    let chosen: Vec<&FoundDisk> = offered
        .iter()
        .filter(|found| disks.contains(&found.disk))
        .collect();
    if disks.is_empty() || chosen.len() != disks.len() || chosen.iter().any(|d| !d.offered) {
        return Err("the disks to add are no longer the ones offered for this game".into());
    }
    // The copy is the one holding the game's other disks: a disk it is
    // started from that is not in it yet was never played from it.
    let earlier = history(game).unwrap_or_default();
    let mut kept = kept_folders(folders, game, &earlier);
    for folder in game_working_copy::copy_folders(&folders.copies, game, history)? {
        if !kept.contains(&folder) {
            kept.push(folder);
        }
    }
    if kept.is_empty() {
        return Err("the game has no private copy".into());
    }
    for folder in &kept {
        if KeptCopyUse::new(observer, None).observe(&binding(folder)) != EmulatorQuiescence::Closed
        {
            return Err("close the emulator first".into());
        }
    }
    for folder in &kept {
        make_automatic_held(folders, folder, false, observer)
            .map_err(|e| format!("no backup of the copy could be made first: {e}"))?;
    }
    let mut digests = Vec::new();
    for found in &chosen {
        digests.push((
            found.name.clone(),
            game_working_copy::digest_of(&found.disk)?,
        ));
    }
    let mut record = AddedDisks {
        format_version: 1,
        game: game.to_path_buf(),
        unix_seconds: now(),
        sequence: all_journals(folders)
            .iter()
            .map(|added| added.sequence)
            .max()
            .map_or(1, |last| last + 1),
        status: AddedStatus::Started,
        disks: digests,
        before: listing(&kept)?,
        folders: kept,
        files: Vec::new(),
        made_folders: Vec::new(),
        journal: PathBuf::new(),
    };
    let dir = journals(folders);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    record.journal = tempfile::Builder::new()
        .prefix("added-")
        .suffix(".json")
        .tempfile_in(&dir)
        .and_then(|file| file.keep().map_err(|e| e.error))
        .map_err(|e| format!("the journal could not be started: {e}"))?
        .1;
    write(&record)?;
    let copied = add_chosen(folders, platform_id, game, history, &chosen);
    // What was made is read even when copying failed, so it can be taken back.
    let made = made_since(&record);
    match (copied, made) {
        (Ok(()), Ok((files, made_folders))) => {
            record.files = files;
            record.made_folders = made_folders;
            record.status = AddedStatus::Added;
            write(&record)?;
            Ok(record)
        }
        (copied, _) => {
            let why = copied
                .err()
                .unwrap_or_else(|| "what was made could not be read".into());
            // What it made is taken back, found the way Undo finds it for an
            // add that never finished. If that cannot be done safely, the
            // journal stays unfinished, so Undo on the Saves page still
            // offers it and no other add starts before.
            let taken_back = made_by(&record).and_then(|(files, made_folders)| {
                record.files = files;
                record.made_folders = made_folders;
                take_back(&record, false, observer, &|| {})
            });
            Err(match taken_back {
                Ok(()) => format!("no disk was added: {why}. The copy is as it was"),
                Err(left) => format!(
                    "no disk was added: {why}. What was made could not all be taken back \
                     ({left}); Undo on the Saves page settles it"
                ),
            })
        }
    }
}

fn add_chosen(
    folders: &Folders,
    platform_id: &str,
    game: &Path,
    history: History,
    chosen: &[&FoundDisk],
) -> Result<(), String> {
    let copies = &folders.copies;
    let named: Vec<PathBuf> = chosen
        .iter()
        .filter(|d| d.named_with_game)
        .map(|d| d.disk.clone())
        .collect();
    if !named.is_empty() {
        game_working_copy::take_in_disks(copies, platform_id, game, history, &named)?;
    }
    for other in chosen.iter().filter(|d| !d.named_with_game) {
        game_working_copy::add_disk_copy(copies, platform_id, game, history, &other.disk)?;
    }
    Ok(())
}

/// The newest add of disks to the game at `game`'s copy that Undo can take
/// back, or that never finished.
pub fn added_disks_to_undo(folders: &Folders, game: &Path) -> Option<AddedDisks> {
    newest(folders, game, &names_in_history)
}

/// The newest of the game's adds that never finished, looking at all of them,
/// not only the newest add.
fn unfinished(folders: &Folders, game: &Path, history: History) -> Option<AddedDisks> {
    games_adds(folders, game, history)
        .into_iter()
        .rfind(|added| added.status == AddedStatus::Started)
}

fn newest(folders: &Folders, game: &Path, history: History) -> Option<AddedDisks> {
    games_adds(folders, game, history).pop()
}

/// Every journal of an add, as read.
fn all_journals(folders: &Folders) -> Vec<AddedDisks> {
    std::fs::read_dir(journals(folders))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let mut added: AddedDisks = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
            added.journal = path;
            Some(added)
        })
        .collect()
}

/// The game's adds not undone, oldest first by their sequence. An add is the
/// game's when it was made from any of its disks: it was made to the
/// private copy that holds them, whichever disk's page it was made from (or
/// the game's own path or an earlier name of it).
fn games_adds(folders: &Folders, game: &Path, history: History) -> Vec<AddedDisks> {
    let earlier = history(game).unwrap_or_default();
    let mut copy = kept_folders(folders, game, &earlier);
    copy.extend(
        game_working_copy::copy_folders(&folders.copies, game, history).unwrap_or_default(),
    );
    let mut found: Vec<AddedDisks> = all_journals(folders)
        .into_iter()
        .filter(|added| {
            added.status != AddedStatus::Undone
                && (added.game == game
                    || earlier.contains(&added.game)
                    || added.folders.iter().any(|folder| copy.contains(folder)))
                && added
                    .folders
                    .iter()
                    .all(|f| is_kept_folder(&folders.copies, f) || !f.exists())
        })
        .collect();
    found.sort_by(|a, b| {
        (a.sequence, a.unix_seconds, &a.journal).cmp(&(b.sequence, b.unix_seconds, &b.journal))
    });
    found
}

/// Takes back what an add made, only while every file is as it was made.
/// Nothing is removed if one has changed: the game may have saved onto it.
pub fn undo_added_disks(
    folders: &Folders,
    added: &AddedDisks,
    observer: &dyn QuiescenceProvider,
) -> Result<Vec<String>, String> {
    undo_added_disks_with(folders, added, observer, &|| {})
}

/// `between`: run after every file is checked, before any is removed (tests).
fn undo_added_disks_with(
    folders: &Folders,
    added: &AddedDisks,
    observer: &dyn QuiescenceProvider,
    between: &dyn Fn(),
) -> Result<Vec<String>, String> {
    let _turn = turn(folders)?;
    let mut fresh: AddedDisks = std::fs::read(&added.journal)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .ok_or("the journal of that add can no longer be read")?;
    fresh.journal = added.journal.clone();
    if fresh.status == AddedStatus::Undone {
        return Err("it was undone already".into());
    }
    for folder in fresh.folders.iter().filter(|f| f.exists()) {
        if KeptCopyUse::new(observer, None).observe(&binding(folder)) != EmulatorQuiescence::Closed
        {
            return Err("close the emulator first".into());
        }
    }
    let checked = fresh.status == AddedStatus::Added;
    if !checked {
        let (files, made_folders) = made_by(&fresh)?;
        fresh.files = files;
        fresh.made_folders = made_folders;
    }
    take_back(&fresh, checked, observer, between)?;
    Ok(fresh.names())
}

/// What an add that did not finish made: what is new in its copy since it
/// started and is one of its disks, or the note of where a disk was played
/// from. Anything else new refuses: it is not known to be the add's.
fn made_by(added: &AddedDisks) -> Result<(Vec<AddedFile>, Vec<PathBuf>), String> {
    let (files, made_folders) = made_since(added)?;
    let digests: Vec<&String> = added.disks.iter().map(|(_, digest)| digest).collect();
    let theirs = |file: &AddedFile| {
        digests.contains(&&file.sha256) || game_working_copy::is_note(&file.path)
    };
    if let Some(other) = files.iter().find(|file| !theirs(file)) {
        return Err(format!(
            "{} is new in the copy and is not a disk that was being added. Nothing was removed",
            other.path.display()
        ));
    }
    Ok((files, made_folders))
}

/// Removes what `added` made, after checking every file first; then marks it
/// undone. `checked`: each file must still be the one made (inode and
/// content), not only the same content. A file already gone counts as taken
/// back, so an Undo that stopped part way (a crash, a later file that could
/// not be removed) can be done again; every file still there is checked.
///
/// Each file still there is leased before it is checked and stays leased
/// until it is removed: a program (the emulator) opening one to write in
/// between breaks its lease, and what is left is then left as it is. The
/// emulator is looked for under those leases too. A file that cannot be
/// leased refuses, as the other private-copy steps do.
fn take_back(
    added: &AddedDisks,
    checked: bool,
    observer: &dyn QuiescenceProvider,
    between: &dyn Fn(),
) -> Result<(), String> {
    let gone = |path: &Path| matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    for file in added.files.iter().filter(|file| gone(&file.path)) {
        finish_held(added, file, between)?;
    }
    let patience = LeasePatience::whole_job();
    let mut leased = Vec::new();
    for file in added.files.iter().filter(|file| !gone(&file.path)) {
        let lease = match CardWriteLease::acquire_within(&file.path, None, &patience) {
            CardLeaseAttempt::Held(lease) => lease,
            CardLeaseAttempt::Writers => {
                return Err(format!(
                    "{} is open in another program. Close the emulator first. Nothing was \
                     removed",
                    file.path.display()
                ));
            }
            CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                return Err(format!(
                    "{} cannot be protected while it is taken back. Nothing was removed",
                    file.path.display()
                ));
            }
        };
        let same_file = lease.inode() == Some((file.device, file.inode));
        let about = std::fs::symlink_metadata(&file.path).map_err(|e| {
            format!(
                "{} cannot be checked ({e}). Nothing was removed",
                file.path.display()
            )
        })?;
        if !about.is_file()
            || (checked && !same_file)
            || sha256_of(&file.path).as_deref() != Some(file.sha256.as_str())
        {
            return Err(format!(
                "{} has changed since it was added (the game may have saved onto it). \
                 Nothing was removed",
                file.path.display()
            ));
        }
        leased.push((file, lease));
    }
    if let Some((_, lease)) = leased.first() {
        for folder in added.folders.iter().filter(|f| f.exists()) {
            if observer.observe_under_card_lease(&binding(folder), lease)
                != EmulatorQuiescence::Closed
            {
                return Err("close the emulator first. Nothing was removed".into());
            }
        }
    }
    let intact =
        |leased: &[(&AddedFile, CardWriteLease)]| leased.iter().all(|(_, lease)| lease.intact());
    if !intact(&leased) {
        return Err(
            "a disk being taken back was opened by another program. Close the \
                    emulator first. Nothing was removed"
                .into(),
        );
    }
    between();
    for (file, lease) in &leased {
        // Every lease still unbroken right before each removal: anything
        // opened since is left, with the rest, for another Undo.
        if !intact(&leased) {
            return Err(format!(
                "a disk being taken back was opened by another program, so {} and what is \
                 left were not removed. Close the emulator and Undo again",
                file.path.display()
            ));
        }
        remove_leased(added, file, lease)?;
    }
    drop(leased);
    for folder in &added.folders {
        // Anything still held (a file that could not be put back, or one an
        // earlier try left) keeps the add unfinished, for another Undo.
        let hold = holding(added, folder);
        match std::fs::remove_dir(&hold) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "{} still holds files from this Undo ({e}). They are left as they are; \
                     Undo again",
                    hold.display()
                ));
            }
            _ => {}
        }
    }
    let mut made = added.made_folders.clone();
    made.sort_by_key(|f| std::cmp::Reverse(f.components().count()));
    for folder in made {
        // Only while empty: anything put there since stays.
        let _ = std::fs::remove_dir(folder);
    }
    let mut done = added.clone();
    done.status = AddedStatus::Undone;
    write(&done)
}

/// The folder in `folder` (a kept folder of the add) that Undo moves a file
/// into before removing it: on the same drive, named after the journal.
fn holding(added: &AddedDisks, folder: &Path) -> PathBuf {
    let journal = added
        .journal
        .file_stem()
        .map_or_else(|| "undo".into(), |stem| stem.to_string_lossy());
    folder.join(format!(".emuwiz-undo-{journal}"))
}

/// Removes the file `file` was checked as, never another file put at its
/// path since: it is moved (never over anything) into the holding folder,
/// and only what arrives there with the leased file's inode is removed.
/// Anything else is moved back, or left in the holding folder if that
/// cannot be done, and Undo stops; it can be done again.
fn remove_leased(
    added: &AddedDisks,
    file: &AddedFile,
    lease: &CardWriteLease,
) -> Result<(), String> {
    let folder = added
        .folders
        .iter()
        .find(|folder| file.path.starts_with(folder))
        .ok_or_else(|| format!("{} is not in the game's private copy", file.path.display()))?;
    let hold = holding(added, folder);
    match std::fs::create_dir(&hold) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(format!("{} could not be made: {e}", hold.display()));
        }
        _ => {}
    }
    let about = std::fs::symlink_metadata(&hold).map_err(|e| e.to_string())?;
    if !about.is_dir() || about.file_type().is_symlink() {
        return Err(format!("{} is not a folder EmuWiz made", hold.display()));
    }
    let held = held_as(&hold, file);
    match rename_noreplace(&file.path, &held) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(format!(
                "{} could not be taken back: {e}",
                file.path.display()
            ));
        }
        Ok(()) => {}
    }
    let arrived = std::fs::symlink_metadata(&held).map_err(|e| e.to_string())?;
    let leased = lease.inode();
    if arrived.is_file() && Some((arrived.dev(), arrived.ino())) == leased && lease.intact() {
        return std::fs::remove_file(&held)
            .map_err(|e| format!("{} could not be removed: {e}", file.path.display()));
    }
    // Not the file that was checked: put back as it was.
    let back = rename_noreplace(&held, &file.path);
    Err(match back {
        Ok(()) => format!(
            "{} was replaced after it was checked. It is left as it is; Undo again",
            file.path.display()
        ),
        Err(e) => format!(
            "{} was replaced after it was checked and could not be put back ({e}); it is in {}",
            file.path.display(),
            hold.display()
        ),
    })
}

/// Where `file` is put in the holding folder `hold`.
fn held_as(hold: &Path, file: &AddedFile) -> PathBuf {
    let name = file
        .path
        .file_name()
        .map_or_else(|| "file".into(), |name| name.to_string_lossy());
    hold.join(format!("{}-{name}", file.inode))
}

/// A file an Undo that stopped had already moved into its holding folder,
/// still the one it checked: removed now, as on the first try. It is leased
/// before it is checked (inode as in the journal, then content) and stays
/// leased until it is removed; it is moved aside (never over anything) and
/// only what arrives with the leased inode, lease unbroken, is removed.
/// Anything else refuses and is left for another Undo. `between`: run after
/// it is checked, before it is removed (tests).
fn finish_held(added: &AddedDisks, file: &AddedFile, between: &dyn Fn()) -> Result<(), String> {
    let Some(folder) = added.folders.iter().find(|f| file.path.starts_with(f)) else {
        return Ok(());
    };
    let held = held_as(&holding(added, folder), file);
    let removing = held.with_extension("removing");
    if std::fs::symlink_metadata(&held).is_err() {
        // Stopped after it was moved aside to be removed: put back where it
        // was held (never over anything) and checked again as below.
        if std::fs::symlink_metadata(&removing).is_err() {
            return Ok(());
        }
        rename_noreplace(&removing, &held).map_err(|e| {
            format!(
                "{} could not be checked ({e}). It is left as it is; Undo again",
                removing.display()
            )
        })?;
    }
    let refused = |why: &str| {
        format!(
            "{} {why}. It is left as it is; close the emulator and Undo again",
            held.display()
        )
    };
    let lease = match CardWriteLease::acquire(&held, None) {
        CardLeaseAttempt::Held(lease) => lease,
        CardLeaseAttempt::Writers => return Err(refused("is open in another program")),
        CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
            return Err(refused("cannot be protected while it is taken back"));
        }
    };
    let about = std::fs::symlink_metadata(&held).map_err(|e| refused(&e.to_string()))?;
    if !about.is_file()
        || lease.inode() != Some((file.device, file.inode))
        || (about.dev(), about.ino()) != (file.device, file.inode)
        || sha256_of(&held).as_deref() != Some(file.sha256.as_str())
    {
        return Err(refused("is not the disk that was being taken back"));
    }
    between();
    if !lease.intact() {
        return Err(refused("was opened by another program"));
    }
    rename_noreplace(&held, &removing).map_err(|e| refused(&e.to_string()))?;
    let arrived = std::fs::symlink_metadata(&removing).map_err(|e| refused(&e.to_string()))?;
    if arrived.is_file() && Some((arrived.dev(), arrived.ino())) == lease.inode() && lease.intact()
    {
        return std::fs::remove_file(&removing)
            .map_err(|e| format!("{} could not be removed: {e}", removing.display()));
    }
    let _ = rename_noreplace(&removing, &held);
    Err(refused("changed while it was being taken back"))
}

/// Renames `from` to `to`, never over something already at `to`.
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in name"))
    };
    let (from, to) = (name(from)?, name(to)?);
    // SAFETY: both are valid NUL-terminated paths; RENAME_NOREPLACE makes
    // the kernel refuse (EEXIST) rather than replace a file at `to`.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The files and folders in `folders` now that were not there before.
fn made_since(added: &AddedDisks) -> Result<(Vec<AddedFile>, Vec<PathBuf>), String> {
    let mut files = Vec::new();
    let mut made_folders = Vec::new();
    for path in listing(&added.folders)? {
        if added.before.contains(&path) {
            continue;
        }
        let about = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if about.is_dir() {
            made_folders.push(path);
        } else {
            files.push(AddedFile {
                sha256: sha256_of(&path)
                    .ok_or_else(|| format!("{} cannot be read", path.display()))?,
                device: about.dev(),
                inode: about.ino(),
                path,
            });
        }
    }
    Ok((files, made_folders))
}

/// Every file and folder inside `folders`.
fn listing(folders: &[PathBuf]) -> Result<BTreeSet<PathBuf>, String> {
    let mut found = BTreeSet::new();
    let mut pending: Vec<PathBuf> = folders.to_vec();
    while let Some(next) = pending.pop() {
        let entries = match std::fs::read_dir(&next) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            entries => entries.map_err(|e| format!("{} cannot be read: {e}", next.display()))?,
        };
        for entry in entries {
            let path = entry.map_err(|e| e.to_string())?.path();
            let about = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if about.is_dir() {
                pending.push(path.clone());
            }
            found.insert(path);
            if found.len() > super::MAX_FILES {
                return Err("the private copy has too many files".into());
            }
        }
    }
    Ok(found)
}

fn sha256_of(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Replaces the journal with `added`: written whole beside it, then renamed.
fn write(added: &AddedDisks) -> Result<(), String> {
    let dir = added.journal.parent().ok_or("the journal has no folder")?;
    let text = serde_json::to_vec_pretty(added).map_err(|e| e.to_string())?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, &text).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(&added.journal)
        .map_err(|e| format!("the journal could not be written: {e}"))?;
    Ok(())
}

#[cfg(test)]
#[path = "added_disks_tests.rs"]
mod tests;
