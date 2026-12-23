//! Guarded single-file restore and Undo.
//!
//! The generic executor in [`super`] takes the emulator's closure as an input.
//! This module is the only place that produces it for a live save file, and
//! it keeps the proof alive across the write:
//!
//! 1. A kernel read lease on the exact target file is taken (granted only
//!    while no process at all has it open, readers included) and the process
//!    scan runs under it. Without a usable lease (unsupported filesystem,
//!    target missing, other owner) the strict scan alone decides, so any
//!    unreadable process or missing target is `Unknown`.
//! 2. The restore is refused unless that observation is a proved `Closed` and
//!    the fresh preflight still matches the one the person confirmed.
//! 3. The proof is re-checked after the journal is durable and immediately
//!    before the atomic publication (refused as `SaveInUse` if it no longer
//!    holds), and once more after the write against the new file (a fresh
//!    lease, since the write replaces the inode) which must still say
//!    `Closed`. If not, the
//!    result is reported as `opened_during_restore` and nothing is hidden.
//!    The write is not reversed automatically: reversing under a program that
//!    may be writing the same file would be a second unsafe write. The receipt
//!    stays, so Undo remains available once the program is closed.
//!
//! Process names are only ever used to refuse. A missing name never clears.

use super::{
    NewerProgressKeep, SaveQuiescenceRequirement, SaveRestoreApplyOptions, SaveRestoreError,
    SaveRestorePreflight, SaveRestoreReceipt, SaveRestoreRefusal, SaveRestoreResult, SaveSnapshot,
    StateRestoreGate, apply_single_file_restore_gated, apply_state_restore_gated,
    build_single_file_restore_preflight, build_state_restore_preflight, history::closure_binding,
    history::snapshot_closure_supported, undo_single_file_restore_gated,
    undo_single_file_restore_keeping_newer,
};
use crate::memory_card_inventory::restore_guard::{
    CardLeaseAttempt, CardWriteLease, LeasePatience,
};
use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::tree_restore::safety::{EmulatorQuiescence, QuiescenceProvider};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct GuardedRestore {
    pub result: SaveRestoreResult,
    /// A program may have opened the save while it was being replaced.
    pub opened_during_restore: bool,
}

#[derive(Debug)]
pub struct GuardedUndo {
    pub opened_during_undo: bool,
}

/// An Undo of a restore whose save was played since (see
/// [`undo_single_file_keeping_newer_guarded`]).
#[derive(Debug)]
pub struct GuardedUndoKeepingNewer {
    pub opened_during_undo: bool,
    /// Where the save as it was before the Undo was kept, verified; `None`
    /// when the save still held the restore's bytes.
    pub newer_progress_kept: Option<PathBuf>,
}

fn requirement(state: EmulatorQuiescence) -> SaveQuiescenceRequirement {
    match state {
        EmulatorQuiescence::Closed => SaveQuiescenceRequirement::ConfirmedClosed,
        EmulatorQuiescence::Running => SaveQuiescenceRequirement::Running,
        EmulatorQuiescence::CardInUse => SaveQuiescenceRequirement::InUse,
        EmulatorQuiescence::Unknown => SaveQuiescenceRequirement::Unknown,
    }
}

/// Observation held open for one operation.
struct Window<'a> {
    observer: &'a dyn QuiescenceProvider,
    binding: crate::save_snapshots::tree_restore::safety::DirectorySaveBinding,
    lease: Option<CardWriteLease>,
    before: SaveQuiescenceRequirement,
    target: &'a Path,
    /// The save did not exist when the window opened and the caller
    /// publishes without replacing (restore only, #774): closure is proved
    /// by the strict scan with no file to lease.
    missing: bool,
}

impl<'a> Window<'a> {
    fn open(
        emulator: StateEmulator,
        target: &'a Path,
        observer: &'a dyn QuiescenceProvider,
    ) -> Self {
        Self::open_with(
            emulator,
            target,
            observer,
            false,
            &LeasePatience::one_file(),
        )
    }

    /// [`Self::open`] for a restore, which may create a save that does not
    /// exist yet: its publication refuses rather than replace anything that
    /// appears (`RENAME_NOREPLACE`).
    fn open_for_restore(
        emulator: StateEmulator,
        target: &'a Path,
        observer: &'a dyn QuiescenceProvider,
    ) -> Self {
        Self::open_with(emulator, target, observer, true, &LeasePatience::one_file())
    }

