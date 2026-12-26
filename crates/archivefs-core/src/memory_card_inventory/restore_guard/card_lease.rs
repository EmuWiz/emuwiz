//! Kernel evidence of file access, independent of process identity.
//!
//! A Linux read lease (`F_SETLEASE`, `F_RDLCK`) on a card inode is granted
//! only while no process (any user, any container, inspectable or not) has
//! that inode open for writing, including writable shared mappings. While it
//! is held, any open of the inode for writing, or a truncate, breaks it: the
//! opener is held back by the kernel until we release the lease (or until
//! `fs.lease-break-time` expires, below), and we see the break. The lease says nothing about which programs are running; it
//! only proves that the inode was not opened for writing in the window.
//!
//! Before settling on the read lease, a write lease is taken on the same
//! descriptor and immediately downgraded. A write lease is granted only while
//! no other descriptor is open on the inode at all, readers included: the
//! kernel compares the inode's open-for-read and open-for-write counts
//! (`i_readcount`, `i_writecount`) with the lease holder's own descriptor.
//! `i_readcount` is maintained whenever file locking is built in
//! (`CONFIG_FILE_LOCKING`, which leases themselves require) or IMA is
//! enabled; this does not depend on IMA. So at the
//! moment of acquisition the kernel answers what a complete descriptor scan
//! would: nobody else has the card open. From then on the read lease catches
//! every new open for writing.
//!
//! Leases are trusted only on local filesystems where every write goes
//! through the leased inode. FUSE (mergerfs, rclone), overlayfs and network
//! filesystems can grant leases that writes through another path, a backing
//! store or another host never break; there the strict process scan alone
//! decides.
//!
//! A lease protects only for `fs.lease-break-time` (45 s by default) after a
//! break; after that the kernel lets the opener proceed. The lease then reads
//! as broken (`F_UNLCK`) for good, so no operation can report success, and
//! the identity and SHA-256 checks catch a write that got through
//! (RollbackFailed or UndoFailed, both files kept).
//!
//! The card operations hold these leases across their whole publication
//! window and only release them after any reversal (see `restore_guard`).
use super::*;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

/// Sent to us when a lease is broken. Its default action is to be ignored;
/// the kernel's default lease-break signal, SIGIO, would end the process.
const LEASE_BREAK_SIGNAL: libc::c_int = libc::SIGURG;
/// `F_SETSIG` (asm-generic/fcntl.h, every Linux architecture); not exported
/// by the `libc` crate.
const F_SETSIG: libc::c_int = 10;

/// A held read lease on one inode. Released on drop.
pub struct CardWriteLease {
    file: std::mem::ManuallyDrop<fs::File>,
    /// (device, inode), registered in `HELD_HERE` while held.
    key: (u64, u64),
}

/// Leases held by this process, with the thread that took each. A probe
/// refused because EmuWiz itself (another thread: a preview check, a
/// snapshot copy, another operation) holds a lease on the inode waits for it
/// to be released instead of reporting the card as in use. Only the wait is
/// affected; whether a lease is granted is still decided by the kernel.
static HELD_HERE: std::sync::Mutex<Vec<((u64, u64), std::thread::ThreadId)>> =
    std::sync::Mutex::new(Vec::new());
static RELEASED_HERE: std::sync::Condvar = std::sync::Condvar::new();
/// Longest wait for this process's own lease on the same card.
const IN_PROCESS_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// The same for a caller on the window's own thread.
const BRIEF_IN_PROCESS_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

/// Wait until no other thread of this process holds a lease on `key`.
/// False if none did (the holder is elsewhere) or the wait timed out.
fn wait_for_own_release(key: (u64, u64), deadline: std::time::Instant) -> bool {
    let me = std::thread::current().id();
    let held_elsewhere = |held: &Vec<((u64, u64), std::thread::ThreadId)>| {
        held.iter().any(|(k, owner)| *k == key && *owner != me)
    };
    let mut held = HELD_HERE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !held_elsewhere(&held) {
        return false;
    }
    while held_elsewhere(&held) {
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        held = RELEASED_HERE
            .wait_timeout(held, deadline - now)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0;
    }
    true
}

/// Attempts every file gets, 10 ms apart: about 100 ms.
const ATTEMPTS: u32 = 10;
const BETWEEN_ATTEMPTS: std::time::Duration = std::time::Duration::from_millis(10);
/// What one file may be asked about beyond [`ATTEMPTS`]: about 500 ms in all.
const EXTRA_FOR_A_FILE: std::time::Duration = std::time::Duration::from_millis(400);
/// What all files of one job may take together beyond their [`ATTEMPTS`].
const EXTRA_FOR_A_JOB: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a file that looks open elsewhere is asked about again.
///
/// Any process that forks holds a copy of every descriptor of its parent
/// until it executes, so a program EmuWiz itself starts at the wrong moment
/// makes a save look open in another program. On a busy computer that can
/// last longer than 100 ms.
///
/// Every file gets the same first attempts (about 100 ms). Only the time
/// beyond them is limited here, so a job over many files is never more
/// impatient than one that asks briefly.
#[derive(Debug)]
pub struct LeasePatience {
    /// What is left of the extra time, shared by all files asked with this.
    extra: std::sync::Mutex<std::time::Duration>,
    /// Longest wait, for one file, for a lease another thread of EmuWiz
    /// itself holds.
    own: std::time::Duration,
}

