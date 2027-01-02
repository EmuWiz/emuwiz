//! Whether a game file's data can be had right now, answered within a fixed
//! time. The Rust form of `tools/remote_source_probe/probe.py`.
//!
//! A remote-backed file (debrid, Usenet, WebDAV, an archive mounted over one
//! of them) can still be listed after its data has gone: `stat` answers and
//! the first read hangs for half a minute or more. A read that hangs inside a
//! FUSE mount cannot be interrupted from within the program doing it, so the
//! look and the read happen in a child process that is stopped at the
//! deadline. The caller never touches the file itself.
//!
//! The probe is deliberately tiny: one `stat` and at most
//! [`PROBE_READ_BYTES`] from the start of the file. Only the start is read,
//! because a read further in from a compressed archive member would make the
//! mount fetch everything before it. It is never a bulk read.

mod watch;

pub use watch::{Held, Permit, Refused, StorageWatch};

/// Held while a file is read on a thread that may wait, from before the first
/// byte to the last (see [`turn_to_read`]).
#[must_use]
#[derive(Debug)]
pub struct ReadingTurn(#[allow(dead_code)] Option<crate::identity_source::mounted_reads::Turn>);

/// For how long something has been waiting in [`turn_to_read`] or in one of the
/// checks that take their turn themselves.
pub fn waiting_for_a_turn() -> Option<std::time::Duration> {
    crate::identity_source::mounted_reads::waiting_for()
}

/// What waits now reads without its turn.
pub fn wait_no_longer() {
    crate::identity_source::mounted_reads::wait_no_longer();
}

/// The turn to read `path` when it is shown by an archive of which one file is
/// read at a time; nothing to wait for anywhere else. The error is for the
/// person: what a read without the turn does not find says nothing.
pub fn turn_to_read(path: &Path) -> Result<ReadingTurn, &'static str> {
    crate::identity_source::mounted_reads::turn_for_a_short_read(path)
        .map(ReadingTurn)
        .map_err(|_| crate::identity_source::mounted_reads::NOT_NOW)
}

use crate::save_library::storage::{Mounts, Place, Storage};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// First argument that makes an EmuWiz executable the probe's reader.
pub const HELPER_ARGUMENT: &str = "--emuwiz-internal-source-probe-v1";
/// The most one probe ever reads from the file.
pub const PROBE_READ_BYTES: usize = 4096;
const ANSWER: &str = "EMUWIZ-SOURCE-PROBE ";
/// The whole probe ends by this, whatever the storage does.
const DEADLINE: Duration = Duration::from_secs(4);
/// An answer slower than this is usable but worth saying so.
const SLOW_AFTER: Duration = Duration::from_millis(1500);
/// How long a stopped reader is waited for before it is set aside.
const GRACE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(10);
const MAX_ANSWER: u64 = 1024;
/// With this many readers on one mount not yet ended (running, or stopped
/// and not let go by the kernel), no more are started on that mount.
pub const MAX_PER_MOUNT: usize = 3;
/// With this many readers set aside on all mounts together, a mount that
/// has stuck readers of its own gets no more; one that has none is still
/// checked.
pub const MAX_ALIVE: usize = 12;
/// The mode word that makes the reader hand over a file's content.
const READ_MODE: &str = "read-bytes";
/// The most a bounded read is ever asked for.
pub const MAX_READ_BYTES: usize = 32 * 1024 * 1024;
/// A bounded read's deadline grows from the probe's by one second per this
/// many bytes asked for...
const READ_BYTES_PER_SECOND: f64 = 1024.0 * 1024.0;
/// ...and never past this.
const READ_CEILING: Duration = Duration::from_secs(20);
/// Room in the parent for the reader's own lines around the content.
const READ_SLACK: usize = 4096;
/// The mode words for the reader's other bounded questions.
const STAT_MODE: &str = "stat";
const LIST_MODE: &str = "list";
const LINK_MODE: &str = "read-link";
const PREFIX_MODE: &str = "read-prefix";
/// The most names a bounded listing is ever asked for.
pub const MAX_LIST_NAMES: usize = 65_536;
/// Room in the parent for one listed name, on average.
const LIST_BYTES_PER_NAME: usize = 256;
/// The longest link target handed over.
const MAX_LINK_BYTES: usize = 4096;
/// The most a bounded read of a file's start is ever asked for.
pub const MAX_PREFIX_BYTES: usize = 1024 * 1024;
/// A mount that did not answer is not asked again by anything automatic
/// for this long, and for as long after it as any reader on it has not
/// ended. A person's Recheck asks at once.
const STALL_HOLD: Duration = Duration::from_secs(15);
const JOB_MODE: &str = "job";
/// A job's answer is small: a checksum, a yes or no, a sentence.
const MAX_JOB_ANSWER: usize = 64 * 1024;
/// A job over a whole file is given a second for every this many bytes the
/// file is listed with, on top of the base deadline, up to the ceiling.
const JOB_BYTES_PER_SECOND: f64 = 512.0 * 1024.0;
const JOB_CEILING: Duration = Duration::from_secs(30 * 60);
/// The program a live probe runs: the running image itself, whatever has
/// since been put at the path it was started from.
const RUNNING_IMAGE: &str = "/proc/self/exe";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Availability {
    /// The data answered promptly.
    Available,
    /// The data answered, but slowly: playable, expect waits.
    Slow,
    /// The file is listed but reading it failed, or the reader could not
    /// say anything usable. Not proof that the file is missing or damaged.
    Unavailable,
    /// The storage did not answer in time. Never proof of anything about
    /// the file: it is asked again ([`crate::storage_state`]).
    TimedOut,
    /// The storage or collection the file is on is not there: the folder
    /// holding it is gone or empty (an unmounted collection leaves an empty
    /// mount point), or the mount stopped answering (ENOTCONN, ENODEV).
    Offline,
    /// The storage answered and refused EmuWiz access to the file.
    Denied,
    /// The folder holding the file answered with its other contents, and
    /// the file is not among them.
    Missing,
    /// The file is still listed but its data is not delivered: the mark of
    /// remote content that has aged out and has to be fetched again.
    AgedOut,
    /// Not looked at: earlier readers on the same storage have not ended,
    /// which a storage that answers never causes. Not playable either.
    NotChecked,
}

impl Availability {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::Slow => "Available, slow",
            Self::Unavailable => "Unavailable",
            Self::TimedOut => "Did not answer in time",
            Self::Offline => "Storage not connected",
            Self::Denied => "Access refused",
            Self::Missing => "File not there",
            Self::AgedOut => "Listed, not delivering",
            Self::NotChecked => "Not checked",
        }
    }

    /// Whether a game may be started from this source now.
    pub fn playable(self) -> bool {
        matches!(self, Self::Available | Self::Slow)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub availability: Availability,
    /// Where the mount table says the file is kept.
    pub storage: Storage,
    pub elapsed: Duration,
    /// Bytes of the file the probe read: never above [`PROBE_READ_BYTES`].
    pub bytes_read: u64,
    /// False when a stopped reader had not ended yet. It is then reaped by a
    /// thread of its own as soon as the kernel lets it go.
    pub reader_ended: bool,
    /// One plain sentence saying what was seen.
    pub detail: String,
}

/// The detail of a read refused because the file was replaced after it was
/// listed, or changed while it was read.
pub const CHANGED_WHILE_READ: &str =
    "The file changed while it was being read. Nothing of it was used.";

impl ReadRefusal {
    /// The file was replaced after it was listed, or changed while it was
    /// read: what was read is not the file, and nothing was handed over.
    pub fn changed_while_read(&self) -> bool {
        matches!(self, Self::Storage(refused) if refused.detail == CHANGED_WHILE_READ)
    }
}

/// The detail of a probe that could not start a reader at all. The game is
/// then tried as it was before the check existed, so the availability
/// reads as available: this says it was not looked at.
const NO_READER: &str = "Not probed: the check could not be started.";

impl ProbeResult {
    /// Nothing was asked of the storage because no reader could be
    /// started. The availability is then not an answer from the storage,
    /// and must not be shown as one.
    pub fn reader_not_started(&self) -> bool {
        self.detail == NO_READER
    }
}

/// How readers are started and stopped. Production runs this executable
/// again; tests run stand-ins.
#[derive(Clone)]
pub struct SourceProber {
    pub program: PathBuf,
    /// Arguments before the file.
    pub leading: Vec<OsString>,
    pub environment: Vec<(OsString, OsString)>,
    pub deadline: Duration,
    pub slow_after: Duration,
    grace: Duration,
    /// Stops a reader at the deadline.
    stop: fn(&mut Child),
    ledger: Arc<Ledger>,
}

/// Kills the reader and everything it started.
fn stop_reader(child: &mut Child) {
    let _ = child.kill();
    // SAFETY: the child's own group (`process_group(0)` when started), and
    // the child is not reaped yet, so the id is still its own.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
}

/// Readers started and not yet ended, per mount (its mount-table id; `None`
/// for a path on no listed non-local mount). One for the whole process, so
/// every prober counts against the same caps.
/// One reader inside this process: its mount, when it is overdue, and
/// whether it has been counted as overdue.
type Watched = (Option<u64>, Instant, bool);

#[derive(Debug, Default)]
struct Ledger {
    mounts: Mutex<HashMap<Option<u64>, Count>>,
    /// The last thing each mount did when asked: answered, or not.
    health: Mutex<HashMap<Option<u64>, Health>>,
    /// Readers inside this process, by permit: their mount and when each
    /// is overdue.
    watched: Mutex<HashMap<u64, Watched>>,
    next_permit: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Clone)]
enum Health {
    Answering(Instant),
    Stalled { since: Instant, detail: String },
}

/// What is remembered of a mount, read without asking it anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountState {
    /// This computer's own disks: never asked, never remembered.
    Local,
    /// Nothing is remembered: it has not been asked, or not lately.
    Unknown,
    /// It answered a bounded question this long ago.
    Answering { age: Duration },
    /// It did not answer in time, and has not been asked since. `readers`
    /// started on it have not ended.
    Stalled { detail: String, readers: usize },
}

impl MountState {
    pub fn stalled(&self) -> bool {
        matches!(self, Self::Stalled { .. })
    }
}

/// One mount's readers: all not yet ended, and of those the ones set aside
/// because they would not end at their deadline.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Count {
    alive: usize,
    stuck: usize,
}

static LEDGER: LazyLock<Arc<Ledger>> = LazyLock::new(Arc::default);

/// One reader counted in the ledger until this is dropped.
#[derive(Debug)]
struct Slot {
    ledger: Arc<Ledger>,
    mount: Option<u64>,
    stuck: bool,
}

/// Why a reader was not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Full {
    /// Readers on this mount not yet ended, and of those set aside.
    here: Count,
    /// Readers set aside on every mount.
    stuck_everywhere: usize,
}

impl Ledger {
    /// Counts one more reader on `mount`, in the same step as the check, or
    /// refuses. A mount never has more than [`MAX_PER_MOUNT`] readers. The
    /// whole process holds back once [`MAX_ALIVE`] readers are set aside,
    /// but only on mounts that have stuck readers of their own: storage
    /// that has not hung is always checked.
    fn reserve(self: &Arc<Self>, mount: Option<u64>) -> Result<Slot, Full> {
        let mut mounts = self.mounts.lock().unwrap_or_else(PoisonError::into_inner);
        let here = mounts.get(&mount).copied().unwrap_or_default();
        let stuck_everywhere: usize = mounts.values().map(|count| count.stuck).sum();
        if here.alive >= MAX_PER_MOUNT || (here.stuck > 0 && stuck_everywhere >= MAX_ALIVE) {
            return Err(Full {
                here,
                stuck_everywhere,
            });
        }
        mounts.entry(mount).or_default().alive += 1;
        Ok(Slot {
            ledger: Arc::clone(self),
            mount,
            stuck: false,
        })
    }

    fn total(&self) -> usize {
        let mounts = self.mounts.lock().unwrap_or_else(PoisonError::into_inner);
        mounts.values().map(|count| count.alive).sum()
    }
}

impl Slot {
    /// Its reader would not end at its deadline.
    fn set_stuck(&mut self) {
        if !self.stuck {
            self.stuck = true;
            let mut mounts = self
                .ledger
                .mounts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            mounts.entry(self.mount).or_default().stuck += 1;
        }
    }
}

impl Ledger {
    fn on(&self, mount: Option<u64>) -> usize {
        let mounts = self.mounts.lock().unwrap_or_else(PoisonError::into_inner);
        mounts.get(&mount).map_or(0, |count| count.alive)
    }

    /// A bounded question on `mount` ended in time, or did not.
    fn record(&self, mount: Option<u64>, answered: bool, detail: &str) {
        let mut health = self.health.lock().unwrap_or_else(PoisonError::into_inner);
        if answered {
            // The mount demonstrably answers. Readers it still holds stay
            // counted against it until they end.
            health.insert(mount, Health::Answering(Instant::now()));
        } else {
            health.insert(
                mount,
                Health::Stalled {
                    since: Instant::now(),
                    detail: detail.into(),
                },
            );
        }
    }

    /// What is remembered of `mount`. A reader inside this process that is
    /// overdue marks its mount as not answering here, when it is looked at.
    fn state(&self, mount: Option<u64>) -> MountState {
        let now = Instant::now();
        // Said once per overdue reader: a later answer from the mount is
        // not taken back by a reader that is still held.
        let mut overdue = false;
        for (on, due, reported) in self
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values_mut()
        {
            if *on == mount && *due <= now && !*reported {
                *reported = true;
                overdue = true;
            }
        }
        let mut health = self.health.lock().unwrap_or_else(PoisonError::into_inner);
        if overdue {
            health.insert(
                mount,
                Health::Stalled {
                    since: now,
                    detail: "A background read of this storage has not finished.".into(),
                },
            );
        }
        let readers = self.on(mount);
        match health.get(&mount) {
            None => MountState::Unknown,
            Some(Health::Answering(at)) => MountState::Answering { age: at.elapsed() },
            Some(Health::Stalled { since, .. })
                if readers == 0 && since.elapsed() >= STALL_HOLD =>
            {
                health.remove(&mount);
                MountState::Unknown
            }
            Some(Health::Stalled { detail, .. }) => MountState::Stalled {
                detail: detail.clone(),
                readers,
            },
        }
    }

    fn forget(&self, mount: Option<u64>) {
        self.health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&mount);
    }
}

/// The facts of one name, as a bounded `stat` saw them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileFacts {
    pub kind: FileKind,
    pub size: u64,
    /// Seconds and nanoseconds since the epoch, when the storage says.
    pub modified: Option<(i64, u32)>,
    /// When the file's content or attributes last changed (ctime), which a
    /// tool cannot set back the way it can the modification time.
    pub changed: Option<(i64, u32)>,
    pub inode: u64,
    pub device: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileKind {
    File,
    Folder,
    /// Only a no-follow look reports a link as itself.
    Link,
    Other,
}

