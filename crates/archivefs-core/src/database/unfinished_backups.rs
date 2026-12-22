//! Unfinished safety copies of the library database.
//!
//! A safety copy ([`super::create_verified_library_backup`]) is over a gigabyte
//! for a large library. It is written under a clearly temporary name beside
//! its final one (`<library>.<purpose>-<unix time>.unfinished-copy`) and renamed to the final name only
//! after the copy has been checked and its checksum taken, so a copy that
//! EmuWiz was closed during can never be taken for a finished backup.
//!
//! While a copy is being made, the process holds an advisory lock on the
//! temporary file. The operating system releases it when the process ends,
//! however it ends. On a network or other remote filesystem no lock is taken
//! and nothing is ever removed: there `flock` becomes a server-side byte-range
//! lock on the whole file (NFS emulates it that way; on CIFS such locks are
//! mandatory), which can clash with the locks SQLite itself takes on the same
//! file, and which closing any other descriptor of the file would drop. [`remove_unfinished_library_backups`] (run once, off the
//! window thread, at the next start) removes only a temporary copy that:
//!
//! - has exactly EmuWiz's own temporary name for this library
//!   (`<library file name>.<purpose>-<unix time>.unfinished-copy[.<n>]`),
//!   in the folder that holds the library file itself;
//! - is a regular file with one name, not a link, owned by this user;
//! - was last written before this start (`started`);
//! - nobody holds the lock on: another running EmuWiz that is still writing
//!   it keeps it.
//!
//! The temporary name deliberately does not contain `.backup`, so nothing
//! that lists backups (Database Recovery, restore) can ever offer an unfinished
//! copy. A finished backup (the final name), a record, a link and everything
//! else are left alone; the copy's own `-journal` goes with it. Copies made before this naming existed have no temporary
//! name and are never touched: nothing proves one of them is unfinished.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const UNFINISHED: &str = ".unfinished-copy";

/// The temporary name a copy is written under until it is finished
/// (`stem` is `<library>.<purpose>-<unix time>`).
pub(super) fn unfinished_name(stem: &str, suffix: &str) -> String {
    format!("{stem}{UNFINISHED}{suffix}")
}

/// What marking a copy as in use came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InUse {
    /// This process holds the lock until the file is closed.
    Held,
    /// Another process holds it: the file is not ours to use.
    ByAnother,
    /// No lock was taken (remote storage, or the filesystem has no locks).
    NoLock,
}

/// Marks the copy as in use by this process until the file is closed. On
/// remote storage (the existing storage detection) nothing is locked.
pub(super) fn hold_in_progress(file: &fs::File, folder: &Path) -> InUse {
    if crate::identity_source::hashing::is_remote(folder) {
        return InUse::NoLock;
    }
    // SAFETY: flock on a descriptor the caller owns; released when it closes.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        InUse::Held
    } else if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
        InUse::ByAnother
    } else {
        InUse::NoLock
    }
}

#[cfg(test)]
type ClaimHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// Test hook: runs on the copying thread once the copy has been claimed
    /// and before it starts, with the temporary file's path.
    pub(super) static AFTER_CLAIM: std::cell::RefCell<Option<ClaimHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Lets a test look at the claimed copy before it is made. Nothing otherwise.
pub(super) fn claimed_for_test(partial: &Path) {
    #[cfg(test)]
    AFTER_CLAIM.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(partial);
        }
    });
    #[cfg(not(test))]
    let _ = partial;
}

