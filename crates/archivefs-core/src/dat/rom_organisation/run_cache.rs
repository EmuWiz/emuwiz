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

use super::game_rename::{FolderEntries, HistoryHolds, RecordHolds, SaveSearchIndex};

type Sidecars = Rc<Vec<(PathBuf, String)>>;
type Journals = Rc<(
    Vec<crate::dat::rename_apply::RenameTransaction>,
    Vec<String>,
)>;

/// The file names of the library's present files, `(name bytes, row id)`,
/// ordered by name: the files whose name starts with a prefix are one range.
/// Names and ids only (about 7 MB for 150,000 games); a path is fetched by id
/// for the few that match.
pub(crate) type NameIndex = std::collections::BTreeSet<(Vec<u8>, i64)>;

/// A folder's names, lowercased name -> names as spelled; `None` when the
/// folder could not be listed.
pub(crate) type FolderListing = Option<Rc<HashMap<String, Vec<String>>>>;

#[derive(Default)]
struct RunCache {
    names: HashMap<PathBuf, FolderListing>,
    folders: Option<Rc<Vec<crate::SourceFolderRecord>>>,
    sidecars: HashMap<PathBuf, Result<Sidecars, String>>,
    journals: HashMap<PathBuf, Journals>,
    holds: HashMap<PathBuf, Rc<HistoryHolds>>,
    saves: SaveSearchIndex,
    /// The run only makes a list of proposals (see [`proposing`]).
    proposes: bool,
    present_names: Option<NameIndex>,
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

/// Marks the running scope as one that only proposes names. It may take from
/// the library that a linked game is a file instead of following the link:
/// games can be links into remote storage, and asking there about every link
/// of a folder took 19 s for one game. An Apply never runs in such a scope,
/// so it looks at every link itself.
pub(crate) fn proposing() {
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.proposes = true;
        }
    });
}

/// In a scope that only proposes: tells the save search which links in
/// `folder` the library knows as files. Does nothing anywhere else.
pub(crate) fn note_linked_files(database: &crate::Database, folder: &Path) {
    if !RUN.with(|run| run.borrow().as_ref().is_some_and(|run| run.proposes)) {
        return;
    }
    with_save_index(|index| {
        let links = index.links_to_judge(folder);
        if !links.is_empty()
            && let Ok(files) = database.paths_recorded_as_files(&links)
        {
            index.take_as_files(files);
        }
    });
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
            .source_folders_uncounted()
            .map_err(|error| format!("could not read the library folders: {error}"))?,
    );
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.folders = Some(folders.clone());
        }
    });
    Ok(folders)
}

/// Up to this many games of one batch, the library is asked for each path
/// (the path column has an index) instead of reading every path it holds.
pub(crate) const ASK_EACH_PATH: usize = 2_000;

/// Runs the checks of a batch of `games` games in one scope. What it asks the
/// library grows with the batch, not with the library.
pub(crate) fn scoped_for<T>(
    database: &crate::Database,
    games: usize,
    mut work: impl FnMut() -> T,
) -> T {
    if games <= ASK_EACH_PATH {
        return scoped(&mut work);
    }
    match database.with_path_lookup(|| scoped(&mut work)) {
        Ok(done) => done,
        Err(_) => scoped(&mut work),
    }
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
    let read = match with_listing(folder, super::game_rename::sidecars_listed) {
        Some(read) => read,
        None => super::game_rename::read_folder_sidecars(folder),
    }
    .map(Rc::new);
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
    let by_lower = |all: &mut dyn Iterator<Item = String>| {
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        for name in all {
            names
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(name);
        }
        Rc::new(names)
    };
    let listed = match with_listing(folder, |listing| by_lower(&mut listing.file_names())) {
        Some(names) => Some(names),
        None => std::fs::read_dir(folder).ok().map(|entries| {
            by_lower(
                &mut entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned()),
            )
        }),
    };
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

