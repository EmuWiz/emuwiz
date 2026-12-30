//! One answer to "can this game's file be used now, and if not, why",
//! shared by every page and job (owner, r11): Game Library, Play and
//! launch, Identify Games, Rename Games, Organise Library, Artwork, Library
//! Cleanup and Duplicates read this, and nothing decides it locally.
//!
//! The owner's rules this module keeps:
//! * a check that did not answer in time is never proof that a file is
//!   missing, damaged or invalid: it is [`StorageState::TimedOut`] or
//!   [`StorageState::Busy`], asked again with backoff ([`Backoff`]), and
//!   recovers by itself when the storage answers;
//! * only [`StorageState::Missing`] may make a game eligible for clean-up,
//!   retirement or deletion ([`StorageState::confirmed_gone`]), and only
//!   when the drive the library recorded is proven present
//!   ([`StorageState::on_recorded_drive`]);
//! * a local archive collection (Ratarmount over archives on this
//!   computer's disks) is not remote storage: when it is slow, the drive
//!   under it is busy, which is said as such.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::bounded_paths::Storage;
use crate::catalogue_health::{FolderState, SourceRootBinding, own_filesystem_id};
use crate::source_availability::{Availability, ProbeResult};

/// Where a game's file stands, in the eight states the owner named.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum StorageState {
    /// The file answered.
    Available,
    /// Being asked now; nothing is known yet.
    Checking,
    /// The storage is busy (other reading on the same drive has not ended,
    /// or a local archive collection answered too slowly): asked again.
    Busy,
    /// The storage did not answer in time, or a read failed without saying
    /// why: asked again with backoff. Never proof of anything.
    TimedOut,
    /// The drive or collection is not connected or not mounted.
    Offline,
    /// The storage refused EmuWiz access.
    PermissionDenied,
    /// The storage answered and the file is not there.
    Missing,
    /// A check read the archive and found it damaged or incomplete.
    Damaged,
}

impl StorageState {
    /// The short label for a badge.
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::Checking => "Checking",
            Self::Busy => "Storage busy",
            Self::TimedOut => "Check timed out, retrying",
            Self::Offline => "Collection offline",
            Self::PermissionDenied => "Permission denied",
            Self::Missing => "File missing",
            Self::Damaged => "Archive damaged",
        }
    }

    /// One plain sentence for the person: what is known and what happens.
    pub fn sentence(self) -> &'static str {
        match self {
            Self::Available => "The game's file answered.",
            Self::Checking => "Checking that the game's storage is delivering the file.",
            Self::Busy => {
                "The drive is busy with other work. EmuWiz will check again shortly; nothing is wrong with the file as far as is known."
            }
            Self::TimedOut => {
                "The game's storage did not answer in time. That does not mean the file is missing or damaged. EmuWiz will try again by itself."
            }
            Self::Offline => {
                "This game's folder cannot be reached. Usually its drive or collection is not connected or not mounted: connect it and the game comes back by itself. If it is connected, the folder may have been moved or deleted."
            }
            Self::PermissionDenied => {
                "The storage refused EmuWiz access to this file. Check its permissions."
            }
            Self::Missing => {
                "The game's folder answered, and this file is not in it. It may have been moved or deleted, or another drive may be connected in its place."
            }
            Self::Damaged => "A check read this archive and found it damaged or incomplete.",
        }
    }

    /// Whether the game can be started now.
    pub fn playable(self) -> bool {
        self == Self::Available
    }

    /// Whether the state can change by itself: EmuWiz asks again with
    /// backoff and the game recovers without a restart or rescan.
    pub fn temporary(self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Busy | Self::TimedOut | Self::Offline
        )
    }

    /// The only state that may make a game eligible for clean-up,
    /// retirement or deletion. Everything else keeps the game, its
    /// identity, artwork, saves and launch settings as they are.
    pub fn confirmed_gone(self) -> bool {
        self == Self::Missing
    }

    /// `self` for a file on storage whose recorded drive is (`true`) or is
    /// not (`false`) proven present. A missing file on a drive that is not
    /// proven to be the recorded one only says the collection is away.
    pub fn on_recorded_drive(self, drive_proven: bool) -> Self {
        match self {
            Self::Missing if !drive_proven => Self::Offline,
            other => other,
        }
    }

    /// The answer of the file probe. `local_archive`: the file is inside a
    /// collection mount proven to be backed by archives on this computer's
    /// own disks (`ArchiveMounts`), where no answer in time means the
    /// drive is busy, not that the storage is away.
    pub fn from_probe(result: &ProbeResult, local_archive: bool) -> Self {
        Self::from_availability(result.availability, local_archive)
    }

    /// [`Self::from_probe`] from the availability alone.
    pub fn from_availability(availability: Availability, local_archive: bool) -> Self {
        match availability {
            Availability::Available | Availability::Slow => Self::Available,
            Availability::NotChecked => Self::Busy,
            Availability::TimedOut | Availability::AgedOut | Availability::Unavailable
                if local_archive =>
            {
                Self::Busy
            }
            Availability::TimedOut | Availability::AgedOut | Availability::Unavailable => {
                Self::TimedOut
            }
            Availability::Offline => Self::Offline,
            Availability::Denied => Self::PermissionDenied,
            Availability::Missing => Self::Missing,
        }
    }

    /// The answer of the folder look (`storage_findings`) for a game in
    /// that folder. Only a recorded drive that is present with the folder
    /// gone or empty confirms the games in it are gone.
    pub fn from_folder(state: FolderState) -> Self {
        match state {
            FolderState::Away | FolderState::NotConfirmed | FolderState::Uncertain => Self::Offline,
            FolderState::NotResponding => Self::TimedOut,
            FolderState::Busy => Self::Busy,
            FolderState::NoPermission => Self::PermissionDenied,
            FolderState::FolderGone | FolderState::FolderEmpty => Self::Missing,
        }
    }
}

