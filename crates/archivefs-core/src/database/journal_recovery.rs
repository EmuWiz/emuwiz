//! Copy-first recovery from an interrupted write (a hot rollback journal).
//!
//! The open guard ([`journal_state::require_inert_rollback_journal`]) refuses
//! a library whose rollback journal has a live header, because opening it
//! makes SQLite roll the journal back and delete it, and from the file name
//! alone EmuWiz cannot tell a crashed writer from one it cannot see. That
//! guard is unchanged. This module is the explicit path out of that state:
//!
//! 1. **Prepare** (changes nothing in the library). Under the upgrade lock,
//!    with no SQLite write lock on the database, on a local filesystem whose
//!    locks can be trusted, the database and its journal are copied into a
//!    recovery folder and shown to be the same objects before and after the
//!    copy. SQLite then performs its own rollback on a *second* copy, which
//!    is checked (integrity, foreign keys, schema, saved evidence readable).
//!    Whether the journal actually restored anything is read off the result,
//!    not guessed from the journal's presence.
//! 2. **Apply** (explicitly requested). Only when the live database and
//!    journal are still byte-for-byte the preserved set does SQLite roll the
//!    journal back on the live database: the same operation, on the same
//!    bytes, that was just checked on the copy. The result must hash to the
//!    checked copy. No recovered copy ever replaces the live file.
//!
//! The preserved set and its receipt are never deleted here. Anything this
//! module cannot establish (a visible or undeterminable writer, a network
//! or FUSE filesystem, a WAL, a multi-database journal, a damaged journal)
//! is refused and left for the manual procedure in
//! `docs/DATABASE_RECOVERY.md`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::backup_ownership::UpgradeLock;
use super::journal_state::{self, RollbackJournalState};
use super::library_file::{LibraryFile, LibraryReplacement, names};
use super::{Database, MIGRATIONS, latest_known_version, now_utc_string};
use crate::{ArchiveFsError, Result};

/// Starts the refusal of a check that found too little free space. Nothing
/// was copied then.
pub const RECOVERY_NEEDS_ROOM: &str = "preparing a recovery needs about";
/// Starts the refusal of an undo that found too little free space. Nothing
/// was copied or changed then.
pub const UNDO_NEEDS_ROOM: &str = "undoing the recovery needs about";
/// Starts the refusal of an undo whose safety copy is missing or changed.
/// Nothing was changed then.
pub const UNDO_COPY_DAMAGED: &str =
    "the safety copy in the recovery folder no longer matches its receipt";
/// Kept free beside the copies when a person asked for them.
const RESERVE: u64 = 64 * 1024 * 1024;
/// Kept free at least when the copies are made without anyone asking.
const AUTOMATIC_RESERVE: u64 = 2 * 1024 * 1024 * 1024;
/// So many copies left unfinished since the last finished one, and no
/// further copy is made without being asked for.
const UNFINISHED_LIMIT: usize = 2;
const RECEIPT_FORMAT: u32 = 1;
const RECEIPT_NAME: &str = "receipt.json";
/// Written instead of a receipt when the recovered copy did not pass.
const CHECK_FAILED_NAME: &str = "check-failed.json";
/// A lock released a moment ago can still look held for a few milliseconds
/// (a process being spawned elsewhere briefly shares the descriptor).
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// SQLite's rollback-journal magic; it also ends a super-journal record.
const JOURNAL_MAGIC: [u8; 8] = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];

fn refuse(message: impl Into<String>) -> ArchiveFsError {
    ArchiveFsError::Database(message.into())
}

/// One preserved file: what it was when it was copied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreservedFile {
    pub sha256: String,
    pub bytes: u64,
}

/// Where a recovery stands. Written atomically at each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalRecoveryState {
    /// The copy was recovered and checked. The library is untouched.
    Prepared,
    /// An apply started. The live database may be part-way through SQLite's
    /// rollback; applying again finishes it.
    Applying,
    /// SQLite rolled the journal back on the live database and the result
    /// matched the checked copy.
    Applied,
    /// An undo started: the library as it was after the repair has been set
    /// aside, and the preserved originals are being put back. Undoing again
    /// finishes it.
    Undoing,
    /// The preserved originals (database and journal) are back in place,
    /// byte for byte; the library needs recovering again.
    Undone,
}

/// What an undo of an applied recovery set aside and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecoveryUndo {
    pub started_at: String,
    pub undone_at: Option<String>,
    /// Folder inside the recovery folder holding the library as it was just
    /// before the undo.
    pub set_aside_dir: PathBuf,
    pub set_aside_database: PreservedFile,
    /// An inert (zeroed or empty) journal that sat beside it, if any.
    pub set_aside_journal: Option<PreservedFile>,
    /// Whether the library had changed since the recovery was applied.
    pub changed_since_recovery: bool,
    /// The very file this undo puts in the library's place, which must never
    /// be opened without its journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_database: Option<PlacedFile>,
    /// The library file from before the undo and the one put in its place, so
    /// that renames recorded in the first can still be undone in the second.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<Box<LibraryReplacement>>,
}

/// One file on the library's drive, recognised without reading it. Without
/// the drive's number, which a restart may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacedFile {
    pub inode: u64,
    pub bytes: u64,
    pub modified: (i64, i64),
}

impl From<Stamp> for PlacedFile {
    fn from(stamp: Stamp) -> Self {
        Self {
            inode: stamp.inode,
            bytes: stamp.len,
            modified: stamp.mtime,
        }
    }
}

/// The preserved pair whose recovered copy did not pass its check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FailedCheck {
    format: u32,
    database_path: PathBuf,
    database: PreservedFile,
    journal: PreservedFile,
    reason: String,
    /// The EmuWiz build that checked it: another build checks again.
    #[serde(default)]
    build: String,
}

/// What [`check_journal_recovery`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalRecoveryCheck {
    /// A checked recovery is ready to be applied.
    Ready(Box<JournalRecoveryReceipt>),
    /// The copy did not recover cleanly, so applying is not offered. The
    /// library was not changed; the preserved pair is in `recovery_dir`.
    CopyFailed {
        recovery_dir: PathBuf,
        reason: String,
    },
    /// Earlier checks were cut off and left these folders with unfinished
    /// copies, so no further copy was made without being asked for.
    LeftUnfinished { folders: Vec<PathBuf> },
}

/// Why a recovered copy has no result.
enum CopyCheck {
    /// What the copy is: the same bytes give the same answer again.
    Verdict(String),
    /// Something got in the way (a full or failing drive, a busy file), so
    /// nothing is known about the copy.
    Trouble(ArchiveFsError),
}

impl From<ArchiveFsError> for CopyCheck {
    fn from(error: ArchiveFsError) -> Self {
        Self::Trouble(error)
    }
}

impl From<CopyCheck> for ArchiveFsError {
    fn from(check: CopyCheck) -> Self {
        match check {
            CopyCheck::Verdict(reason) => refuse(reason),
            CopyCheck::Trouble(error) => error,
        }
    }
}

/// The durable record of one recovery, kept beside the preserved files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalRecoveryReceipt {
    pub format: u32,
    pub state: JournalRecoveryState,
    pub database_path: PathBuf,
    pub recovery_dir: PathBuf,
    pub created_at: String,
    pub applied_at: Option<String>,
    pub database: PreservedFile,
    pub journal: PreservedFile,
    /// The database after SQLite's rollback on the isolated copy.
    pub recovered: PreservedFile,
    /// Whether the rollback changed the database at all. `false` means the
    /// journal was a leftover that restored nothing.
    pub journal_restored_content: bool,
    pub schema_version: i64,
    /// Whether this build opens the recovered copy as a current library. A
    /// copy at an older schema is whole but still needs the normal upgrade.
    pub opens_as_current_library: bool,
    /// Saved DAT rows in the recovered copy, by verdict. Read for the
    /// report only: recovery neither adds nor upgrades evidence.
    pub saved_dat_rows: BTreeMap<String, u64>,
    /// Present once an undo has started. Absent in receipts written before
    /// undo existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<JournalRecoveryUndo>,
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    len: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

