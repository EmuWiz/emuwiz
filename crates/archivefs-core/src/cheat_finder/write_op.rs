//! Phase 2 W1c: one protected write operation (FOLLOWUPS 83c).
//!
//! **Tier A, for the reviewer.** [`write_once`] is the only caller of
//! [`Batch::build`] and [`Link::exchange_batch`] (both `pub(crate)`), so a
//! write is always, in one call with nothing in between: the gate check
//! (R2), the batch built from the gate's own approval and profile (83b), for
//! every write (one-off, restore or freeze tick) a read-only check of the game and machine
//! that must pass before anything is written (owner 2026-11-27), one
//! atomic send on a bounded pipe (83a; R2), the reply check, and on any
//! failure the write lock closed for the rest of the session with the
//! evidence returned (R3). A refusal sends nothing and changes nothing.
//!
//! The caller keeps the evidence ([`crate::cheat_finder::kept_log::keep_evidence`])
//! and must treat a [`WriteOutcome::Failed`] as the end of writing for the
//! session (the lock it passed is now closed, and the link may be broken).

use std::time::{Duration, Instant};

use crate::cheat_finder::retroarch_stdin::protocol::{MemoryReply, Request, Status};

use crate::cheat_finder::core_ram::{RamBatch, RamMap, RamRead, RamReplies};
use crate::cheat_finder::retroarch_stdin::backend::same_memory;
use crate::cheat_finder::retroarch_stdin::link::{BATCH_TIMEOUT, Link};
use crate::cheat_finder::retroarch_stdin::registrations::ErrorLog;
use crate::cheat_finder::write::{
    ActiveEntry, Batch, BatchOk, Canary, CoreCheck, Evidence, MachineFact, Order, Refusal,
    SeriousFailure, SessionIdentity, SessionState, Span, WriteGate, WriteKind, WriteLock,
    WriteRequest, fact_is_profiles, game_boy_wram1_refusal,
};

/// What the gate needs besides the lock (which [`write_once`] borrows and,
/// on a serious failure, closes).
#[derive(Clone, Copy)]
pub(crate) struct GateInputs<'a> {
    pub session: &'a str,
    pub state: SessionState,
    pub profile_id: &'a str,
    pub core: Option<&'a dyn CoreCheck>,
    pub byte_order: Option<Order>,
    pub active: &'a [ActiveEntry],
    pub pause_confirmed: bool,
    /// Game Boy: discovery measured work RAM bank 1 as its own descriptor
    /// ([`crate::cheat_finder::write::game_boy_wram1_mapped`]); without it
    /// 0xD000-0xDFFF is refused.
    pub wram1: bool,
}

#[derive(Debug)]
pub enum WriteOutcome {
    /// Nothing was sent: the gate, the batch rules or the link refused.
    Refused(Refusal),
    /// Sent, and every reply was exactly as expected.
    Written(BatchOk),
    /// The read-only identity check before a write did
    /// not confirm this game and machine (or did not answer): NOTHING was
    /// written, and the write lock is closed for the rest of the session.
    NotVerified {
        reason: String,
        /// The check's replies, as received.
        replies: Vec<String>,
    },
    /// Sent (or being sent), and something was not as expected. The write
    /// lock is closed; keep the evidence.
    Failed {
        failure: SeriousFailure,
        evidence: Box<Evidence>,
    },
}