    fn open_with(
        emulator: StateEmulator,
        target: &'a Path,
        observer: &'a dyn QuiescenceProvider,
        may_create: bool,
        patience: &LeasePatience,
    ) -> Self {
        let binding = closure_binding(emulator, target);
        let missing = may_create
            && matches!(
                std::fs::symlink_metadata(target),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            );
        if !snapshot_closure_supported(emulator) {
            return Self {
                observer,
                binding,
                lease: None,
                before: SaveQuiescenceRequirement::Unknown,
                target,
                missing,
            };
        }
        if missing {
            let state = observer.observe_missing_target(&binding);
            return Self {
                observer,
                binding,
                lease: None,
                before: requirement(state),
                target,
                missing,
            };
        }
        let (lease, state) = match CardWriteLease::acquire_within(target, None, patience) {
            CardLeaseAttempt::Held(lease) => {
                let state = observer.observe_under_card_lease(&binding, &lease);
                // Broken while observing: something opened the file for
                // writing, whatever the scan concluded (unless it saw the
                // emulator itself).
                let state = if state != EmulatorQuiescence::Running && !lease.intact() {
                    EmulatorQuiescence::CardInUse
                } else {
                    state
                };
                (Some(lease), state)
            }
            CardLeaseAttempt::Writers => (None, EmulatorQuiescence::CardInUse),
            CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                (None, observer.observe(&binding))
            }
        };
        Self {
            observer,
            binding,
            lease,
            before: requirement(state),
            target,
            missing,
        }
    }

    /// Pre-publication gate: the original lease is intact AND a fresh scan
    /// made under it still says exactly `Closed` (not merely "not Running").
    /// Without a lease the strict scan alone must say `Closed`.
    fn still_closed(&self) -> bool {
        match &self.lease {
            Some(lease) => {
                lease.intact()
                    && self.observer.observe_under_card_lease(&self.binding, lease)
                        == EmulatorQuiescence::Closed
                    && lease.intact()
            }
            None if self.missing => {
                self.observer.observe_missing_target(&self.binding) == EmulatorQuiescence::Closed
            }
            None => self.observer.observe(&self.binding) == EmulatorQuiescence::Closed,
        }
    }

    /// Post-write check. The write replaced the file with a new inode, so the
    /// original lease says nothing about it: take a fresh lease on the file
    /// now at the path and scan under it (or scan strictly where no lease can
    /// be had). Anything but a proved `Closed` is reported to the person.
    fn closed_after_write(&self) -> bool {
        // The ordinary patience, whatever the window was opened with: only
        // the restore and the undos below come here, and they run on a
        // worker. `HeldClosure`, which the window's own thread uses, does
        // not offer this check.
        match CardWriteLease::acquire(self.target, None) {
            CardLeaseAttempt::Held(lease) => {
                self.observer
                    .observe_under_card_lease(&self.binding, &lease)
                    == EmulatorQuiescence::Closed
                    && lease.intact()
            }
            CardLeaseAttempt::Writers => false,
            CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                self.observer.observe(&self.binding) == EmulatorQuiescence::Closed
            }
        }
    }
}

/// The same proof of closure, for another writer that replaces one file (a
/// standalone save export): opened on the target, it holds the kernel lease
/// until dropped, so [`HeldClosure::still_closed`] right before the write and
/// the write itself happen under it.
pub struct HeldClosure<'a>(Window<'a>);

impl<'a> HeldClosure<'a> {
    /// The Snes9x export asks this on the window's own thread, so it asks
    /// only briefly whether the file is open elsewhere.
    pub fn open(
        emulator: StateEmulator,
        target: &'a Path,
        observer: &'a dyn QuiescenceProvider,
    ) -> Self {
        let patience = LeasePatience::brief();
        Self(Window::open_with(
            emulator, target, observer, false, &patience,
        ))
    }

    /// Proved closed when opened.
    pub fn proved_closed(&self) -> bool {
        self.0.before == SaveQuiescenceRequirement::ConfirmedClosed
    }

    /// Still proved closed now, under the lease taken when opened.
    pub fn still_closed(&self) -> bool {
        self.0.still_closed()
    }
}

/// Restore `snapshot` over the exact file the person previewed. `confirmed`
/// is the preflight shown at confirmation; the restore refuses if anything it
/// described has changed.
pub fn restore_single_file_guarded(
    snapshot: &SaveSnapshot,
    confirmed: &SaveRestorePreflight,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    options: &SaveRestoreApplyOptions,
) -> Result<GuardedRestore, SaveRestoreError> {
    restore_guarded(snapshot, confirmed, None, emulator, observer, options)
}