impl FileFacts {
    pub fn is_file(&self) -> bool {
        self.kind == FileKind::File
    }

    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Folder
    }

    pub fn is_symlink(&self) -> bool {
        self.kind == FileKind::Link
    }

    pub fn modified_time(&self) -> Option<std::time::SystemTime> {
        let (seconds, nanos) = self.modified?;
        let since = Duration::new(seconds.unsigned_abs(), nanos);
        if seconds >= 0 {
            std::time::UNIX_EPOCH.checked_add(since)
        } else {
            std::time::UNIX_EPOCH.checked_sub(since)
        }
    }

    /// What a remembered answer about the file's content is held against:
    /// a file whose evidence is unchanged is not read again. Size,
    /// modification time and change time everywhere; inode and device too
    /// on this computer's own disks (a FUSE mount may hand out a new inode
    /// number for an unchanged file). Storage that makes its change time up
    /// from the modification time cannot show a same-length rewrite with
    /// the modification time put back.
    pub fn change_evidence(&self, storage: Storage) -> ChangeEvidence {
        let stable = storage == Storage::Local;
        ChangeEvidence {
            size: self.size,
            modified: self.modified,
            changed: self.changed,
            inode: stable.then_some((self.inode, self.device)),
        }
    }

    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        let kind = metadata.file_type();
        Self {
            kind: if kind.is_symlink() {
                FileKind::Link
            } else if kind.is_dir() {
                FileKind::Folder
            } else if kind.is_file() {
                FileKind::File
            } else {
                FileKind::Other
            },
            size: metadata.len(),
            modified: Some((metadata.mtime(), metadata.mtime_nsec() as u32)),
            changed: Some((metadata.ctime(), metadata.ctime_nsec() as u32)),
            inode: metadata.ino(),
            device: metadata.dev(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChangeEvidence {
    pub size: u64,
    pub modified: Option<(i64, u32)>,
    pub changed: Option<(i64, u32)>,
    pub inode: Option<(u64, u64)>,
}

/// The answer to one bounded question of the storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bounded<T> {
    Answered(T),
    /// The storage answered: the name is not there.
    Absent,
    /// The storage answered with an error, or with something that is not
    /// what was asked for (a folder for a file, a file for a folder).
    Unreadable(String),
    /// No answer by the deadline. The mount is remembered as not answering.
    Stalled,
    /// Not asked: earlier readers on this storage have not ended.
    BudgetSpent,
    /// Not asked: the reader could not be started.
    NotStarted,
}

impl<T> Bounded<T> {
    pub fn answered(self) -> Option<T> {
        match self {
            Self::Answered(value) => Some(value),
            _ => None,
        }
    }

    pub fn map<U>(self, with: impl FnOnce(T) -> U) -> Bounded<U> {
        match self {
            Self::Answered(value) => Bounded::Answered(with(value)),
            Self::Absent => Bounded::Absent,
            Self::Unreadable(detail) => Bounded::Unreadable(detail),
            Self::Stalled => Bounded::Stalled,
            Self::BudgetSpent => Bounded::BudgetSpent,
            Self::NotStarted => Bounded::NotStarted,
        }
    }

    /// One plain sentence for a card, when nothing was answered.
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Answered(_) => None,
            Self::Absent => Some("The file is not there."),
            Self::Unreadable(_) => Some("The storage could not be read."),
            Self::Stalled => Some("The storage did not answer in time."),
            Self::BudgetSpent => Some(
                "Not checked: earlier checks of this storage have not ended, and no more are started until they do.",
            ),
            Self::NotStarted => Some("Not checked: the check could not be started."),
        }
    }
}

/// The names in a folder, and whether there were more than were asked for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Listing {
    pub names: Vec<OsString>,
    pub truncated: bool,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut mounts = self
            .ledger
            .mounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = mounts.get_mut(&self.mount) {
            count.alive = count.alive.saturating_sub(1);
            if self.stuck {
                count.stuck = count.stuck.saturating_sub(1);
            }
            if count.alive == 0 {
                mounts.remove(&self.mount);
            }
        }
    }
}

/// What a refusal says: true for whichever cap was met.
fn refusal_detail(full: Full) -> String {
    if full.here.alive >= MAX_PER_MOUNT {
        format!(
            "Not checked: {} earlier checks of this storage have not ended.",
            full.here.alive
        )
    } else {
        format!(
            "Not checked: {} earlier checks of this storage, and {} of all storage, have not ended.",
            full.here.stuck, full.stuck_everywhere
        )
    }
}

impl SourceProber {
    pub fn new(program: PathBuf, leading: Vec<OsString>) -> Self {
        Self {
            program,
            leading,
            environment: Vec::new(),
            deadline: DEADLINE,
            slow_after: SLOW_AFTER,
            grace: GRACE,
            stop: stop_reader,
            ledger: Arc::clone(&LEDGER),
        }
    }

    /// Runs the running image again (through `/proc/self/exe`, so a binary
    /// replaced or rolled back on disk mid-session is never what starts).
    pub fn live() -> Self {
        Self::new(RUNNING_IMAGE.into(), vec![HELPER_ARGUMENT.into()])
    }

    /// Counts this prober's readers apart from the rest of the process, so
    /// tests running side by side never meet each other's caps.
    pub fn with_own_ledger(mut self) -> Self {
        self.ledger = Arc::default();
        self
    }

    /// Leaves a stopped reader running, as the kernel does with one a hung
    /// FUSE server holds: for tests of readers that will not end. `grace`
    /// is how long each is then waited for before it is set aside.
    pub fn with_readers_the_kernel_keeps(mut self, grace: Duration) -> Self {
        self.stop = |_| {};
        self.grace = grace;
        self
    }

    /// Readers started and not yet ended, on every mount, counted in this
    /// prober's ledger (the whole process's, unless it has its own).
    pub fn stuck(&self) -> usize {
        self.ledger.total()
    }

    /// Readers not yet ended in each budget (a mount's, or a folder's
    /// when the mount table cannot place it): for tests that hold every
    /// budget to its own limit.
    #[cfg(test)]
    pub(crate) fn readers_per_budget(&self) -> Vec<usize> {
        let mounts = self
            .ledger
            .mounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        mounts.values().map(|count| count.alive).collect()
    }

    /// Probes `path` unless the mount table says it is on this machine's own
    /// disks, where the ordinary file checks already answer at once. Reads
    /// the mount table only to decide; blocks no longer than the deadline
    /// and a short grace.
    pub fn probe(&self, path: &Path) -> ProbeResult {
        let place = Mounts::live().place(path);
        let storage = place.storage;
        if storage == Storage::Local {
            return ProbeResult {
                availability: Availability::Available,
                storage,
                elapsed: Duration::ZERO,
                bytes_read: 0,
                reader_ended: true,
                detail: "On this computer's own disks; not probed.".into(),
            };
        }
        self.probe_on(path, storage, place.mount_id)
    }

    /// Probes `path` whatever its storage, which is only reported. Its
    /// readers count against the mount the mount table puts it on.
    pub fn probe_as(&self, path: &Path, storage: Storage) -> ProbeResult {
        self.probe_on(path, storage, Mounts::live().place(path).mount_id)
    }

    fn probe_on(&self, path: &Path, storage: Storage, mount: Option<u64>) -> ProbeResult {
        let started = Instant::now();
        let result = |availability, bytes_read, reader_ended, detail: &str| ProbeResult {
            availability,
            storage,
            elapsed: started.elapsed(),
            bytes_read,
            reader_ended,
            detail: detail.into(),
        };
        let run = match self.run_reader(
            &[],
            path,
            mount,
            self.deadline,
            MAX_ANSWER as usize,
            Sizing::Fixed,
        ) {
            Started::Ran(run) => run,
            Started::Refused(detail) => {
                return result(Availability::NotChecked, 0, true, detail.as_str());
            }
            // Still reachable with `/proc/self/exe`: no process to spare
            // (EAGAIN, ENOMEM), no /proc, or EmuWiz ending while it forks.
            // None of that says anything about the storage, and holding a
            // game back for it would refuse every remote game at once, so
            // the game is tried as it was before this check existed. Only a
            // wait is at stake: nothing of the game is written by Play.
            Started::NoReader => {
                return result(Availability::Available, 0, true, NO_READER);
            }
        };
        let said = said(&run.output);
        let (availability, bytes_read, detail) = classify(&said, run.finished, run.elapsed, self);
        ProbeResult {
            availability,
            storage,
            elapsed: run.elapsed,
            bytes_read,
            reader_ended: run.reader_ended,
            detail: detail.into(),
        }
    }

    /// The content of `path`, all of it and at most `max_bytes`, or why
    /// not. A file on this computer's own disks is read here, as [`probe`]
    /// leaves it alone. Anything else is read by the same child reader as a
    /// probe, against the same per-mount budget, and stopped at a deadline
    /// that grows with `max_bytes` up to a fixed ceiling. A file larger than
    /// `max_bytes` is refused, never cut short.
    ///
    /// [`probe`]: Self::probe
    pub fn read_bounded(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, ReadRefusal> {
        let place = Mounts::live().place(path);
        if place.reads_in_place() {
            return read_local(path, max_bytes).map(|(bytes, _)| bytes);
        }
        self.read_on(path, max_bytes, place.storage, place.mount_id)
    }

    /// The whole of `path`, at most `max` bytes, with the proof of what
    /// was read: the file is opened once (by the child reader unless it is
    /// on this computer's own disks, against the same budget and deadline
    /// as [`read_bounded`](Self::read_bounded)), its state is taken from
    /// that descriptor before and after the read, and the bytes are handed
    /// over only when both agree and the bytes are all of the file. A file
    /// replaced after it was listed, rewritten while it was read (also to
    /// the same length) or cut short is refused
    /// ([`ReadRefusal::changed_while_read`] for the first two), never
    /// handed over as the file. The state returned is what the bytes were
    /// read from: compare it with a later one to know the file is the same.
    pub fn read_whole(&self, path: &Path, max: usize) -> Result<(Vec<u8>, FileState), ReadRefusal> {
        let place = Mounts::live().place(path);
        if place.reads_in_place() {
            return read_local(path, max);
        }
        self.read_whole_on(path, max, place.storage, place.mount_id)
    }

    /// [`read_whole`](Self::read_whole) as if `path` were kept on `storage`.
    pub fn read_whole_as(
        &self,
        path: &Path,
        max: usize,
        storage: Storage,
    ) -> Result<(Vec<u8>, FileState), ReadRefusal> {
        if storage == Storage::Local {
            return read_local(path, max);
        }
        self.read_whole_on(path, max, storage, Mounts::live().place(path).mount_id)
    }

    fn read_whole_on(
        &self,
        path: &Path,
        max: usize,
        storage: Storage,
        mount: Option<u64>,
    ) -> Result<(Vec<u8>, FileState), ReadRefusal> {
        let (bytes, state) = self.read_state_on(path, max, storage, mount)?;
        // A reader that did not say what it read from proved nothing.
        let state = state.ok_or_else(|| {
            ReadRefusal::Storage(ProbeResult {
                availability: Availability::Unavailable,
                storage,
                elapsed: Duration::ZERO,
                bytes_read: 0,
                reader_ended: true,
                detail: "The file could not be read in full.".into(),
            })
        })?;
        Ok((bytes, state))
    }

    /// A bounded read of `path` as if it were kept on `storage`: the read
    /// twin of [`probe_as`](Self::probe_as). Anything but local storage is
    /// read by the child reader, against the same per-mount budget as every
    /// probe and read. For callers that already know the storage, and tests.
    pub fn read_as(
        &self,
        path: &Path,
        max_bytes: usize,
        storage: Storage,
    ) -> Result<Vec<u8>, ReadRefusal> {
        if storage == Storage::Local {
            return read_local(path, max_bytes).map(|(bytes, _)| bytes);
        }
        self.read_on(
            path,
            max_bytes,
            storage,
            Mounts::live().place(path).mount_id,
        )
    }

    /// The deadline for a bounded read of up to `max_bytes`.
    pub fn read_deadline(&self, max_bytes: usize) -> Duration {
        (self.deadline + Duration::from_secs_f64(max_bytes as f64 / READ_BYTES_PER_SECOND))
            .min(READ_CEILING)
    }

    fn read_on(
        &self,
        path: &Path,
        max_bytes: usize,
        storage: Storage,
        mount: Option<u64>,
    ) -> Result<Vec<u8>, ReadRefusal> {
        self.read_state_on(path, max_bytes, storage, mount)
            .map(|(bytes, _)| bytes)
    }

    fn read_state_on(
        &self,
        path: &Path,
        max_bytes: usize,
        storage: Storage,
        mount: Option<u64>,
    ) -> Result<(Vec<u8>, Option<FileState>), ReadRefusal> {
        let started = Instant::now();
        let refuse = |availability, reader_ended, detail: &str| {
            ReadRefusal::Storage(ProbeResult {
                availability,
                storage,
                elapsed: started.elapsed(),
                bytes_read: 0,
                reader_ended,
                detail: detail.into(),
            })
        };
        if max_bytes > MAX_READ_BYTES {
            return Err(ReadRefusal::TooLarge {
                size: max_bytes as u64,
                max: MAX_READ_BYTES,
            });
        }
        let mode = [OsString::from(READ_MODE), max_bytes.to_string().into()];
        let run = match self.run_reader(
            &mode,
            path,
            mount,
            self.read_deadline(max_bytes),
            max_bytes + READ_SLACK,
            Sizing::Read(max_bytes),
        ) {
            Started::Ran(run) => run,
            Started::Refused(detail) => {
                return Err(refuse(Availability::NotChecked, true, detail.as_str()));
            }
            // Unlike a probe, nothing can be handed over without a reader.
            Started::NoReader => {
                return Err(refuse(
                    Availability::Unavailable,
                    true,
                    "Not read: the reader could not be started.",
                ));
            }
        };
        if run.overflowed {
            return Err(refuse(
                Availability::Unavailable,
                run.reader_ended,
                "The reader handed over more than was asked for.",
            ));
        }
        let (head, content) = split_content(&run.output);
        let said = said(head);
        if !run.finished {
            return Err(if said.listed {
                refuse(
                    Availability::AgedOut,
                    run.reader_ended,
                    "The file is listed, but its data did not arrive in time.",
                )
            } else {
                refuse(
                    Availability::TimedOut,
                    run.reader_ended,
                    "The storage did not answer in time.",
                )
            });
        }
        if let Some(size) = said.too_large {
            return Err(ReadRefusal::TooLarge {
                size,
                max: max_bytes,
            });
        }
        // Less (or more) than the file is listed at is never handed over
        // as the file.
        let delivered = said
            .short
            .or_else(|| content.map(|bytes| bytes.len() as u64));
        if let (Some(listed), Some(delivered)) = (said.size, delivered)
            && listed != delivered
        {
            return Err(refuse(
                Availability::AgedOut,
                true,
                &format!(
                    "The file is listed at {listed} bytes, but the storage delivered {delivered}."
                ),
            ));
        }
        if said.short.is_some() {
            return Err(refuse(
                Availability::AgedOut,
                true,
                "The storage delivered less of the file than it lists.",
            ));
        }
        if said.changed {
            return Err(refuse(Availability::Unavailable, true, CHANGED_WHILE_READ));
        }
        // What the reader read from must be what it read: all of it.
        if let (Some(state), Some(bytes)) = (said.state, content)
            && state.len != bytes.len() as u64
        {
            return Err(refuse(
                Availability::Unavailable,
                true,
                "The file could not be read in full.",
            ));
        }
        match content {
            Some(bytes) if bytes.len() <= max_bytes => Ok((bytes.to_vec(), said.state)),
            Some(bytes) => Err(ReadRefusal::TooLarge {
                size: bytes.len() as u64,
                max: max_bytes,
            }),
            None if said.absent && said.collection_gone => Err(refuse(
                Availability::Offline,
                true,
                "The folder that holds the file is gone or empty: its drive or collection is not connected.",
            )),
            None if said.absent => Err(refuse(
                Availability::Missing,
                true,
                "The file is not there.",
            )),
            None if said.folder => Err(refuse(
                Availability::Unavailable,
                true,
                "That is a folder, not a file.",
            )),
            None => Err(refuse(
                Availability::Unavailable,
                true,
                "The file could not be read in full.",
            )),
        }
    }

    /// What is remembered of the mount `path` is on, without asking it
    /// anything and without starting a reader. Reads the mount table.
    pub fn mount_state(&self, path: &Path) -> MountState {
        self.mount_state_at(&Mounts::live().place(path))
    }

    /// The same, for a place already looked up.
    pub fn mount_state_at(&self, place: &Place) -> MountState {
        if place.reads_in_place() {
            return MountState::Local;
        }
        self.ledger.state(place.mount_id)
    }

    /// Recheck: forgets that the mount `place` is on did not answer, so the
    /// next question is asked. Readers it still holds stay counted.
    pub fn forget_mount_at(&self, place: &Place) {
        self.ledger.forget(place.mount_id);
    }

    /// Lets a reader inside this process (a worker thread reading through
    /// the mount at `place`) count against the same budget as the child
    /// readers, until the returned permit is dropped. A reader not finished
    /// `overdue_after` from now marks its mount as not answering. Refused,
    /// with how many readers there are, when the budget is spent.
    pub fn permit_at(&self, place: &Place, overdue_after: Duration) -> Result<Permit, usize> {
        if place.reads_in_place() {
            return Ok(Permit::local());
        }
        let slot = self
            .ledger
            .reserve(place.mount_id)
            .map_err(|full| full.here.alive)?;
        let id = self
            .ledger
            .next_permit
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.ledger
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, (place.mount_id, Instant::now() + overdue_after, false));
        Ok(Permit::counted(slot, id))
    }