impl LeasePatience {
    pub(super) fn with_extra(extra: std::time::Duration) -> Self {
        Self {
            extra: std::sync::Mutex::new(extra),
            own: IN_PROCESS_WAIT,
        }
    }

    /// For one file: about 500 ms.
    pub fn one_file() -> Self {
        Self::with_extra(EXTRA_FOR_A_FILE)
    }

    /// For one job that asks about many files: about 500 ms for each, and
    /// two seconds of extra time for all of them together. After that each
    /// file still gets the first 100 ms.
    pub fn whole_job() -> Self {
        Self::with_extra(EXTRA_FOR_A_JOB)
    }

    /// About 100 ms for each file another program has open, and at most
    /// [`BRIEF_IN_PROCESS_WAIT`] more for each that EmuWiz itself holds. Not
    /// a limit for all files together. For callers on the window's own
    /// thread, which must not stand still for long.
    pub fn brief() -> Self {
        Self {
            own: BRIEF_IN_PROCESS_WAIT,
            ..Self::with_extra(std::time::Duration::ZERO)
        }
    }

    #[cfg(test)]
    pub(super) fn extra_left(&self) -> std::time::Duration {
        *self.extra.lock().unwrap()
    }

    /// Waits a moment before a file is asked about again, at the cost of the
    /// extra time. `spent` is what this file has had of it. False, without
    /// waiting, when the file or the job has had it all.
    fn wait(&self, spent: &mut std::time::Duration) -> bool {
        {
            let extra = self.extra.lock().unwrap_or_else(|p| p.into_inner());
            if *spent >= EXTRA_FOR_A_FILE || extra.is_zero() {
                return false;
            }
        }
        let started = std::time::Instant::now();
        std::thread::sleep(BETWEEN_ATTEMPTS);
        let took = started.elapsed();
        *spent += took;
        let mut extra = self.extra.lock().unwrap_or_else(|p| p.into_inner());
        *extra = extra.saturating_sub(took);
        true
    }
}

pub enum CardLeaseAttempt {
    /// Nobody else had the inode open at all when the lease was granted, and
    /// no open for writing has happened since (check `intact`).
    Held(CardWriteLease),
    /// The kernel refused: another descriptor is open on the inode now (by
    /// any process, including this one), or it is leased.
    Writers,
    /// The path no longer names the expected inode.
    Changed,
    /// No kernel evidence: not the owner, no lease support, leases
    /// disabled, a link, several hard links, a filesystem whose writes can
    /// bypass the inode, or the break signal is not safe to receive.
    Unavailable,
}

/// Local filesystems on which every write to the card goes through the leased
/// inode (`statfs` magic numbers, linux/magic.h).
pub(super) fn lease_trusted_filesystem(magic: i64) -> bool {
    const EXT2_3_4: i64 = 0xEF53;
    const XFS: i64 = 0x5846_5342;
    const BTRFS: i64 = 0x9123_683E;
    const F2FS: i64 = 0xF2F5_2010;
    const TMPFS: i64 = 0x0102_1994;
    [EXT2_3_4, XFS, BTRFS, F2FS, TMPFS].contains(&magic)
}

#[cfg(test)]
thread_local! {
    /// Tests: behave as on a system without lease support.
    pub(crate) static LEASES_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: another longest wait than [`IN_PROCESS_WAIT`].
    pub(super) static OWN_WAIT: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(IN_PROCESS_WAIT) };
}

impl CardWriteLease {
    /// Lease the regular file at `path`, never following a link. With
    /// `expected`, the opened inode must be that file.
    ///
    /// A refusal because another descriptor is open is retried briefly
    /// (about 500 ms in all, see [`LeasePatience`]): any process that forks
    /// holds a copy of every descriptor of its parent until it executes, so
    /// a program starting a child at the wrong moment would otherwise make
    /// the card look in use.
    /// Each attempt starts again from scratch, so a lease is only ever
    /// granted when the kernel shows no other descriptor at that moment; a
    /// program that keeps the card open is still reported (`Writers`). A
    /// lease held by another thread of this process is waited for (at most
    /// `IN_PROCESS_WAIT` for one file, less with [`LeasePatience::brief`]), see `HELD_HERE`; that wait is counted
    /// apart from the retries and is not repeated with them.
    ///
    /// One file, on a worker thread. A job over many files shares one
    /// patience, and the window's own thread uses [`LeasePatience::brief`]:
    /// both through [`Self::acquire_within`].
    pub fn acquire(path: &Path, expected: Option<FileIdentity>) -> CardLeaseAttempt {
        Self::acquire_within(path, expected, &LeasePatience::one_file())
    }

