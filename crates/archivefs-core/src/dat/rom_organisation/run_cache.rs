//! What one long, read-only run of rename checks reads once instead of once
//! per game: the library folders (their listing counts every game in the
//! library), each folder's playlist and cue texts, the History journals, and
//! the RetroArch save-folder listings.
//!
//! The cache belongs to ONE run on ONE thread: a streamed preview, or the
//! pre-flight rechecks of one Apply batch. It is built when the run starts
//! and dropped when it ends, so every preview chunk-run and every Apply batch
//! reads the disk afresh; nothing is carried between runs. Nothing that
//! renames a file runs inside a scope. Outside a scope every function reads
//! the disk exactly as before.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::game_rename::SaveSearchIndex;

type Sidecars = Rc<Vec<(PathBuf, String)>>;
type Journals = Rc<(
    Vec<crate::dat::rename_apply::RenameTransaction>,
    Vec<String>,
)>;

/// Every present library file: `(file name bytes, row id, path bytes)`, sorted
/// by name bytes, so the files whose name starts with a prefix are one run.
pub(crate) type NameIndex = Vec<(Vec<u8>, i64, Vec<u8>)>;

/// A folder's names, lowercased name -> names as spelled; `None` when the
/// folder could not be listed.
pub(crate) type FolderListing = Option<Rc<HashMap<String, Vec<String>>>>;

#[derive(Default)]
struct RunCache {
    names: HashMap<PathBuf, FolderListing>,
    folders: Option<Rc<Vec<crate::SourceFolderRecord>>>,
    sidecars: HashMap<PathBuf, Result<Sidecars, String>>,
    journals: HashMap<PathBuf, Journals>,
    saves: SaveSearchIndex,
    present_names: Option<Rc<NameIndex>>,
}

thread_local! {
    static RUN: RefCell<Option<RunCache>> = const { RefCell::new(None) };
}

thread_local! {
    /// Reads that really went to the library or the disk on this thread:
    /// library folder lists, folder listings, sidecar folders, journal folders.
    static READS: std::cell::Cell<[u32; 4]> = const { std::cell::Cell::new([0; 4]) };
}

fn counted(slot: usize) {
    READS.with(|all| {
        let mut now = all.get();
        now[slot] = now[slot].saturating_add(1);
        all.set(now);
    });
}

/// The reads counted on this thread since the last call (library folder
/// lists, folder listings, sidecar folders, journal folders), and reset.
pub(crate) fn take_reads() -> [u32; 4] {
    READS.with(|all| all.replace([0; 4]))
}

/// Runs `work` with a fresh cache. A scope inside a scope shares the outer one.
pub(crate) fn scoped<T>(work: impl FnOnce() -> T) -> T {
    let started = RUN.with(|run| {
        let mut run = run.borrow_mut();
        if run.is_some() {
            false
        } else {
            *run = Some(RunCache::default());
            true
        }
    });
    struct End(bool);
    impl Drop for End {
        fn drop(&mut self) {
            if self.0 {
                RUN.with(|run| *run.borrow_mut() = None);
            }
        }
    }
    let _end = End(started);
    work()
}

fn active() -> bool {
    RUN.with(|run| run.borrow().is_some())
}

/// The library folders; read once per scope.
pub(crate) fn source_folders(
    database: &crate::Database,
) -> Result<Rc<Vec<crate::SourceFolderRecord>>, String> {
    if let Some(found) = RUN.with(|run| run.borrow().as_ref().and_then(|run| run.folders.clone())) {
        return Ok(found);
    }
    counted(0);
    let folders = Rc::new(
        database
            .list_source_folders()
            .map_err(|error| format!("could not read the library folders: {error}"))?,
    );
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.folders = Some(folders.clone());
        }
    });
    Ok(folders)
}