fn stamp(path: &Path) -> Result<Stamp> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        refuse(format!(
            "could not inspect {}: {error}. Nothing was changed.",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(refuse(format!(
            "{} is not a regular file. Nothing was changed.",
            path.display()
        )));
    }
    Ok(Stamp {
        device: metadata.dev(),
        inode: metadata.ino(),
        len: metadata.len(),
        mtime: (metadata.mtime(), metadata.mtime_nsec()),
        ctime: (metadata.ctime(), metadata.ctime_nsec()),
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_file(path: &Path) -> Result<PreservedFile> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|error| refuse(format!("could not read {}: {error}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut bytes = 0_u64;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|error| refuse(format!("could not read {}: {error}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        bytes += n as u64;
    }
    Ok(PreservedFile {
        sha256: hex(&hasher.finalize()),
        bytes,
    })
}

/// Copies `source` to a new file, hashing what was read.
fn copy_new(source: &Path, target: &Path) -> Result<PreservedFile> {
    let error = |what: &str, path: &Path, error: std::io::Error| {
        refuse(format!("could not {what} {}: {error}", path.display()))
    };
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(source)
        .map_err(|e| error("read", source, e))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(target)
        .map_err(|e| error("create", target, e))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut bytes = 0_u64;
    loop {
        let n = input
            .read(&mut buffer)
            .map_err(|e| error("read", source, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        output
            .write_all(&buffer[..n])
            .map_err(|e| error("write", target, e))?;
        bytes += n as u64;
    }
    output.sync_all().map_err(|e| error("flush", target, e))?;
    Ok(PreservedFile {
        sha256: hex(&hasher.finalize()),
        bytes,
    })
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|error| refuse(format!("could not flush {}: {error}", path.display())))
}

/// Filesystems whose POSIX record locks SQLite and `/proc/locks` agree on.
fn local_filesystem(path: &Path) -> Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| refuse("the database path contains a NUL byte"))?;
    // SAFETY: `c_path` is a valid NUL-terminated string and `stats` is a
    // properly sized, writable buffer for `statfs`.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stats) } != 0 {
        return Err(refuse(format!(
            "could not read the filesystem type of {}: {}. Nothing was changed.",
            path.display(),
            std::io::Error::last_os_error()
        )));
    }
    // Not overlayfs: the inode `/proc/locks` reports for a file there need
    // not be the one `stat` reports, so a live writer could go unseen.
    const LOCAL: [i64; 6] = [
        0xEF53,      // ext2/3/4
        0x5846_5342, // xfs
        0x9123_683E, // btrfs
        0x0102_1994, // tmpfs
        0x2FC1_2FC1, // zfs
        0xF2F5_2010, // f2fs
    ];
    Ok(LOCAL.contains(&(stats.f_type as i64)))
}

/// Processes that have `database` or its journal open right now, by file
/// identity, from `/proc/<pid>/fd`. A writer whose locks were lost (closing
/// any descriptor on a file drops a process's POSIX locks on it) still has
/// the file open, and so does an idle connection in this very process; both
/// are invisible to the lock table. Only processes this user may inspect are
/// seen; that covers every EmuWiz process of this user.
fn processes_holding(paths: &[&Path]) -> Result<Vec<u32>> {
    let targets: Vec<(u64, u64)> = paths
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|metadata| (metadata.dev(), metadata.ino()))
        .collect();
    let mut holders = Vec::new();
    let processes = fs::read_dir("/proc").map_err(|error| {
        refuse(format!(
            "could not read /proc to see who has the library database open: {error}. Nothing \
             was changed."
        ))
    })?;
    for process in processes.flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(descriptors) = fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        for descriptor in descriptors.flatten() {
            if let Ok(metadata) = fs::metadata(descriptor.path())
                && targets.contains(&(metadata.dev(), metadata.ino()))
            {
                holders.push(pid);
                break;
            }
        }
    }
    Ok(holders)
}

/// Whether every page of `live` is the same page of `first` or of `second`.
/// That is what a database part-way through SQLite's rollback of the checked
/// journal looks like: each page is either still the interrupted one or
/// already the restored one. Anything else is not the checked database.
fn every_page_from_either(live: &Path, first: &Path, second: &Path) -> Result<bool> {
    let open = |path: &Path| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|error| refuse(format!("could not read {}: {error}", path.display())))
    };
    let (mut live_file, mut first_file, mut second_file) =
        (open(live)?, open(first)?, open(second)?);
    let mut header = [0_u8; 18];
    first_file
        .read_exact(&mut header)
        .and_then(|_| first_file.seek(SeekFrom::Start(0)))
        .map_err(|error| refuse(format!("could not read {}: {error}", first.display())))?;
    let page = match u16::from_be_bytes([header[16], header[17]]) {
        1 => 65_536_usize,
        size if size >= 512 && size.is_power_of_two() => usize::from(size),
        _ => return Ok(false),
    };
    let length = |file: &File, path: &Path| {
        file.metadata()
            .map(|metadata| metadata.len())
            .map_err(|error| refuse(format!("could not read {}: {error}", path.display())))
    };
    let (live_len, first_len, second_len) = (
        length(&live_file, live)?,
        length(&first_file, first)?,
        length(&second_file, second)?,
    );
    // A rollback changes the file's length only once, from the interrupted
    // length to the restored one, so the live file is as long as one of the
    // two. A shorter or emptied file is not a state of this rollback (and
    // SQLite would drop the journal of an empty file instead of replaying it).
    if live_len % page as u64 != 0 || (live_len != first_len && live_len != second_len) {
        return Ok(false);
    }
    let mut buffers = (vec![0_u8; page], vec![0_u8; page], vec![0_u8; page]);
    let mut offset = 0_u64;
    while offset < live_len {
        let read = |file: &mut File, buffer: &mut [u8], path: &Path| {
            file.read_exact(buffer)
                .map_err(|error| refuse(format!("could not read {}: {error}", path.display())))
        };
        read(&mut live_file, &mut buffers.0, live)?;
        let mut matches = false;
        if offset + page as u64 <= first_len {
            read(&mut first_file, &mut buffers.1, first)?;
            matches |= buffers.0 == buffers.1;
        }
        if offset + page as u64 <= second_len {
            read(&mut second_file, &mut buffers.2, second)?;
            matches |= buffers.0 == buffers.2;
        }
        if !matches {
            return Ok(false);
        }
        offset += page as u64;
    }
    Ok(true)
}

/// A rollback journal that names a super-journal belongs to a transaction
/// across several databases; this module only handles a single database.
fn names_super_journal(journal: &Path) -> Result<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(journal)
        .map_err(|error| refuse(format!("could not read {}: {error}", journal.display())))?;
    let len = file
        .metadata()
        .map_err(|error| refuse(format!("could not read {}: {error}", journal.display())))?
        .len();
    if len < 16 {
        return Ok(false);
    }
    let mut tail = [0_u8; 16];
    file.seek(SeekFrom::Start(len - 16))
        .and_then(|_| file.read_exact(&mut tail))
        .map_err(|error| refuse(format!("could not read {}: {error}", journal.display())))?;
    let name_len = u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]);
    Ok(tail[8..] == JOURNAL_MAGIC && name_len > 0 && u64::from(name_len) < len)
}