    /// A no-follow `stat` of `path` (`follow`: of what it leads to), or why
    /// not. On this computer's own disks it is looked at here; anywhere
    /// else by the child reader, against the same budget and deadline as a
    /// probe. Never reads the file.
    pub fn stat_bounded(&self, path: &Path, follow: bool) -> Bounded<FileFacts> {
        let place = Mounts::live().place(path);
        if place.absent && !place.through_link {
            // The walk to it has just looked on this computer's own disk and
            // found a name not there: no reader to ask (in a test binary or
            // with the readers' cap reached, asking would turn a folder that
            // was simply never made into "no answer"). Not when a link led
            // there: a no-follow look must still see the link itself, and a
            // link to nowhere may be storage that is not connected.
            return Bounded::Absent;
        }
        self.stat_at(path, follow, &place)
    }

    /// The file's facts, looked at directly by the calling thread (for a disk
    /// that can be asleep, a thread of its own, not the window's).
    pub(super) fn stat_here(path: &Path, follow: bool) -> Bounded<FileFacts> {
        let metadata = if follow {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        };
        match metadata {
            Ok(metadata) => Bounded::Answered(FileFacts::of(&metadata)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Bounded::Absent,
            Err(error) => Bounded::Unreadable(error.kind().to_string()),
        }
    }

    pub fn stat_at(&self, path: &Path, follow: bool, place: &Place) -> Bounded<FileFacts> {
        if place.reads_in_place() {
            return Self::stat_here(path, follow);
        }
        let mode = [
            OsString::from(STAT_MODE),
            if follow { "follow" } else { "no-follow" }.into(),
        ];
        match self.ask(&mode, path, place, self.deadline, MAX_ANSWER as usize, None) {
            Bounded::Answered((said, _)) => match said.facts {
                Some(facts) => Bounded::Answered(facts),
                None => Bounded::Unreadable("The storage could not be read.".into()),
            },
            other => other.map(|_| unreachable!()),
        }
    }

    /// The names in the folder `path`, at most `max_names` of them (and
    /// whether there were more), names only. Bounded as [`stat_bounded`].
    ///
    /// [`stat_bounded`]: Self::stat_bounded
    pub fn list_bounded(&self, path: &Path, max_names: usize) -> Bounded<Listing> {
        let place = Mounts::live().place(path);
        if place.absent && !place.through_link {
            // As in `stat_bounded`: found not there on this computer's own disk.
            return Bounded::Absent;
        }
        self.list_at(path, max_names, &place)
    }

    pub fn list_at(&self, path: &Path, max_names: usize, place: &Place) -> Bounded<Listing> {
        let max_names = max_names.min(MAX_LIST_NAMES);
        if place.reads_in_place() {
            let entries = match std::fs::read_dir(path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Bounded::Absent,
                Err(error) => return Bounded::Unreadable(error.kind().to_string()),
            };
            let mut listing = Listing::default();
            for entry in entries {
                let Ok(entry) = entry else {
                    return Bounded::Unreadable("The folder could not be listed.".into());
                };
                if listing.names.len() == max_names {
                    listing.truncated = true;
                    break;
                }
                listing.names.push(entry.file_name());
            }
            return Bounded::Answered(listing);
        }
        let mode = [OsString::from(LIST_MODE), max_names.to_string().into()];
        let cap = max_names * LIST_BYTES_PER_NAME + READ_SLACK;
        match self.ask(&mode, path, place, self.read_deadline(cap), cap, None) {
            Bounded::Answered((said, Some(bytes))) => {
                use std::os::unix::ffi::OsStringExt;
                Bounded::Answered(Listing {
                    names: bytes
                        .split(|byte| *byte == 0)
                        .filter(|name| !name.is_empty())
                        .map(|name| OsString::from_vec(name.to_vec()))
                        .collect(),
                    truncated: said.more,
                })
            }
            Bounded::Answered((said, None)) if said.not_that => {
                Bounded::Unreadable("That is not a folder.".into())
            }
            Bounded::Answered(_) => Bounded::Unreadable("The folder could not be listed.".into()),
            other => other.map(|_| unreachable!()),
        }
    }

    /// Where the link `path` points. Read here only when the link's own
    /// folder is on this computer's own disks; anywhere else by the child
    /// reader, bounded as [`stat_bounded`].
    ///
    /// [`stat_bounded`]: Self::stat_bounded
    pub fn read_link_bounded(&self, path: &Path) -> Bounded<PathBuf> {
        let parent = path.parent().unwrap_or(Path::new("/"));
        let place = Mounts::live().place(parent);
        if place.absent && !place.through_link {
            // Its folder was found not there on this computer's own disk, so
            // the link is not there either (as in `stat_bounded`).
            return Bounded::Absent;
        }
        self.read_link_at(path, &place)
    }

    /// `place`: where the link's own folder is kept.
    pub fn read_link_at(&self, path: &Path, place: &Place) -> Bounded<PathBuf> {
        if place.reads_in_place() {
            return match std::fs::read_link(path) {
                Ok(target) => Bounded::Answered(target),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Bounded::Absent,
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                    Bounded::Unreadable("That is not a link.".into())
                }
                Err(error) => Bounded::Unreadable(error.kind().to_string()),
            };
        }
        let mode = [OsString::from(LINK_MODE)];
        let cap = MAX_LINK_BYTES + READ_SLACK;
        match self.ask(&mode, path, place, self.deadline, cap, None) {
            Bounded::Answered((_, Some(bytes))) => {
                use std::os::unix::ffi::OsStringExt;
                Bounded::Answered(PathBuf::from(OsString::from_vec(bytes)))
            }
            Bounded::Answered((said, None)) if said.not_that => {
                Bounded::Unreadable("That is not a link.".into())
            }
            Bounded::Answered(_) => Bounded::Unreadable("The link could not be read.".into()),
            other => other.map(|_| unreachable!()),
        }
    }

    /// The first `bytes` of the file `path` (fewer when it is shorter), for
    /// headers of files too large to hand over whole. At most
    /// [`MAX_PREFIX_BYTES`]. Bounded as [`read_bounded`].
    ///
    /// [`read_bounded`]: Self::read_bounded
    pub fn read_prefix_bounded(&self, path: &Path, bytes: usize) -> Bounded<Vec<u8>> {
        self.read_prefix_at(path, bytes, &Mounts::live().place(path))
    }

    pub fn read_prefix_at(&self, path: &Path, bytes: usize, place: &Place) -> Bounded<Vec<u8>> {
        let bytes = bytes.min(MAX_PREFIX_BYTES);
        if place.reads_in_place() {
            let mut prefix = Vec::new();
            return match std::fs::File::open(path)
                .and_then(|file| file.take(bytes as u64).read_to_end(&mut prefix))
            {
                Ok(_) => Bounded::Answered(prefix),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Bounded::Absent,
                Err(error) => Bounded::Unreadable(error.kind().to_string()),
            };
        }
        let mode = [OsString::from(PREFIX_MODE), bytes.to_string().into()];
        let deadline = self.read_deadline(bytes);
        match self.ask(
            &mode,
            path,
            place,
            deadline,
            bytes + READ_SLACK,
            Some(bytes),
        ) {
            Bounded::Answered((_, Some(prefix))) => Bounded::Answered(prefix),
            Bounded::Answered((said, None)) if said.folder => {
                Bounded::Unreadable("That is a folder, not a file.".into())
            }
            Bounded::Answered(_) => Bounded::Unreadable("The file could not be read.".into()),
            other => other.map(|_| unreachable!()),
        }
    }

    /// The deadline for a job over a whole file listed with `size` bytes.
    pub fn job_deadline(&self, size: u64) -> Duration {
        (self.deadline + Duration::from_secs_f64(size as f64 / JOB_BYTES_PER_SECOND))
            .min(JOB_CEILING.max(self.deadline))
    }

    /// Runs one of the named jobs ([`JOBS`]) over the file `path` and hands
    /// over its small answer: a checksum, a yes or no, a refusal's words.
    /// On this computer's own disks the job runs here. Anywhere else it
    /// runs in the child reader, so the blocking reads are never inside
    /// this process: against the same budget, stopped at a deadline that
    /// grows with the file's listed size, and at once when `cancel` is set.
    /// The file's bytes never cross the pipe, only the answer.
    pub fn job_bounded(
        &self,
        name: &str,
        arguments: &[&str],
        path: &Path,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Bounded<Result<Vec<u8>, String>> {
        let place = Mounts::live().place(path);
        self.job_at(name, arguments, path, &place, cancel)
    }

    pub fn job_at(
        &self,
        name: &str,
        arguments: &[&str],
        path: &Path,
        place: &Place,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Bounded<Result<Vec<u8>, String>> {
        if place.reads_in_place() {
            return match job(name, arguments, path) {
                Some(answer) => Bounded::Answered(answer),
                None => Bounded::Unreadable("There is no such job.".into()),
            };
        }
        let mut mode = vec![OsString::from(JOB_MODE), name.into()];
        mode.extend(arguments.iter().map(OsString::from));
        let run = match self.run_reader(
            &mode,
            path,
            place.mount_id,
            self.deadline,
            MAX_JOB_ANSWER + READ_SLACK,
            Sizing::Job(cancel),
        ) {
            Started::Ran(run) => run,
            Started::Refused(_) => return Bounded::BudgetSpent,
            Started::NoReader => return Bounded::NotStarted,
        };
        if run.cancelled {
            return Bounded::NotStarted;
        }
        if !run.finished {
            return Bounded::Stalled;
        }
        if run.overflowed {
            return Bounded::Unreadable("The reader handed over more than was asked for.".into());
        }
        let (head, content) = split_content(&run.output);
        let said = said(head);
        if said.absent {
            return Bounded::Absent;
        }
        match content {
            Some([b'O', answer @ ..]) if !said.failed => Bounded::Answered(Ok(answer.to_vec())),
            Some([b'E', why @ ..]) if !said.failed => {
                Bounded::Answered(Err(String::from_utf8_lossy(why).into_owned()))
            }
            _ => Bounded::Unreadable("The storage could not be read.".into()),
        }
    }

    /// One question of the child reader about `path`: what it said, and
    /// the content it handed over, if any.
    fn ask(
        &self,
        mode: &[OsString],
        path: &Path,
        place: &Place,
        deadline: Duration,
        cap: usize,
        asked_bytes: Option<usize>,
    ) -> Bounded<(Said, Option<Vec<u8>>)> {
        let run = match self.run_reader(
            mode,
            path,
            place.mount_id,
            deadline,
            cap,
            asked_bytes.map_or(Sizing::Fixed, Sizing::Read),
        ) {
            Started::Ran(run) => run,
            Started::Refused(_) => return Bounded::BudgetSpent,
            Started::NoReader => return Bounded::NotStarted,
        };
        if !run.finished {
            return Bounded::Stalled;
        }
        if run.overflowed {
            return Bounded::Unreadable("The reader handed over more than was asked for.".into());
        }
        let (head, content) = split_content(&run.output);
        let said = said(head);
        if said.absent {
            return Bounded::Absent;
        }
        if said.failed {
            return Bounded::Unreadable("The storage could not be read.".into());
        }
        Bounded::Answered((said, content.map(<[u8]>::to_vec)))
    }

    /// Starts a reader for `path` (after `mode`) against `mount`'s budget,
    /// takes in what it writes (at most `cap` bytes) while it runs, and
    /// stops it at `deadline`. A reader that will not end is set aside,
    /// still counted, until it does.
    ///
    /// `sizing`: how the deadline follows the size the reader says the file
    /// is listed with. For a read of the file's content `deadline` allows
    /// for all that was asked for; once the listed size is known it is the
    /// one for what can actually come (the smaller of the two), so a small
    /// file asked for with a large allowance is not waited for as if it
    /// were large. For a job over the whole file it grows with that size.
    fn run_reader(
        &self,
        mode: &[OsString],
        path: &Path,
        mount: Option<u64>,
        deadline: Duration,
        cap: usize,
        sizing: Sizing<'_>,
    ) -> Started {
        let started = Instant::now();
        let slot = match self.ledger.reserve(budget_of(mount, path)) {
            Ok(slot) => slot,
            Err(full) => return Started::Refused(refusal_detail(full)),
        };
        let parent = std::process::id();
        let mut command = Command::new(&self.program);
        command
            .args(&self.leading)
            .args(mode)
            .arg(path)
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        // SAFETY: only async-signal-safe calls. The reader ends with EmuWiz.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                // Nothing of EmuWiz's own (a database, the display, a
                // lock) stays open in a reader the kernel may keep: every
                // descriptor above the standard three closes at exec. A
                // kernel without the call leaves them as they were opened
                // (close-on-exec already, as the standard library does).
                const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
                libc::syscall(
                    libc::SYS_close_range,
                    3 as libc::c_uint,
                    libc::c_uint::MAX,
                    CLOSE_RANGE_CLOEXEC,
                );
                Ok(())
            });
        }
        let Ok(mut child) = command.spawn() else {
            return Started::NoReader;
        };
        let mut output = Output::new(child.stdout.take(), cap);
        let mut deadline = deadline;
        let mut sized = false;
        let mut cancelled = false;
        let finished = loop {
            // Taken in as it comes: a reader with more to say than the
            // pipe holds would otherwise wait on the parent for ever.
            output.take_in();
            if !sized && let Some(listed) = listed_size(&output.bytes) {
                match sizing {
                    Sizing::Fixed => {}
                    Sizing::Read(asked) => {
                        let coming = usize::try_from(listed).unwrap_or(usize::MAX).min(asked);
                        deadline = deadline.min(self.read_deadline(coming));
                    }
                    Sizing::Job(_) => deadline = self.job_deadline(listed),
                }
                sized = true;
            }
            if let Sizing::Job(Some(cancel)) = sizing
                && cancel.load(std::sync::atomic::Ordering::Relaxed)
            {
                cancelled = true;
                break false;
            }
            match child.try_wait() {
                Ok(Some(_)) => break true,
                // Whether it ended cannot be told: it is not taken for
                // finished. It is stopped like one that ran out of time,
                // and that says nothing about the storage.
                Err(_) => {
                    cancelled = true;
                    break false;
                }
                Ok(None) if started.elapsed() >= deadline => break false,
                Ok(None) => std::thread::sleep(POLL),
            }
        };
        let elapsed = started.elapsed();
        // A reader stopped because its answer is no longer wanted says
        // nothing about the storage.
        if !cancelled {
            self.ledger
                .record(mount, finished, "The storage did not answer in time.");
        }
        let reader_ended = finished || self.put_away(&mut child);
        output.take_in();
        if !reader_ended {
            self.set_aside(child, slot);
        }
        let (output, overflowed) = output.into_bytes();
        Started::Ran(Run {
            finished,
            cancelled,
            elapsed,
            reader_ended,
            output,
            overflowed,
        })
    }

    /// Stops a reader and waits a short grace for it to end.
    fn put_away(&self, child: &mut Child) -> bool {
        (self.stop)(child);
        let until = Instant::now() + self.grace;
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < until => std::thread::sleep(POLL),
                Ok(None) => return false,
                _ => return true,
            }
        }
    }

    /// The kernel does not let even a killed process go while a FUSE server
    /// sits on its request: a thread of its own reaps it when it does end.
    /// It stays counted against its mount until it is reaped.
    ///
    /// One long-lived thread reaps them all. When it cannot be started the
    /// reader waits, still counted, in [`UNREAPED`], and is handed over the
    /// next time a reader is set aside: a slot is never lost for good.
    fn set_aside(&self, child: Child, mut slot: Slot) {
        slot.set_stuck();
        let mut waiting = UNREAPED.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.push((child, slot));
        let mut reaper = REAPER.lock().unwrap_or_else(PoisonError::into_inner);
        for _ in 0..2 {
            if reaper.is_none() {
                let (sender, set_aside) = std::sync::mpsc::channel();
                if std::thread::Builder::new()
                    .name("source-probe-reap".into())
                    .spawn(move || reap(set_aside))
                    .is_ok()
                {
                    *reaper = Some(sender);
                }
            }
            let Some(sender) = reaper.as_ref() else {
                // No thread to be had now: they wait for the next try.
                return;
            };
            while let Some(reader) = waiting.pop() {
                if let Err(std::sync::mpsc::SendError(reader)) = sender.send(reader) {
                    // The reaper is gone: a new one is started.
                    waiting.push(reader);
                    *reaper = None;
                    break;
                }
            }
            if waiting.is_empty() {
                return;
            }
        }
    }
}