    /// [`Self::acquire`], asking again only as long as `patience` allows.
    pub fn acquire_within(
        path: &Path,
        expected: Option<FileIdentity>,
        patience: &LeasePatience,
    ) -> CardLeaseAttempt {
        #[cfg(not(test))]
        let own_wait = patience.own;
        #[cfg(test)]
        let own_wait = patience.own.min(OWN_WAIT.get());
        let deadline = std::time::Instant::now() + own_wait;
        let mut attempts = 0;
        let mut spent = std::time::Duration::ZERO;
        loop {
            match Self::acquire_once(path, expected) {
                CardLeaseAttempt::Writers => {
                    if let Ok(metadata) = fs::symlink_metadata(path)
                        && wait_for_own_release((metadata.dev(), metadata.ino()), deadline)
                    {
                        continue;
                    }
                    attempts += 1;
                    if attempts < ATTEMPTS {
                        std::thread::sleep(BETWEEN_ATTEMPTS);
                    } else if !patience.wait(&mut spent) {
                        return CardLeaseAttempt::Writers;
                    }
                }
                outcome => return outcome,
            }
        }
    }

    fn acquire_once(path: &Path, expected: Option<FileIdentity>) -> CardLeaseAttempt {
        #[cfg(test)]
        if LEASES_DISABLED.with(|disabled| disabled.get()) {
            return CardLeaseAttempt::Unavailable;
        }
        if !signal_is_default_or_ignored(LEASE_BREAK_SIGNAL) {
            return CardLeaseAttempt::Unavailable;
        }
        // Read-only (a read lease requires it), and never blocking on
        // someone else's lease.
        let file = match fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(libc::EWOULDBLOCK) => {
                return CardLeaseAttempt::Writers;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return CardLeaseAttempt::Changed;
            }
            Err(_) => return CardLeaseAttempt::Unavailable,
        };
        let Ok(metadata) = file.metadata() else {
            return CardLeaseAttempt::Unavailable;
        };
        if !metadata.is_file() || metadata.nlink() != 1 {
            return CardLeaseAttempt::Unavailable;
        }
        if let Some(expected) = expected
            && (metadata.dev() != expected.device || metadata.ino() != expected.inode)
        {
            return CardLeaseAttempt::Changed;
        }
        let fd = file.as_raw_fd();
        // SAFETY: statfs into zeroed storage for a descriptor we own.
        let mut filesystem: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(fd, &mut filesystem) } != 0
            || !lease_trusted_filesystem(filesystem.f_type as i64)
        {
            return CardLeaseAttempt::Unavailable;
        }
        // SAFETY: fcntl on a descriptor we own, with integer arguments.
        if unsafe { libc::fcntl(fd, F_SETSIG, LEASE_BREAK_SIGNAL) } != 0 {
            return CardLeaseAttempt::Unavailable;
        }
        // Exclusive probe: granted only if no other descriptor is open.
        // SAFETY: as above.
        if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_WRLCK) } != 0 {
            return match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EAGAIN) => CardLeaseAttempt::Writers,
                // EACCES (not the owner), EINVAL (no lease support), ...
                _ => CardLeaseAttempt::Unavailable,
            };
        }
        let key = (metadata.dev(), metadata.ino());
        HELD_HERE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((key, std::thread::current().id()));
        let lease = Self {
            file: std::mem::ManuallyDrop::new(file),
            key,
        };
        // Downgrade so that our own and others' reads proceed; any open for
        // writing that raced the probe leaves an unlock pending, so the
        // lease then reads as broken.
        // SAFETY: as above.
        if unsafe { libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) } != 0 || !lease.intact() {
            return CardLeaseAttempt::Writers;
        }
        CardLeaseAttempt::Held(lease)
    }

    /// Still an unbroken read lease: nobody opened the inode for writing.
    pub fn intact(&self) -> bool {
        // SAFETY: fcntl on a descriptor we own.
        (unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_GETLEASE) }) == libc::F_RDLCK
    }

    /// (device, inode) of the leased file.
    pub fn inode(&self) -> Option<(u64, u64)> {
        self.file.metadata().ok().map(|m| (m.dev(), m.ino()))
    }
}

