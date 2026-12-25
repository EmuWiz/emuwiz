//! Changing and holding values in an RPCS3 session: the [`WorkSession`] the
//! Cheat Finder workshop uses, through RPCS3's own GDB server.
//!
//! The same rules as every other session's writes, judged here because the
//! transport is RPCS3's:
//!
//! - **Bound first.** Nothing is written until [`write_binding`] has
//!   passed: the profile is the RPCS3 one and may write, and the machine
//!   holds the game that was started.
//! - **One lock.** Anything that is not exactly as expected closes writing
//!   for the rest of the session; it is never reopened.
//! - **Only the game's own memory.** A change must lie wholly inside the
//!   profile's write allowlist, be no wider than the profile allows, and be
//!   big-endian (the console's own order).
//! - **Checked before, read back after.** The game is stopped, its program
//!   must still be the one first seen, the bytes there before are read, the
//!   change is written and read back, and the game runs again if it was
//!   running (measured on RPCS3 0.0.42: a stop takes 3-15 ms). If it cannot
//!   be stopped or does not run again, it is told to run, writing closes and
//!   the session must end; the old value stays in the evidence. Read-only
//!   memory is refused by RPCS3 itself and changes nothing.
//! - **Held values** are written only by the session's own tick, at most
//!   four, none overlapping, and only after one change was seen to arrive.
//!
//! One GDB connection is kept for the session: RPCS3 stops answering a new
//! connection while the game runs after one was closed.
//!
//! The session is started by a launcher that does not exist yet (it follows
//! the shared "which installation Play starts" function); until then nothing
//! can start one.
//!
//! [`write_binding`]: WorkSession::write_binding

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use archivefs_memscan::{
    BackendError, BackendReport, Capabilities, ContentIdentity, FrameCount, MemoryBackend,
    ReadReply, Region,
};

use super::retroarch_stdin::session::Held;
use super::rpcs3_backend::{ChangeError, Rpcs3Backend};
use super::state_op::{SlotFile, StateFailure};
use super::work_session::WorkSession;
use super::write::{
    ActiveEntry, BatchOk, Canary, Evidence, Order, Refusal, SeriousFailure, SessionIdentity,
    SessionState, Span, Value, WriteKind, WriteLock, WriteRequest, may_hold, profile_max_width,
    profile_may_write, write_allowlist,
};
use super::write_op::WriteOutcome;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Said when the game's memory does not change between two looks.
pub const NOT_MOVING: &str = "The game does not seem to be running: it may be paused in RPCS3's \
     own window. Press Resume there and try again, or ask for the same change again to go ahead \
     anyway. Nothing was changed.";

/// The one profile an RPCS3 session writes under.
pub const PROFILE_ID: &str = super::profiles::RPCS3_PROFILE_ID;

struct Bound {
    session: String,
}

pub struct Rpcs3Work<S: Read + Write> {
    backend: Rpcs3Backend<S>,
    /// The title id the session started (for example `NPEB00526`).
    title_id: String,
    /// The build that runs it, named by its program's SHA-256 or Flatpak commit.
    build: String,
    bound: Option<Bound>,
    lock: WriteLock,
    held: Vec<Held>,
    /// A checked change has been seen to arrive in this session.
    proved: bool,
    /// The player was told the game does not seem to be moving; asking again
    /// goes ahead.
    warned_still: bool,
}

impl<S: Read + Write> Rpcs3Work<S> {
    #[cfg(test)]
    pub(crate) fn backend_mut(&mut self) -> &mut Rpcs3Backend<S> {
        &mut self.backend
    }

    pub fn new(backend: Rpcs3Backend<S>, title_id: &str, build: &str) -> Self {
        Self {
            backend,
            title_id: title_id.to_string(),
            build: build.to_string(),
            bound: None,
            lock: WriteLock::Open,
            held: Vec::new(),
            proved: false,
            warned_still: false,
        }
    }

    pub fn build(&self) -> &str {
        &self.build
    }

    pub fn held(&self) -> &[Held] {
        &self.held
    }

    pub fn backend(&mut self) -> &mut Rpcs3Backend<S> {
        &mut self.backend
    }

    fn refuse(why: impl Into<String>) -> WriteOutcome {
        WriteOutcome::Refused(Refusal(why.into()))
    }