/// Whose budget a reader of `path` counts against: its mount's. A path on
/// no listed mount (the mount table could not place it) counts against its
/// own folder's, so that unrelated places of that kind do not use up one
/// budget between them. The top bit keeps these apart from mount ids.
fn budget_of(mount: Option<u64>, path: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    mount.or_else(|| {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        path.parent().unwrap_or(path).hash(&mut hasher);
        Some(hasher.finish() | 1 << 63)
    })
}

/// Readers set aside, on their way to the reaper.
static UNREAPED: Mutex<Vec<(Child, Slot)>> = Mutex::new(Vec::new());
static REAPER: Mutex<Option<std::sync::mpsc::Sender<(Child, Slot)>>> = Mutex::new(None);

/// The reaper: lets each set-aside reader go, and its slot with it, as soon
/// as the kernel has let the reader end.
fn reap(set_aside: std::sync::mpsc::Receiver<(Child, Slot)>) {
    let mut held: Vec<(Child, Slot)> = Vec::new();
    loop {
        if held.is_empty() {
            match set_aside.recv() {
                Ok(reader) => held.push(reader),
                Err(_) => return,
            }
        }
        held.extend(set_aside.try_iter());
        // An error says there is nothing left to wait for.
        held.retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
        std::thread::sleep(POLL);
    }
}

/// Why a bounded read handed nothing over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadRefusal {
    /// Larger than the caller allowed (or a request above
    /// [`MAX_READ_BYTES`]): nothing is returned, nothing is cut short.
    TooLarge { size: u64, max: usize },
    /// The storage did not hand it over: the same answer a probe gives,
    /// [`Availability::NotChecked`] included when the budget is spent.
    Storage(ProbeResult),
}

/// A reader started, or why not.
enum Started {
    Ran(Run),
    /// The budget is spent: the detail says whose.
    Refused(String),
    /// No reader could be started.
    NoReader,
}

/// How a reader's deadline follows the listed size of its file.
#[derive(Clone, Copy)]
enum Sizing<'a> {
    /// It does not.
    Fixed,
    /// A read of at most this many bytes of the content.
    Read(usize),
    /// A job over the whole file; stopped early when the flag is set.
    Job(Option<&'a std::sync::atomic::AtomicBool>),
}

struct Run {
    finished: bool,
    /// Stopped because the caller no longer wanted the answer.
    cancelled: bool,
    elapsed: Duration,
    reader_ended: bool,
    output: Vec<u8>,
    /// The reader wrote more than it was allowed to.
    overflowed: bool,
}

/// What a reader writes, taken in without ever waiting for more.
struct Output {
    pipe: Option<std::process::ChildStdout>,
    bytes: Vec<u8>,
    cap: usize,
    /// More came than `cap`: what was kept is not trusted.
    overflowed: bool,
}

impl Output {
    fn new(pipe: Option<std::process::ChildStdout>, cap: usize) -> Self {
        let pipe = pipe.filter(|pipe| {
            // SAFETY: a descriptor this struct owns.
            unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) != -1 }
        });
        Self {
            pipe,
            bytes: Vec::new(),
            cap,
            overflowed: false,
        }
    }

    fn take_in(&mut self) {
        let Some(pipe) = self.pipe.as_mut() else {
            return;
        };
        let mut buffer = [0u8; 64 * 1024];
        loop {
            match pipe.read(&mut buffer) {
                Ok(0) => {
                    self.pipe = None;
                    return;
                }
                Ok(count) => {
                    let room = self.cap.saturating_sub(self.bytes.len());
                    self.overflowed |= count > room;
                    self.bytes.extend_from_slice(&buffer[..count.min(room)]);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    /// The first `cap` bytes, and whether more came.
    fn into_bytes(self) -> (Vec<u8>, bool) {
        (self.bytes, self.overflowed)
    }
}

/// The reader's own lines, and the content it handed over: exactly the
/// length it announced, followed by its closing line.
fn split_content(output: &[u8]) -> (&[u8], Option<&[u8]>) {
    let marker = format!("\n{ANSWER}bytes ");
    let Some(at) = output
        .windows(marker.len())
        .position(|window| window == marker.as_bytes())
    else {
        return (output, None);
    };
    let head = &output[..at];
    let rest = &output[at + marker.len()..];
    let content = rest.iter().position(|byte| *byte == b'\n').and_then(|end| {
        let length: usize = std::str::from_utf8(&rest[..end]).ok()?.parse().ok()?;
        let body = &rest[end + 1..];
        let closing = format!("\n{ANSWER}end\n");
        (body.len() >= length && body[length..].starts_with(closing.as_bytes()))
            .then(|| &body[..length])
    });
    (head, content)
}

/// What the reader got to say before it ended or was stopped.
#[derive(Debug, Default, PartialEq, Eq)]
struct Said {
    listed: bool,
    folder: bool,
    empty: bool,
    absent: bool,
    /// With `absent`: the folder holding it is gone or empty too.
    collection_gone: bool,
    /// The storage refused access.
    denied: bool,
    /// The storage is not connected (ENOTCONN, ENODEV, ENXIO, ESTALE).
    offline: bool,
    read: Option<u64>,
    too_large: Option<u64>,
    /// The length the reader listed a regular file at.
    size: Option<u64>,
    /// A regular file whose read ended before its listed length.
    short: Option<u64>,
    /// The file a whole read came from, as its descriptor showed it.
    state: Option<FileState>,
    /// Replaced after it was listed, or changed while it was read.
    changed: bool,
    failed: bool,
    facts: Option<FileFacts>,
    /// A listing had more names than were asked for.
    more: bool,
    /// Not the kind of thing the question was about.
    not_that: bool,
}

/// The size the reader said the file is listed with, once its first line
/// is in (it is said before anything of the file is read).
fn listed_size(bytes: &[u8]) -> Option<u64> {
    // Whole lines only; the reader's first line of its own decides.
    let whole = &bytes[..bytes.iter().rposition(|byte| *byte == b'\n')?];
    let line = whole
        .split(|byte| *byte == b'\n')
        .find(|line| line.starts_with(ANSWER.as_bytes()))?;
    let word = std::str::from_utf8(&line[ANSWER.len()..]).ok()?;
    // Something that is not a regular file is listed with no length to
    // wait for: it is given the base deadline, like an empty file.
    if word == "stream" {
        return Some(0);
    }
    word.strip_prefix("listed ")?.parse().ok()
}

/// The reader's lines among what it wrote.
fn said(bytes: &[u8]) -> Said {
    let mut said = Said::default();
    for line in String::from_utf8_lossy(bytes).lines() {
        let Some(word) = line.strip_prefix(ANSWER) else {
            continue;
        };
        match word.split_once(' ') {
            Some(("listed", size)) => {
                said.listed = true;
                said.empty = size == "0";
                said.size = size.parse().ok();
            }
            Some(("state", state)) => {
                let numbers: Vec<&str> = state.split(' ').collect();
                said.state = (|| {
                    let [dev, ino, len, mtime, mtime_ns, ctime, ctime_ns] = numbers[..] else {
                        return None;
                    };
                    Some(FileState {
                        dev: dev.parse().ok()?,
                        ino: ino.parse().ok()?,
                        len: len.parse().ok()?,
                        mtime: (mtime.parse().ok()?, mtime_ns.parse().ok()?),
                        ctime: (ctime.parse().ok()?, ctime_ns.parse().ok()?),
                    })
                })();
                said.failed |= said.state.is_none();
            }
            Some(("short", count)) => {
                said.short = count.parse().ok();
                said.failed |= said.short.is_none();
            }
            Some(("too-large", size)) => {
                said.too_large = size.parse().ok();
                said.failed |= said.too_large.is_none();
            }
            Some(("read", count)) => {
                said.read = count
                    .parse()
                    .ok()
                    .filter(|count| *count <= PROBE_READ_BYTES as u64);
                said.failed |= said.read.is_none();
            }
            Some(("stat", facts)) => {
                said.facts = parse_facts(facts);
                said.failed |= said.facts.is_none();
            }
            None if word == "folder" => said.folder = true,
            None if word == "changed" => said.changed = true,
            // Listed, but not a regular file: no length to hold it to.
            None if word == "stream" => said.listed = true,
            None if word == "absent" => said.absent = true,
            None if word == "absent-collection" => {
                said.absent = true;
                said.collection_gone = true;
            }
            // Also a failure, as before, for every question that only
            // knows "answered" or not.
            None if word == "denied" => {
                said.denied = true;
                said.failed = true;
            }
            None if word == "offline" => {
                said.offline = true;
                said.failed = true;
            }
            None if word == "more" => said.more = true,
            None if word == "not-that" => said.not_that = true,
            _ => said.failed = true,
        }
    }
    said
}

/// `<kind> <size> <seconds> <nanoseconds> <inode> <device> <changed seconds>
/// <changed nanoseconds>`.
fn parse_facts(text: &str) -> Option<FileFacts> {
    let mut words = text.split(' ');
    let kind = match words.next()? {
        "file" => FileKind::File,
        "folder" => FileKind::Folder,
        "link" => FileKind::Link,
        "other" => FileKind::Other,
        _ => return None,
    };
    let facts = FileFacts {
        kind,
        size: words.next()?.parse().ok()?,
        modified: Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?)),
        changed: None,
        inode: words.next()?.parse().ok()?,
        device: words.next()?.parse().ok()?,
    };
    let facts = FileFacts {
        changed: Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?)),
        ..facts
    };
    words.next().is_none().then_some(facts)
}

fn classify(
    said: &Said,
    finished: bool,
    elapsed: Duration,
    prober: &SourceProber,
) -> (Availability, u64, &'static str) {
    let answered = |bytes| {
        if elapsed > prober.slow_after {
            (
                Availability::Slow,
                bytes,
                "The storage answered, but slowly.",
            )
        } else {
            (Availability::Available, bytes, "The storage answered.")
        }
    };
    if !finished {
        return if said.listed {
            (
                Availability::AgedOut,
                0,
                "The file is listed, but its data did not arrive in time.",
            )
        } else {
            (
                Availability::TimedOut,
                0,
                "The storage did not answer in time.",
            )
        };
    }
    match said {
        Said { folder: true, .. } => answered(0),
        Said {
            listed: true,
            empty: true,
            failed: false,
            ..
        } => answered(0),
        Said {
            listed: true,
            read: Some(0),
            ..
        } => (
            Availability::AgedOut,
            0,
            "The file is listed, but the storage delivered none of its data.",
        ),
        Said {
            listed: true,
            read: Some(bytes),
            ..
        } => answered(*bytes),
        Said { listed: true, .. } => (
            Availability::Unavailable,
            0,
            "The file is listed, but reading it failed.",
        ),
        Said {
            absent: true,
            collection_gone: true,
            ..
        } => (
            Availability::Offline,
            0,
            "The folder that holds the file is gone or empty: its drive or collection is not connected.",
        ),
        Said { absent: true, .. } => (Availability::Missing, 0, "The file is not there."),
        Said { denied: true, .. } => (
            Availability::Denied,
            0,
            "The storage refused EmuWiz access to the file.",
        ),
        Said { offline: true, .. } => (
            Availability::Offline,
            0,
            "The storage holding the file is not connected.",
        ),
        _ => (
            Availability::Unavailable,
            0,
            "The storage could not be read.",
        ),
    }
}

/// When this process was started as the probe's reader: reads and exits.
/// Call it first in `main`, beside the other child dispatches and before any
/// writer, seal, database or configuration work. The reader needs none of
/// it, nothing it registered would be released (it ends with
/// `process::exit`), and every moment spent on it counts against the
/// probe's deadline.
pub fn dispatch_if_probe_child() {
    let mut arguments = std::env::args_os().skip(1);
    if arguments
        .next()
        .is_some_and(|first| first == HELPER_ARGUMENT)
    {
        let rest: Vec<OsString> = arguments.collect();
        std::process::exit(run_helper(&rest).is_err() as i32);
    }
}