/// Everything that must hold before the live files may be read or, later,
/// recovered. Returns the journal length.
fn require_recoverable_state(database_path: &Path) -> Result<u64> {
    for suffix in ["-wal", "-shm"] {
        if fs::symlink_metadata(sidecar(database_path, suffix)).is_ok() {
            return Err(refuse(format!(
                "a write-ahead log sidecar ({}) sits beside the library database. That is not \
                 an interrupted rollback-journal write; follow docs/DATABASE_RECOVERY.md. \
                 Nothing was changed.",
                sidecar(database_path, suffix).display()
            )));
        }
    }
    let RollbackJournalState::LiveHeader { bytes } =
        journal_state::rollback_journal_state(database_path)?
    else {
        return Err(refuse(
            "the library database has no interrupted write to recover: there is no rollback \
             journal with a live header beside it. Nothing was changed.",
        ));
    };
    if !local_filesystem(database_path)? {
        return Err(refuse(
            "the library database is on a filesystem whose file locks cannot be relied on \
             (network or FUSE storage), so a writer that is still running could not be seen. \
             Follow docs/DATABASE_RECOVERY.md. Nothing was changed.",
        ));
    }
    if journal_state::sqlite_write_lock_held(database_path)? {
        return Err(refuse(
            "another EmuWiz worker or process is writing the library database right now. Wait \
             for it to finish; there is nothing to recover while it runs. Nothing was changed.",
        ));
    }
    if journal_state::own_process_holds_lock(database_path)? {
        return Err(refuse(
            "this process still has the library database open with a lock. Close the library \
             and try again. Nothing was changed.",
        ));
    }
    let holders = processes_holding(&[database_path, &sidecar(database_path, "-journal")])?;
    if !holders.is_empty() {
        return Err(refuse(format!(
            "the library database or its journal is still open in {} (process {}). Close every \
             EmuWiz window and process and try again. Nothing was changed.",
            if holders.len() == 1 {
                "another program"
            } else {
                "other programs"
            },
            holders
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if names_super_journal(&sidecar(database_path, "-journal"))? {
        return Err(refuse(
            "the rollback journal belongs to a transaction across several databases. Follow \
             docs/DATABASE_RECOVERY.md. Nothing was changed.",
        ));
    }
    Ok(bytes)
}

fn receipt_path(recovery_dir: &Path) -> PathBuf {
    recovery_dir.join(RECEIPT_NAME)
}

fn write_receipt(receipt: &JournalRecoveryReceipt) -> Result<()> {
    let path = receipt_path(&receipt.recovery_dir);
    let temporary = receipt.recovery_dir.join("receipt.json.tmp");
    let bytes = serde_json::to_vec_pretty(receipt)
        .map_err(|error| refuse(format!("could not encode the recovery receipt: {error}")))?;
    let error = |error: std::io::Error| {
        refuse(format!(
            "could not write the recovery receipt {}: {error}",
            path.display()
        ))
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .map_err(error)?;
    file.write_all(&bytes).map_err(error)?;
    file.sync_all().map_err(error)?;
    fs::rename(&temporary, &path).map_err(error)?;
    sync_dir(&receipt.recovery_dir)
}

/// Reads the receipt of an earlier [`prepare_journal_recovery`].
pub fn read_journal_recovery_receipt(recovery_dir: &Path) -> Result<JournalRecoveryReceipt> {
    let path = receipt_path(recovery_dir);
    let mut bytes = Vec::new();
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .and_then(|file| file.take(1024 * 1024).read_to_end(&mut bytes))
        .map_err(|error| {
            refuse(format!(
                "{} has no finished recovery receipt ({error}). Only a recovery that was \
                 prepared and checked can be applied.",
                recovery_dir.display()
            ))
        })?;
    let receipt: JournalRecoveryReceipt = serde_json::from_slice(&bytes)
        .map_err(|error| refuse(format!("the recovery receipt is unreadable: {error}")))?;
    if receipt.format != RECEIPT_FORMAT {
        return Err(refuse(format!(
            "the recovery receipt has format {}, which this build does not understand",
            receipt.format
        )));
    }
    Ok(receipt)
}

/// Lets SQLite roll back on `database` (a private copy, or the live file
/// during an authorised apply) and checks the result. Returns the schema
/// version and saved DAT rows by verdict.
fn sqlite_rollback_and_check(
    database: &Path,
) -> std::result::Result<(i64, BTreeMap<String, u64>), CopyCheck> {
    let error = |what: &str, error: rusqlite::Error| {
        let reason = format!("SQLite could not {what} {}: {error}", database.display());
        // Only what SQLite says about the content is a verdict.
        match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase) => {
                CopyCheck::Verdict(reason)
            }
            _ => CopyCheck::Trouble(refuse(reason)),
        }
    };
    let connection = rusqlite::Connection::open_with_flags(
        database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| error("open", e))?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| error("open", e))?;
    // The first read is what makes SQLite replay a hot journal. It checks
    // for a live writer itself first, and reports "busy" if there is one.
    let _: i64 = connection
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))
        .map_err(|e| error("recover", e))?;
    let integrity: Vec<String> = connection
        .prepare("PRAGMA integrity_check")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get(0))
                .and_then(|rows| rows.collect())
        })
        .map_err(|e| error("check", e))?;
    if integrity != ["ok"] {
        return Err(CopyCheck::Verdict(format!(
            "after SQLite's rollback {} fails its integrity check: {}",
            database.display(),
            integrity.join("; ")
        )));
    }
    let broken_keys = connection
        .prepare("PRAGMA foreign_key_check")
        .and_then(|mut statement| statement.exists([]))
        .map_err(|e| error("check", e))?;
    if broken_keys {
        return Err(CopyCheck::Verdict(format!(
            "after SQLite's rollback {} has broken record relationships",
            database.display()
        )));
    }
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| error("read", e))?;
    let mut saved = BTreeMap::new();
    let has_identities: bool = connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='library_dat_identities'")
        .and_then(|mut statement| statement.exists([]))
        .map_err(|e| error("read", e))?;
    if has_identities {
        let mut statement = connection
            .prepare("SELECT verification_state, COUNT(*) FROM library_dat_identities GROUP BY 1")
            .map_err(|e| error("read", e))?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|e| error("read", e))?;
        for row in rows {
            let (state, count) = row.map_err(|e| error("read", e))?;
            saved.insert(state, count.max(0) as u64);
        }
    }
    connection.close().map_err(|(_, e)| error("close", e))?;
    Ok((version, saved))
}

/// Preserves the database and its journal, recovers a copy and checks it.
/// Changes nothing in the library: the live database and journal are only
/// read. Creates one recovery folder beside the database.
pub fn prepare_journal_recovery(database_path: &Path) -> Result<JournalRecoveryReceipt> {
    let _lock = UpgradeLock::acquire_waiting(database_path, LOCK_WAIT)?;
    match prepare_locked(database_path, "", RESERVE)? {
        JournalRecoveryCheck::Ready(receipt) => Ok(*receipt),
        JournalRecoveryCheck::CopyFailed { reason, .. } => Err(refuse(reason)),
        JournalRecoveryCheck::LeftUnfinished { .. } => Err(refuse(
            "the recovery was not prepared. Nothing was changed.",
        )),
    }
}

/// [`prepare_journal_recovery`] for a check that runs by itself, so perhaps
/// at every start: when the library and its journal are still byte for byte
/// a pair that was checked before, that result is given again and nothing is
/// copied. Changes nothing in the library.
///
/// `build` names the running EmuWiz: a copy that did not pass is checked
/// again by another build. `asked` is a person asking for another try: a copy
/// that did not pass, and copies left unfinished, then hold nothing back.
pub fn check_journal_recovery(
    database_path: &Path,
    build: &str,
    asked: bool,
) -> Result<JournalRecoveryCheck> {
    let _lock = UpgradeLock::acquire_waiting(database_path, LOCK_WAIT)?;
    require_recoverable_state(database_path)?;
    let prepared: Vec<_> = journal_recoveries(database_path)
        .into_iter()
        .filter(|receipt| receipt.state == JournalRecoveryState::Prepared)
        .collect();
    let failed: Vec<_> = if asked {
        Vec::new()
    } else {
        failed_checks(database_path)
            .into_iter()
            .filter(|(_, check)| check.build == build)
            .collect()
    };
    if !prepared.is_empty() || !failed.is_empty() {
        let live = (
            hash_file(database_path)?,
            hash_file(&sidecar(database_path, "-journal"))?,
        );
        for receipt in prepared.into_iter().rev() {
            if (&receipt.database, &receipt.journal) == (&live.0, &live.1)
                && preserved_as_recorded(&receipt)
            {
                return Ok(JournalRecoveryCheck::Ready(Box::new(receipt)));
            }
        }
        for (recovery_dir, check) in failed {
            if (&check.database, &check.journal) == (&live.0, &live.1) {
                return Ok(JournalRecoveryCheck::CopyFailed {
                    recovery_dir,
                    reason: check.reason,
                });
            }
        }
    }
    if !asked {
        let folders = left_unfinished(database_path);
        if folders.len() >= UNFINISHED_LIMIT {
            return Ok(JournalRecoveryCheck::LeftUnfinished { folders });
        }
    }
    let library = fs::symlink_metadata(database_path).map_or(0, |metadata| metadata.len());
    let reserve = if asked {
        RESERVE
    } else {
        AUTOMATIC_RESERVE.max(library)
    };
    prepare_locked(database_path, build, reserve)
}