/// Whether `path` is inside a collection mount (Ratarmount) backed by
/// archives on this computer's own disks. Read from `/proc` only, never
/// from the mount itself, and held for half a minute. It reads every
/// process's command line, which can wait on a process stuck on storage:
/// call it on a worker, never on the window's thread.
pub fn in_local_archive_collection(path: &Path) -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    static HELD: Mutex<Option<(crate::dat::archive_mounts::ArchiveMounts, Instant)>> =
        Mutex::new(None);
    const LASTS: Duration = Duration::from_secs(30);
    let lock = || {
        HELD.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    {
        let held = lock();
        if let Some((mounts, at)) = held.as_ref()
            && at.elapsed() < LASTS
        {
            return mounts.local(path);
        }
    }
    // Loaded with the lock released: reading the processes' command lines
    // can wait on a process stuck on storage, and no other caller waits
    // behind that. Two callers may both load; the later one is kept.
    let mounts = crate::dat::archive_mounts::ArchiveMounts::load();
    let local = mounts.local(path);
    *lock() = Some((mounts, Instant::now()));
    local
}

/// What an error looking at a path says about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// Not found, and the folder holding it answered with other contents.
    Missing,
    /// Not found, and the folder holding it is gone or empty: the drive or
    /// collection (an unmounted one leaves an empty mount point) is away.
    CollectionAway,
    Denied,
    /// The mount is there but not connected (ENOTCONN, ENODEV, ENXIO,
    /// ESTALE, EHOSTDOWN: [`crate::bounded_paths::Storage::from_error`]).
    Offline,
    /// Anything else (an I/O error, a timeout): proves nothing.
    Other,
}

impl ErrorKind {
    pub fn state(self) -> StorageState {
        match self {
            Self::Missing => StorageState::Missing,
            Self::CollectionAway | Self::Offline => StorageState::Offline,
            Self::Denied => StorageState::PermissionDenied,
            Self::Other => StorageState::TimedOut,
        }
    }
}