/// The reader itself: one file. Says what it sees as it goes, so a reader
/// stopped in the middle has still said how far it got.
pub fn run_helper(arguments: &[OsString]) -> Result<(), String> {
    let path = match arguments {
        [path] => path,
        [mode, max, path] if mode == READ_MODE => {
            let max = max
                .to_str()
                .and_then(|max| max.parse().ok())
                .filter(|max| *max <= MAX_READ_BYTES)
                .ok_or("wrong arguments")?;
            return hand_over(Path::new(path), max);
        }
        [mode, follow, path] if mode == STAT_MODE => {
            return say_facts(Path::new(path), follow == "follow");
        }
        [mode, max, path] if mode == LIST_MODE => {
            let max = max
                .to_str()
                .and_then(|max| max.parse().ok())
                .filter(|max| *max <= MAX_LIST_NAMES)
                .ok_or("wrong arguments")?;
            return say_names(Path::new(path), max);
        }
        [mode, path] if mode == LINK_MODE => return say_link(Path::new(path)),
        [mode, name, arguments @ .., path] if mode == JOB_MODE => {
            let arguments: Vec<&str> = arguments
                .iter()
                .map(|argument| argument.to_str().ok_or("wrong arguments"))
                .collect::<Result<_, _>>()?;
            let name = name.to_str().ok_or("wrong arguments")?;
            return run_job(name, &arguments, Path::new(path));
        }
        [mode, max, path] if mode == PREFIX_MODE => {
            let max = max
                .to_str()
                .and_then(|max| max.parse().ok())
                .filter(|max| *max <= MAX_PREFIX_BYTES)
                .ok_or("wrong arguments")?;
            return say_prefix(Path::new(path), max);
        }
        _ => return Err("wrong arguments".into()),
    };
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return say(error_word(Path::new(path), &error)),
    };
    if metadata.is_dir() {
        return say("folder");
    }
    say(&format!("listed {}", metadata.len()))?;
    if metadata.is_file() && metadata.len() == 0 {
        return Ok(());
    }
    let mut buffer = [0u8; PROBE_READ_BYTES];
    let mut got = 0;
    let read = std::fs::File::open(path).and_then(|mut file| {
        // Short reads are usual on FUSE: fill up to the budget, never past it.
        while got < buffer.len() {
            match file.read(&mut buffer[got..])? {
                0 => break,
                count => got += count,
            }
        }
        Ok(())
    });
    match read {
        Ok(()) => say(&format!("read {got}")),
        Err(_) if got > 0 => say(&format!("read {got}")),
        Err(error) => say(error_word(Path::new(path), &error)),
    }
}

/// The reader's word for an error looking at `path`. "absent" only when
/// the folder holding it answered with other contents; a folder that is
/// gone or empty (an unmounted collection leaves an empty mount point)
/// says the collection is away, not that the file is.
fn error_word(path: &Path, error: &io::Error) -> &'static str {
    use crate::storage_state::ErrorKind;
    match crate::storage_state::error_kind(path, error) {
        ErrorKind::Missing => "absent",
        ErrorKind::CollectionAway => "absent-collection",
        ErrorKind::Denied => "denied",
        ErrorKind::Offline => "offline",
        ErrorKind::Other => "unreadable",
    }
}

/// Says a line of the reader's own, on a line of its own whatever was
/// written before it.
fn say(text: &str) -> Result<(), String> {
    let mut out = io::stdout().lock();
    write!(out, "\n{ANSWER}{text}\n")
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

/// Says content: its length, the bytes, then a closing line, so a reader
/// stopped part-way is never taken for a short answer.
fn say_content(bytes: &[u8]) -> Result<(), String> {
    say(&format!("bytes {}", bytes.len()))?;
    let mut out = io::stdout().lock();
    out.write_all(bytes)
        .and_then(|()| write!(out, "\n{ANSWER}end\n"))
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

fn say_facts(path: &Path, follow: bool) -> Result<(), String> {
    let metadata = if follow {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    };
    let facts = match metadata {
        Ok(metadata) => FileFacts::of(&metadata),
        Err(error) => return say(error_word(path, &error)),
    };
    let kind = match facts.kind {
        FileKind::File => "file",
        FileKind::Folder => "folder",
        FileKind::Link => "link",
        FileKind::Other => "other",
    };
    let (seconds, nanos) = facts.modified.unwrap_or_default();
    let (changed, changed_nanos) = facts.changed.unwrap_or_default();
    say(&format!(
        "stat {kind} {} {seconds} {nanos} {} {} {changed} {changed_nanos}",
        facts.size, facts.inode, facts.device
    ))
}

fn say_names(path: &Path, max: usize) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return say(error_word(path, &error));
        }
        Err(error) if error.kind() == io::ErrorKind::NotADirectory => return say("not-that"),
        Err(_) => return say("unreadable"),
    };
    let mut names = Vec::new();
    let budget = max * LIST_BYTES_PER_NAME;
    for (count, entry) in entries.enumerate() {
        let Ok(entry) = entry else {
            return say("unreadable");
        };
        let name = entry.file_name();
        if count == max || names.len() + name.len() + 1 > budget {
            say("more")?;
            break;
        }
        names.extend_from_slice(name.as_bytes());
        names.push(0);
    }
    say_content(&names)
}

fn say_link(path: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    match std::fs::read_link(path) {
        Ok(target) if target.as_os_str().len() <= MAX_LINK_BYTES => {
            say_content(target.as_os_str().as_bytes())
        }
        Ok(_) => say("unreadable"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => say(error_word(path, &error)),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => say("not-that"),
        Err(_) => say("unreadable"),
    }
}

fn say_prefix(path: &Path, max: usize) -> Result<(), String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return say(error_word(path, &error)),
    };
    if metadata.is_dir() {
        return say("folder");
    }
    say(&format!("listed {}", metadata.len()))?;
    let mut bytes = Vec::new();
    if std::fs::File::open(path)
        .and_then(|file| file.take(max as u64).read_to_end(&mut bytes))
        .is_err()
    {
        return say("unreadable");
    }
    say_content(&bytes)
}

/// The jobs the child reader can run over a file, by name, with what each
/// hands back. Each is the function the program already used on the path.
///
/// - `nkit <system>`: whether a GameCube or Wii disc may be launched as it
///   is. Nothing on yes; the refusal's words on no.
/// - `ipf-zip <system>`: one byte, whether every disk in the ZIP names the
///   system in its own IPF header.
/// - `zipped-disc <system>`: one byte, whether the ZIP holds one valid disc.
/// - `hashes [linked]`: the whole file's CRC32, MD5 and SHA-1 with the
///   fingerprint they describe ([`crate::identity_source::hashing::LocalHashes`],
///   JSON). Without `linked` a link is refused; with it a library link is
///   followed under the scanner's rules (the caller has checked that the
///   game may be looked up online).
/// - `cheat-key`: SHA-256 (32 bytes), CRC32 and size (little-endian, 4 and
///   8 bytes) of the whole file.
/// - `adf-media`: an Amiga floppy image's SHA-256 and the facts of the file
///   it was read from ([`crate::launch::fsuae_adf_local::LocalAdfMedia`]).
/// - `online`: nothing, or the reason anything about this game may not be
///   sent to an online service
///   ([`crate::scan_links::online_lookup_allowed`]: its link chain, the
///   game folders and the authorised links are read, never its bytes).
pub const JOBS: [&str; 8] = [
    "nkit",
    "ipf-zip",
    "zipped-disc",
    "hashes",
    "cheat-key",
    "ps2-cheat-key",
    "adf-media",
    "online",
];

/// Runs the named job here. `None`: no such job, or wrong arguments.
fn job(name: &str, arguments: &[&str], path: &Path) -> Option<Result<Vec<u8>, String>> {
    Some(match (name, arguments) {
        ("nkit", [system]) => {
            crate::launch::nkit_readiness::check_raw_nkit_launch(system, path).map(|()| Vec::new())
        }
        ("ipf-zip", [system]) => Ok(vec![u8::from(
            crate::launch::fsuae_ipf_zip::is_amiga_ipf_zip(path, system),
        )]),
        ("zipped-disc", [system]) => Ok(vec![u8::from(crate::launch::beebjit::is_zipped_disc(
            path, system,
        ))]),
        ("hashes", []) => hashes_job(
            path,
            crate::safe_read::TrustedRoots::from_paths([path.parent().unwrap_or(path)]),
        ),
        // A library link the caller has found may be read for an online
        // lookup: followed under the scanner's link rules, and only while
        // it is still allowed here (the link may have been retargeted
        // since the caller checked).
        ("hashes", ["linked"]) => crate::scan_links::online_lookup_allowed(path)
            .and_then(|()| hashes_job(path, crate::scan_links::library_link_roots(path))),
        ("adf-media", []) => crate::launch::fsuae_adf_local::local_adf_media(path)
            .map(|media| media.to_answer())
            .map_err(|_| "The ADF could not be used.".to_string()),
        ("cheat-key", []) => crate::cheat_finder::cheat_store::GameKey::of_file(path).map(|key| {
            let mut answer = key.sha256.to_vec();
            answer.extend(key.crc32.to_le_bytes());
            answer.extend(key.size.to_le_bytes());
            answer
        }),
        // A PlayStation 2 disc is keyed by its serial and executable CRC (a
        // bounded read, never a whole-disc hash), as Cheat Finder saved its
        // cheats; the answer has the same layout as `cheat-key`.
        ("ps2-cheat-key", []) => crate::cheat_finder::disc_key::identify(path, "ps2")
            .and_then(|disc| crate::cheat_finder::cheat_store::GameKey::of_disc(path, &disc))
            .map(|key| {
                let mut answer = key.sha256.to_vec();
                answer.extend(key.crc32.to_le_bytes());
                answer.extend(key.size.to_le_bytes());
                answer
            }),
        ("online", []) => crate::scan_links::online_lookup_allowed(path).map(|()| Vec::new()),
        _ => return None,
    })
}

/// The `hashes` job: the whole file's checksums as JSON, read under `trusted`.
fn hashes_job(path: &Path, trusted: crate::safe_read::TrustedRoots) -> Result<Vec<u8>, String> {
    crate::identity_source::hashing::hash_file(path, &trusted, None)
        .map_err(|refusal| refusal.detail())
        .and_then(|hashes| serde_json::to_vec(&hashes).map_err(|error| error.to_string()))
}

/// The reader for a job: says the file's listed size first (the deadline
/// follows it), then the job's answer, marked as found or refused.
fn run_job(name: &str, arguments: &[&str], path: &Path) -> Result<(), String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return say(error_word(path, &error)),
    };
    say(&format!(
        "listed {}",
        if metadata.is_dir() { 0 } else { metadata.len() }
    ))?;
    let mut answer = match job(name, arguments, path).ok_or("wrong arguments")? {
        Ok(found) => [b"O".as_slice(), &found].concat(),
        Err(why) => [b"E".as_slice(), why.as_bytes()].concat(),
    };
    answer.truncate(MAX_JOB_ANSWER);
    say_content(&answer)
}

/// The reader for a bounded read: the whole file, at most `max` bytes, or
/// a line saying why not. Says the length, the bytes, then a closing line,
/// so a reader stopped part-way is never taken for a short file.
fn hand_over(path: &Path, max: usize) -> Result<(), String> {
    let whole = read_through_one_descriptor(
        path,
        max,
        false,
        |listed| match listed {
            Some(length) => say(&format!("listed {length}")),
            None => say("stream"),
        },
        || {},
    )?;
    let (bytes, state) = match whole {
        Whole::Absent => {
            return say(error_word(path, &io::Error::from(io::ErrorKind::NotFound)));
        }
        Whole::Unreadable | Whole::NotRegular => return say("unreadable"),
        Whole::Folder => return say("folder"),
        Whole::TooLarge(size) => return say(&format!("too-large {size}")),
        Whole::Short(read) => return say(&format!("short {read}")),
        Whole::Changed => return say("changed"),
        Whole::Read(bytes, state) => (bytes, state),
    };
    say(&format!(
        "state {} {} {} {} {} {} {}",
        state.dev, state.ino, state.len, state.mtime.0, state.mtime.1, state.ctime.0, state.ctime.1
    ))?;
    say(&format!("bytes {}", bytes.len()))?;
    let mut out = io::stdout().lock();
    out.write_all(&bytes)
        .and_then(|()| write!(out, "\n{ANSWER}end\n"))
        .and_then(|()| out.flush())
        .map_err(|error| error.to_string())
}

/// The file a whole read came from, as its open descriptor showed it both
/// before and after the read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileState {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    /// Seconds and nanoseconds since the epoch.
    pub mtime: (i64, u32),
    pub ctime: (i64, u32),
}

impl FileState {
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            mtime: (metadata.mtime(), metadata.mtime_nsec() as u32),
            ctime: (metadata.ctime(), metadata.ctime_nsec() as u32),
        }
    }
}

/// What reading a whole file through one descriptor came to.
enum Whole {
    Absent,
    Unreadable,
    Folder,
    /// Not a regular file, where only regular files are read.
    NotRegular,
    TooLarge(u64),
    /// The read ended at this many bytes, before the file's length.
    Short(u64),
    /// The file was replaced between listing and opening, or it changed
    /// while it was read.
    Changed,
    Read(Vec<u8>, FileState),
}

/// Reads the whole of `path`, at most `max` bytes, and proves what was
/// read: the file is opened once, its facts are taken from that descriptor
/// before and after the read, and the bytes are handed over only when the
/// two agree and the bytes are all of the file. So a file replaced between
/// being listed and being opened, a file rewritten while it is read (also
/// to the same length), and a file cut short are each refused, never
/// handed over as the file.
///
/// `listed` is told the length the name is listed with before the file is
/// opened (`None` for something that is not a regular file: a pipe has no
/// length to hold it to, and is read only when `regular_only` is false).
/// `read_done` runs between the read and the second look; production
/// passes nothing.
///
/// Timestamps are as fine as the file system keeps them: a rewrite to the
/// same length inside one timestamp tick is not seen.
fn read_through_one_descriptor(
    path: &Path,
    max: usize,
    regular_only: bool,
    listed: impl FnOnce(Option<u64>) -> Result<(), String>,
    read_done: impl FnOnce(),
) -> Result<Whole, String> {
    let named = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Whole::Absent),
        Err(_) => return Ok(Whole::Unreadable),
    };
    if named.is_dir() {
        return Ok(Whole::Folder);
    }
    let regular = named.is_file();
    if !regular && regular_only {
        return Ok(Whole::NotRegular);
    }
    if named.len() > max as u64 {
        return Ok(Whole::TooLarge(named.len()));
    }
    listed(regular.then_some(named.len()))?;
    let Ok(mut file) = std::fs::File::open(path) else {
        return Ok(Whole::Unreadable);
    };
    let Ok(before) = file.metadata() else {
        return Ok(Whole::Unreadable);
    };
    let (named, before) = (FileState::of(&named), FileState::of(&before));
    // Another file under the same name since it was listed.
    if (named.dev, named.ino) != (before.dev, before.ino) {
        return Ok(Whole::Changed);
    }
    if regular && before.len > max as u64 {
        return Ok(Whole::TooLarge(before.len));
    }
    let mut bytes = Vec::new();
    if (&mut file)
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return Ok(Whole::Unreadable);
    }
    read_done();
    let Ok(after) = file.metadata() else {
        return Ok(Whole::Unreadable);
    };
    let after = FileState::of(&after);
    if !regular {
        if bytes.len() > max {
            return Ok(Whole::TooLarge(bytes.len() as u64));
        }
        let len = bytes.len() as u64;
        return Ok(Whole::Read(bytes, FileState { len, ..after }));
    }
    if before != after {
        return Ok(Whole::Changed);
    }
    if bytes.len() > max {
        return Ok(Whole::TooLarge(bytes.len() as u64));
    }
    // A regular file is all of its length or nothing: a read that ends
    // early is never handed over as the whole file.
    if bytes.len() as u64 != after.len {
        return Ok(Whole::Short(bytes.len() as u64));
    }
    Ok(Whole::Read(bytes, after))
}