/// The undo that put the half-saved library back but whose journal is gone:
/// another program opened the library between the two steps, or the computer
/// stopped there. Such a library must not be opened, because without its
/// journal it looks whole. Reads receipts and file facts only, never the
/// library itself, so no lock on it is disturbed.
fn half_undone(database_path: &Path) -> Option<JournalRecoveryReceipt> {
    let live = PlacedFile::from(stamp(database_path).ok()?);
    let found = journal_recoveries(database_path)
        .into_iter()
        .find(|receipt| {
            receipt.state == JournalRecoveryState::Undoing
                && receipt.undo.as_ref().is_some_and(|undo| {
                    undo.placed_database == Some(live)
                        && undo.set_aside_database != receipt.database
                })
        })?;
    let journal = journal_state::rollback_journal_state(database_path);
    (!matches!(journal, Ok(RollbackJournalState::LiveHeader { .. }))).then_some(found)
}

/// Test-only: beside `database_path`, the receipt of an undo that was cut off
/// after it put this very file back. Answers with the recovery folder.
#[cfg(test)]
pub(crate) fn mark_half_undone(database_path: &Path) -> PathBuf {
    let name = database_path.file_name().unwrap().to_string_lossy();
    let recovery_dir = database_path.with_file_name(format!("{name}.journal-recovery-1-1"));
    fs::create_dir(&recovery_dir).unwrap();
    let file = |sha256: &str| PreservedFile {
        sha256: sha256.into(),
        bytes: 1,
    };
    write_receipt(&JournalRecoveryReceipt {
        format: RECEIPT_FORMAT,
        state: JournalRecoveryState::Undoing,
        database_path: database_path.to_path_buf(),
        recovery_dir: recovery_dir.clone(),
        created_at: "2026-12-23T00:00:00Z".into(),
        applied_at: None,
        database: file("damaged"),
        journal: file("journal"),
        recovered: file("repaired"),
        journal_restored_content: true,
        schema_version: 1,
        opens_as_current_library: true,
        saved_dat_rows: BTreeMap::new(),
        undo: Some(JournalRecoveryUndo {
            started_at: "2026-12-23T00:00:00Z".into(),
            undone_at: None,
            set_aside_dir: recovery_dir.join("before-undo"),
            set_aside_database: file("repaired"),
            set_aside_journal: None,
            changed_since_recovery: false,
            placed_database: Some(stamp(database_path).unwrap().into()),
            replacement: None,
        }),
    })
    .unwrap();
    assert!(half_undone(database_path).is_some());
    recovery_dir
}

/// Refuses to open a library that an undo left without its journal.
pub(super) fn refuse_half_undone(database_path: &Path) -> Result<()> {
    match half_undone(database_path) {
        None => Ok(()),
        Some(receipt) => Err(refuse(format!(
            "undoing the repair of this library was interrupted, and it must be finished before \
             the library can be opened. Open EmuWiz and choose Finish undoing. The recovery \
             folder is {}. Nothing was changed.",
            receipt.recovery_dir.display()
        ))),
    }
}

/// Recovery folders newer than the last finished check that hold neither a
/// receipt nor a failed check: their copying or checking was cut off. The
/// name starts with the time, so names sort by age.
fn left_unfinished(database_path: &Path) -> Vec<PathBuf> {
    let mut folders = recovery_folders(database_path);
    folders.sort();
    let finished = |folder: &PathBuf| {
        [RECEIPT_NAME, CHECK_FAILED_NAME]
            .iter()
            .any(|name| fs::symlink_metadata(folder.join(name)).is_ok())
    };
    let newest_first = folders.into_iter().rev();
    let mut unfinished: Vec<_> = newest_first
        .take_while(|folder| !finished(folder))
        .collect();
    unfinished.reverse();
    unfinished
}

/// The recovery whose apply or undo was cut off and that can still be
/// finished on the library as it is now: the journal beside the library is
/// the one it recorded, its safety copy is whole, and the database is in a
/// state that step leaves behind. A receipt that merely still says "applying"
/// or "undoing" (the step had in fact finished, and the library went on) is
/// not one: a later cut-off write needs a check of its own. Only reads.
pub fn cut_off_journal_recovery(database_path: &Path) -> Result<Option<JournalRecoveryReceipt>> {
    let _lock = UpgradeLock::acquire_waiting(database_path, LOCK_WAIT)?;
    if let Some(receipt) = half_undone(database_path) {
        return Ok(Some(receipt));
    }
    let started: Vec<_> = journal_recoveries(database_path)
        .into_iter()
        .rev()
        .filter(|receipt| {
            matches!(
                receipt.state,
                JournalRecoveryState::Applying | JournalRecoveryState::Undoing
            )
        })
        .collect();
    if started.is_empty() {
        return Ok(None);
    }
    require_recoverable_state(database_path)?;
    let journal = hash_file(&sidecar(database_path, "-journal"))?;
    for receipt in started {
        if receipt.journal != journal {
            continue;
        }
        let Some(name) = database_path.file_name() else {
            continue;
        };
        let original = receipt.recovery_dir.join("original").join(name);
        let can_finish = match (receipt.state, &receipt.undo) {
            (JournalRecoveryState::Applying, _) => {
                preserved_as_recorded(&receipt)
                    && every_page_from_either(
                        database_path,
                        &original,
                        &receipt.recovery_dir.join("recovered").join(name),
                    )?
            }
            (_, Some(undo)) => {
                let live = hash_file(database_path)?;
                (live == undo.set_aside_database || live == receipt.database)
                    && hash_file(&original).is_ok_and(|found| found == receipt.database)
                    && hash_file(&sidecar(&original, "-journal"))
                        .is_ok_and(|found| found == receipt.journal)
            }
            (_, None) => false,
        };
        if can_finish {
            return Ok(Some(receipt));
        }
    }
    Ok(None)
}

/// Whether the preserved pair and the checked copy still are what `receipt`
/// says. Applying verifies the same again.
fn preserved_as_recorded(receipt: &JournalRecoveryReceipt) -> bool {
    let Some(name) = receipt.database_path.file_name() else {
        return false;
    };
    let original = receipt.recovery_dir.join("original").join(name);
    let recovered = receipt.recovery_dir.join("recovered").join(name);
    let is = |path: &Path, expected: &PreservedFile| {
        hash_file(path).is_ok_and(|found| &found == expected)
    };
    is(&original, &receipt.database)
        && is(&sidecar(&original, "-journal"), &receipt.journal)
        && is(&recovered, &receipt.recovered)
}

/// Recovery folders of `database_path` whose copy did not pass its check.
fn failed_checks(database_path: &Path) -> Vec<(PathBuf, FailedCheck)> {
    recovery_folders(database_path)
        .into_iter()
        .filter_map(|folder| {
            let mut bytes = Vec::new();
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(folder.join(CHECK_FAILED_NAME))
                .and_then(|file| file.take(1024 * 1024).read_to_end(&mut bytes))
                .ok()?;
            let check: FailedCheck = serde_json::from_slice(&bytes).ok()?;
            (check.format == RECEIPT_FORMAT && check.database_path == database_path)
                .then_some((folder, check))
        })
        .collect()
}