/// Gives a finished temporary copy its final name without ever replacing
/// something that is already there.
///
/// One atomic no-replace rename (the one the rename transactions use). Where
/// the filesystem cannot do that, a hard link, which also refuses an existing
/// name. If neither is possible it is an error: it never falls back to a
/// check followed by a rename.
pub(super) fn publish_without_replacing(partial: &Path, final_path: &Path) -> io::Result<()> {
    use crate::dat::rename_apply::noclobber::{NoClobberError, rename_noreplace};
    match rename_noreplace(partial, final_path) {
        Ok(()) => Ok(()),
        Err(NoClobberError::DestinationExists) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => match fs::hard_link(partial, final_path) {
            Ok(()) => fs::remove_file(partial),
            Err(error) => Err(error),
        },
    }
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Whether `name` is exactly a temporary copy name for the library file
/// called `library_name`.
fn is_unfinished_name(library_name: &str, name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix(library_name)
        .and_then(|rest| rest.strip_prefix('.'))
    else {
        return false;
    };
    let Some((stem, tail)) = rest.split_once(UNFINISHED) else {
        return false;
    };
    let tail_ok = tail.is_empty() || tail.strip_prefix('.').is_some_and(is_digits);
    let Some((purpose, unix_time)) = stem.rsplit_once('-') else {
        return false;
    };
    tail_ok
        && is_digits(unix_time)
        && !purpose.is_empty()
        && purpose
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Removes the unfinished copies described in the module notes, beside
/// `database_path`; returns what it removed. Never waits for anything: a
/// copy somebody holds is skipped.
pub fn remove_unfinished_library_backups(
    database_path: &Path,
    started: SystemTime,
) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let (Some(folder), Some(library_name)) = (
        database_path.parent(),
        database_path.file_name().and_then(|name| name.to_str()),
    ) else {
        return removed;
    };
    // Only beside a library file that really is there (its own folder).
    if !fs::symlink_metadata(database_path).is_ok_and(|meta| meta.file_type().is_file()) {
        return removed;
    }
    // Remote storage: no lock was ever taken there, so nothing proves a copy
    // unfinished. Leave everything.
    if crate::identity_source::hashing::is_remote(folder) {
        return removed;
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return removed;
    };
    // SAFETY: plain integer syscall.
    let me = unsafe { libc::geteuid() };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_unfinished_name(library_name, &name) {
            continue;
        }
        let path = entry.path();
        let Ok(before) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !before.file_type().is_file()
            || before.nlink() != 1
            || before.uid() != me
            || !before.modified().is_ok_and(|modified| modified < started)
        {
            continue;
        }
        // Never follow a link, never wait for a writer.
        let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        else {
            continue;
        };
        let Ok(open) = file.metadata() else {
            continue;
        };
        if !open.file_type().is_file()
            || open.dev() != before.dev()
            || open.ino() != before.ino()
            || !open.modified().is_ok_and(|modified| modified < started)
        {
            continue;
        }
        // In use by another running EmuWiz: leave it.
        if hold_in_progress(&file, folder) != InUse::Held {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            log::info!(
                "removed an unfinished library safety copy: {}",
                path.display()
            );
            // SQLite's own journal of that copy, if the close left one.
            let mut journal = path.as_os_str().to_os_string();
            journal.push("-journal");
            let journal = PathBuf::from(journal);
            // Only a plain file with one name that is ours, never a link.
            if fs::symlink_metadata(&journal).is_ok_and(|meta| {
                meta.file_type().is_file() && meta.nlink() == 1 && meta.uid() == me
            }) {
                let _ = fs::remove_file(journal);
            }
            removed.push(path);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const LIBRARY: &str = "library.sqlite3";
    const PARTIAL: &str = "library.sqlite3.before-auto-identify-1700000000.unfinished-copy";
    const FINISHED: &str = "library.sqlite3.before-auto-identify-1700000000.backup";

    struct Folder {
        dir: tempfile::TempDir,
        started: SystemTime,
    }

    impl Folder {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(LIBRARY), b"library").unwrap();
            Self {
                dir,
                started: SystemTime::now(),
            }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        /// A file last written well before this start.
        fn old(&self, name: &str) -> PathBuf {
            let path = self.path(name);
            fs::write(&path, b"copy").unwrap();
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(self.started - Duration::from_secs(3600))
                .unwrap();
            path
        }
        fn clean(&self) -> Vec<PathBuf> {
            remove_unfinished_library_backups(&self.path(LIBRARY), self.started)
        }
    }

    #[test]
    fn a_copy_left_by_closing_during_it_is_removed_at_the_next_start() {
        let folder = Folder::new();
        let partial = folder.old(PARTIAL);
        let numbered =
            folder.old("library.sqlite3.before-auto-identify-1700000000.unfinished-copy.1");
        let removed = folder.clean();
        assert_eq!(removed.len(), 2, "{removed:?}");
        assert!(!partial.exists() && !numbered.exists());
        assert!(folder.path(LIBRARY).exists(), "the library itself stays");
    }

    #[test]
    fn a_finished_backup_and_its_neighbours_stay() {
        let folder = Folder::new();
        let finished = folder.old(FINISHED);
        let record = folder.old("library.sqlite3.auto-identify-backup.json");
        let other = folder.old("library.sqlite3.before-auto-identify-1700000000.backup.bak");
        let partial = folder.old(PARTIAL);
        assert_eq!(folder.clean(), vec![partial]);
        assert!(finished.exists() && record.exists() && other.exists());
    }

    #[test]
    fn only_the_exact_temporary_name_is_taken() {
        for name in [
            "library.sqlite3.before-auto-identify-x.unfinished-copy",
            "library.sqlite3.before-auto-identify-.unfinished-copy",
            "library.sqlite3.-1700000000.unfinished-copy",
            "library.sqlite3.Before-1700000000.unfinished-copy",
            "library.sqlite3.before-1700000000.unfinished-copy.x",
            "library.sqlite3.before-1700000000.unfinished-copy.1.2",
            "library.sqlite3.before-1700000000.unfinished-copy-old",
            "library.sqlite3.before-1700000000.backup.partial",
            "other.sqlite3.before-1700000000.unfinished-copy",
            "library.sqlite3before-1700000000.unfinished-copy",
            "x.library.sqlite3.before-1700000000.unfinished-copy",
        ] {
            let folder = Folder::new();
            let path = folder.old(name);
            assert!(folder.clean().is_empty(), "{name}");
            assert!(path.exists(), "{name}");
        }
    }

    #[test]
    fn the_journal_of_a_removed_copy_goes_with_it_and_a_lone_one_stays() {
        let folder = Folder::new();
        let partial = folder.old(PARTIAL);
        let journal = folder.old(&format!("{PARTIAL}-journal"));
        folder.clean();
        assert!(!partial.exists() && !journal.exists());
        let lone = folder.old(&format!("{FINISHED}-journal"));
        assert!(folder.clean().is_empty());
        assert!(lone.exists());
    }

    #[test]
    fn a_copy_another_emuwiz_is_still_writing_stays() {
        let folder = Folder::new();
        let partial = folder.old(PARTIAL);
        // The other EmuWiz holds the lock while it writes.
        let writer = fs::OpenOptions::new().write(true).open(&partial).unwrap();
        assert_eq!(hold_in_progress(&writer, folder.dir.path()), InUse::Held);
        assert!(folder.clean().is_empty());
        assert!(partial.exists());
        // Once that process ends (the lock is released), it is unfinished.
        drop(writer);
        assert_eq!(folder.clean(), vec![partial]);
    }

    #[test]
    fn a_copy_written_after_this_start_stays() {
        let folder = Folder::new();
        let partial = folder.path(PARTIAL);
        fs::write(&partial, b"copy").unwrap();
        let file = fs::OpenOptions::new().write(true).open(&partial).unwrap();
        file.set_modified(folder.started + Duration::from_secs(60))
            .unwrap();
        assert!(folder.clean().is_empty());
        assert!(partial.exists());
    }

    #[test]
    fn a_link_with_that_name_is_not_followed() {
        let folder = Folder::new();
        let target = folder.old(FINISHED);
        let link = folder.path(PARTIAL);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(folder.clean().is_empty());
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            b"copy",
            "the target is untouched"
        );
        // A link to something outside the folder too.
        let outside = tempfile::tempdir().unwrap();
        let precious = outside.path().join("precious");
        fs::write(&precious, b"keep").unwrap();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&precious, &link).unwrap();
        assert!(folder.clean().is_empty());
        assert_eq!(fs::read(&precious).unwrap(), b"keep");
    }

    #[test]
    fn a_file_with_a_second_name_stays() {
        let folder = Folder::new();
        let finished = folder.old(FINISHED);
        let partial = folder.path(PARTIAL);
        fs::hard_link(&finished, &partial).unwrap();
        assert!(folder.clean().is_empty());
        assert!(partial.exists() && finished.exists());
    }

    #[test]
    fn nothing_is_removed_unless_the_library_file_is_there() {
        let folder = Folder::new();
        let partial = folder.old(PARTIAL);
        fs::remove_file(folder.path(LIBRARY)).unwrap();
        assert!(folder.clean().is_empty());
        assert!(partial.exists());
    }

    #[test]
    fn a_copy_holds_its_lock_and_uses_only_the_temporary_name_while_it_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join(LIBRARY);
        drop(crate::Database::open_or_create(&library).unwrap());
        if crate::identity_source::hashing::is_remote(dir.path()) {
            return; // no lock is taken on remote storage, by design
        }
        let seen = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = std::rc::Rc::clone(&seen);
        let folder = dir.path().to_path_buf();
        AFTER_CLAIM.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |partial| {
                let names: Vec<String> = fs::read_dir(&folder)
                    .unwrap()
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                assert!(partial.is_file(), "the temporary copy exists");
                assert!(
                    !names.iter().any(|name| name.contains(".backup")),
                    "no finished-looking name while it is made: {names:?}"
                );
                // Another process (a new open file) cannot take the lock...
                let other = fs::OpenOptions::new().read(true).open(partial).unwrap();
                assert_eq!(hold_in_progress(&other, &folder), InUse::ByAnother);
                // ...and a clean-up at a later start leaves it alone.
                let later = SystemTime::now() + Duration::from_secs(3600);
                let library = folder.join(LIBRARY);
                assert!(remove_unfinished_library_backups(&library, later).is_empty());
                assert!(partial.is_file());
                flag.set(true);
            }));
        });
        let backup = crate::create_verified_library_backup(&library, "before-auto-identify");
        AFTER_CLAIM.with(|hook| *hook.borrow_mut() = None);
        let backup = backup.unwrap();
        assert!(seen.get(), "the hook ran");
        assert!(backup.backup_path.is_file());
        assert!(!partial_of(&backup.backup_path).exists());
    }

    /// The temporary name of a finished backup's copy (same stem).
    fn partial_of(finished: &Path) -> PathBuf {
        let name = finished.file_name().unwrap().to_string_lossy().into_owned();
        let (stem, _) = name.split_once(".backup").unwrap();
        finished.with_file_name(unfinished_name(stem, ""))
    }

    #[test]
    fn a_remote_folder_gets_no_lock_and_no_clean_up() {
        // The decision is the existing storage detection's; here only that a
        // folder it calls remote is never touched is checked, by name.
        let folder = Folder::new();
        let partial = folder.old(PARTIAL);
        let file = fs::OpenOptions::new().read(true).open(&partial).unwrap();
        if crate::identity_source::hashing::is_remote(folder.dir.path()) {
            assert_eq!(hold_in_progress(&file, folder.dir.path()), InUse::NoLock);
            assert!(folder.clean().is_empty());
            assert!(partial.exists());
        } else {
            assert_eq!(hold_in_progress(&file, folder.dir.path()), InUse::Held);
        }
    }

    #[test]
    fn publishing_never_replaces_and_leaves_no_temporary_name() {
        let folder = Folder::new();
        let partial = folder.old(PARTIAL);
        let finished = folder.path(FINISHED);
        assert!(
            !PARTIAL.contains(".backup"),
            "restore lists must never see it"
        );
        publish_without_replacing(&partial, &finished).unwrap();
        assert!(!partial.exists());
        assert_eq!(fs::read(&finished).unwrap(), b"copy");

        let again = folder.old(PARTIAL);
        fs::write(&finished, b"already there").unwrap();
        let error = publish_without_replacing(&again, &finished).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&finished).unwrap(), b"already there");
    }

    #[test]
    fn a_made_copy_is_a_finished_backup_with_no_temporary_file_left() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join(LIBRARY);
        drop(crate::Database::open_or_create(&library).unwrap());
        let backup =
            crate::create_verified_library_backup(&library, "before-auto-identify").unwrap();
        assert!(backup.backup_path.to_string_lossy().ends_with(".backup"));
        assert!(backup.backup_path.is_file());
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|name| name.contains("unfinished-copy")),
            "{names:?}"
        );
    }

    #[test]
    fn a_stopped_copy_leaves_neither_a_backup_nor_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join(LIBRARY);
        drop(crate::Database::open_or_create(&library).unwrap());
        let stop = std::sync::atomic::AtomicBool::new(true);
        assert!(
            crate::create_verified_library_backup_unless_stopped(
                &library,
                "before-auto-identify",
                &stop
            )
            .is_err()
        );
        let leftovers: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".backup") || name.contains("unfinished-copy"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