/// One write, start to end. `timeout` is capped at [`BATCH_TIMEOUT`] (O1).
/// Crate-private: the only outside way to write is
/// [`crate::cheat_finder::retroarch_stdin::session::FinderSession::write_once`],
/// which supplies its own binding, lock and core check.
// One protected operation: each input is a separate, deliberately visible
// part of the check, and bundling them would hide which ones a caller gives.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_once(
    link: &mut Link,
    lock: &mut WriteLock,
    inputs: &GateInputs<'_>,
    request: &WriteRequest,
    identity: SessionIdentity,
    canary: Canary,
    fact: &MachineFact,
    timeout: Duration,
) -> WriteOutcome {
    if !link.writes_bounded() {
        return WriteOutcome::Refused(Refusal(
            "the command pipe could not be bounded, so this session writes nothing".into(),
        ));
    }
    if let Some(why) = link.broken() {
        return WriteOutcome::Refused(Refusal(format!(
            "the command channel is no longer trusted ({why}), so nothing is written"
        )));
    }
    // Bank 1 only with the measured map (owner 2026-12-03), before the gate.
    let span = Span::of(request.address, request.value.width());
    if let Some(why) = game_boy_wram1_refusal(inputs.profile_id, inputs.wram1, &span) {
        return WriteOutcome::Refused(Refusal(why.into()));
    }
    let approved = {
        let gate = WriteGate {
            session: inputs.session,
            state: inputs.state,
            profile_id: inputs.profile_id,
            core: inputs.core,
            byte_order: inputs.byte_order,
            lock,
            active: inputs.active,
            pause_confirmed: inputs.pause_confirmed,
        };
        gate.check(request)
    };
    let approved = match approved {
        Ok(a) => a,
        Err(r) => return WriteOutcome::Refused(r),
    };
    let batch = match Batch::build(approved, identity, canary) {
        Ok(b) => b,
        Err(r) => return WriteOutcome::Refused(r),
    };
    // Owner 2026-11-27: before every write (a one-off write, a restore and,
    // since W3, every freeze tick), a read-only check of the game and
    // machine, sequential, in this same operation and under the same lock;
    // if it fails, nothing is written. Only a freeze tick may find the game
    // running (§5.1). The batch's own checks after the write stay as well.
    if let Err((reason, replies)) = identity_check(
        link,
        batch.profile_id(),
        batch.identity(),
        batch.canary(),
        fact,
        request.kind != WriteKind::FreezeTick,
        timeout.min(BATCH_TIMEOUT),
    ) {
        lock.close(&reason);
        return WriteOutcome::NotVerified { reason, replies };
    }
    let exchange = link.exchange_batch(batch, timeout.min(BATCH_TIMEOUT));
    let raw = exchange.raw.join("\n");
    let failure = match &exchange.replies {
        Ok(replies) => match exchange.sent.verify(replies) {
            Ok(ok) => return WriteOutcome::Written(ok),
            Err(f) => f,
        },
        Err(e) => SeriousFailure {
            reason: format!("the replies did not complete: {e}"),
        },
    };
    lock.close(&failure.reason);
    let evidence = Box::new(exchange.sent.evidence(&raw, &failure));
    WriteOutcome::Failed { failure, evidence }
}

/// The read-only check: GET_STATUS (this game: system, name, CRC, and
/// paused when `need_pause`), the canary at its span (the measured bytes) and the profile's
/// machine fact bound for the session ([`MachineFact`]), sent as one
/// read-only exchange, all answers within `timeout`. The fact must be the
/// profile's own kind (Spectrum: its RAM fact; Game Boy: its cartridge
/// header span) and must match unless `may_differ` (Spectrum: the content
/// fixed a 48K machine at binding, and the unchanged CRC here proves it is
/// still that content; the game may have used that memory for itself, and
/// its value is kept as evidence only). A Game Boy header never may differ.
/// Sends no write. Any error, timeout or mismatch is a failure. A one-off
/// write may therefore take up to two waits of at most [`BATCH_TIMEOUT`]
/// each: this check, then the batch (O1's 2 s is per exchange; the batch's
/// own wait is never shortened, so its write is always verified).
/// Also used before a scratch savestate is saved or loaded (W4).
pub(crate) fn identity_check(
    link: &mut Link,
    profile_id: &str,
    identity: &SessionIdentity,
    canary: &Canary,
    fact: &MachineFact,
    need_pause: bool,
    timeout: Duration,
) -> Result<(), (String, Vec<String>)> {
    if !fact_is_profiles(profile_id, canary, fact) {
        return Err((
            "this profile has no machine fact like this one, so nothing is written".into(),
            vec![],
        ));
    }
    let (fact_at, machine_from_content) = (fact.address, fact.may_differ);
    let deadline = Instant::now() + timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    let mut seen = Vec::new();
    let fail = |why: String, seen: Vec<String>| Err((format!("identity check: {why}"), seen));
    if let Err(e) = link.send(&[
        Request::GetStatus,
        Request::ReadCoreMemory {
            address: canary.address,
            len: canary.bytes.len() as u32,
        },
        Request::ReadCoreMemory {
            address: fact_at,
            len: fact.bytes.len() as u32,
        },
    ]) {
        return fail(format!("could not be sent: {e}"), seen);
    }
    // Take every reply first, so a mismatch never leaves a reply unread
    // (the link stays in step for the next exchange); an error here breaks
    // the link anyway.
    let status = link.expect_status(left());
    let status = match status {
        Ok(s) => s,
        Err(e) => return fail(format!("no status: {e}"), seen),
    };
    let mut memory = Vec::new();
    for (at, want, what) in [
        (canary.address, canary.bytes.as_slice(), "machine check"),
        (fact_at, fact.bytes.as_slice(), fact.what),
    ] {
        match link.expect_memory(left(), at) {
            Ok(reply) => memory.push((at, want, what, reply)),
            Err(e) => return fail(format!("{what}: {e}"), seen),
        }
    }
    // Every reply goes into the evidence before anything is judged.
    seen.push(format!("{status:?}"));
    for (at, _, _, reply) in &memory {
        seen.push(match reply {
            MemoryReply::Bytes { bytes, .. } => format!("{at:#x} {bytes:02x?}"),
            MemoryReply::Refused { message, .. } => format!("{at:#x} refused: {message}"),
        });
    }
    match status {
        Status::Content(s) => {
            if s.system != identity.system
                || s.basename != identity.basename
                || s.crc32 != identity.crc32
            {
                return fail(
                    format!(
                        "the game is not the bound one ({} {} crc32 {:08x})",
                        s.system, s.basename, s.crc32
                    ),
                    seen,
                );
            }
            if need_pause && !s.paused {
                return fail("the game is not paused".into(), seen);
            }
        }
        Status::Contentless => return fail("no game is running".into(), seen),
    }
    for (at, want, what, reply) in memory {
        match reply {
            MemoryReply::Bytes { bytes, .. } => {
                if bytes != want && !(machine_from_content && at == fact_at) {
                    return fail(format!("{what} at {at:#x} does not match"), seen);
                }
            }
            MemoryReply::Refused { message, .. } => {
                return fail(format!("{what} could not be read: {message}"), seen);
            }
        }
    }
    Ok(())
}