/// Free space for this user in `folder`.
fn free_space(folder: &Path) -> Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(folder.as_os_str().as_bytes())
        .map_err(|_| refuse("the database folder path contains a NUL byte"))?;
    // SAFETY: zeroed `statvfs` is a valid out-buffer; the path is NUL-terminated.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) } != 0 {
        return Err(refuse(
            "could not read the free space beside the library database",
        ));
    }
    Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

/// Refuses, starting with `what`, when fewer than `needed` bytes are free.
fn require_room(what: &str, folder: &Path, needed: u64) -> Result<()> {
    let free = free_space(folder)?;
    #[cfg(test)]
    let free = TEST_FREE_SPACE.with(std::cell::Cell::get).unwrap_or(free);
    if free < needed {
        return Err(refuse(format!(
            "{what} {} MiB free beside the library database and only {} MiB is free. Nothing \
             was changed.",
            needed / (1024 * 1024),
            free / (1024 * 1024)
        )));
    }
    Ok(())
}

/// `build` is recorded with a copy that did not pass; `reserve` stays free
/// beside the copies.
fn prepare_locked(database_path: &Path, build: &str, reserve: u64) -> Result<JournalRecoveryCheck> {
    if !database_path.is_absolute() || database_path.to_str().is_none() {
        return Err(refuse(
            "the library database path must be absolute and valid UTF-8 for a recovery receipt \
             to name it. Nothing was changed.",
        ));
    }
    let journal_path = sidecar(database_path, "-journal");
    let journal_bytes = require_recoverable_state(database_path)?;
    let before = (stamp(database_path)?, stamp(&journal_path)?);
    let file_name = database_path
        .file_name()
        .ok_or_else(|| refuse("the library database path has no file name"))?
        .to_os_string();
    let parent = database_path
        .parent()
        .ok_or_else(|| refuse("the library database path has no parent folder"))?;

    // Two copies of the database and of the journal, plus headroom.
    require_room(
        RECOVERY_NEEDS_ROOM,
        parent,
        2 * (before.0.len + journal_bytes) + reserve,
    )?;

    let created_at = now_utc_string();
    use std::os::unix::fs::DirBuilderExt;
    let make = |path: &Path| {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|error| {
                refuse(format!(
                    "could not create {}: {error}. Nothing was changed.",
                    path.display()
                ))
            })
    };
    // A new folder every time: an earlier recovery is never reused or
    // written into, even one made in the same second.
    let mut attempt = 0_u32;
    let recovery_dir = loop {
        let mut dir_name = file_name.clone();
        dir_name.push(format!(
            ".journal-recovery-{}-{}{}",
            created_at.replace([':', '-'], ""),
            std::process::id(),
            if attempt == 0 {
                String::new()
            } else {
                format!("-{attempt}")
            }
        ));
        let candidate = parent.join(dir_name);
        match fs::DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 1000 => {
                attempt += 1;
            }
            Err(error) => {
                return Err(refuse(format!(
                    "could not create {}: {error}. Nothing was changed.",
                    candidate.display()
                )));
            }
        }
    };
    let original_dir = recovery_dir.join("original");
    let recovered_dir = recovery_dir.join("recovered");
    make(&original_dir)?;
    make(&recovered_dir)?;
    // The folder itself must survive a power cut before a receipt in it says
    // that the safety copy exists.
    sync_dir(&recovery_dir)?;
    sync_dir(parent)?;

    let mut journal_name = file_name.clone();
    journal_name.push("-journal");
    let database = copy_new(database_path, &original_dir.join(&file_name))?;
    let journal = copy_new(&journal_path, &original_dir.join(&journal_name))?;
    sync_dir(&original_dir)?;
    // The pair is only a recovery set if nothing wrote either file while it
    // was being copied, and no writer has appeared.
    let after = (stamp(database_path)?, stamp(&journal_path)?);
    if before != after
        || database.bytes != before.0.len
        || journal.bytes != before.1.len
        || journal_state::sqlite_write_lock_held(database_path)?
    {
        return Err(refuse(format!(
            "the library database or its journal changed while it was being copied, so the \
             copy in {} is not a recovery set and has no receipt. Something is still writing \
             the library. Nothing was changed.",
            recovery_dir.display()
        )));
    }

    // SQLite recovers a second copy; the preserved set is never opened by it.
    let work = recovered_dir.join(&file_name);
    let work_copy = copy_new(&original_dir.join(&file_name), &work)?;
    let work_journal = copy_new(
        &original_dir.join(&journal_name),
        &recovered_dir.join(&journal_name),
    )?;
    if work_copy != database || work_journal != journal {
        return Err(refuse(
            "the preserved recovery set changed while it was being copied",
        ));
    }
    sync_dir(&recovered_dir)?;
    #[cfg(test)]
    if let Some(error) = CHECK_TROUBLE.with(std::cell::Cell::take) {
        return Err(refuse(error));
    }
    let checked = sqlite_rollback_and_check(&work).and_then(|found| {
        if journal_state::rollback_journal_state(&work)?
            == (RollbackJournalState::LiveHeader {
                bytes: journal.bytes,
            })
        {
            return Err(CopyCheck::Verdict(
                "SQLite did not treat the journal as an interrupted write on the copy. Follow \
                 docs/DATABASE_RECOVERY.md. Nothing was changed."
                    .into(),
            ));
        }
        Ok(found)
    });
    let (schema_version, saved_dat_rows) = match checked {
        Ok(found) => found,
        // Says nothing about the copy, so it is not remembered.
        Err(CopyCheck::Trouble(error)) => return Err(error),
        Err(CopyCheck::Verdict(reason)) => {
            // Remembered, so that the same pair is not copied and checked
            // again at every start. Not being able to write it changes
            // nothing about the answer.
            let failed = FailedCheck {
                format: RECEIPT_FORMAT,
                database_path: database_path.to_path_buf(),
                database,
                journal,
                reason: reason.clone(),
                build: build.to_string(),
            };
            if let Err(error) = write_failed_check(&recovery_dir, &failed) {
                log::warn!("library recovery: the failed check was not recorded: {error}");
            }
            return Ok(JournalRecoveryCheck::CopyFailed {
                recovery_dir,
                reason,
            });
        }
    };
    let recovered = hash_file(&work)?;
    let opens_as_current_library = schema_version == latest_known_version(MIGRATIONS)
        && Database::open_read_only(&work)
            .and_then(|db| {
                db.saved_dat_evidence_status(&Default::default())
                    .map(|_| ())
            })
            .is_ok();
    let receipt = JournalRecoveryReceipt {
        format: RECEIPT_FORMAT,
        state: JournalRecoveryState::Prepared,
        database_path: database_path.to_path_buf(),
        recovery_dir,
        created_at,
        applied_at: None,
        journal_restored_content: recovered.sha256 != database.sha256,
        database,
        journal,
        recovered,
        schema_version,
        opens_as_current_library,
        saved_dat_rows,
        undo: None,
    };
    write_receipt(&receipt)?;
    Ok(JournalRecoveryCheck::Ready(Box::new(receipt)))
}

fn write_failed_check(recovery_dir: &Path, failed: &FailedCheck) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(recovery_dir.join(CHECK_FAILED_NAME))?;
    file.write_all(&serde_json::to_vec_pretty(failed)?)?;
    file.sync_all()
}