    /// Everything that can be judged without touching RPCS3.
    fn judge(
        &self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        others: &[ActiveEntry],
    ) -> Result<(), String> {
        let Some(bound) = &self.bound else {
            return Err("writing has not been bound to this game and machine".into());
        };
        if request.session != bound.session {
            return Err("this change belongs to another session".into());
        }
        if let WriteLock::Closed { reason } = &self.lock {
            return Err(format!("writes are off for this session: {reason}"));
        }
        match (state, request.kind) {
            (SessionState::Active, _) | (SessionState::Restoring, WriteKind::Restore) => {}
            (SessionState::Restoring, _) => {
                return Err("only original values are being put back now".into());
            }
            _ => return Err("the session is stopping; nothing new is written".into()),
        }
        let width = request.value.width();
        if width > profile_max_width(PROFILE_ID) {
            return Err("this value is wider than can be changed here".into());
        }
        let little = matches!(
            request.value,
            Value::U16 {
                order: Order::Little,
                ..
            } | Value::U32 {
                order: Order::Little,
                ..
            }
        );
        if width > 1 && (byte_order != Some(Order::Big) || little) {
            return Err("PlayStation 3 values are big-endian".into());
        }
        let span = Span::of(request.address, width);
        if !write_allowlist(PROFILE_ID)
            .iter()
            .any(|allowed| allowed.start <= span.start && span.end <= allowed.end)
        {
            return Err("this address is outside the memory a game may be changed in".into());
        }
        if others.iter().any(|e| e.span.overlaps(&span)) {
            return Err("this overlaps another value that is being changed".into());
        }
        Ok(())
    }

    fn evidence(&self, request: &WriteRequest, reason: &str, replies: String) -> Box<Evidence> {
        Box::new(Evidence {
            session: request.session.clone(),
            identity: SessionIdentity {
                session: request.session.clone(),
                system: "PlayStation 3 (RPCS3)".into(),
                basename: self.title_id.clone(),
                crc32: 0,
            },
            profile_id: PROFILE_ID.into(),
            request: request.clone(),
            command_text: format!(
                "GDB: stop, check the game's program, read, write and read back {} byte(s) at {:#x}",
                request.value.width(),
                request.address
            ),
            replies,
            canary: Canary {
                address: 0,
                bytes: Vec::new(),
            },
            reason: reason.into(),
        })
    }

    /// The one place a byte is sent. `others`: every other held place.
    fn write_inner(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        others: &[ActiveEntry],
        timeout: Duration,
    ) -> WriteOutcome {
        if let Err(why) = self.judge(request, state, byte_order, others) {
            return Self::refuse(why);
        }
        let bytes = request.value.bytes();
        // A one-off change first asks whether the game is moving: a game
        // paused in RPCS3's own window must not be started by the look that
        // follows, and the player is told instead.
        if request.kind == WriteKind::SetOnce && self.backend.is_paused() == Ok(false) {
            match self.backend.moves() {
                // A warning the player can go past: the same change asked
                // for again goes ahead (a quiet menu may change nothing).
                Ok(false) if !self.warned_still => {
                    self.warned_still = true;
                    return Self::refuse(NOT_MOVING);
                }
                Ok(true) => self.warned_still = false,
                _ => {}
            }
        }
        let deadline = Instant::now() + timeout;
        match self
            .backend
            .change(u64::from(request.address), &bytes, deadline)
        {
            Ok(before) => {
                if request.kind == WriteKind::SetOnce {
                    self.proved = true;
                }
                let paused = self.backend.is_paused().unwrap_or(false);
                WriteOutcome::Written(BatchOk { before, paused })
            }
            Err(ChangeError::OtherGame(what)) => {
                let reason = format!("RPCS3 no longer holds this session's game ({what})");
                self.lock.close(&reason);
                self.held.clear();
                WriteOutcome::NotVerified {
                    reason,
                    replies: Vec::new(),
                }
            }
            // Read-only memory: RPCS3 said no and nothing changed. Writing stays open.
            Err(ChangeError::Refused(why)) => Self::refuse(why),
            Err(ChangeError::Answer { why, before }) => {
                // The player is told what may have happened: the change may or
                // may not have landed and EmuWiz cannot put it back itself.
                let reason = match &before {
                    Some(old) => format!(
                        "RPCS3 did not take the change as expected; it may have happened, and EmuWiz cannot put it back. The value at address {:#x} before was {}",
                        request.address,
                        hex(old)
                    ),
                    None => "RPCS3 did not take the change as expected; it may have happened, and EmuWiz cannot put it back".to_string(),
                };
                self.lock.close(&reason);
                self.held.clear();
                // The old value is also kept in the evidence.
                let replies = match before {
                    Some(before) => format!("{why}; the bytes there before: {}", hex(&before)),
                    None => why,
                };
                WriteOutcome::Failed {
                    evidence: self.evidence(request, &reason, replies),
                    failure: SeriousFailure { reason },
                }
            }
        }
    }

    fn spans(&self, except: Option<u32>) -> Vec<ActiveEntry> {
        self.held
            .iter()
            .filter(|h| Some(h.address) != except)
            .map(|h| ActiveEntry {
                span: Span::of(h.address, h.value.width()),
            })
            .collect()
    }
}

impl<S: Read + Write> WorkSession for Rpcs3Work<S> {
    fn memory(&mut self) -> &mut dyn MemoryBackend {
        &mut self.backend
    }

