//! Every move EmuWiz's rename journals record as applied, remembered for as
//! long as this EmuWiz runs.
//!
//! The history of a large library is tens of megabytes, and every scan and
//! several pages ask it where a missing game went. A journal is read again
//! only when its file is another one than before. Where its folders are now is
//! checked at every call, as a fresh read does.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use super::journal::{display_read, journal_files, list_journals, read_journal};
use super::model::{EntryState, RenameTransaction, TransactionOperation};

type Moves = Vec<(PathBuf, PathBuf)>;

/// A file as a journal describes it: its own number on its drive, its size
/// and its date in whole seconds. A move within the drive changes none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecordedFile {
    /// 0 when the journal does not say.
    pub(crate) inode: u64,
    pub(crate) size: u64,
    pub(crate) modified: i64,
}

/// A journal file as it was when it was read. Every write replaces the file.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp([i64; 7]);

fn stamp(path: &Path) -> Option<Stamp> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::symlink_metadata(path).ok()?;
        meta.is_file().then(|| {
            Stamp([
                meta.dev() as i64,
                meta.ino() as i64,
                meta.size() as i64,
                meta.mtime(),
                meta.mtime_nsec(),
                meta.ctime(),
                meta.ctime_nsec(),
            ])
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

struct Kept {
    stamp: Stamp,
    transaction_id: String,
    created_at: u64,
    moves: Moves,
    /// The files it moved, each under its old and its new path.
    files: Vec<(PathBuf, RecordedFile)>,
    /// The folders its moves went between, for the check at every call.
    folders: Vec<PathBuf>,
}

static KEPT: LazyLock<Mutex<HashMap<PathBuf, Arc<Kept>>>> = LazyLock::new(Mutex::default);

#[cfg(test)]
thread_local! {
    pub(crate) static JOURNALS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn moves_of(transaction: &RenameTransaction) -> Moves {
    transaction
        .entries
        .iter()
        .filter(|entry| {
            entry.state == EntryState::Applied
                && matches!(entry.operation, TransactionOperation::RenameMove)
        })
        .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
        .collect()
}

/// The regular files an applied transaction moved, by both paths.
fn files_of(transaction: &RenameTransaction) -> Vec<(PathBuf, RecordedFile)> {
    #[cfg(unix)]
    {
        transaction
            .entries
            .iter()
            .filter(|entry| {
                entry.state == EntryState::Applied
                    && matches!(entry.operation, TransactionOperation::RenameMove)
                    && entry.identity.kind == super::model::ObjectKind::RegularFile
            })
            .flat_map(|entry| {
                let file = RecordedFile {
                    inode: entry.identity.ino,
                    size: entry.identity.size_bytes,
                    modified: entry.identity.modified_unix,
                };
                [
                    (entry.source_path.clone(), file),
                    (entry.destination_path.clone(), file),
                ]
            })
            .collect()
    }
    #[cfg(not(unix))]
    {
        let _ = transaction;
        Vec::new()
    }
}

/// The `(old path, new path)` of every applied move in `dir`, in the order of
/// [`list_journals`]. A journal that cannot be read, or whose folders are
/// redirected now or do not answer, is left out, as it is there.
pub(crate) fn applied_moves(dir: &Path) -> Moves {
    kept_journals(dir)
        .iter()
        .flat_map(|kept| kept.moves.iter().cloned())
        .collect()
}

/// The applied moves of every journal in `dirs`, in the order they were made.
/// A record both folders hold counts once.
pub(crate) fn applied_moves_in_order(dirs: &[PathBuf]) -> Moves {
    let mut kept: Vec<Arc<Kept>> = dirs.iter().flat_map(|dir| kept_journals(dir)).collect();
    kept.sort_by(|a, b| (a.created_at, &a.transaction_id).cmp(&(b.created_at, &b.transaction_id)));
    kept.dedup_by(|a, b| a.created_at == b.created_at && a.transaction_id == b.transaction_id);
    kept.iter()
        .flat_map(|kept| kept.moves.iter().cloned())
        .collect()
}

/// The files the journals of `dirs` describe, by path. A path two different
/// files had at different times describes neither.
pub(crate) fn recorded_files(dirs: &[PathBuf]) -> HashMap<PathBuf, RecordedFile> {
    let mut out: HashMap<PathBuf, Option<RecordedFile>> = HashMap::new();
    for kept in dirs.iter().flat_map(|dir| kept_journals(dir)) {
        for (path, file) in &kept.files {
            out.entry(path.clone())
                .and_modify(|known| *known = known.filter(|known| known == file))
                .or_insert(Some(*file));
        }
    }
    out.into_iter()
        .filter_map(|(path, file)| Some((path, file?)))
        .collect()
}

type Read = HashMap<PathBuf, Vec<Arc<Kept>>>;

thread_local! {
    /// What one operation has read ([`ReadOnce`]).
    static READ: std::cell::RefCell<Option<Read>> = const { std::cell::RefCell::new(None) };
}

/// While held, journals are read once on this thread. One started inside
/// another belongs to it.
pub(crate) struct ReadOnce {
    outermost: bool,
    /// Only the thread that started it may end it.
    _here: std::marker::PhantomData<*const ()>,
}

impl ReadOnce {
    pub(crate) fn start() -> Self {
        let outermost = READ.with_borrow_mut(|read| {
            let none = read.is_none();
            read.get_or_insert_with(HashMap::new);
            none
        });
        Self {
            outermost,
            _here: std::marker::PhantomData,
        }
    }
}

impl Drop for ReadOnce {
    fn drop(&mut self) {
        if self.outermost {
            READ.set(None);
        }
    }
}

/// The journals of `dir` that can be trusted now, as they were read.
fn kept_journals(dir: &Path) -> Vec<Arc<Kept>> {
    let known = READ.with_borrow(|read| read.as_ref().and_then(|read| read.get(dir)).cloned());
    if let Some(known) = known {
        return known;
    }
    let found = kept_journals_now(dir);
    READ.with_borrow_mut(|read| {
        if let Some(read) = read {
            read.insert(dir.to_path_buf(), found.clone());
        }
    });
    found
}

fn kept_journals_now(dir: &Path) -> Vec<Arc<Kept>> {
    // A folder with compact records has readers of its own, and what they
    // answer does not depend on the journal file alone.
    #[cfg(target_os = "linux")]
    if super::compact_recovery::discovery_path(dir).is_some() {
        return list_journals(dir)
            .0
            .iter()
            .map(|transaction| {
                Arc::new(Kept {
                    stamp: Stamp([0; 7]),
                    transaction_id: transaction.transaction_id.clone(),
                    created_at: transaction.created_at_unix,
                    moves: moves_of(transaction),
                    files: files_of(transaction),
                    folders: Vec::new(),
                })
            })
            .collect();
    }
    let (files, _problems) = journal_files(dir);
    let mut answers: HashMap<PathBuf, bool> = HashMap::new();
    let mut found: Vec<Arc<Kept>> = Vec::new();
    for path in &files {
        let before = stamp(path);
        // Never held while a drive is asked.
        let known = KEPT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .filter(|kept| Some(kept.stamp) == before)
            .cloned();
        if let Some(kept) = known {
            if kept
                .folders
                .iter()
                .all(|folder| in_place(folder, &mut answers))
            {
                found.push(kept);
            }
            continue;
        }
        #[cfg(test)]
        JOURNALS_READ.with(|count| count.set(count.get() + 1));
        let Ok(transaction) = read_journal(path) else {
            continue;
        };
        let moves = moves_of(&transaction);
        let folders: BTreeSet<&Path> = moves
            .iter()
            .flat_map(|(from, to)| [from.parent(), to.parent()])
            .flatten()
            .chain((!moves.is_empty()).then_some(Path::new(&transaction.source_scan_root)))
            .collect();
        let kept = Arc::new(Kept {
            stamp: before.unwrap_or(Stamp([0; 7])),
            folders: folders.into_iter().map(Path::to_path_buf).collect(),
            transaction_id: transaction.transaction_id.clone(),
            created_at: transaction.created_at_unix,
            moves,
            files: files_of(&transaction),
        });
        // Kept only when the file read is the file looked at, and only for an
        // ordinary record: the others are proved against the disk each time.
        if before.is_some() && before == stamp(path) && is_ordinary(dir, &transaction) {
            KEPT.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(path.clone(), kept.clone());
        }
        found.push(kept);
    }
    // A journal removed from History is forgotten.
    KEPT.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|path, _| path.parent() != Some(dir) || files.binary_search(path).is_ok());
    found.sort_by(|a, b| a.transaction_id.cmp(&b.transaction_id));
    found
}

fn is_ordinary(dir: &Path, transaction: &RenameTransaction) -> bool {
    #[cfg(target_os = "linux")]
    {
        !super::compact_recovery::is_enrolled(dir, &transaction.transaction_id)
            && !transaction
                .entries
                .iter()
                .any(super::identity::fd_publication_probe::contract::enrolled)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dir, transaction);
        true
    }
}

/// Whether `folder` is no link to elsewhere now; one that is not there counts
/// as in place, as in a fresh read. Asked once per call.
fn in_place(folder: &Path, answers: &mut HashMap<PathBuf, bool>) -> bool {
    if !folder.is_absolute() {
        return true;
    }
    if let Some(answer) = answers.get(folder) {
        return *answer;
    }
    let answer = match display_read::canonical(folder) {
        Some(Ok(real)) => real == folder,
        Some(Err(_)) => true,
        None => false,
    };
    answers.insert(folder.to_path_buf(), answer);
    answer
}

#[cfg(test)]
#[path = "applied_moves_tests.rs"]
mod tests;