/// Lets SQLite roll the journal back on the live database, after proving
/// the live files still are the preserved, checked set. Call only on the
/// person's explicit say-so. Never copies a recovered file over the library.
///
/// Safe to call again after an interruption: the journal is not changed by
/// a rollback until it has finished, and replaying it is idempotent.
///
/// Call it from a process that has no connection to this library open (the
/// command-line tool). It refuses when any process, this one included,
/// still has the database or its journal open.
pub fn apply_journal_recovery(
    database_path: &Path,
    recovery_dir: &Path,
) -> Result<JournalRecoveryReceipt> {
    let _lock = UpgradeLock::acquire_waiting(database_path, LOCK_WAIT)?;
    let mut receipt = read_journal_recovery_receipt(recovery_dir)?;
    if receipt.database_path != database_path || receipt.recovery_dir != recovery_dir {
        return Err(refuse(
            "this recovery was prepared for a different library database or folder. Nothing \
             was changed.",
        ));
    }
    if receipt.state == JournalRecoveryState::Applied {
        return Err(refuse(
            "this recovery has already been applied. Nothing was changed.",
        ));
    }
    if matches!(
        receipt.state,
        JournalRecoveryState::Undoing | JournalRecoveryState::Undone
    ) {
        return Err(refuse(
            "this recovery was undone. Prepare a new recovery. Nothing was changed.",
        ));
    }
    let journal_path = sidecar(database_path, "-journal");
    // An apply that was cut off after SQLite had finished: the journal is
    // gone, so there is nothing left to roll back, only to confirm.
    if receipt.state == JournalRecoveryState::Applying
        && !matches!(
            journal_state::rollback_journal_state(database_path)?,
            RollbackJournalState::LiveHeader { .. }
        )
    {
        // Nothing may have the database open while it is read with plain
        // I/O: closing such a descriptor would drop that holder's locks.
        if journal_state::sqlite_write_lock_held(database_path)?
            || journal_state::own_process_holds_lock(database_path)?
            || !processes_holding(&[database_path])?.is_empty()
        {
            return Err(refuse(
                "the library database is open in a running program. Close every EmuWiz \
                 window and process and try again. Nothing was changed.",
            ));
        }
        if hash_file(database_path)? != receipt.recovered {
            return Err(refuse(format!(
                "an earlier apply of this recovery was interrupted, the journal is gone, and \
                 the library database is not the copy that was checked. Nothing was changed \
                 now. The preserved originals are in {}.",
                recovery_dir.join("original").display()
            )));
        }
        receipt.state = JournalRecoveryState::Applied;
        receipt.applied_at = Some(now_utc_string());
        write_receipt(&receipt)?;
        return Ok(receipt);
    }
    require_recoverable_state(database_path)?;
    let file_name = database_path
        .file_name()
        .ok_or_else(|| refuse("the library database path has no file name"))?;
    let mut journal_name = file_name.to_os_string();
    journal_name.push("-journal");
    let original_dir = recovery_dir.join("original");
    if hash_file(&original_dir.join(file_name))? != receipt.database
        || hash_file(&original_dir.join(&journal_name))? != receipt.journal
    {
        return Err(refuse(
            "the preserved copy in the recovery folder no longer matches its receipt. Prepare \
             a new recovery. Nothing was changed.",
        ));
    }
    if hash_file(&journal_path)? != receipt.journal {
        return Err(refuse(
            "the rollback journal beside the library is not the one this recovery checked. \
             Prepare a new recovery. Nothing was changed.",
        ));
    }
    // Before a first apply the database must be exactly the preserved one.
    // After an interrupted apply it may be part-way through the same
    // rollback: then every page is either still the preserved page or
    // already the checked, restored page. Any other database (one put
    // there since, say) is not what this recovery checked.
    let is_checked_database = match receipt.state {
        JournalRecoveryState::Prepared => hash_file(database_path)? == receipt.database,
        _ => every_page_from_either(
            database_path,
            &original_dir.join(file_name),
            &recovery_dir.join("recovered").join(file_name),
        )?,
    };
    if !is_checked_database {
        return Err(refuse(
            "the library database is not the one this recovery checked. Prepare a new \
             recovery. Nothing was changed.",
        ));
    }
    if hash_file(&recovery_dir.join("recovered").join(file_name))? != receipt.recovered {
        return Err(refuse(
            "the checked copy in the recovery folder no longer matches its receipt. Prepare a \
             new recovery. Nothing was changed.",
        ));
    }
    receipt.state = JournalRecoveryState::Applying;
    write_receipt(&receipt)?;

    sqlite_rollback_and_check(database_path)?;
    if matches!(
        journal_state::rollback_journal_state(database_path)?,
        RollbackJournalState::LiveHeader { .. }
    ) {
        return Err(refuse(format!(
            "SQLite did not roll the journal back on the library database. The preserved \
             originals are in {}.",
            original_dir.display()
        )));
    }
    let now = hash_file(database_path)?;
    if now != receipt.recovered {
        return Err(refuse(format!(
            "SQLite rolled the journal back, but the library database does not match the copy \
             that was checked (expected SHA-256 {}, found {}). Do not use the library until \
             this is understood. The preserved originals are in {}.",
            receipt.recovered.sha256,
            now.sha256,
            original_dir.display()
        )));
    }
    receipt.state = JournalRecoveryState::Applied;
    receipt.applied_at = Some(now_utc_string());
    write_receipt(&receipt)?;
    Ok(receipt)
}

/// Whether an interrupted write stands between EmuWiz and the library.
/// Read from the journal's header and the kernel's lock table only; the
/// database is never opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptedWrite {
    /// No rollback journal with a live header: nothing to recover.
    None,
    /// A live journal whose SQLite write lock is held: a writer is still at
    /// work. There is nothing to recover while it runs.
    WriterActive,
    /// A live journal and no visible writer: the library needs
    /// [`prepare_journal_recovery`] and [`apply_journal_recovery`].
    NeedsRecovery,
}

/// Classifies the library's rollback journal without opening the database.
pub fn interrupted_write(database_path: &Path) -> Result<InterruptedWrite> {
    use journal_state::LiveJournalVerdict;
    Ok(match journal_state::classify_live_journal(database_path)? {
        None => InterruptedWrite::None,
        Some(LiveJournalVerdict::WriterActive) => InterruptedWrite::WriterActive,
        Some(LiveJournalVerdict::ActivityUndetermined) => InterruptedWrite::NeedsRecovery,
    })
}

/// Processes (this one included) that have the library database or its
/// journal open right now, by file identity. Recovery and undo refuse while
/// this is not empty; callers use it to say who holds the library.
pub fn library_database_open_by(database_path: &Path) -> Result<Vec<u32>> {
    processes_holding(&[database_path, &sidecar(database_path, "-journal")])
}

/// Every recovery folder beside `database_path` whose receipt names it,
/// oldest first. Unreadable folders are skipped. Reads only receipts.
pub fn journal_recoveries(database_path: &Path) -> Vec<JournalRecoveryReceipt> {
    let mut receipts: Vec<JournalRecoveryReceipt> = recovery_folders(database_path)
        .into_iter()
        .filter_map(|folder| {
            read_journal_recovery_receipt(&folder)
                .ok()
                .filter(|receipt| {
                    receipt.database_path == database_path && receipt.recovery_dir == folder
                })
        })
        .collect();
    receipts.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.recovery_dir.cmp(&b.recovery_dir))
    });
    receipts
}

/// The library files that finished undos put in another's place.
pub(super) fn replacements(library: &Path) -> Vec<LibraryReplacement> {
    recovery_folders(library)
        .iter()
        .filter_map(|folder| read_journal_recovery_receipt(folder).ok())
        .filter(|receipt| {
            receipt.state == JournalRecoveryState::Undone && names(&receipt.database_path, library)
        })
        .filter_map(|receipt| Some(*receipt.undo?.replacement?))
        .collect()
}

/// This user's processes, other than this one, whose open files cannot be
/// looked at, so that [`library_database_open_by`] cannot speak for them.
/// Processes of other users are not counted. Those in another PID namespace
/// are not visible at all.
pub fn own_processes_not_inspectable() -> usize {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    let me = unsafe { libc::geteuid() };
    let Ok(processes) = fs::read_dir("/proc") else {
        return 0;
    };
    processes
        .flatten()
        .filter(|process| {
            let name = process.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
                return false;
            };
            pid != std::process::id()
                && fs::read_dir(process.path().join("fd"))
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
                // The folder's owner is root for a process that forbids being
                // looked at, so the real user is read from its status.
                && fs::read_to_string(process.path().join("status")).is_ok_and(|status| {
                    status
                        .lines()
                        .find_map(|line| line.strip_prefix("Uid:"))
                        .and_then(|ids| ids.split_whitespace().next())
                        .and_then(|id| id.parse::<u32>().ok())
                        == Some(me)
                })
        })
        .count()
}