/// [`super::game_rename::folder_sidecars`], read once per folder per scope.
pub(crate) fn sidecars(folder: &Path) -> Result<Sidecars, String> {
    if active()
        && let Some(found) = RUN.with(|run| {
            run.borrow()
                .as_ref()
                .and_then(|run| run.sidecars.get(folder).cloned())
        })
    {
        return found;
    }
    counted(2);
    let read = super::game_rename::read_folder_sidecars(folder).map(Rc::new);
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.sidecars.insert(folder.to_path_buf(), read.clone());
        }
    });
    read
}

/// The names in `folder`, listed once per scope (and on every call outside
/// one).
pub(crate) fn folder_names(folder: &Path) -> FolderListing {
    if let Some(found) = RUN.with(|run| {
        run.borrow()
            .as_ref()
            .and_then(|run| run.names.get(folder).cloned())
    }) {
        return found;
    }
    counted(1);
    let listed = std::fs::read_dir(folder).ok().map(|entries| {
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            names
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(name);
        }
        Rc::new(names)
    });
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.names.insert(folder.to_path_buf(), listed.clone());
        }
    });
    listed
}

/// The History journals of `dir`, read once per scope.
pub(crate) fn journals(dir: &Path) -> Journals {
    if let Some(found) = RUN.with(|run| {
        run.borrow()
            .as_ref()
            .and_then(|run| run.journals.get(dir).cloned())
    }) {
        return found;
    }
    counted(3);
    let read = Rc::new(crate::dat::rename_apply::journal::list_journals(dir));
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.journals.insert(dir.to_path_buf(), read.clone());
        }
    });
    read
}

/// Runs `work` with the scope's save-folder index (a fresh private one
/// outside a scope, as every check used to build).
pub(crate) fn with_save_index<T>(work: impl FnOnce(&mut SaveSearchIndex) -> T) -> T {
    let taken = RUN.with(|run| {
        run.borrow_mut()
            .as_mut()
            .map(|run| std::mem::take(&mut run.saves))
    });
    match taken {
        Some(mut index) => {
            let out = work(&mut index);
            RUN.with(|run| {
                if let Some(run) = run.borrow_mut().as_mut() {
                    run.saves = index;
                }
            });
            out
        }
        None => work(&mut SaveSearchIndex::default()),
    }
}

/// The paths of `rows` (sorted by name bytes) whose name starts with
/// `prefix`, in row-id order: byte for byte what
/// `substr(CAST(file_name_cached AS BLOB), 1, n) = CAST(prefix AS BLOB)` selects.
pub(crate) fn named_with_prefix(rows: &NameIndex, prefix: &[u8]) -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let from = rows.partition_point(|(name, _, _)| name.as_slice() < prefix);
    let mut found: Vec<&(Vec<u8>, i64, Vec<u8>)> = rows[from..]
        .iter()
        .take_while(|(name, _, _)| name.starts_with(prefix))
        .collect();
    found.sort_by_key(|(_, id, _)| *id);
    found
        .into_iter()
        .map(|(_, _, path)| PathBuf::from(std::ffi::OsString::from_vec(path.clone())))
        .collect()
}

/// [`crate::Database::present_archive_paths_named_after`] (the present library
/// files named `<stem>.…`). Inside a scope the library's file names are read
/// once and every question is a binary search; the answers are those at the
/// start of the scope, which is right because nothing that renames a file or
/// changes the library runs inside a scope (the next run builds its own).
/// Outside a scope it asks the library directly, as before.
pub(crate) fn present_paths_named_after(
    database: &crate::Database,
    stem: &str,
) -> crate::Result<Vec<PathBuf>> {
    if !active() {
        return database.present_archive_paths_named_after(stem);
    }
    let held = RUN.with(|run| {
        run.borrow()
            .as_ref()
            .and_then(|run| run.present_names.clone())
    });
    let index = match held {
        Some(index) => index,
        None => {
            let mut rows = database.present_archive_names()?;
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            let index = Rc::new(rows);
            RUN.with(|run| {
                if let Some(run) = run.borrow_mut().as_mut() {
                    run.present_names = Some(index.clone());
                }
            });
            index
        }
    };
    Ok(named_with_prefix(&index, format!("{stem}.").as_bytes()))
}