/// Classifies `error` from looking at `path`: the single-file form, for a
/// card or a probe. Clean-up, which may retire records, uses the stronger
/// walk to the nearest existing folder on the proven recorded drive
/// (PANTHEON's bulk form), where a deleted folder on a connected drive is
/// still Missing. For a file not found it
/// looks at the folder holding it, once and without following further:
/// call it only where a look at that folder is itself bounded (the probe's
/// child reader, or this computer's own disks).
pub fn error_kind(path: &Path, error: &io::Error) -> ErrorKind {
    // The errno reading every bounded look already uses: anything that is
    // not a clear answer counts as not answering, never as missing.
    match Storage::from_error(error) {
        Storage::NoPermission => return ErrorKind::Denied,
        Storage::Disconnected => return ErrorKind::Offline,
        Storage::Missing => {}
        Storage::Present | Storage::NotAnswering | Storage::Unreadable => {
            return ErrorKind::Other;
        }
    }
    let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return ErrorKind::Missing;
    };
    match std::fs::read_dir(folder) {
        Ok(entries) => {
            let mut entries = entries;
            if entries.next().is_some() {
                ErrorKind::Missing
            } else {
                ErrorKind::CollectionAway
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => ErrorKind::CollectionAway,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => ErrorKind::Denied,
        Err(_) => ErrorKind::Offline,
    }
}

/// What [`look_for_all`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LookedForAll {
    /// The drive the library recorded for the folder is there now. False when
    /// none was recorded: then "missing" is no proof
    /// ([`StorageState::on_recorded_drive`]).
    pub drive_proven: bool,
    /// One for each path asked about, in order.
    pub states: Vec<StorageState>,
}

/// Where each of `paths`, old places of games under `root`, stands: the look
/// for many records at once, for clean-up. A deleted folder on a connected
/// drive is told from a drive or collection that is away, which
/// [`error_kind`] (one file, one folder) cannot do.
///
/// The rule: a file is gone only when its recorded drive is there and lacks
/// it; where no drive was recorded, a person may say so, and only while the
/// old folder is there, holds something and lacks the file; a missing or empty
/// folder, a timeout or an error never counts.
///
/// A file is missing only when the nearest folder above it that is there is
/// on the drive `recorded` for `root`, was listed to the end and does not name
/// the next step to it. An empty folder may be where a collection is mounted,
/// so it says "offline", unless it is the recorded `root` itself or
/// `mounts_known`: the caller has shown every mount inside `root` present.
///
/// Changes nothing. Call it inside a bounded look; `tick` says it gets on.
pub(crate) fn look_for_all(
    root: &Path,
    recorded: Option<&SourceRootBinding>,
    mounts_known: bool,
    paths: &[PathBuf],
    tick: &mut dyn FnMut(),
) -> LookedForAll {
    use std::os::unix::fs::MetadataExt;
    let all = |state| LookedForAll {
        drive_proven: false,
        states: vec![state; paths.len()],
    };
    let device = match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => {
            let there = match recorded {
                Some(recorded) => {
                    SourceRootBinding::inspect(root).is_some_and(|now| now.same_storage(recorded))
                }
                None => !crate::bounded_paths::holds_nothing(root).unwrap_or(true),
            };
            if !there {
                return all(StorageState::Offline);
            }
            Some(meta.dev())
        }
        Ok(_) => return all(StorageState::Offline),
        Err(error) => match (Storage::from_error(&error), recorded) {
            // The folder itself was deleted: its drive may still be there, if
            // that drive can be told from another one connected in its place.
            (Storage::Missing, Some(recorded))
                if own_filesystem_id(recorded.device, &recorded.filesystem_id) =>
            {
                None
            }
            (Storage::Missing, _) => return all(StorageState::Offline),
            (storage, _) => return all(no_answer(storage)),
        },
    };
    let on_drive = |folder: &Path, meta: &std::fs::Metadata| match (device, recorded) {
        (Some(device), _) => meta.dev() == device,
        (None, Some(recorded)) => SourceRootBinding::inspect(folder)
            .is_some_and(|now| recorded.same_filesystem(&now) == Some(true)),
        (None, None) => false,
    };
    let mut known = std::collections::HashMap::new();
    let states = paths
        .iter()
        .map(|path| {
            // A path outside the folder, or one that goes back up, says nothing.
            if !path.starts_with(root)
                || path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            {
                return StorageState::TimedOut;
            }
            let mut child = path.as_path();
            while let Some(folder) = child
                .parent()
                .filter(|folder| device.is_none() || folder.starts_with(root))
            {
                tick();
                let seen = known
                    .entry(folder.to_path_buf())
                    .or_insert_with(|| look_in(folder, &on_drive, tick));
                match seen {
                    FolderSeen::Gone => child = folder,
                    FolderSeen::Unclear(state) => return *state,
                    FolderSeen::Names(names) => {
                        return match child.file_name() {
                            Some(name) if names.contains(&alike(name)) => {
                                if child == path {
                                    StorageState::Available
                                } else {
                                    StorageState::TimedOut
                                }
                            }
                            _ if names.is_empty()
                                && !mounts_known
                                && !(folder == root && recorded.is_some()) =>
                            {
                                StorageState::Offline
                            }
                            _ => StorageState::Missing,
                        };
                    }
                }
            }
            StorageState::TimedOut
        })
        .collect();
    LookedForAll {
        drive_proven: recorded.is_some(),
        states,
    }
}