/// Folders beside `database_path` with the name of a recovery of it.
fn recovery_folders(database_path: &Path) -> Vec<PathBuf> {
    let (Some(parent), Some(file_name)) = (database_path.parent(), database_path.file_name())
    else {
        return Vec::new();
    };
    let mut prefix = file_name.to_os_string();
    prefix.push(".journal-recovery-");
    let prefix = prefix.to_string_lossy().into_owned();
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

#[cfg(test)]
thread_local! {
    /// Test-only free space beside the library.
    pub(super) static TEST_FREE_SPACE: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
    /// Test-only fault: the next check of a copy ends with this error, as a
    /// failing drive would make it.
    pub(super) static CHECK_TROUBLE: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
    /// Test-only fault: stop an undo at this point, as a kill would.
    pub(super) static UNDO_STOP: std::cell::Cell<Option<UndoStop>> =
        const { std::cell::Cell::new(None) };
    /// Test-only: what another program does to the library at that point.
    pub(super) static UNDO_OUTSIDER: std::cell::Cell<Option<Outsider>> =
        const { std::cell::Cell::new(None) };
}

/// When another program comes, and what it does to the library.
#[cfg(test)]
pub(super) type Outsider = (UndoStop, fn(&Path));

/// The points at which an undo can be cut off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UndoStop {
    /// Both files are ready; nothing is written down or replaced.
    Staged,
    /// Written down; nothing is replaced.
    Recorded,
    /// The journal is back, the database is not.
    JournalBack,
    /// Both are back; that is not written down yet.
    BothBack,
}

fn undo_reached(point: UndoStop, database_path: &Path) -> Result<()> {
    #[cfg(test)]
    {
        if let Some((at, outsider)) = UNDO_OUTSIDER.get()
            && at == point
        {
            outsider(database_path);
        }
        if UNDO_STOP.get() == Some(point) {
            return Err(refuse(format!("test fault: stopped at {point:?}")));
        }
    }
    let _ = (point, database_path);
    Ok(())
}

/// Files an undo made and still has to answer for: removed again when it
/// ends before they are needed.
#[derive(Default)]
struct Unneeded {
    files: Vec<PathBuf>,
    folder: Option<PathBuf>,
}

impl Unneeded {
    fn keep(&mut self) {
        self.files.clear();
        self.folder = None;
    }
}

impl Drop for Unneeded {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = fs::remove_file(file);
        }
        if let Some(folder) = &self.folder {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// Copies `source` to `staged`, a name of its own inside the recovery folder
/// (the same drive as the library), and checks it is `expected`. What an
/// undo that was cut off left under that name is replaced.
fn stage(
    source: &Path,
    staged: &Path,
    expected: &PreservedFile,
    unneeded: &mut Unneeded,
) -> Result<()> {
    match fs::remove_file(staged) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(refuse(format!(
                "could not replace {}: {error}",
                staged.display()
            )));
        }
    }
    unneeded.files.push(staged.to_path_buf());
    if &copy_new(source, staged)? != expected {
        return Err(refuse(format!(
            "the safety copy {} read back differently while it was being put back",
            source.display()
        )));
    }
    Ok(())
}

fn swap_in(staged: &Path, target: &Path) -> Result<()> {
    fs::rename(staged, target).map_err(|error| {
        refuse(format!(
            "could not put {} back in place: {error}",
            target.display()
        ))
    })
}

