//! Keeps the saved attention evidence between looks, and reads it again only
//! when something it was read from has changed.
//!
//! "Changed" is decided from the size and times of the files, never from their
//! contents, so a look at an unchanged library costs a few file lookups. The
//! library and the receipts are told apart: a new receipt does not make
//! EmuWiz read the whole library again. Changes made by another EmuWiz
//! process are noticed the same way.
use super::attention::{AttentionReceiptPaths, read_receipts, receipt_stamps};
use crate::attention::AttentionSnapshot;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A file changed this recently can change again without its times moving on.
const SETTLED_AFTER_SECONDS: i64 = 2;

/// Where a file is and what it looked like. `found` is `None` for "not there".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileStamp {
    path: PathBuf,
    found: Option<Found>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Found {
    device: u64,
    inode: u64,
    size: u64,
    /// Seconds and nanoseconds, as the file system keeps them.
    written: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    /// `None` when the file is there but cannot be looked at.
    pub(super) fn of(path: &Path) -> Option<Self> {
        let found = match std::fs::symlink_metadata(path) {
            Ok(meta) => Some(Found {
                device: meta.dev(),
                inode: meta.ino(),
                size: meta.size(),
                written: (meta.mtime(), meta.mtime_nsec()),
                changed: (meta.ctime(), meta.ctime_nsec()),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        Some(Self {
            path: path.to_path_buf(),
            found,
        })
    }

    fn settled(&self, now: i64, after: i64) -> bool {
        self.found
            .is_none_or(|found| now - found.changed.0 >= after)
    }
}

/// The library file and the two files SQLite keeps new changes in.
fn library_stamps(database: &Path) -> Option<Vec<FileStamp>> {
    let beside = |suffix: &str| {
        let mut name = database.as_os_str().to_owned();
        name.push(suffix);
        FileStamp::of(Path::new(&name))
    };
    let mut log = beside("-wal")?;
    // SQLite makes an empty log just for reading; that is not a change.
    if log.found.is_some_and(|found| found.size == 0) {
        log.found = None;
    }
    Some(vec![FileStamp::of(database)?, log, beside("-journal")?])
}

struct Kept {
    stamps: Vec<FileStamp>,
    snapshot: AttentionSnapshot,
}

/// `kept` when `stamps` says nothing moved since it was read; otherwise what
/// `read` finds, which is kept if it says it may be and every file it came
/// from had been left alone for a moment. `stamps` was taken before reading,
/// so a change made during the read is found at the next look.
fn unchanged_or_read(
    kept: &mut Option<Kept>,
    stamps: Option<Vec<FileStamp>>,
    settled_after: i64,
    read: impl FnOnce() -> (AttentionSnapshot, bool),
) -> AttentionSnapshot {
    if let (Some(kept), Some(stamps)) = (kept.as_ref(), stamps.as_ref())
        && kept.stamps == *stamps
    {
        return kept.snapshot.clone();
    }
    *kept = None;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    let (snapshot, keep) = read();
    if keep
        && let Some(stamps) = stamps
        && stamps.iter().all(|stamp| stamp.settled(now, settled_after))
    {
        *kept = Some(Kept {
            stamps,
            snapshot: snapshot.clone(),
        });
    }
    snapshot
}

/// The saved (library and receipt) attention evidence, read when needed.
pub struct SavedAttention {
    settled_after: i64,
    library: Option<Kept>,
    receipts: Option<Kept>,
    #[cfg(test)]
    library_reads: usize,
    #[cfg(test)]
    receipt_reads: usize,
}

impl Default for SavedAttention {
    fn default() -> Self {
        Self {
            settled_after: SETTLED_AFTER_SECONDS,
            library: None,
            receipts: None,
            #[cfg(test)]
            library_reads: 0,
            #[cfg(test)]
            receipt_reads: 0,
        }
    }
}

impl SavedAttention {
    /// Opens the library read-only and only if it changed; writes nothing. A
    /// missing library is reported as a coverage note, never created. A
    /// failed read is never kept, so the next look tries again.
    pub fn load(
        &mut self,
        database: Option<&Path>,
        receipts: &AttentionReceiptPaths,
    ) -> AttentionSnapshot {
        #[cfg(test)]
        let (library_reads, receipt_reads) = (&mut self.library_reads, &mut self.receipt_reads);
        let mut snapshot = unchanged_or_read(
            &mut self.library,
            database.and_then(library_stamps),
            self.settled_after,
            || {
                #[cfg(test)]
                {
                    *library_reads += 1;
                }
                read_library(database)
            },
        );
        snapshot.merge(unchanged_or_read(
            &mut self.receipts,
            receipt_stamps(receipts),
            self.settled_after,
            || {
                #[cfg(test)]
                {
                    *receipt_reads += 1;
                }
                read_receipts(receipts)
            },
        ));
        snapshot
    }
}

fn read_library(database: Option<&Path>) -> (AttentionSnapshot, bool) {
    let read = match database {
        Some(path) if path.is_file() => crate::Database::open_read_only(path)
            .and_then(|db| db.attention_snapshot())
            .map_err(|error| error.to_string()),
        Some(_) => Err("no library catalogue has been created yet".into()),
        None => Err("the library catalogue location could not be resolved".into()),
    };
    match read {
        Ok(snapshot) => (snapshot, true),
        Err(error) => {
            let mut snapshot = AttentionSnapshot::default();
            snapshot
                .coverage_notes
                .push(format!("Catalogue evidence unavailable: {error}"));
            (snapshot, false)
        }
    }
}

#[cfg(test)]
mod tests;