enum FolderSeen {
    /// Not there: the folder above it is asked.
    Gone,
    /// All the names in it.
    Names(std::collections::HashSet<String>),
    Unclear(StorageState),
}

fn look_in(
    folder: &Path,
    on_drive: &dyn Fn(&Path, &std::fs::Metadata) -> bool,
    tick: &mut dyn FnMut(),
) -> FolderSeen {
    let unclear = |error: &io::Error| FolderSeen::Unclear(no_answer(Storage::from_error(error)));
    match std::fs::symlink_metadata(folder) {
        Err(error) if Storage::from_error(&error) == Storage::Missing => FolderSeen::Gone,
        Err(error) => unclear(&error),
        Ok(meta) if meta.is_dir() && on_drive(folder, &meta) => {
            let names: io::Result<_> = std::fs::read_dir(folder).and_then(|entries| {
                entries
                    .map(|entry| {
                        tick();
                        Ok(alike(&entry?.file_name()))
                    })
                    .collect()
            });
            names.map_or_else(|error| unclear(&error), FolderSeen::Names)
        }
        // A link, a file, or a folder on another drive.
        Ok(_) => FolderSeen::Unclear(StorageState::Offline),
    }
}

/// The state for a look that failed; never "missing".
fn no_answer(storage: Storage) -> StorageState {
    match storage {
        Storage::NoPermission => StorageState::PermissionDenied,
        Storage::Disconnected | Storage::Missing => StorageState::Offline,
        Storage::Present | Storage::NotAnswering | Storage::Unreadable => StorageState::TimedOut,
    }
}

/// A name as drives compare it that take upper and lower case, or two ways of
/// writing an accent, for the same.
fn alike(name: &std::ffi::OsStr) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.to_string_lossy()
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

/// When to ask again about a file in a temporary state: 5 s after the
/// first answer, doubling to at most 2 minutes, so an already busy drive
/// is not flooded with checks. A fresh answer that is not temporary resets
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Backoff {
    tries: u32,
}

impl Backoff {
    pub const FIRST: Duration = Duration::from_secs(5);
    pub const LONGEST: Duration = Duration::from_secs(120);

    /// The wait before the next automatic try.
    pub fn wait(self) -> Duration {
        Self::FIRST
            .saturating_mul(1u32 << self.tries.min(8))
            .min(Self::LONGEST)
    }