/// What the History records of `dir` hold back, worked out once per scope.
/// Inside an operation a settled record whose file has not changed since this
/// operation read it is not read again; every other one is.
pub(super) fn history_holds(dir: &Path) -> Rc<HistoryHolds> {
    use crate::dat::rename_apply::journal;
    if let Some(found) = RUN.with(|run| {
        run.borrow()
            .as_ref()
            .and_then(|run| run.holds.get(dir).cloned())
    }) {
        return found;
    }
    counted(3);
    let (files, mut problems) = journal::journal_files(dir);
    let mut records: Vec<(String, RecordHolds)> = Vec::new();
    for path in files {
        let now = std::time::SystemTime::now();
        let stamp = FolderStamp::of_file(&path);
        let settled = SETTLED_RECORDS.with(|held| {
            held.borrow()
                .as_ref()
                .is_some_and(|all| stamp.is_some() && all.get(&path) == stamp.as_ref())
        });
        if settled {
            continue;
        }
        let transaction = match journal::read_journal(&path) {
            Ok(transaction) => transaction,
            Err(error) => {
                problems.push(format!("{}: {error}", path.display()));
                continue;
            }
        };
        let holds = RecordHolds::of(&transaction);
        SETTLED_RECORDS.with(|held| {
            if let Some(all) = held.borrow_mut().as_mut()
                && let Some(stamp) = stamp
                && holds.is_settled()
                && stamp.settled_before(now)
                && journal::is_one_file(dir, &transaction.transaction_id)
                && crate::identity_source::hashing::storage_shows_every_change(&path)
                && FolderStamp::of_file(&path) == Some(stamp)
            {
                all.insert(path.clone(), stamp);
            }
        });
        records.push((transaction.transaction_id, holds));
    }
    records.sort_by(|a, b| a.0.cmp(&b.0));
    let holds = Rc::new(HistoryHolds::of(
        records.into_iter().map(|(_, holds)| holds).collect(),
        problems,
    ));
    RUN.with(|run| {
        if let Some(run) = run.borrow_mut().as_mut() {
            run.holds.insert(dir.to_path_buf(), holds.clone());
        }
    });
    holds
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

/// Asks the scope's own listing of `folder`, the one its save search uses, so
/// a folder is listed once for all the checks of a scope. `None` outside a
/// scope and for a folder that could not be listed whole: the caller then
/// reads it itself and words its own refusal.
fn with_listing<T>(folder: &Path, ask: impl FnOnce(&FolderEntries) -> T) -> Option<T> {
    if !active() {
        return None;
    }
    with_save_index(|index| index.entries_of(folder)).map(|listing| ask(&listing))
}

/// What tells that a folder's entries are still the same: any file added,
/// removed or renamed in it changes its times.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FolderStamp {
    device: u64,
    inode: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FolderStamp {
    fn of(folder: &Path) -> Option<Self> {
        std::fs::metadata(folder).ok().map(|meta| Self::from(&meta))
    }

    /// Of a file, never following a link.
    fn of_file(path: &Path) -> Option<Self> {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(std::fs::Metadata::is_file)
            .map(|meta| Self::from(&meta))
    }

    fn from(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }

    /// Whether the last change lies well before `now`. A folder's times move
    /// in small steps, so a change straight after another may not show.
    fn settled_before(&self, now: std::time::SystemTime) -> bool {
        let Ok(now) = now.duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        let latest = self.modified.max(self.changed).0;
        i64::try_from(now.as_secs()).is_ok_and(|now| latest.saturating_add(2) <= now)
    }
}

type KeptListings = HashMap<PathBuf, (FolderStamp, Rc<FolderEntries>)>;

thread_local! {
    /// The folder listings of one whole operation, each with the folder's
    /// stamp from just before and after it was read; `None` outside one.
    static OPERATION_FOLDERS: RefCell<Option<KeptListings>> = const { RefCell::new(None) };
    /// The History records of this operation that hold nothing back, each as
    /// it was when read; `None` outside an operation.
    static SETTLED_RECORDS: RefCell<Option<HashMap<PathBuf, FolderStamp>>> =
        const { RefCell::new(None) };
}

/// Runs `work` (a whole Apply) keeping each folder's listing for as long as the
/// folder itself has not changed. Before every use the folder is asked again
/// whether it changed, so a file that came, went or got another name since is
/// always noticed, and a folder this operation renamed in is listed afresh.
/// Only on drives of this computer that keep a real change time; any other
/// folder is listed each time, as before.
pub(crate) fn with_operation_folders<T>(work: impl FnOnce() -> T) -> T {
    let _kept = keep_operation_folders();
    work()
}

/// Ends what [`keep_operation_folders`] began, on the thread that began it.
#[must_use = "the listings are kept only while this lives"]
pub struct KeptFolders {
    began: bool,
    _this_thread: std::marker::PhantomData<*const ()>,
}

impl Drop for KeptFolders {
    fn drop(&mut self) {
        if self.began {
            SETTLED_RECORDS.with(|held| *held.borrow_mut() = None);
            OPERATION_FOLDERS.with(|held| *held.borrow_mut() = None);
        }
    }
}

/// [`with_operation_folders`] until the answer is dropped. Inside an operation
/// already begun it changes nothing.
pub fn keep_operation_folders() -> KeptFolders {
    let began = OPERATION_FOLDERS.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_some() {
            false
        } else {
            *held = Some(HashMap::new());
            SETTLED_RECORDS.with(|held| *held.borrow_mut() = Some(HashMap::new()));
            true
        }
    });
    KeptFolders {
        began,
        _this_thread: std::marker::PhantomData,
    }
}

