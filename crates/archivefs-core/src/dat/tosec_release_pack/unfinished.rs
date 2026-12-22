//! The unpacked copy of a pack ZIP whose import has not finished.
//!
//! An import unpacks first and registers the pack at the end. When the
//! program is closed in between, the copy is left with nothing pointing at
//! it. So the import writes a marker into the folder before anything else and
//! holds a lock on it; the marker goes when the pack is registered. At the
//! next start only a folder with that marker, that no running import holds
//! and no registered pack uses, is cleared. Any other folder is left alone.
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MARKER: &str = ".emuwiz-unfinished-import";
const WRITTEN: &str = "EmuWiz is still importing the catalogue pack in this folder. When it was interrupted, this folder is cleared at the next start.\n";

/// A folder this import has made. Dropping it leaves folder and marker, as an
/// interrupted import does.
#[derive(Debug)]
pub struct UnfinishedCopy {
    folder: PathBuf,
    /// Held while the import runs, so another EmuWiz leaves the folder alone.
    _lock: File,
}

impl UnfinishedCopy {
    /// Makes `folder`, which must not exist yet, and marks it.
    pub(super) fn create(folder: &Path) -> std::io::Result<Self> {
        std::fs::create_dir(folder)?;
        let mut lock = File::create_new(folder.join(MARKER))?;
        // Some filesystems have no locks; the marker is then enough here, and
        // clearing refuses what it cannot lock.
        let _ = lock.try_lock();
        lock.write_all(WRITTEN.as_bytes())?;
        Ok(Self {
            folder: folder.to_path_buf(),
            _lock: lock,
        })
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The pack is registered: the folder is an ordinary one from now on.
    pub fn finish(self) -> PathBuf {
        // While the lock is still held; see `clear_unfinished`.
        let _ = std::fs::remove_file(self.folder.join(MARKER));
        self.folder
    }

    /// Nothing was imported: the folder this import made goes.
    pub fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Whether the file at `path` is still the one that is open.
fn is_still(path: &Path, open: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::symlink_metadata(path), open.metadata()) {
        (Ok(at), Ok(open)) => (at.dev(), at.ino()) == (open.dev(), open.ino()),
        _ => false,
    }
}

/// Whether the opened `marker` is one that an interrupted import left behind.
/// Takes its lock, which `lock` then holds.
fn is_left_behind(marker: &Path, lock: &mut File) -> bool {
    let mut written = String::new();
    lock.try_lock().is_ok()
        && (&mut *lock)
            .take(WRITTEN.len() as u64 + 1)
            .read_to_string(&mut written)
            .is_ok()
        && written == WRITTEN
        // An import that finished just now took its marker away before it
        // let go of the lock: what is locked here is then no marker.
        && is_still(marker, lock)
}

/// Clears what interrupted imports left in `parent` and returns how many
/// copies that were. `registered` are the folders of the saved packs.
pub fn clear_unfinished(parent: &Path, registered: &[PathBuf]) -> usize {
    let Ok(entries) = std::fs::canonicalize(parent).and_then(std::fs::read_dir) else {
        return 0;
    };
    let mut cleared = 0;
    for entry in entries.flatten() {
        // Never through a link.
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let folder = entry.path();
        let marker = folder.join(MARKER);
        if !std::fs::symlink_metadata(&marker).is_ok_and(|at| at.is_file()) {
            continue;
        }
        let Ok(mut lock) = File::open(&marker) else {
            continue;
        };
        if !is_left_behind(&marker, &mut lock) {
            continue;
        }
        if registered.iter().any(|root| root.starts_with(&folder)) {
            // Interrupted after the pack was saved: only the marker is stale.
            let _ = std::fs::remove_file(&marker);
            continue;
        }
        if std::fs::remove_dir_all(&folder).is_ok() {
            cleared += 1;
        }
    }
    cleared
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_that_finished_while_its_marker_was_looked_at_is_not_left_behind() {
        let temp = tempfile::tempdir().unwrap();
        let copy = UnfinishedCopy::create(&temp.path().join("copy")).unwrap();
        let marker = copy.folder().join(MARKER);
        // The cleaning opened the marker; the import finishes before it is locked.
        let mut open = File::open(&marker).unwrap();
        copy.finish();
        assert!(!is_left_behind(&marker, &mut open));
        drop(open);

        std::fs::write(&marker, WRITTEN).unwrap();
        let mut open = File::open(&marker).unwrap();
        assert!(is_left_behind(&marker, &mut open));
    }

    #[test]
    fn only_a_marked_unregistered_copy_that_nobody_holds_is_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let parent = std::fs::canonicalize(temp.path()).unwrap();
        let folder = |name: &str| parent.join(name);
        let copy = |name: &str| {
            let copy = UnfinishedCopy::create(&folder(name)).unwrap();
            std::fs::write(copy.folder().join("a.dat"), "x").unwrap();
            copy
        };
        drop(copy("interrupted"));
        let running = copy("running");
        drop(copy("registered"));
        assert_eq!(copy("finished").finish(), folder("finished"));
        copy("refused").discard();
        assert!(!folder("refused").exists());
        // What a person put there, also with a marker that is not ours.
        std::fs::create_dir(folder("own")).unwrap();
        std::fs::write(folder("own").join("a.dat"), "x").unwrap();
        std::fs::create_dir(folder("odd")).unwrap();
        std::fs::write(folder("odd").join(MARKER), "something else").unwrap();
        let outside = tempfile::tempdir().unwrap();
        drop(UnfinishedCopy::create(&outside.path().join("copy")).unwrap());
        std::os::unix::fs::symlink(outside.path().join("copy"), folder("link")).unwrap();

        // A pack can be registered by a folder inside the copy.
        let registered = [folder("registered").join("TOSEC")];
        assert_eq!(clear_unfinished(&parent, &registered), 1);
        assert!(!folder("interrupted").exists());
        for name in ["running", "registered", "finished", "own", "odd", "link"] {
            assert!(folder(name).exists(), "{name}");
        }
        assert!(outside.path().join("copy").join(MARKER).exists());
        assert!(!folder("registered").join(MARKER).exists());
        // Later, without the pack: it is an ordinary folder now.
        assert_eq!(clear_unfinished(&parent, &[]), 0);
        drop(running);
        assert_eq!(clear_unfinished(&parent, &[]), 1);
        assert_eq!(clear_unfinished(&folder("missing"), &[]), 0);
    }
}