/// [`restore_single_file_guarded`] for a save state, under exactly the same
/// proof of closure. `gate` carries the compatibility the caller decided now,
/// from the state's recorded origin and the emulator that would load it, and
/// whether the person chose Try restore; an incompatible state, or an unknown
/// one without Try restore, refuses and the state stays as it is.
pub fn restore_state_guarded(
    snapshot: &SaveSnapshot,
    confirmed: &SaveRestorePreflight,
    gate: &StateRestoreGate,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    options: &SaveRestoreApplyOptions,
) -> Result<GuardedRestore, SaveRestoreError> {
    restore_guarded(snapshot, confirmed, Some(gate), emulator, observer, options)
}

fn restore_guarded(
    snapshot: &SaveSnapshot,
    confirmed: &SaveRestorePreflight,
    state: Option<&StateRestoreGate>,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    options: &SaveRestoreApplyOptions,
) -> Result<GuardedRestore, SaveRestoreError> {
    let target = &confirmed.target_binding.target_path;
    let window = Window::open_for_restore(emulator, target, observer);
    // A save that does not exist yet is created only on a proved closure,
    // whatever the caller's preview said.
    if window.missing {
        match window.before {
            SaveQuiescenceRequirement::ConfirmedClosed => {}
            SaveQuiescenceRequirement::Running => {
                return Err(SaveRestoreError::Refused(
                    SaveRestoreRefusal::EmulatorRunning,
                ));
            }
            SaveQuiescenceRequirement::InUse => {
                return Err(SaveRestoreError::Refused(SaveRestoreRefusal::SaveInUse));
            }
            SaveQuiescenceRequirement::Unknown => {
                return Err(SaveRestoreError::Refused(
                    SaveRestoreRefusal::EmulatorStateUnknown,
                ));
            }
        }
    }
    let fresh = match state {
        None => {
            build_single_file_restore_preflight(snapshot, &confirmed.target_binding, window.before)
        }
        Some(gate) => {
            build_state_restore_preflight(snapshot, &confirmed.target_binding, window.before, gate)
        }
    };
    if fresh.snapshot_sha256 != confirmed.snapshot_sha256 {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::SnapshotHashChanged,
        ));
    }
    if fresh.target_fingerprint != confirmed.target_fingerprint
        || fresh.target_exists != confirmed.target_exists
    {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }
    // Re-proved after the journal is durable, immediately before publication.
    let still = || window.still_closed();
    let result = match state {
        None => apply_single_file_restore_gated(snapshot, &fresh, options, &still)?,
        Some(gate) => apply_state_restore_gated(snapshot, &fresh, gate, options, &still)?,
    };
    // A write that landed after publication shows as different bytes: report
    // it too, whatever the scan says.
    let bytes_intact = super::hash_and_metadata(target)
        .is_ok_and(|(_, hash, _)| hash == result.receipt.snapshot_sha256);
    let opened_during_restore = !window.closed_after_write() || !bytes_intact;
    Ok(GuardedRestore {
        result,
        opened_during_restore,
    })
}

/// Undo one restore, under the same proof of closure.
pub fn undo_single_file_guarded(
    receipt: &SaveRestoreReceipt,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
) -> Result<GuardedUndo, SaveRestoreError> {
    let window = Window::open(emulator, &receipt.target_binding.target_path, observer);
    // Re-proved after the previous save is staged, immediately before it is
    // published over the restored file, exactly as apply does.
    undo_single_file_restore_gated(receipt, window.before, &|| window.still_closed())?;
    Ok(GuardedUndo {
        opened_during_undo: !window.closed_after_write(),
    })
}

/// Undo a restore whose save was played since, only because the person chose
/// it by name: the save as it is now is first kept (verified) in
/// `keep.backup_root`, then the save from before the restore is put back, under
/// the same proof of closure as [`undo_single_file_guarded`].
pub fn undo_single_file_keeping_newer_guarded(
    receipt: &SaveRestoreReceipt,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    keep: &NewerProgressKeep,
) -> Result<GuardedUndoKeepingNewer, SaveRestoreError> {
    let window = Window::open(emulator, &receipt.target_binding.target_path, observer);
    let newer_progress_kept = undo_single_file_restore_keeping_newer(
        receipt,
        window.before,
        &|| window.still_closed(),
        keep,
    )?;
    Ok(GuardedUndoKeepingNewer {
        opened_during_undo: !window.closed_after_write(),
        newer_progress_kept,
    })
}

#[cfg(test)]
mod tests;