    /// The emulator build a cheat was found on.
    fn running_identity(&self) -> Option<String> {
        Some(self.build.clone())
    }

    fn write_binding(&mut self, finder_session: &str, profile_id: &str) -> Result<(), String> {
        let result = (|| {
            if profile_id != PROFILE_ID || !profile_may_write(profile_id) {
                return Err("changing values is not available for this machine".to_string());
            }
            if finder_session.is_empty() {
                return Err("the session has no name".to_string());
            }
            // Read only: records the game's program and checks it is there.
            self.backend
                .remember_program()
                .map_err(|e| format!("RPCS3 does not hold this session's game ({e})"))?;
            self.backend.confirm_program().map_err(|e| match e {
                ChangeError::OtherGame(what) => {
                    format!("RPCS3 is not running the game this session started ({what})")
                }
                ChangeError::Refused(why) => why,
                ChangeError::Answer { why, .. } => format!(
                    "EmuWiz could not check the game ({why}). The game may be paused in RPCS3: press Resume there."
                ),
            })
        })();
        match result {
            Ok(()) => {
                self.bound = Some(Bound {
                    session: finder_session.into(),
                });
                Ok(())
            }
            Err(why) => {
                self.lock.close(&why);
                Err(why)
            }
        }
    }

    fn write_once(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        active: &[ActiveEntry],
        _pause_confirmed: bool,
        timeout: Duration,
    ) -> WriteOutcome {
        if request.kind == WriteKind::FreezeTick {
            return Self::refuse("a held value is written only by the session's own freeze tick");
        }
        // Every held entry counts as active, whatever the caller passed.
        let mut others = active.to_vec();
        others.extend(self.spans(None));
        self.write_inner(request, state, byte_order, &others, timeout)
    }

    fn needs_first_write(&self) -> bool {
        self.bound.is_some() && !self.proved
    }

    fn hold(&mut self, address: u32, value: Value) -> Result<(), Refusal> {
        if self.bound.is_none() {
            return Err(Refusal(
                "writing has not been bound to this game and machine".into(),
            ));
        }
        if !self.proved {
            return Err(Refusal(
                "change a value once before holding one, so it is known that changes arrive".into(),
            ));
        }
        if let WriteLock::Closed { reason } = &self.lock {
            return Err(Refusal(format!(
                "writes are off for this session: {reason}"
            )));
        }
        may_hold(&self.spans(None), Span::of(address, value.width()))?;
        self.held.push(Held { address, value });
        Ok(())
    }

    fn release(&mut self, address: u32) -> Option<Held> {
        let i = self.held.iter().position(|h| h.address == address)?;
        Some(self.held.remove(i))
    }

    fn release_all(&mut self) -> usize {
        let n = self.held.len();
        self.held.clear();
        n
    }

    fn freeze_tick(
        &mut self,
        timeout: Duration,
        byte_order: Option<Order>,
    ) -> Vec<(Held, WriteOutcome)> {
        let mut out = Vec::new();
        let Some(session) = self.bound.as_ref().map(|b| b.session.clone()) else {
            self.held.clear();
            return out;
        };
        for held in self.held.clone() {
            let request = WriteRequest {
                session: session.clone(),
                address: held.address,
                value: held.value,
                kind: WriteKind::FreezeTick,
            };
            let others = self.spans(Some(held.address));
            let outcome =
                self.write_inner(&request, SessionState::Active, byte_order, &others, timeout);
            let clean = matches!(outcome, WriteOutcome::Written(_));
            out.push((held, outcome));
            if !clean {
                self.held.clear();
                break;
            }
        }
        out
    }

    fn save_state(&mut self, _timeout: Duration) -> Result<SlotFile, StateFailure> {
        Err(StateFailure::Refused(
            "save points are not available with RPCS3 yet".into(),
        ))
    }

    fn load_state(
        &mut self,
        _set: &[(u32, u8)],
        _retry: bool,
        _timeout: Duration,
    ) -> Result<(), StateFailure> {
        Err(StateFailure::Refused(
            "save points are not available with RPCS3 yet".into(),
        ))
    }

    fn close_writes(&mut self, reason: &str) {
        self.lock.close(reason);
        self.held.clear();
    }
}

impl<S: Read + Write> MemoryBackend for Rpcs3Work<S> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.backend.probe()
    }
    fn regions(&self) -> &[Region] {
        self.backend.regions()
    }
    fn capabilities(&self) -> &Capabilities {
        self.backend.capabilities()
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.backend.identity()
    }
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.backend.read(addr, max_len)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        self.backend.frame_count()
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        self.backend.is_paused()
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        self.backend.pause()
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        self.backend.resume()
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.backend.frame_advance()
    }
}

#[cfg(test)]
mod tests;