/// Stage A: what a CORE_RAM write is bound to, from the session itself.
#[derive(Clone, Copy)]
pub(crate) struct RamProof<'a> {
    pub map: &'a RamMap,
    pub log: &'a ErrorLog,
    /// A change has already arrived in this session. Until then a write must
    /// change the byte: a write without effect would prove nothing.
    pub proved: bool,
}

/// Stage A: one write through `WRITE_CORE_RAM`, start to end, with nothing in
/// between: the gate (R2); the one checked command ([`RamMap::write`], W1);
/// the full check as its own exchange (N2: no registration since the memory
/// was verified, this game by system, name and CRC, paused unless a freeze
/// tick, the byte reads); one atomic batch ([`RamBatch`], checked again);
/// then every reply, the neighbours, the read-back and the registration
/// count once more. Any failure closes the lock for the session; a failure
/// before the batch wrote nothing.
///
/// Left over (owner 2026-12-01, accepted): a command has no identity of its
/// own, so a reset between this check and the batch (one poll of RetroArch)
/// is seen only after one byte was written to the new memory of the same
/// verified size, in a session with scratch saves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ram_write_once(
    link: &mut Link,
    lock: &mut WriteLock,
    inputs: &GateInputs<'_>,
    request: &WriteRequest,
    identity: SessionIdentity,
    proof: RamProof<'_>,
    timeout: Duration,
) -> WriteOutcome {
    let refused = |why: &str| WriteOutcome::Refused(Refusal(why.into()));
    if !link.writes_bounded() {
        return refused("the command pipe could not be bounded, so this session writes nothing");
    }
    if let Some(why) = link.broken() {
        return WriteOutcome::Refused(Refusal(format!(
            "the command channel is no longer trusted ({why}), so nothing is written"
        )));
    }
    if proof.map.binding().profile_id != inputs.profile_id {
        return refused("the verified memory is another machine's");
    }
    if identity.crc32 == 0 {
        return refused("the game's identity (CRC) is not known, so nothing is written");
    }
    let gate = WriteGate {
        session: inputs.session,
        state: inputs.state,
        profile_id: inputs.profile_id,
        core: inputs.core,
        byte_order: inputs.byte_order,
        lock,
        active: inputs.active,
        pause_confirmed: inputs.pause_confirmed,
    };
    if let Err(r) = gate.check(request) {
        return WriteOutcome::Refused(r);
    }
    // CALIBURN: 1, 2 or 4 bytes in the machine's order, written as ONE
    // contiguous run (refused, never split, where the layout splits it).
    let machine = request.value.bytes();
    let (batch, run_read) = match proof
        .map
        .write_bytes(request.address, &machine)
        .and_then(|w| {
            Ok((
                RamBatch::build(proof.map, w)?,
                proof.map.read(w.offset(), w.len())?,
            ))
        }) {
        Ok(b) => b,
        Err(r) => return WriteOutcome::Refused(r),
    };
    let write = batch.write();
    let value = write.wire_bytes().to_vec();
    let need_pause = request.kind != WriteKind::FreezeTick;
    let timeout = timeout.min(BATCH_TIMEOUT);
    let mut replies = Vec::new();
    let old = match ram_check(
        link,
        &proof,
        &identity,
        run_read,
        need_pause,
        timeout,
        &mut replies,
    ) {
        Ok(old) => old,
        Err(why) => {
            let reason = format!("identity check: {why}");
            lock.close(&reason);
            return WriteOutcome::NotVerified { reason, replies };
        }
    };
    if !proof.proved && old == value {
        return refused(
            "the first change of a session must really change the value: pick another number",
        );
    }
    let command_text = batch.text().to_string();
    let old_machine = write.machine_order(&old).unwrap_or_default();
    let mut raw = Vec::new();
    let exchange = link.exchange_ram(batch, timeout, &mut raw);
    // After the replies, or whatever became of them.
    let memory = same_memory(&proof.log.barrier(), proof.map.lines());
    let judged = exchange
        .map_err(|e| format!("the replies did not complete: {e}"))
        .and_then(|r| {
            memory?;
            judge_ram(&r, &identity, need_pause, &old, &value, proof.proved).map(|mut ok| {
                ok.before = write.machine_order(&ok.before).unwrap_or_default();
                ok
            })
        });
    let reason = match judged {
        Ok(ok) => return WriteOutcome::Written(ok),
        Err(reason) => reason,
    };
    lock.close(&reason);
    let evidence = Box::new(Evidence {
        session: identity.session.clone(),
        profile_id: inputs.profile_id.to_string(),
        identity,
        request: request.clone(),
        command_text,
        replies: raw.join("\n"),
        canary: Canary {
            address: request.address,
            bytes: old_machine,
        },
        reason: reason.clone(),
    });
    WriteOutcome::Failed {
        failure: SeriousFailure { reason },
        evidence,
    }
}