/// The entries of `folder` by `read`, or the operation's own listing of it
/// when the folder has not changed since that was read.
pub(super) fn folder_entries(
    folder: &Path,
    read: impl FnOnce() -> Result<Option<FolderEntries>, String>,
) -> Result<Option<Rc<FolderEntries>>, String> {
    let keeping = OPERATION_FOLDERS.with(|held| held.borrow().is_some());
    if !keeping {
        return Ok(read()?.map(Rc::new));
    }
    let now = std::time::SystemTime::now();
    let before = FolderStamp::of(folder);
    let kept = OPERATION_FOLDERS.with(|held| {
        held.borrow()
            .as_ref()
            .and_then(|all| all.get(folder))
            .filter(|(stamp, _)| Some(*stamp) == before)
            .map(|(_, listing)| listing.clone())
    });
    if kept.is_some() {
        return Ok(kept);
    }
    let listing = read()?.map(Rc::new);
    OPERATION_FOLDERS.with(|held| {
        if let Some(all) = held.borrow_mut().as_mut() {
            all.remove(folder);
            if let (Some(stamp), Some(listing)) = (before, &listing)
                && stamp.settled_before(now)
                && crate::identity_source::hashing::storage_shows_every_change(folder)
                && FolderStamp::of(folder) == Some(stamp)
            {
                all.insert(folder.to_path_buf(), (stamp, listing.clone()));
            }
        }
    });
    Ok(listing)
}

thread_local! {
    /// The file-name index of one whole operation (an Apply of many batches):
    /// `None` outside one, `Some(None)` inside one before it is first needed.
    static OPERATION_NAMES: RefCell<Option<Option<NameIndex>>> = const { RefCell::new(None) };
}

/// Runs `work` (a whole Apply, many batches, each with its own scope) with ONE
/// file-name index for the operation: read once, then kept in step with each
/// batch's own renames by [`names_changed`], instead of read again per batch.
pub(crate) fn with_operation_names<T>(work: impl FnOnce() -> T) -> T {
    let started = OPERATION_NAMES.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_some() {
            false
        } else {
            *held = Some(None);
            true
        }
    });
    struct End(bool);
    impl Drop for End {
        fn drop(&mut self) {
            if self.0 {
                OPERATION_NAMES.with(|held| *held.borrow_mut() = None);
            }
        }
    }
    let _end = End(started);
    with_operation_folders(work)
}