impl Drop for CardWriteLease {
    fn drop(&mut self) {
        // Closing would release it too; releasing first frees any waiting
        // opener without depending on close ordering.
        // SAFETY: fcntl on a descriptor we own.
        unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_SETLEASE, libc::F_UNLCK) };
        // Closed before waiters are told, so their retry finds it gone.
        // SAFETY: dropped exactly once, here; never used afterwards.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.file) };
        let me = std::thread::current().id();
        let mut held = HELD_HERE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(index) = held
            .iter()
            .position(|(key, owner)| *key == self.key && *owner == me)
            .or_else(|| held.iter().position(|(key, _)| *key == self.key))
        {
            held.swap_remove(index);
        }
        drop(held);
        RELEASED_HERE.notify_all();
    }
}

/// The card is on a filesystem whose writes can bypass the card inode
/// (FUSE such as mergerfs or rclone, overlayfs, network filesystems), judged
/// from the filesystem of the file itself, never from its path. Leases are
/// never trusted there. False when it cannot be determined.
pub fn card_storage_unprotectable(card: &Path) -> bool {
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(card)
    else {
        return false;
    };
    // SAFETY: statfs into zeroed storage for a descriptor we own.
    let mut filesystem: libc::statfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::fstatfs(file.as_raw_fd(), &mut filesystem) }) == 0
        && !lease_trusted_filesystem(filesystem.f_type as i64)
}

fn signal_is_default_or_ignored(signal: libc::c_int) -> bool {
    // SAFETY: querying (not changing) a disposition into zeroed storage.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    if unsafe { libc::sigaction(signal, std::ptr::null(), &mut current) } != 0 {
        return false;
    }
    current.sa_sigaction == libc::SIG_DFL || current.sa_sigaction == libc::SIG_IGN
}

/// Observe under a lease on the card held only for this observation. The
/// caller must protect its own later window (re-check, or hold a lease).
/// Without kernel evidence this is exactly `observe` (strict).
pub fn observe_card_now(
    quiescence: &dyn QuiescenceProvider,
    binding: &DirectorySaveBinding,
    card: &Path,
) -> EmulatorQuiescence {
    observe_card_now_within(quiescence, binding, card, &LeasePatience::one_file())
}

/// [`observe_card_now`] for one of many files: `patience` is shared by the
/// whole job.
pub fn observe_card_now_within(
    quiescence: &dyn QuiescenceProvider,
    binding: &DirectorySaveBinding,
    card: &Path,
    patience: &LeasePatience,
) -> EmulatorQuiescence {
    match CardWriteLease::acquire_within(card, None, patience) {
        CardLeaseAttempt::Held(lease) => {
            let state = quiescence.observe_under_card_lease(binding, &lease);
            // Broken while observing: a program opened the card for writing,
            // whatever the provider concluded (unless it saw the emulator).
            if state != EmulatorQuiescence::Running && !lease.intact() {
                EmulatorQuiescence::CardInUse
            } else {
                state
            }
        }
        CardLeaseAttempt::Writers => EmulatorQuiescence::CardInUse,
        CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => quiescence.observe(binding),
    }
}

/// Leases on both inodes taking part in one atomic exchange: the live card
/// and the prepared replacement. Held until the operation, including any
/// reversal, is finished.
pub(super) struct PublicationLeases {
    /// The card being replaced. After the exchange it sits at the staging
    /// path; an opener that resolved the card path before the exchange holds
    /// it, so a break here means the exchange must be reversed.
    pub(super) outgoing: CardWriteLease,
    /// The replacement. A break after the exchange means a program opened
    /// the new live card: it is held back until release and then sees the
    /// new card, exactly as if it had opened it after the operation.
    pub(super) incoming: CardWriteLease,
}

pub(super) enum PublicationLeaseAttempt {
    Held(PublicationLeases),
    Writers,
    Changed,
    Unavailable,
}

impl PublicationLeases {
    pub(super) fn acquire(
        card: &Path,
        card_identity: FileIdentity,
        replacement: &Path,
        replacement_identity: FileIdentity,
    ) -> PublicationLeaseAttempt {
        let outgoing = match CardWriteLease::acquire(card, Some(card_identity)) {
            CardLeaseAttempt::Held(lease) => lease,
            CardLeaseAttempt::Writers => return PublicationLeaseAttempt::Writers,
            CardLeaseAttempt::Changed => return PublicationLeaseAttempt::Changed,
            CardLeaseAttempt::Unavailable => return PublicationLeaseAttempt::Unavailable,
        };
        match CardWriteLease::acquire(replacement, Some(replacement_identity)) {
            CardLeaseAttempt::Held(incoming) => {
                PublicationLeaseAttempt::Held(Self { outgoing, incoming })
            }
            CardLeaseAttempt::Writers => PublicationLeaseAttempt::Writers,
            CardLeaseAttempt::Changed => PublicationLeaseAttempt::Changed,
            CardLeaseAttempt::Unavailable => PublicationLeaseAttempt::Unavailable,
        }
    }
}
