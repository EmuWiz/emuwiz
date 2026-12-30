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
use std::path::Path;
use std::time::Duration;

use crate::catalogue_health::FolderState;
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
                "The drive or collection that holds this game is not connected or not mounted. Connect it and the game comes back by itself."
            }
            Self::PermissionDenied => {
                "The storage refused EmuWiz access to this file. Check its permissions."
            }
            Self::Missing => {
                "The game's folder answered, and the file is not in it: it was moved or deleted."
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
/// from the mount itself, and held for half a minute, so a page may ask
/// it every frame.
pub fn in_local_archive_collection(path: &Path) -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    static HELD: Mutex<Option<(crate::dat::archive_mounts::ArchiveMounts, Instant)>> =
        Mutex::new(None);
    const LASTS: Duration = Duration::from_secs(30);
    let mut held = HELD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if held.as_ref().is_none_or(|(_, at)| at.elapsed() >= LASTS) {
        *held = Some((
            crate::dat::archive_mounts::ArchiveMounts::load(),
            Instant::now(),
        ));
    }
    held.as_ref().is_some_and(|(mounts, _)| mounts.local(path))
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
    use crate::bounded_paths::Storage;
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