/// This game, still: system, name, CRC, and paused when asked. Gives paused.
fn this_game(
    status: &Status,
    identity: &SessionIdentity,
    need_pause: bool,
) -> Result<bool, String> {
    let Status::Content(s) = status else {
        return Err("no game is running".into());
    };
    if s.system != identity.system || s.basename != identity.basename || s.crc32 != identity.crc32 {
        return Err(format!(
            "the game is not the bound one ({} {} crc32 {:08x})",
            s.system, s.basename, s.crc32
        ));
    }
    if need_pause && !s.paused {
        return Err("the game is not paused".into());
    }
    Ok(s.paused)
}

fn ram_check(
    link: &mut Link,
    proof: &RamProof<'_>,
    identity: &SessionIdentity,
    read: RamRead,
    need_pause: bool,
    timeout: Duration,
    seen: &mut Vec<String>,
) -> Result<Vec<u8>, String> {
    let deadline = Instant::now() + timeout;
    let left = || deadline.saturating_duration_since(Instant::now());
    same_memory(&proof.log.barrier(), proof.map.lines())?;
    link.send(&[Request::GetStatus, Request::ReadCoreRam(read)])
        .map_err(|e| format!("could not be sent: {e}"))?;
    let status = link
        .expect_status(left())
        .map_err(|e| format!("no status: {e}"))?;
    let bytes = link
        .expect_ram(left(), read)
        .map_err(|e| format!("the value could not be read: {e}"))?;
    seen.push(format!("{status:?}"));
    seen.push(format!("{:#x} {bytes:02x?}", read.offset()));
    same_memory(&proof.log.barrier(), proof.map.lines())?;
    this_game(&status, identity, need_pause)?;
    match bytes {
        Some(b) if b.len() == read.len() as usize => Ok(b),
        _ => Err("the value could not be read".into()),
    }
}

fn judge_ram(
    replies: &RamReplies,
    identity: &SessionIdentity,
    need_pause: bool,
    checked: &[u8],
    value: &[u8],
    proved: bool,
) -> Result<BatchOk, String> {
    let paused = this_game(&replies.status_before, identity, need_pause)
        .map_err(|e| format!("status before: {e}"))?;
    this_game(&replies.status_after, identity, need_pause)
        .map_err(|e| format!("status after: {e}"))?;
    let n = value.len();
    if n == 0 || replies.before.len() < n || replies.after.len() != replies.before.len() {
        return Err("the replies are incomplete".into());
    }
    let (before, near) = replies.before.split_at(n);
    let (after, near_after) = replies.after.split_at(n);
    // A paused game changes nothing by itself.
    if need_pause && before != checked {
        return Err(format!(
            "pre-read: {before:02x?}, not the {checked:02x?} of the check just before"
        ));
    }
    if after != value {
        return Err(format!(
            "read-back: {after:02x?}, not the written {value:02x?}"
        ));
    }
    if near != near_after {
        return Err(format!(
            "the bytes beside it changed: {near:02x?}, then {near_after:02x?}"
        ));
    }
    if !proved && before == value {
        return Err("the first change of a session changed nothing".into());
    }
    Ok(BatchOk {
        before: before.to_vec(),
        paused,
    })
}

#[cfg(test)]
mod tests;