    /// After an answer: one more try counted while it stays temporary,
    /// back to the start otherwise.
    pub fn after(self, state: StorageState) -> Self {
        if state.temporary() {
            Self {
                tries: self.tries.saturating_add(1),
            }
        } else {
            Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_answer_in_time_is_never_missing_and_never_allows_clean_up() {
        for availability in [
            Availability::TimedOut,
            Availability::AgedOut,
            Availability::Unavailable,
            Availability::NotChecked,
        ] {
            for local in [false, true] {
                let state = StorageState::from_availability(availability, local);
                assert!(state.temporary(), "{availability:?} {local}: {state:?}");
                assert!(!state.confirmed_gone());
                assert!(!state.playable());
            }
        }
    }

    #[test]
    fn a_slow_local_archive_collection_is_a_busy_drive_not_remote_storage() {
        assert_eq!(
            StorageState::from_availability(Availability::TimedOut, true),
            StorageState::Busy
        );
        assert_eq!(
            StorageState::from_availability(Availability::TimedOut, false),
            StorageState::TimedOut
        );
    }

    #[test]
    fn a_missing_file_counts_only_on_the_recorded_drive() {
        let missing = StorageState::from_availability(Availability::Missing, false);
        assert!(missing.confirmed_gone());
        assert_eq!(missing.on_recorded_drive(false), StorageState::Offline);
        assert!(!missing.on_recorded_drive(false).confirmed_gone());
        assert_eq!(missing.on_recorded_drive(true), StorageState::Missing);
    }

    #[test]
    fn a_folder_that_did_not_answer_or_is_unproven_never_confirms_its_games_gone() {
        for (folder, state) in [
            (FolderState::Away, StorageState::Offline),
            (FolderState::NotResponding, StorageState::TimedOut),
            (FolderState::Busy, StorageState::Busy),
            (FolderState::NotConfirmed, StorageState::Offline),
            (FolderState::Uncertain, StorageState::Offline),
            (FolderState::NoPermission, StorageState::PermissionDenied),
        ] {
            assert_eq!(StorageState::from_folder(folder), state);
            assert!(!state.confirmed_gone(), "{folder:?}");
        }
        assert!(StorageState::from_folder(FolderState::FolderGone).confirmed_gone());
        assert!(StorageState::from_folder(FolderState::FolderEmpty).confirmed_gone());
    }

    #[test]
    fn a_missing_file_a_missing_folder_and_an_empty_mount_point_are_told_apart() {
        let root = tempfile::tempdir().unwrap();
        let games = root.path().join("games");
        std::fs::create_dir(&games).unwrap();
        std::fs::write(games.join("other.zip"), b"x").unwrap();
        let not_found = || io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(
            error_kind(&games.join("gone.zip"), &not_found()),
            ErrorKind::Missing
        );
        // An unmounted collection leaves an empty mount point.
        let mount_point = root.path().join("collection");
        std::fs::create_dir(&mount_point).unwrap();
        assert_eq!(
            error_kind(&mount_point.join("game.zip"), &not_found()),
            ErrorKind::CollectionAway
        );
        assert_eq!(
            error_kind(&root.path().join("nowhere/game.zip"), &not_found()),
            ErrorKind::CollectionAway
        );
        assert_eq!(
            error_kind(
                &games.join("x"),
                &io::Error::from_raw_os_error(libc::ENOTCONN)
            ),
            ErrorKind::Offline
        );
        assert_eq!(
            error_kind(
                &games.join("x"),
                &io::Error::from(io::ErrorKind::PermissionDenied)
            ),
            ErrorKind::Denied
        );
        assert_eq!(
            error_kind(&games.join("x"), &io::Error::from_raw_os_error(libc::EIO)),
            ErrorKind::Other
        );
        assert_eq!(ErrorKind::Other.state(), StorageState::TimedOut);
    }

    fn states(
        root: &Path,
        recorded: Option<&SourceRootBinding>,
        mounts_known: bool,
        names: &[&str],
    ) -> LookedForAll {
        let paths: Vec<PathBuf> = names.iter().map(|name| root.join(name)).collect();
        look_for_all(root, recorded, mounts_known, &paths, &mut || {})
    }

    #[test]
    fn only_a_folder_listed_on_the_recorded_drive_shows_that_a_file_is_gone() {
        use StorageState::{Available, Missing, Offline, TimedOut};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("drive");
        std::fs::create_dir_all(root.join("here")).unwrap();
        std::fs::create_dir(root.join("empty")).unwrap();
        std::fs::write(root.join("here/a"), "a").unwrap();
        std::fs::write(root.join("Poke\u{301}mon.ZIP"), "a").unwrap();
        std::os::unix::fs::symlink(root.join("here"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("loop"), root.join("loop")).unwrap();
        let recorded = SourceRootBinding::inspect(&root).unwrap();
        let names = [
            "here/a",
            "here/b",
            "no/such/c",
            "empty/d",
            "link/e",
            "loop/f",
            "../g",
            // One drive's `Pokémon.ZIP` is another's `pokémon.zip`.
            "pok\u{e9}mon.zip",
            "pokemon.zip",
        ];
        let expected = [
            Available, Missing, Missing, Offline, Offline, Offline, TimedOut, Available, Missing,
        ];
        let looked = states(&root, Some(&recorded), false, &names);
        assert_eq!(
            (looked.drive_proven, &looked.states[..]),
            (true, &expected[..])
        );
        // With every mount in the folder known, an empty folder is only empty.
        let known = states(&root, Some(&recorded), true, &["empty/d"]);
        assert_eq!(known.states, [Missing]);
        // No drive was recorded: the same answers, and no proof.
        let unproven = states(&root, None, false, &names);
        assert_eq!(
            (unproven.drive_proven, &unproven.states[..]),
            (false, &expected[..])
        );
    }

    #[test]
    fn a_folder_on_another_drive_or_an_empty_place_never_shows_a_file_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("drive");
        std::fs::create_dir(&root).unwrap();
        let recorded = SourceRootBinding::inspect(&root).unwrap();
        // The recorded folder itself, with every game taken out of it.
        let emptied = states(&root, Some(&recorded), false, &["a/b"]);
        assert_eq!(emptied.states, [StorageState::Missing]);
        // Empty, and nothing says which drive belongs there.
        let nothing = states(&root, None, false, &["a/b"]);
        assert_eq!(nothing.states, [StorageState::Offline]);
        // Another drive is there now, holding other files.
        std::fs::write(root.join("other"), "x").unwrap();
        let other = SourceRootBinding {
            device: recorded.device.wrapping_add(1),
            filesystem_type: 0xef53,
            filesystem_id: vec![7; 8],
            ..recorded.clone()
        };
        let swapped = states(&root, Some(&other), false, &["a/b"]);
        assert_eq!(swapped.states, [StorageState::Offline]);
        // The folder is deleted: its drive is there, or it is not.
        std::fs::write(dir.path().join("beside"), "x").unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let deleted = states(&root, Some(&recorded), false, &["a/b"]);
        assert_eq!(deleted.states, [StorageState::Missing]);
        let away = states(&root, Some(&other), false, &["a/b"]);
        assert_eq!(away.states, [StorageState::Offline]);
        // A drive numbered only by its device: another of its kind in the same
        // place has the same number, so nothing is proven.
        let number = crate::catalogue_health::device_number_as_filesystem_id(recorded.device);
        let halves = [number as u32, (number >> 32) as u32].map(u32::to_ne_bytes);
        let numbered = SourceRootBinding {
            filesystem_id: halves.concat(),
            ..recorded.clone()
        };
        assert_eq!(numbered.same_filesystem(&numbered), Some(true));
        let swapped = states(&root, Some(&numbered), false, &["a/b"]);
        assert_eq!(swapped.states, [StorageState::Offline]);
        let unknown = states(&root, None, false, &["a/b"]);
        assert_eq!(unknown.states, [StorageState::Offline]);
    }

    #[test]
    fn retries_back_off_and_reset_once_the_storage_answers() {
        let mut backoff = Backoff::default();
        assert_eq!(backoff.wait(), Backoff::FIRST);
        let mut waits = Vec::new();
        for _ in 0..8 {
            backoff = backoff.after(StorageState::TimedOut);
            waits.push(backoff.wait());
        }
        assert!(waits.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(*waits.last().unwrap(), Backoff::LONGEST);
        assert_eq!(backoff.after(StorageState::Available), Backoff::default());
    }
}