/// A bounded read of a file on this computer's own disks.
fn read_local(path: &Path, max: usize) -> Result<(Vec<u8>, FileState), ReadRefusal> {
    let refuse = |detail: &str| {
        ReadRefusal::Storage(ProbeResult {
            availability: Availability::Unavailable,
            storage: Storage::Local,
            elapsed: Duration::ZERO,
            bytes_read: 0,
            reader_ended: true,
            detail: detail.into(),
        })
    };
    // Read here with no deadline: only what cannot block. A pipe, socket
    // or device (a FIFO waits for a writer for ever) is refused.
    match read_through_one_descriptor(path, max, true, |_| Ok(()), || {}) {
        Ok(Whole::Read(bytes, state)) => Ok((bytes, state)),
        Ok(Whole::Absent) => Err(refuse("The file is not there.")),
        Ok(Whole::Folder) => Err(refuse("That is a folder, not a file.")),
        Ok(Whole::NotRegular) => Err(refuse("That is not a regular file.")),
        Ok(Whole::TooLarge(size)) => Err(ReadRefusal::TooLarge { size, max }),
        Ok(Whole::Changed) => Err(refuse(CHANGED_WHILE_READ)),
        Ok(Whole::Short(_)) => Err(refuse("The file could not be read in full.")),
        Ok(Whole::Unreadable) | Err(_) => Err(refuse("The file could not be read.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Not a test normally; the reader when a test starts it.
    #[test]
    fn helper_entry() {
        if std::env::var_os("EMUWIZ_SOURCE_PROBE_CHILD").is_some() {
            // The reader's own arguments follow the test runner's.
            let arguments: Vec<OsString> = std::env::args_os().collect();
            let at = arguments
                .iter()
                .position(|argument| argument == "--test-threads=1")
                .unwrap();
            run_helper(&arguments[at + 1..]).unwrap();
        }
    }

    /// A linked game's checksums are read only when the caller passes
    /// `linked` AND the link is allowed online when the child reads it;
    /// without `linked` the strict read refuses the link.
    #[test]
    fn the_hashes_job_follows_a_library_link_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().join("games");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&games).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("real.bin"), b"linked game bytes").unwrap();
        std::os::unix::fs::symlink(elsewhere.join("real.bin"), games.join("Game.bin")).unwrap();
        let link = games.join("Game.bin");

        let strict = job("hashes", &[], &link).unwrap();
        assert!(strict.is_err(), "a link is refused without `linked`");
        // `linked` is checked again here: not authorised, not read.
        crate::scan_links::set_test_grants(Some(Default::default()));
        let unauthorised = job("hashes", &["linked"], &link).unwrap();
        assert!(unauthorised.is_err(), "{unauthorised:?}");

        let mut grants = crate::scan_links::OnlineLinkGrants::default();
        grants.authorise(&link).unwrap();
        crate::scan_links::set_test_grants(Some(grants));
        let followed = job("hashes", &["linked"], &link).unwrap().unwrap();
        let hashes: crate::identity_source::hashing::LocalHashes =
            serde_json::from_slice(&followed).unwrap();
        let plain = job("hashes", &[], &elsewhere.join("real.bin"))
            .unwrap()
            .unwrap();
        let plain: crate::identity_source::hashing::LocalHashes =
            serde_json::from_slice(&plain).unwrap();
        assert_eq!(hashes.sha1, plain.sha1);
        assert!(job("hashes", &["other"], &link).is_none());

        // The question alone, as the GUI asks it off its own thread.
        crate::scan_links::set_test_grants(Some(Default::default()));
        assert!(job("online", &[], &link).unwrap().is_err());
        let mut grants = crate::scan_links::OnlineLinkGrants::default();
        grants.authorise(&link).unwrap();
        crate::scan_links::set_test_grants(Some(grants));
        assert_eq!(job("online", &[], &link).unwrap(), Ok(Vec::new()));
        crate::scan_links::set_test_grants(None);
    }

    /// The real reader, through this test program.
    pub(super) fn real() -> SourceProber {
        let mut prober = SourceProber::new(
            std::env::current_exe().unwrap(),
            [
                "--exact",
                "source_availability::tests::helper_entry",
                "--nocapture",
                "--test-threads=1",
            ]
            .map(OsString::from)
            .to_vec(),
        );
        prober
            .environment
            .push(("EMUWIZ_SOURCE_PROBE_CHILD".into(), "1".into()));
        prober.with_own_ledger()
    }

    /// A pipe nobody writes to: listed at once, and opening it for reading
    /// blocks in the kernel for ever, as an aged-out remote file's read does.
    pub(super) fn stalling(dir: &Path) -> PathBuf {
        let pipe = dir.join("aged-out.bin");
        let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
        assert!(made.success());
        pipe
    }

    /// A stand-in reader that writes `lines`, then hangs if `hang`.
    fn says(dir: &Path, lines: &str, hang: bool) -> SourceProber {
        let pipe = dir.join("pipe");
        if hang && !pipe.exists() {
            assert!(
                Command::new("mkfifo")
                    .arg(&pipe)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let script = if hang {
            "echo $$ >> \"$1\"; printf '%s' \"$0\"; exec 3< \"$2\""
        } else {
            "printf '%s' \"$0\""
        };
        SourceProber::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                script.into(),
                lines.into(),
                dir.join("pids").into(),
                pipe.into(),
            ],
        )
        .with_own_ledger()
    }

    fn running(dir: &Path) -> Vec<i32> {
        fs::read_to_string(dir.join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.parse().ok())
            .filter(|pid| Path::new(&format!("/proc/{pid}")).exists())
            .collect()
    }

    #[test]
    fn a_file_that_answers_is_available_and_only_its_start_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game.bin");
        fs::write(&file, vec![7u8; 3 * PROBE_READ_BYTES]).unwrap();
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        let result = real().probe_as(&file, Storage::Remote);
        assert_eq!(result.availability, Availability::Available, "{result:?}");
        assert_eq!(result.bytes_read, PROBE_READ_BYTES as u64);
        assert!(result.reader_ended);
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);

        let small = dir.path().join("small.bin");
        fs::write(&small, b"abc").unwrap();
        let result = real().probe_as(&small, Storage::Remote);
        assert_eq!(
            (result.availability, result.bytes_read),
            (Availability::Available, 3)
        );
    }

    #[test]
    fn folders_empty_files_and_missing_files_need_no_read() {
        let dir = tempfile::tempdir().unwrap();
        let prober = real();
        let folder = prober.probe_as(dir.path(), Storage::Remote);
        assert_eq!(
            (folder.availability, folder.bytes_read),
            (Availability::Available, 0)
        );
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            prober.probe_as(&empty, Storage::Remote).availability,
            Availability::Available
        );
        let missing = prober.probe_as(&dir.path().join("gone"), Storage::Remote);
        // The folder answered without it: missing, not "unavailable".
        assert_eq!(missing.availability, Availability::Missing);
        assert_eq!(missing.detail, "The file is not there.");
    }

    #[test]
    fn a_local_file_is_not_probed_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game.bin");
        fs::write(&file, b"x").unwrap();
        // A reader that cannot be started: it must never be asked for.
        let prober =
            SourceProber::new(dir.path().join("no such program"), Vec::new()).with_own_ledger();
        let result = prober.probe(&file);
        if result.storage == Storage::Local {
            assert_eq!(result.availability, Availability::Available);
            assert_eq!(result.bytes_read, 0);
        } else {
            // A temporary folder the mount table does not call local: asked
            // for, and a check that cannot start never holds a game back.
            assert!(result.detail.starts_with("Not probed"));
        }
    }

    #[test]
    fn a_listed_file_whose_read_stalls_is_aged_out_within_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let file = stalling(dir.path());
        let mut prober = real();
        prober.deadline = Duration::from_millis(600);
        let started = Instant::now();
        let result = prober.probe_as(&file, Storage::Remote);
        let took = started.elapsed();
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        assert_eq!(result.bytes_read, 0);
        assert!(!result.availability.playable());
        // The deadline, the grace and room for a busy machine: never the
        // half minute the read itself would have taken.
        assert!(took < Duration::from_secs(5), "{took:?}");
        // The stopped reader is gone and reaped: nothing is left stuck.
        assert!(result.reader_ended);
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn storage_that_never_answers_is_unavailable_and_its_reader_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let mut prober = says(dir.path(), "", true);
        prober.deadline = Duration::from_millis(400);
        let started = Instant::now();
        let result = prober.probe_as(Path::new("/x"), Storage::Remote);
        // No answer in time is its own answer, never "missing".
        assert_eq!(result.availability, Availability::TimedOut, "{result:?}");
        assert_eq!(result.detail, "The storage did not answer in time.");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(result.reader_ended);
        assert!(running(dir.path()).is_empty());

        // Listed, then hung: aged out, from a reader stopped mid-way.
        let mut prober = says(dir.path(), "EMUWIZ-SOURCE-PROBE listed 900\n", true);
        prober.deadline = Duration::from_millis(400);
        let result = prober.probe_as(Path::new("/x"), Storage::Remote);
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        assert!(running(dir.path()).is_empty());
    }

    #[test]
    fn answers_are_classified_and_never_trusted_past_the_budget() {
        let dir = tempfile::tempdir().unwrap();
        let probe = |lines: &str| {
            says(dir.path(), lines, false)
                .probe_as(Path::new("/x"), Storage::Remote)
                .availability
        };
        let line = |text: &str| format!("{ANSWER}{text}\n");
        assert_eq!(
            probe(&(line("listed 900") + &line("read 900"))),
            Availability::Available
        );
        // Listed with a size, and not one byte delivered.
        assert_eq!(
            probe(&(line("listed 900") + &line("read 0"))),
            Availability::AgedOut
        );
        assert_eq!(
            probe(&(line("listed 900") + &line("unreadable"))),
            Availability::Unavailable
        );
        assert_eq!(probe(&line("listed 900")), Availability::Unavailable);
        // More than the budget was never read by this reader: not believed.
        assert_eq!(
            probe(&(line("listed 9000") + &line("read 9000"))),
            Availability::Unavailable
        );
        assert_eq!(probe(&line("absent")), Availability::Missing);
        assert_eq!(probe(&line("absent-collection")), Availability::Offline);
        assert_eq!(probe(""), Availability::Unavailable);
        assert_eq!(probe("read 900\n"), Availability::Unavailable);

        let mut slow = says(dir.path(), &(line("listed 9") + &line("read 9")), false);
        slow.slow_after = Duration::ZERO;
        let result = slow.probe_as(Path::new("/x"), Storage::Remote);
        assert_eq!(result.availability, Availability::Slow);
        assert!(result.availability.playable());

        // A check that cannot be started says nothing against the storage.
        let missing = SourceProber::new(dir.path().join("no such program"), Vec::new())
            .with_own_ledger()
            .probe_as(Path::new("/x"), Storage::Remote);
        assert!(missing.availability.playable());
        assert!(missing.detail.starts_with("Not probed"));
    }

    #[test]
    fn no_more_readers_start_on_a_mount_while_too_many_there_have_not_ended() {
        let dir = tempfile::tempdir().unwrap();
        let prober = says(dir.path(), "EMUWIZ-SOURCE-PROBE folder\n", false);
        let (hung, healthy) = (Some(41), Some(42));
        let held: Vec<Slot> = (0..MAX_PER_MOUNT)
            .map(|_| prober.ledger.reserve(hung).unwrap())
            .collect();
        let result = prober.probe_on(Path::new("/x"), Storage::Remote, hung);
        assert_eq!(result.availability, Availability::NotChecked);
        assert!(!result.availability.playable());
        assert_eq!(
            result.detail,
            format!("Not checked: {MAX_PER_MOUNT} earlier checks of this storage have not ended.")
        );
        // Another mount is still checked: one hung mount holds back no other.
        assert_eq!(
            prober
                .probe_on(Path::new("/x"), Storage::Remote, healthy)
                .availability,
            Availability::Available
        );
        drop(held);
        assert_eq!(prober.stuck(), 0);
        assert_eq!(
            prober
                .probe_on(Path::new("/x"), Storage::Remote, hung)
                .availability,
            Availability::Available
        );
    }

    #[test]
    fn stuck_readers_everywhere_hold_back_only_storage_that_hung_itself() {
        let ledger = Arc::<Ledger>::default();
        let mut held = Vec::new();
        for mount in 0..4u64 {
            for _ in 0..MAX_PER_MOUNT {
                let mut slot = ledger.reserve(Some(mount)).unwrap();
                slot.set_stuck();
                held.push(slot);
            }
        }
        // Storage that has not hung is checked whatever hangs elsewhere.
        let mut fresh = ledger.reserve(Some(4)).unwrap();
        fresh.set_stuck();
        // Once it hangs too, it waits for the stuck readers everywhere.
        let full = ledger.reserve(Some(4)).unwrap_err();
        assert_eq!(
            refusal_detail(full),
            "Not checked: 1 earlier checks of this storage, and 13 of all storage, have not ended."
        );
        assert!(ledger.reserve(Some(5)).is_ok());
        drop(held);
        drop(fresh);
        assert_eq!(ledger.total(), 0);
        assert!(ledger.reserve(Some(4)).is_ok());
    }

    #[test]
    fn many_healthy_mounts_checked_at_once_all_answer() {
        let prober = SourceProber::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "sleep 0.3; printf 'EMUWIZ-SOURCE-PROBE folder\\n'".into(),
            ],
        )
        .with_own_ledger();
        let mounts = MAX_ALIVE as u64 + 1;
        let barrier = std::sync::Barrier::new(mounts as usize);
        let answers: Vec<ProbeResult> = std::thread::scope(|scope| {
            let looks: Vec<_> = (0..mounts)
                .map(|mount| {
                    let (prober, barrier) = (&prober, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        prober.probe_on(Path::new("/x"), Storage::Remote, Some(100 + mount))
                    })
                })
                .collect();
            looks.into_iter().map(|look| look.join().unwrap()).collect()
        });
        for answer in &answers {
            assert_eq!(answer.availability, Availability::Available, "{answer:?}");
        }
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn the_check_and_the_count_are_one_step() {
        let ledger = Arc::<Ledger>::default();
        let barrier = std::sync::Barrier::new(32);
        let won = std::thread::scope(|scope| {
            let tries: Vec<_> = (0..32)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        ledger.reserve(Some(7)).ok()
                    })
                })
                .collect();
            tries
                .into_iter()
                .filter_map(|t| t.join().unwrap())
                .collect::<Vec<Slot>>()
        });
        assert_eq!(won.len(), MAX_PER_MOUNT);
        drop(won);
        assert_eq!(ledger.total(), 0);
    }

    #[test]
    fn every_prober_counts_against_the_same_readers() {
        // Two probers made apart, as a page refresh and a card would.
        let a = SourceProber::new("/bin/true".into(), Vec::new());
        let b = SourceProber::live();
        assert!(Arc::ptr_eq(&a.ledger, &b.ledger));
        // A mount id no real mount has, so no other test meets it.
        let mount = Some(u64::MAX - 7);
        let held: Vec<Slot> = (0..MAX_PER_MOUNT)
            .map(|_| a.ledger.reserve(mount).unwrap())
            .collect();
        assert_eq!(
            b.probe_on(Path::new("/x"), Storage::Remote, mount)
                .availability,
            Availability::NotChecked
        );
        drop(held);
    }

    #[test]
    fn the_live_reader_is_the_running_image() {
        let live = SourceProber::live();
        assert_eq!(live.program, Path::new("/proc/self/exe"));
        assert_eq!(live.leading, [OsString::from(HELPER_ARGUMENT)]);
    }

    fn pipe_writer(pipe: &Path) -> fs::File {
        fs::OpenOptions::new().write(true).open(pipe).unwrap()
    }

    #[test]
    fn a_bounded_read_hands_over_exactly_the_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let prober = real();
        // Bytes that look like the reader's own lines, and more than a pipe
        // holds at once.
        let mut content = format!("x\n{ANSWER}bytes 3\n{ANSWER}end\n").into_bytes();
        content.extend((0..300_000u32).map(|n| (n % 251) as u8));
        let file = dir.path().join("gamelist.xml");
        fs::write(&file, &content).unwrap();
        let read = prober.read_on(&file, 1 << 20, Storage::Remote, None);
        assert_eq!(read.as_deref(), Ok(content.as_slice()));
        let cue = dir.path().join("game.cue");
        fs::write(&cue, b"FILE \"game.bin\" BINARY\n").unwrap();
        assert_eq!(
            prober.read_on(&cue, 4096, Storage::Remote, None).unwrap(),
            b"FILE \"game.bin\" BINARY\n"
        );
        let empty = dir.path().join("empty.m3u");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            prober.read_on(&empty, 4096, Storage::Remote, None),
            Ok(Vec::new())
        );
        // On this computer's own disks it is read here, with no reader.
        let unstartable =
            SourceProber::new(dir.path().join("no such program"), Vec::new()).with_own_ledger();
        if Mounts::live().place(&cue).storage == Storage::Local {
            assert_eq!(
                unstartable.read_bounded(&cue, 4096).unwrap(),
                b"FILE \"game.bin\" BINARY\n"
            );
        }
        assert_eq!(prober.stuck(), 0);
    }

    /// A whole-file job (here the cheat key: SHA-256, CRC32, size) runs in
    /// the reader, hands back only its answer, gives the same answer as the
    /// function run in place, and on a file whose read never comes is
    /// stopped at the deadline for the file's listed size, or at once when
    /// its answer is no longer wanted.
    #[test]
    fn a_job_runs_in_the_reader_and_a_stalled_one_is_stopped_at_its_deadline() {
        use sha2::Digest;
        let dir = tempfile::tempdir().unwrap();
        let place = |storage, mount_id| Place {
            storage,
            mount_id,
            absent: false,
            through_link: false,
        };
        let remote = place(Storage::Remote, Some(41));
        let file = dir.path().join("game.bin");
        let bytes = vec![5u8; 300_000];
        fs::write(&file, &bytes).unwrap();
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        let Bounded::Answered(Ok(answer)) = prober.job_at("cheat-key", &[], &file, &remote, None)
        else {
            panic!("no answer");
        };
        assert_eq!(answer.len(), 44);
        assert_eq!(answer[..32], sha2::Sha256::digest(&bytes)[..]);
        assert_eq!(answer[36..], 300_000u64.to_le_bytes());
        assert_eq!(
            prober.job_at("cheat-key", &[], &file, &place(Storage::Local, None), None),
            Bounded::Answered(Ok(answer))
        );
        // A refusal's words come back as the job's own answer.
        assert!(matches!(
            prober.job_at("nkit", &["GameCube"], &file, &remote, None),
            Bounded::Answered(_)
        ));
        assert_eq!(
            prober.job_at("no-such-job", &[], &file, &remote, None),
            Bounded::Unreadable("The storage could not be read.".into())
        );
        assert_eq!(prober.stuck(), 0);

        // Listed, and its read never comes.
        let pipe = stalling(dir.path());
        prober.deadline = Duration::from_millis(1000);
        let started = Instant::now();
        assert_eq!(
            prober.job_at("cheat-key", &[], &pipe, &remote, None),
            Bounded::Stalled
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(prober.mount_state_at(&remote).stalled());
        // No longer wanted: stopped at once, and that says nothing of the mount.
        prober.forget_mount_at(&remote);
        prober.deadline = Duration::from_secs(30);
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let started = Instant::now();
        assert_eq!(
            prober.job_at("cheat-key", &[], &pipe, &remote, Some(&cancel)),
            Bounded::NotStarted
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!prober.mount_state_at(&remote).stalled());
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "a reader is still counted");
            std::thread::sleep(POLL);
        }
    }

    #[test]
    fn bounded_stat_list_link_and_prefix_answer_through_the_reader() {
        let dir = tempfile::tempdir().unwrap();
        let prober = real();
        let remote = Place {
            storage: Storage::Remote,
            mount_id: None,
            absent: false,
            through_link: false,
        };
        let file = dir.path().join("game.iso");
        fs::write(&file, vec![7u8; 10_000]).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("game.iso", &link).unwrap();
        // Stat: the same facts the file system gives, link followed or not.
        let facts = prober.stat_at(&file, true, &remote).answered().unwrap();
        let local = FileFacts::of(&fs::metadata(&file).unwrap());
        assert_eq!(facts, local);
        assert!(facts.is_file() && facts.modified_time().is_some());
        assert_eq!(
            facts.modified_time(),
            fs::metadata(&file).unwrap().modified().ok()
        );
        assert!(
            prober
                .stat_at(&link, false, &remote)
                .answered()
                .unwrap()
                .is_symlink()
        );
        assert!(
            prober
                .stat_at(&link, true, &remote)
                .answered()
                .unwrap()
                .is_file()
        );
        assert!(
            prober
                .stat_at(dir.path(), true, &remote)
                .answered()
                .unwrap()
                .is_dir()
        );
        assert_eq!(
            prober.stat_at(&dir.path().join("gone"), false, &remote),
            Bounded::Absent
        );
        // Names only, capped, and it says when there were more.
        for n in 0..5 {
            fs::write(dir.path().join(format!("extra {n}\n.bin")), b"").unwrap();
        }
        let mut all = prober
            .list_at(dir.path(), 4096, &remote)
            .answered()
            .unwrap();
        all.names.sort();
        let mut here: Vec<OsString> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        here.sort();
        assert_eq!(all.names, here);
        assert!(!all.truncated);
        let some = prober.list_at(dir.path(), 3, &remote).answered().unwrap();
        assert_eq!((some.names.len(), some.truncated), (3, true));
        assert!(matches!(
            prober.list_at(&file, 10, &remote),
            Bounded::Unreadable(_)
        ));
        assert_eq!(
            prober.list_at(&dir.path().join("gone"), 10, &remote),
            Bounded::Absent
        );
        // Links.
        assert_eq!(
            prober.read_link_at(&link, &remote),
            Bounded::Answered(PathBuf::from("game.iso"))
        );
        assert!(matches!(
            prober.read_link_at(&file, &remote),
            Bounded::Unreadable(_)
        ));
        assert_eq!(
            prober.read_link_at(&dir.path().join("gone"), &remote),
            Bounded::Absent
        );
        // The start of a file, and no more than it has.
        assert_eq!(
            prober.read_prefix_at(&file, 512, &remote),
            Bounded::Answered(vec![7u8; 512])
        );
        assert_eq!(
            prober
                .read_prefix_at(&file, 100_000, &remote)
                .answered()
                .unwrap()
                .len(),
            10_000
        );
        // On local disks the same answers come without a reader.
        let unstartable =
            SourceProber::new(dir.path().join("no such program"), Vec::new()).with_own_ledger();
        if Mounts::live().place(&file).storage == Storage::Local {
            assert_eq!(
                unstartable.stat_bounded(&file, true),
                Bounded::Answered(local)
            );
            assert_eq!(
                unstartable.read_prefix_bounded(&file, 4),
                Bounded::Answered(vec![7u8; 4])
            );
            assert_eq!(
                unstartable.read_link_bounded(&link),
                Bounded::Answered(PathBuf::from("game.iso"))
            );
            assert_eq!(
                unstartable
                    .list_bounded(dir.path(), 2)
                    .answered()
                    .unwrap()
                    .names
                    .len(),
                2
            );
        }
        // The mount is remembered as answering, with no reader started.
        assert!(matches!(
            prober.mount_state_at(&remote),
            MountState::Answering { .. }
        ));
        // A reader that never answers: stalled, and remembered so.
        let hung = says(dir.path(), "", true).with_readers_the_kernel_keeps(Duration::ZERO);
        let mut hung = hung;
        hung.deadline = Duration::from_millis(100);
        assert_eq!(hung.stat_at(&file, true, &remote), Bounded::Stalled);
        assert!(hung.mount_state_at(&remote).stalled());
        // With the budget spent nothing is asked, and it says so.
        let spent: Vec<_> = (1..MAX_PER_MOUNT)
            .map(|_| hung.ledger.reserve(budget_of(None, &file)).unwrap())
            .collect();
        assert_eq!(hung.stat_at(&file, true, &remote), Bounded::BudgetSpent);
        drop(spent);
        // Evidence: inode counts only on local disks.
        assert!(facts.change_evidence(Storage::Local).inode.is_some());
        assert!(facts.change_evidence(Storage::Remote).inode.is_none());
        assert_eq!(prober.stuck(), 0);
    }

    /// No reader could be started at all: nothing stays counted, a probe
    /// says it was not looked at (never an answer from the storage), and a
    /// read hands nothing over.
    #[test]
    fn a_reader_that_cannot_be_started_counts_nothing_and_is_not_an_answer() {
        let prober =
            SourceProber::new("/nonexistent/emuwiz-reader".into(), Vec::new()).with_own_ledger();
        let result = prober.probe_on(Path::new("/x"), Storage::Remote, Some(1));
        assert!(result.reader_not_started(), "{result:?}");
        assert_eq!(prober.stuck(), 0);
        assert!(matches!(
            prober.read_on(Path::new("/x"), 4096, Storage::Remote, Some(1)),
            Err(ReadRefusal::Storage(refused)) if refused.availability == Availability::Unavailable
        ));
        assert_eq!(prober.stuck(), 0);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game.bin");
        fs::write(&file, b"data").unwrap();
        assert!(
            !real()
                .probe_on(&file, Storage::Remote, Some(1))
                .reader_not_started()
        );
    }

    #[test]
    fn a_reader_that_hands_over_more_than_was_asked_for_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let much = "x".repeat(16 + READ_SLACK + 4096);
        let read =
            says(dir.path(), &much, false).read_on(Path::new("/x"), 16, Storage::Remote, Some(1));
        let Err(ReadRefusal::Storage(refused)) = read else {
            panic!("{read:?}");
        };
        assert_eq!(
            refused.detail,
            "The reader handed over more than was asked for."
        );
    }

    /// With readers set aside all over, storage that has stuck readers of
    /// its own is not asked, and the refusal says both counts.
    #[test]
    fn the_refusal_for_the_whole_process_cap_says_both_counts() {
        let dir = tempfile::tempdir().unwrap();
        let prober = says(dir.path(), "", false);
        let mut held = Vec::new();
        for mount in 0..(MAX_ALIVE / MAX_PER_MOUNT) as u64 {
            for _ in 0..MAX_PER_MOUNT {
                let mut slot = prober.ledger.reserve(Some(mount)).unwrap();
                slot.set_stuck();
                held.push(slot);
            }
        }
        let mut own = prober.ledger.reserve(Some(99)).unwrap();
        own.set_stuck();
        let result = prober.probe_on(Path::new("/x"), Storage::Remote, Some(99));
        assert_eq!(result.availability, Availability::NotChecked);
        assert_eq!(
            result.detail,
            format!(
                "Not checked: 1 earlier checks of this storage, and {} of all storage, have not ended.",
                MAX_ALIVE + 1
            )
        );
        // Storage with no stuck reader of its own is still asked.
        assert_ne!(
            prober
                .probe_on(Path::new("/x"), Storage::Remote, Some(100))
                .availability,
            Availability::NotChecked
        );
    }

    #[test]
    fn a_reader_inside_this_process_counts_and_an_overdue_one_marks_its_mount() {
        let prober = SourceProber::new("/bin/true".into(), Vec::new()).with_own_ledger();
        let remote = Place {
            storage: Storage::Remote,
            mount_id: Some(5),
            absent: false,
            through_link: false,
        };
        let permits: Vec<Permit> = (0..MAX_PER_MOUNT)
            .map(|_| prober.permit_at(&remote, Duration::from_secs(60)).unwrap())
            .collect();
        assert_eq!(prober.stuck(), MAX_PER_MOUNT);
        assert_eq!(
            prober
                .permit_at(&remote, Duration::from_secs(60))
                .unwrap_err(),
            MAX_PER_MOUNT
        );
        assert_eq!(prober.mount_state_at(&remote), MountState::Unknown);
        drop(permits);
        assert_eq!(prober.stuck(), 0);
        let late = prober.permit_at(&remote, Duration::ZERO).unwrap();
        assert!(prober.mount_state_at(&remote).stalled());
        // Recheck forgets; the held reader is said once, not again.
        prober.forget_mount_at(&remote);
        assert_eq!(prober.mount_state_at(&remote), MountState::Unknown);
        drop(late);
    }

    #[test]
    fn more_than_max_bytes_is_refused_never_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.xml");
        fs::write(&file, vec![b'a'; 5000]).unwrap();
        let too_large = Err(ReadRefusal::TooLarge {
            size: 5000,
            max: 4096,
        });
        assert_eq!(
            real().read_on(&file, 4096, Storage::Remote, None),
            too_large
        );
        assert_eq!(read_local(&file, 4096).map(|(bytes, _)| bytes), too_large);
        assert_eq!(
            real()
                .read_on(&file, 5000, Storage::Remote, None)
                .unwrap()
                .len(),
            5000
        );
        assert!(matches!(
            real().read_on(&file, MAX_READ_BYTES + 1, Storage::Remote, None),
            Err(ReadRefusal::TooLarge { .. })
        ));
        // Missing files and folders say so.
        let missing = real().read_on(&dir.path().join("gone"), 4096, Storage::Remote, None);
        assert!(
            matches!(&missing, Err(ReadRefusal::Storage(r)) if r.detail == "The file is not there."),
            "{missing:?}"
        );
        assert!(matches!(
            real().read_on(dir.path(), 4096, Storage::Remote, None),
            Err(ReadRefusal::Storage(r)) if r.availability == Availability::Unavailable
        ));
    }

    #[test]
    fn the_read_deadline_grows_with_size_up_to_a_ceiling() {
        let prober = real();
        assert!(prober.read_deadline(4096) < prober.deadline + Duration::from_millis(10));
        assert!(prober.read_deadline(4 << 20) > prober.read_deadline(4096));
        assert_eq!(prober.read_deadline(MAX_READ_BYTES), READ_CEILING);
    }

    /// Regression: a whole read compared the bytes against a look at the
    /// NAME taken before the file was opened, and never looked again. A
    /// file replaced between being listed and being opened was handed over
    /// as the file that was listed.
    #[test]
    fn a_file_replaced_between_listing_and_opening_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gamelist.xml");
        fs::write(&file, b"<gameList>one</gameList>").unwrap();
        let other = dir.path().join("other.xml");
        // Same length, another file: only its identity tells them apart.
        fs::write(&other, b"<gameList>two</gameList>").unwrap();
        let whole = read_through_one_descriptor(
            &file,
            4096,
            true,
            |listed| {
                assert_eq!(listed, Some(24));
                fs::rename(&other, &file).unwrap();
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert!(matches!(whole, Whole::Changed), "the replacement was read");
    }

    /// The reader's own `short` branch: a regular file whose read does not
    /// come to the length its descriptor shows is never handed over as the
    /// file. (A file under /proc is listed with no length and delivers
    /// some: the same disagreement storage that cuts a file short shows.)
    #[test]
    fn a_read_that_does_not_come_to_the_files_length_is_short_not_the_file() {
        let whole = read_through_one_descriptor(
            Path::new("/proc/self/stat"),
            1 << 16,
            true,
            |listed| {
                assert_eq!(listed, Some(0));
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert!(matches!(whole, Whole::Short(read) if read > 0));
        // And through the reader: refused, nothing handed over.
        assert!(
            real()
                .read_whole_as(Path::new("/proc/self/stat"), 1 << 16, Storage::Remote)
                .is_err()
        );
    }

    /// Regression: nothing looked at the file after the read, so a file
    /// rewritten while it was being read, to the same length, was handed
    /// over as a complete, unchanged file.
    #[test]
    fn a_same_length_rewrite_during_the_read_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gamelist.xml");
        fs::write(&file, b"<gameList>one</gameList>").unwrap();
        let rewrite = || {
            // Past the file system's timestamp tick.
            std::thread::sleep(Duration::from_millis(50));
            use std::io::{Seek, SeekFrom};
            let mut same = fs::OpenOptions::new().write(true).open(&file).unwrap();
            same.seek(SeekFrom::Start(10)).unwrap();
            same.write_all(b"TWO").unwrap();
            same.sync_all().unwrap();
        };
        let whole = read_through_one_descriptor(&file, 4096, true, |_| Ok(()), rewrite).unwrap();
        assert!(matches!(whole, Whole::Changed), "the rewrite was not seen");
        assert_eq!(fs::metadata(&file).unwrap().len(), 24);
        // Left alone, the same file is read, with the state it was read from.
        let Ok((bytes, state)) = read_local(&file, 4096) else {
            panic!("not read");
        };
        assert_eq!(bytes, b"<gameList>TWO</gameList>");
        assert_eq!(state, FileState::of(&fs::metadata(&file).unwrap()));
        // And through the reader: the same bytes and the same state.
        assert_eq!(
            real().read_whole_as(&file, 4096, Storage::Remote).unwrap(),
            (bytes, state)
        );
        // A refusal for change says so.
        let refused = ReadRefusal::Storage(ProbeResult {
            availability: Availability::Unavailable,
            storage: Storage::Remote,
            elapsed: Duration::ZERO,
            bytes_read: 0,
            reader_ended: true,
            detail: CHANGED_WHILE_READ.into(),
        });
        assert!(refused.changed_while_read());
    }

    /// Regression: the deadline grew with the bytes ASKED for, so a small
    /// stalled file asked for with a 16 MiB allowance was waited for as if
    /// it were 16 MiB (about 20 s). It is refused at about the base deadline.
    #[test]
    fn a_small_stalled_file_asked_with_a_large_cap_is_refused_at_the_base_deadline() {
        let dir = tempfile::tempdir().unwrap();
        // Listed with no bytes; its read never comes.
        let pipe = stalling(dir.path());
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        prober.deadline = Duration::from_millis(1000);
        let cap = 16 << 20;
        // What the old code waited: several times the base deadline.
        assert!(prober.read_deadline(cap) > prober.deadline + Duration::from_secs(8));
        let started = Instant::now();
        let read = prober.read_on(&pipe, cap, Storage::Remote, Some(6));
        let took = started.elapsed();
        assert!(
            took < prober.deadline + Duration::from_secs(3),
            "waited {took:?} for a file listed with no bytes"
        );
        let Err(ReadRefusal::Storage(result)) = read else {
            panic!("{read:?}");
        };
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "the reader is still counted");
            std::thread::sleep(POLL);
        }
    }

    #[test]
    fn a_stalled_read_ends_at_its_deadline_and_its_reader_stays_counted() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = stalling(dir.path());
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        // Room for the reader to start and say the file is listed on a busy
        // machine; the read itself never comes.
        prober.deadline = Duration::from_millis(1000);
        let started = Instant::now();
        let read = prober.read_on(&pipe, 4096, Storage::Remote, Some(5));
        assert!(started.elapsed() < Duration::from_secs(5));
        let Err(ReadRefusal::Storage(result)) = read else {
            panic!("{read:?}");
        };
        assert_eq!(result.availability, Availability::AgedOut, "{result:?}");
        assert!(!result.reader_ended);
        assert_eq!(prober.stuck(), 1);
        // The storage answers: the reader ends and only then is let go.
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "the reader is still counted");
            std::thread::sleep(POLL);
        }
    }

    #[test]
    fn reads_and_probes_share_one_budget_and_capacity_returns_when_the_storage_answers() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = stalling(dir.path());
        let answering = dir.path().join("game.cue");
        fs::write(&answering, b"TRACK 01 MODE1/2352\n").unwrap();
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        prober.deadline = Duration::from_millis(400);
        let mount = Some(9);
        let mut limited = 0;
        for press in 0..4 * MAX_PER_MOUNT {
            let refused = if press % 2 == 0 {
                match prober.read_on(&pipe, 4096, Storage::Remote, mount) {
                    Err(ReadRefusal::Storage(result)) => result,
                    other => panic!("{other:?}"),
                }
            } else {
                prober.probe_on(&pipe, Storage::Remote, mount)
            };
            assert!(prober.stuck() <= MAX_PER_MOUNT, "{}", prober.stuck());
            if refused.availability == Availability::NotChecked {
                limited += 1;
                assert_eq!(
                    refused.detail,
                    format!(
                        "Not checked: {MAX_PER_MOUNT} earlier checks of this storage have not ended."
                    )
                );
            } else {
                assert!(!refused.reader_ended);
            }
        }
        assert_eq!(prober.stuck(), MAX_PER_MOUNT);
        assert_eq!(limited, 3 * MAX_PER_MOUNT);
        // At the limit a file that would answer is not read either: the
        // budget is the storage's, whatever the file.
        assert!(matches!(
            prober.read_on(&answering, 4096, Storage::Remote, mount),
            Err(ReadRefusal::Storage(r)) if r.availability == Availability::NotChecked
        ));
        // The storage answers: every held reader ends, the room comes back.
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "readers still counted");
            std::thread::sleep(POLL);
        }
        assert_eq!(
            prober
                .read_on(&answering, 4096, Storage::Remote, mount)
                .unwrap(),
            b"TRACK 01 MODE1/2352\n"
        );
        assert_eq!(
            prober
                .probe_on(&answering, Storage::Remote, mount)
                .availability,
            Availability::Available
        );
        assert_eq!(prober.stuck(), 0);
    }

    /// One probe of a real file its storage lists but no longer delivers:
    /// the production path (mount table, real reader, real deadline). Reads
    /// at most the probe's few kilobytes of that one path, once.
    #[test]
    #[ignore = "needs a real aged-out remote file"]
    fn a_real_aged_out_file() {
        let Some(file) = std::env::var_os("EMUWIZ_AGED_OUT_FILE").map(PathBuf::from) else {
            return;
        };
        let mut prober = real();
        prober.deadline = DEADLINE;
        let started = Instant::now();
        let result = prober.probe(&file);
        println!(
            "probe: {:?} storage {:?} in {:?} (reader ended {}, {} bytes): {}",
            result.availability,
            result.storage,
            started.elapsed(),
            result.reader_ended,
            result.bytes_read,
            result.detail
        );
        assert!(!result.availability.playable(), "{result:?}");
        assert!(started.elapsed() < DEADLINE + GRACE + Duration::from_secs(2));
    }

    /// Against a real FUSE mount whose reads stall, fail or deliver nothing,
    /// as an aged-out remote item's do: `scripts/qa/unavailable_source_fixture.py`,
    /// started by hand (CI has no FUSE). Run with
    /// `EMUWIZ_UNAVAILABLE_FIXTURE=<mountpoint>:<control folder>` and
    /// `--ignored`; it switches the fixture's modes and leaves it delivering.
    #[test]
    #[ignore = "needs a mounted scripts/qa/unavailable_source_fixture.py"]
    fn a_real_fuse_mount_that_stops_delivering_is_caught_and_its_reader_reaped() {
        let fixture = std::env::var("EMUWIZ_UNAVAILABLE_FIXTURE")
            .expect("EMUWIZ_UNAVAILABLE_FIXTURE=<mountpoint>:<control folder>");
        let (mountpoint, control) = fixture.split_once(':').unwrap();
        let (mountpoint, control) = (Path::new(mountpoint), Path::new(control));
        let file = fs::read_dir(mountpoint)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_file())
            .expect("a file in the fixture");
        let size = fs::metadata(&file).unwrap().len();
        assert!(size > PROBE_READ_BYTES as u64, "use a file over 4 KiB");
        let set = |mode: &str| fs::write(control.join("mode"), mode).unwrap();
        let reads = || fs::read_to_string(control.join("reads.log")).unwrap_or_default();
        let mut prober = real();
        prober.deadline = Duration::from_millis(800);

        // Not taken for this computer's own disks: the probe is asked.
        set("deliver");
        let before = reads().lines().count();
        let delivering = prober.probe(&file);
        assert_ne!(delivering.storage, Storage::Local, "{delivering:?}");
        assert_eq!(delivering.availability, Availability::Available);
        assert_eq!(delivering.bytes_read, PROBE_READ_BYTES as u64);
        // What the storage was asked for: the first 4 KiB, nothing more.
        let asked: u64 = reads()
            .lines()
            .skip(before)
            .map(|line| line.split(' ').nth(2).unwrap().parse::<u64>().unwrap())
            .sum();
        assert!(asked <= PROBE_READ_BYTES as u64, "asked for {asked} bytes");

        set("eio");
        let failing = prober.probe(&file);
        assert_eq!(failing.availability, Availability::Unavailable);
        assert_eq!(failing.detail, "The file is listed, but reading it failed.");

        set("empty");
        let empty = prober.probe(&file);
        assert_eq!(empty.availability, Availability::AgedOut, "{empty:?}");

        // The read is taken by the FUSE server and never answered: the
        // kernel keeps even a killed reader until the server answers.
        set("stall");
        let started = Instant::now();
        let stalled = prober.probe(&file);
        let took = started.elapsed();
        assert_eq!(stalled.availability, Availability::AgedOut, "{stalled:?}");
        assert!(!stalled.availability.playable());
        assert!(took < Duration::from_secs(3), "{took:?}");
        assert!(!stalled.reader_ended, "{stalled:?}");
        assert_eq!(prober.stuck(), 1);
        // Once the storage answers, the set-aside reader is reaped.
        set("deliver");
        let until = Instant::now() + Duration::from_secs(10);
        while prober.stuck() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(prober.stuck(), 0, "the stopped reader was never reaped");
        assert_eq!(
            prober.probe(&file).availability,
            Availability::Available,
            "a retry after the storage recovers is playable"
        );
    }

    #[test]
    fn read_as_reads_a_stalling_file_through_the_reader_and_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = stalling(dir.path());
        let mut prober = real().with_readers_the_kernel_keeps(Duration::from_millis(50));
        prober.deadline = Duration::from_millis(1000);
        // Read as remote storage: by the reader, never here, so the stall
        // ends at the deadline and the reader stays counted.
        let started = Instant::now();
        let read = prober.read_as(&pipe, 4096, Storage::Remote);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(&read, Err(ReadRefusal::Storage(r)) if !r.availability.playable() && !r.reader_ended),
            "{read:?}"
        );
        assert_eq!(prober.stuck(), 1);
        drop(pipe_writer(&pipe));
        let until = Instant::now() + Duration::from_secs(20);
        while prober.stuck() > 0 {
            assert!(Instant::now() < until, "the reader is still counted");
            std::thread::sleep(POLL);
        }
        // A writer that answers: the bytes come back whole.
        let writer = {
            let pipe = pipe.clone();
            std::thread::spawn(move || pipe_writer(&pipe).write_all(b"#EXTM3U\ndisc1.cue\n"))
        };
        assert_eq!(
            prober.read_as(&pipe, 4096, Storage::Remote).unwrap(),
            b"#EXTM3U\ndisc1.cue\n"
        );
        writer.join().unwrap().unwrap();
        assert_eq!(prober.stuck(), 0);
    }

    #[test]
    fn a_read_that_ends_before_the_listed_length_is_never_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let read = |lines: String| {
            says(dir.path(), &lines, false).read_on(Path::new("/x"), 4096, Storage::Remote, None)
        };
        // Listed at 900 bytes, three handed over as if complete.
        let short = read(format!(
            "\n{ANSWER}listed 900\n\n{ANSWER}bytes 3\nabc\n{ANSWER}end\n"
        ));
        assert!(
            matches!(&short, Err(ReadRefusal::Storage(r))
                if r.availability == Availability::AgedOut
                    && r.detail == "The file is listed at 900 bytes, but the storage delivered 3."),
            "{short:?}"
        );
        // The reader saying so itself.
        let said_short = read(format!("\n{ANSWER}listed 900\n\n{ANSWER}short 3\n"));
        assert!(
            matches!(&said_short, Err(ReadRefusal::Storage(r)) if r.availability == Availability::AgedOut),
            "{said_short:?}"
        );
        // All of it: handed over.
        assert_eq!(
            read(format!(
                "\n{ANSWER}listed 3\n\n{ANSWER}bytes 3\nabc\n{ANSWER}end\n"
            )),
            Ok(b"abc".to_vec())
        );
        // Not a regular file: no listed length to hold it to.
        assert_eq!(
            read(format!(
                "\n{ANSWER}stream\n\n{ANSWER}bytes 3\nabc\n{ANSWER}end\n"
            )),
            Ok(b"abc".to_vec())
        );
    }
}