/// The names of the present library files, read in one pass.
fn read_name_index(database: &crate::Database) -> crate::Result<NameIndex> {
    Ok(database.present_archive_names()?.into_iter().collect())
}

/// Brings the operation's index in step with the library after a batch (made,
/// failed or put back): for each `(id, names it may have been listed under)`,
/// drops those entries and lists the name the library has now. Does nothing
/// outside an operation or before the index was first needed.
pub(crate) fn names_changed(database: &crate::Database, changed: &[(i64, Vec<Vec<u8>>)]) {
    let built = OPERATION_NAMES.with(|held| matches!(&*held.borrow(), Some(Some(_))));
    if !built {
        return;
    }
    let now: Vec<(i64, Option<Vec<u8>>)> = changed
        .iter()
        .map(|(id, _)| (*id, database.present_archive_name_of(*id).ok().flatten()))
        .collect();
    OPERATION_NAMES.with(|held| {
        if let Some(Some(index)) = held.borrow_mut().as_mut() {
            for ((id, before), (_, name)) in changed.iter().zip(now) {
                for old in before {
                    index.remove(&(old.clone(), *id));
                }
                if let Some(name) = name {
                    index.insert((name, *id));
                }
            }
        }
    });
}

/// The ids of the entries of `index` whose name starts with `prefix`, in
/// row-id order: what `substr(CAST(file_name_cached AS BLOB), 1, n) = prefix`
/// selects, byte for byte.
pub(crate) fn ids_with_prefix(index: &NameIndex, prefix: &[u8]) -> Vec<i64> {
    let mut ids: Vec<i64> = index
        .range((prefix.to_vec(), i64::MIN)..)
        .take_while(|(name, _)| name.starts_with(prefix))
        .map(|(_, id)| *id)
        .collect();
    ids.sort_unstable();
    ids
}

/// [`crate::Database::present_archive_paths_named_after`] (the present library
/// files named `<stem>.…`). Inside an operation, or else a scope, the library's
/// file names are read once and each question is a range lookup; the answers
/// are those at the start of the operation or scope, kept right across the
/// batches of an operation by [`names_changed`] (nothing renames a file inside
/// a scope itself). Outside both it asks the library directly, as before.
pub(crate) fn present_paths_named_after(
    database: &crate::Database,
    stem: &str,
) -> crate::Result<Vec<PathBuf>> {
    let prefix = format!("{stem}.").into_bytes();
    let in_operation = OPERATION_NAMES.with(|held| held.borrow().is_some());
    if in_operation {
        let ready = OPERATION_NAMES.with(|held| matches!(&*held.borrow(), Some(Some(_))));
        if !ready {
            let index = read_name_index(database)?;
            OPERATION_NAMES.with(|held| *held.borrow_mut() = Some(Some(index)));
        }
        let ids = OPERATION_NAMES.with(|held| {
            held.borrow()
                .as_ref()
                .and_then(Option::as_ref)
                .map(|index| ids_with_prefix(index, &prefix))
                .unwrap_or_default()
        });
        return database.present_archive_paths_of(&ids);
    }
    if !active() {
        return database.present_archive_paths_named_after(stem);
    }
    let held = RUN.with(|run| run.borrow().as_ref().map(|run| run.present_names.is_some()));
    if held != Some(true) {
        let index = read_name_index(database)?;
        RUN.with(|run| {
            if let Some(run) = run.borrow_mut().as_mut() {
                run.present_names = Some(index);
            }
        });
    }
    let ids = RUN.with(|run| {
        run.borrow()
            .as_ref()
            .and_then(|run| run.present_names.as_ref())
            .map(|index| ids_with_prefix(index, &prefix))
            .unwrap_or_default()
    });
    database.present_archive_paths_of(&ids)
}