/// Refuses while any program, this one included, has the library open.
fn require_not_open(database_path: &Path) -> Result<()> {
    let holders = library_database_open_by(database_path)?;
    if !journal_state::sqlite_write_lock_held(database_path)?
        && !journal_state::own_process_holds_lock(database_path)?
        && holders.is_empty()
    {
        return Ok(());
    }
    Err(refuse(format!(
        "the library database is open in a running program{}. Close every EmuWiz window and \
         process and try again. Nothing was changed.",
        if holders.is_empty() {
            String::new()
        } else {
            format!(
                " (process {})",
                holders
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    )))
}

/// Why Undo is refused once the library has changed since the repair.
pub const UNDO_REFUSED_CHANGED_SINCE_REPAIR: &str = "the library has changed since the repair, so Undo would lose those changes. Nothing was \
     changed.";

const CHANGED_MEANWHILE: &str = "the library changed while the undo was being made ready, so something is still using it. \
     Nothing was changed.";

/// Whether the library database is no longer the repaired copy this
/// receipt recorded: something was saved to it after the repair. Undo of
/// an applied repair is refused then (it would drop those changes).
pub fn changed_since_journal_recovery(
    database_path: &Path,
    receipt: &JournalRecoveryReceipt,
) -> Result<bool> {
    Ok(hash_file(database_path)? != receipt.recovered)
}

/// Puts the library back exactly as it was before an applied recovery: the
/// preserved database and journal from `original/`, byte for byte. The
/// library as it is now is first copied into a new folder inside the
/// recovery folder and recorded in the receipt, so nothing is lost. The
/// two files are made ready first and then take their places directly after
/// each other, the journal first: a stop in between leaves the repaired
/// database beside the journal, which SQLite rolls back to the same repaired
/// database. Should the interrupted database ever end up without its journal,
/// no EmuWiz opens it ([`refuse_half_undone`]). Undoing again finishes.
///
/// Afterwards EmuWiz refuses to open the library again until it is
/// recovered (a new recovery). Refuses while any process, this one
/// included, has the library open.
pub fn undo_journal_recovery(
    database_path: &Path,
    recovery_dir: &Path,
) -> Result<JournalRecoveryReceipt> {
    let _lock = UpgradeLock::acquire_waiting(database_path, LOCK_WAIT)?;
    let mut receipt = read_journal_recovery_receipt(recovery_dir)?;
    if receipt.database_path != database_path || receipt.recovery_dir != recovery_dir {
        return Err(refuse(
            "this recovery was prepared for a different library database or folder. Nothing \
             was changed.",
        ));
    }
    match receipt.state {
        JournalRecoveryState::Applied | JournalRecoveryState::Undoing => {}
        JournalRecoveryState::Undone => {
            return Err(refuse(
                "this recovery has already been undone. Nothing was changed.",
            ));
        }
        JournalRecoveryState::Prepared | JournalRecoveryState::Applying => {
            return Err(refuse(
                "this recovery was never completed, so there is nothing to undo. Nothing was \
                 changed.",
            ));
        }
    }
    for suffix in ["-wal", "-shm"] {
        if fs::symlink_metadata(sidecar(database_path, suffix)).is_ok() {
            return Err(refuse(format!(
                "a write-ahead log sidecar ({}) sits beside the library database. Nothing was \
                 changed.",
                sidecar(database_path, suffix).display()
            )));
        }
    }
    if !local_filesystem(database_path)? {
        return Err(refuse(
            "the library database is on a filesystem whose file locks cannot be relied on. \
             Nothing was changed.",
        ));
    }
    let journal_path = sidecar(database_path, "-journal");
    require_not_open(database_path)?;
    let file_name = database_path
        .file_name()
        .ok_or_else(|| refuse("the library database path has no file name"))?
        .to_os_string();
    let mut journal_name = file_name.clone();
    journal_name.push("-journal");
    let original_dir = recovery_dir.join("original");
    let original_database = original_dir.join(&file_name);
    let original_journal = original_dir.join(&journal_name);
    let whole = |path: &Path, expected: &PreservedFile| {
        hash_file(path).is_ok_and(|found| &found == expected)
    };
    if !whole(&original_database, &receipt.database) || !whole(&original_journal, &receipt.journal)
    {
        return Err(refuse(format!(
            "{UNDO_COPY_DAMAGED}, so it cannot be put back. Nothing was changed."
        )));
    }
    let live_stamps = || -> Result<_> {
        let journal = match fs::symlink_metadata(&journal_path) {
            Ok(_) => Some(stamp(&journal_path)?),
            Err(_) => None,
        };
        Ok((stamp(database_path)?, journal))
    };
    let before = live_stamps()?;
    let live_database = hash_file(database_path)?;
    let live_journal = match journal_state::rollback_journal_state(database_path)? {
        RollbackJournalState::Absent => None,
        RollbackJournalState::Inert => Some(hash_file(&journal_path)?),
        RollbackJournalState::LiveHeader { .. } => {
            let journal = hash_file(&journal_path)?;
            if receipt.state != JournalRecoveryState::Undoing || journal != receipt.journal {
                return Err(refuse(
                    "the library has an unfinished change of its own again. Recover it first. \
                     Nothing was changed.",
                ));
            }
            Some(journal)
        }
    };

    // The library as it is now is set aside, and both originals are made
    // ready before anything is replaced.
    let set_aside = if receipt.state == JournalRecoveryState::Applied {
        live_database.bytes + live_journal.as_ref().map_or(0, |journal| journal.bytes)
    } else {
        0
    };
    let staged = if live_database == receipt.database {
        receipt.journal.bytes
    } else {
        receipt.database.bytes + receipt.journal.bytes
    };
    if receipt.state == JournalRecoveryState::Applied && live_database != receipt.recovered {
        return Err(refuse(UNDO_REFUSED_CHANGED_SINCE_REPAIR));
    }
    require_room(UNDO_NEEDS_ROOM, recovery_dir, set_aside + staged + RESERVE)?;

    let was_applied = receipt.state == JournalRecoveryState::Applied;
    let mut set_aside_files = Unneeded::default();
    if was_applied {
        // Undo puts back the library as it was before the repair. Anything
        // saved since the repair (a scan, a rename, corrections) would leave
        // the library silently, so Undo is offered only while the library is
        // still exactly the repaired copy (checked above).
        let started_at = now_utc_string();
        let mut attempt = 0_u32;
        let set_aside_dir = loop {
            let candidate = recovery_dir.join(format!(
                "before-undo-{}-{}{}",
                started_at.replace([':', '-'], ""),
                std::process::id(),
                if attempt == 0 {
                    String::new()
                } else {
                    format!("-{attempt}")
                }
            ));
            use std::os::unix::fs::DirBuilderExt;
            match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => break candidate,
                Err(error)
                    if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 1000 =>
                {
                    attempt += 1;
                }
                Err(error) => {
                    return Err(refuse(format!(
                        "could not create {}: {error}. Nothing was changed.",
                        candidate.display()
                    )));
                }
            }
        };
        set_aside_files.files = vec![
            set_aside_dir.join(&file_name),
            set_aside_dir.join(&journal_name),
        ];
        set_aside_files.folder = Some(set_aside_dir.clone());
        let set_aside_database = copy_new(database_path, &set_aside_dir.join(&file_name))?;
        let set_aside_journal = live_journal
            .as_ref()
            .map(|_| copy_new(&journal_path, &set_aside_dir.join(&journal_name)))
            .transpose()?;
        sync_dir(&set_aside_dir)?;
        if set_aside_database != live_database || set_aside_journal != live_journal {
            return Err(refuse(CHANGED_MEANWHILE));
        }
        receipt.undo = Some(JournalRecoveryUndo {
            started_at,
            undone_at: None,
            set_aside_dir,
            changed_since_recovery: set_aside_database != receipt.recovered,
            set_aside_database,
            set_aside_journal,
            placed_database: None,
            replacement: None,
        });
    } else {
        // An undo that was cut off: the live database is either what it set
        // aside or already the preserved original. A journal with a live
        // header is the preserved one (checked above); any other holds nothing.
        let undo = receipt.undo.as_ref().ok_or_else(|| {
            refuse("the recovery receipt says an undo started but has no record of it")
        })?;
        let database_known =
            live_database == undo.set_aside_database || live_database == receipt.database;
        if !database_known {
            return Err(refuse(
                "the library is neither what the interrupted undo set aside nor the safety copy, \
                 so something else changed it. Nothing was changed.",
            ));
        }
    }

    let mut staged_files = Unneeded::default();
    let staged_journal = recovery_dir.join("undo-ready-journal");
    let staged_database = recovery_dir.join("undo-ready-database");
    let journal_missing = live_journal.as_ref() != Some(&receipt.journal);
    let database_missing = live_database != receipt.database;
    if journal_missing {
        stage(
            &original_journal,
            &staged_journal,
            &receipt.journal,
            &mut staged_files,
        )?;
    }
    if database_missing {
        stage(
            &original_database,
            &staged_database,
            &receipt.database,
            &mut staged_files,
        )?;
    }
    undo_reached(UndoStop::Staged, database_path)?;
    // Making them ready took a while: nobody may have come to the library.
    if live_stamps()? != before {
        return Err(refuse(CHANGED_MEANWHILE));
    }
    require_not_open(database_path)?;
    let placed = stamp(if database_missing {
        &staged_database
    } else {
        database_path
    })?;
    let applied_receipt = was_applied.then(|| JournalRecoveryReceipt {
        undo: None,
        ..receipt.clone()
    });
    let library_file = |path: &Path| {
        LibraryFile::at(path).map_err(|error| {
            refuse(format!(
                "could not inspect {}: {error}. Nothing was changed.",
                path.display()
            ))
        })
    };
    let live = library_file(database_path)?;
    let after = if database_missing {
        library_file(&staged_database)?
    } else {
        live.clone()
    };
    if let Some(undo) = receipt.undo.as_mut() {
        undo.placed_database = Some(placed.into());
        // Finishing an undo that was cut off: the first file is the one the
        // library was, not the one the cut-off undo may have put there.
        let before = undo.replacement.take().map_or(live, |step| step.before);
        undo.replacement = Some(Box::new(LibraryReplacement { before, after }));
    }
    receipt.state = JournalRecoveryState::Undoing;
    write_receipt(&receipt)?;
    if let Err(error) = require_not_open(database_path) {
        // Nothing is replaced yet, so the undo has not started after all.
        if let Some(applied) = applied_receipt
            && let Err(unwritten) = write_receipt(&applied)
        {
            set_aside_files.keep();
            return Err(unwritten);
        }
        return Err(error);
    }
    set_aside_files.keep();
    undo_reached(UndoStop::Recorded, database_path)?;
    if journal_missing {
        swap_in(&staged_journal, &journal_path)?;
    }
    undo_reached(UndoStop::JournalBack, database_path)?;
    if database_missing {
        swap_in(&staged_database, database_path)?;
    }
    undo_reached(UndoStop::BothBack, database_path)?;
    // A program that opened the library between those two steps has rolled
    // the journal back on the file that is gone now, and removed it.
    if !matches!(
        journal_state::rollback_journal_state(database_path)?,
        RollbackJournalState::LiveHeader { .. }
    ) && PlacedFile::from(stamp(database_path)?) == PlacedFile::from(placed)
    {
        stage(
            &original_journal,
            &staged_journal,
            &receipt.journal,
            &mut staged_files,
        )?;
        swap_in(&staged_journal, &journal_path)?;
    }
    if let Some(parent) = database_path.parent() {
        sync_dir(parent)?;
    }
    if hash_file(database_path)? != receipt.database || hash_file(&journal_path)? != receipt.journal
    {
        return Err(refuse(format!(
            "the library database and journal were put back but do not read back as the safety \
             copy. The safety copy is untouched in {}.",
            original_dir.display()
        )));
    }
    receipt.state = JournalRecoveryState::Undone;
    if let Some(undo) = receipt.undo.as_mut() {
        undo.undone_at = Some(now_utc_string());
    }
    write_receipt(&receipt)?;
    Ok(receipt)
}
