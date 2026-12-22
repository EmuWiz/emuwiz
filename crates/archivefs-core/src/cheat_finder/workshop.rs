//! Phase 2 W2: Set value, Read again, Restore original, per-session undo,
//! "Did the game change?" and saved cheats (design rev 3 §5.1, §6, §8,
//! §9, §11). W3: Freeze / Unfreeze, a held value written again on every
//! freeze tick while the game runs, best effort (§5.1-5.3). W4: one scratch
//! savestate, saved and restored only when confirmed (§7). Fuse 48K only.
//!
//! **Tier A, for the reviewer.** Nothing here builds write text or touches
//! the link: every change is one [`WorkSession::write_once`] (session
//! binding, gate, read-only identity pre-check, one atomic batch, read-back,
//! fail closed). A refusal or a stopped write is an ordinary reply, never an
//! error, so a refused write never ends the session. Saved cheats are only
//! records: `apply` is the person's own click, through the same path.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;

use super::cheat_store::{
    self, CheatStore, GameKey, KIND_FREEZE, KIND_SET_ONCE, SavedCheat, Stage,
};
use super::finder::Reply;
use super::kept_log;
use super::native_export::{self, Existing, RetroArchTarget};
use super::published;
use super::retroarch_stdin::link::BATCH_TIMEOUT;
use super::script::{ChtStep, Command, Name, Seen, Which, fingerprint_hex};
use super::state_op::{self, MIN_DIFFERING, RamMap, SlotFile, StateFailure};
use super::work_session::WorkSession;
use super::write::{
    Order, SessionState, Value, ValueType, WriteKind, WriteRequest, profile_may_savestate,
    profile_may_write, write_allowlist,
};
use super::write_op::WriteOutcome;

/// What the first change at a place found there.
#[derive(Debug, Clone)]
struct Original {
    bytes: Vec<u8>,
    at: SystemTime,
}

/// One change this session made (the undo list).
#[derive(Debug, Clone)]
struct Done {
    address: u32,
    before: Vec<u8>,
    value: Value,
}

/// §5.2: one freeze tick at most every 50 ms (20 a second), globally.
/// W4: why changing values ends after a confirmed restore (measured).
const POST_LOAD: &str = "a state was restored, and after a state load RetroArch's view of the \
     Spectrum ROM is no longer reliable, so the machine check that guards every change cannot \
     be trusted";

/// W4: one running-sample chunk at most this often.
pub const SAMPLE_TICK: Duration = Duration::from_millis(100);
/// W4: bytes per running-sample read (one READ_CORE_MEMORY).
pub const SAMPLE_CHUNK: usize = 1024;
pub const FREEZE_TICK: Duration = Duration::from_millis(50);

/// A place this session holds, for the page.
#[derive(Debug, Clone)]
struct Frozen {
    value: Value,
    since: Instant,
    /// Ticks written and read back.
    ticks: u64,
    /// Ticks whose pre-read found another value (the game had changed it).
    corrected: u64,
}

/// The session's workshop state.
pub struct Workshop {
    profile_id: &'static str,
    /// The machine's byte order for 16- and 32-bit values (little-endian
    /// for showing values where the profile does not say).
    order: Order,
    /// The profile states its byte order; without it no value wider than a
    /// byte is written (review 2026-12-02).
    order_known: bool,
    session_id: String,
    /// `Ok`: writes are bound to this game and machine; `Err`: why not.
    available: Result<(), String>,
    originals: BTreeMap<u32, Original>,
    undo: Vec<Done>,
    /// The last value set at each place (what `save` keeps).
    last_set: BTreeMap<u32, Value>,
    seen: BTreeMap<u32, Seen>,
    content: PathBuf,
    kept_logs: Result<PathBuf, String>,
    store_root: Result<PathBuf, String>,
    key: Option<GameKey>,
    /// True once a change was stopped: the session's lock is closed.
    stopped: Option<String>,
    /// W3: the places held now (the session holds the same list).
    frozen: BTreeMap<u32, Frozen>,
    /// When the last freeze tick began.
    last_tick: Option<Instant>,
    /// Whether the last change at a place was a set or a freeze (what
    /// `save` keeps).
    last_kind: BTreeMap<u32, &'static str>,
    /// PlayStation 3: saved cheats whose place is in the program's data, so
    /// that they can be kept for the next start (`address -> width, value`).
    keep_for_restart: BTreeMap<u32, (u8, u32)>,
    /// W3: for each place last frozen, how many times the game changed it
    /// and the freeze put it back (kept after Unfreeze). A freeze can be
    /// confirmed only once this is above zero.
    put_back: BTreeMap<u32, u64>,
    /// W4: the one scratch state, once confirmed saved.
    state: Option<SavedState>,
    /// W4: the running sample (RAM as last seen while the game ran, one
    /// chunk per tick) and which chunks have been read.
    live: Option<(Vec<u8>, Vec<bool>)>,
    next_chunk: usize,
    last_sample: Option<Instant>,
    /// W4 §7: a restore was not confirmed; only Stop or one more restore.
    state_unknown: bool,
    /// W5: places where an imported cheat was just tried (applied by the
    /// person), with its id. Only an explicit Yes there, under the usual
    /// rules (a freeze must have been put back), verifies it.
    trying: BTreeMap<u32, String>,
    /// CALIBURN: every place of the cheat being tried at a first address
    /// (a multi-line code), so its confirmation counts the game's attempts
    /// on any of them (Codex review of #633).
    trying_places: BTreeMap<u32, Vec<u32>>,
    /// W5: the game library folders an export must stay out of (the scan
    /// configuration and the library database; failing to read either
    /// refuses the export).
    library_roots: fn() -> Result<Vec<PathBuf>, String>,
    /// W8: where RetroArch keeps cheat files and its own core.
    retroarch: fn(&'static native_export::ExportRule) -> Result<RetroArchTarget, String>,
    /// W8.1: no running RetroArch could touch this cheat folder.
    retroarch_idle: fn(&Path) -> Result<(), String>,
    /// §9.3: the running core's fingerprint (SHA-256 hex), when known; a
    /// saved cheat is offered only for this core or a measured-compatible
    /// one.
    running_core: Option<String>,
    /// W6: verified cheats chosen for this session (ids). Session only:
    /// never stored, never carried to another session.
    picked: BTreeSet<String>,
    /// The ids of the saved cheats in the order `saved` last showed them.
    shown: Option<Vec<String>>,
    /// W6: the person allowed the chosen freeze cheats to be held in this
    /// session (best effort). Session only.
    freeze_consent: bool,
    /// W6 (F-w6-reverify): ids in `trying` that are a re-verification on
    /// this core, not an imported cheat's first try.
    reverifying: BTreeSet<String>,
}

/// What saving and restoring a scratch state ask of the session, so that a
/// test can run both to the end.
trait StateSession {
    fn paused_now(&mut self) -> Result<bool, String>;
    /// `n` bytes, or why not. May come back short.
    fn read_at(&mut self, address: u32, n: usize) -> Result<Vec<u8>, String>;
    /// Stops holding every value; how many there were.
    fn release_held(&mut self) -> usize;
    fn save_slot(&mut self) -> Result<SlotFile, StateFailure>;
    fn load_slot(&mut self, set: &[(u32, u8)], retry: bool) -> Result<(), StateFailure>;
    fn end_writes(&mut self, reason: &str);
}

impl StateSession for dyn WorkSession + '_ {
    fn paused_now(&mut self) -> Result<bool, String> {
        // A session that cannot pause its game changes values while it
        // runs; each change is still checked and read back.
        if self.holds_still_by_capture() {
            return Ok(true);
        }
        self.memory().is_paused().map_err(|e| e.to_string())
    }

    fn read_at(&mut self, address: u32, n: usize) -> Result<Vec<u8>, String> {
        self.memory()
            .read(u64::from(address), n)
            .map(|r| r.bytes)
            .map_err(|e| format!("memory could not be read ({e})"))
    }

    fn release_held(&mut self) -> usize {
        self.release_all()
    }

    fn save_slot(&mut self) -> Result<SlotFile, StateFailure> {
        self.save_state(BATCH_TIMEOUT)
    }

    fn load_slot(&mut self, set: &[(u32, u8)], retry: bool) -> Result<(), StateFailure> {
        self.load_state(set, retry, BATCH_TIMEOUT)
    }

    fn end_writes(&mut self, reason: &str) {
        self.close_writes(reason);
    }
}

/// W4: a saved scratch state and what proves a restore of it.
#[derive(Debug, Clone)]
struct SavedState {
    file: SlotFile,
    /// The verification set: address and value at the save.
    set: Vec<(u32, u8)>,
    /// All of [`Workshop::ram`] at the save.
    ram: Vec<u8>,
    at: Instant,
}

/// Memory bytes as a value of their width, in the machine's byte order.
fn value_of(order: Order, bytes: &[u8]) -> Option<Value> {
    match bytes.len() {
        1 => Value::from_bytes(ValueType::U8, bytes),
        2 => Value::from_bytes(ValueType::U16(order), bytes),
        4 => Value::from_bytes(ValueType::U32(order), bytes),
        _ => None,
    }
}

fn number(v: &Value) -> u32 {
    match v {
        Value::U8(b) => u32::from(*b),
        Value::U16 { value, .. } => u32::from(*value),
        Value::U32 { value, .. } => *value,
    }
}

/// Cuts `text` to at most `max` bytes on a character boundary.
fn truncate_at_char(text: &mut String, max: usize) {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

fn shown(order: Order, bytes: &[u8]) -> String {
    value_of(order, bytes).map_or_else(|| format!("{bytes:02x?}"), |v| number(&v).to_string())
}

/// What [`run_cheat`] needs from a live session: the workshop's own
/// checked writes (a trait, so the order of writes and take-back is tested
/// without RetroArch).
trait CheatSteps {
    /// The game is paused and values may be changed now.
    fn ready(&mut self) -> Result<(), String>;
    /// Whether the game is paused now.
    fn paused(&mut self) -> Result<bool, String>;
    fn pause(&mut self) -> Result<(), String>;
    fn resume(&mut self) -> Result<(), String>;
    fn read(&mut self, address: u32, width: usize) -> Option<Vec<u8>>;
    /// One checked set (or, with `freeze`, a held value); `written` in the
    /// reply's JSON says whether it was made.
    fn put(
        &mut self,
        address: u32,
        value: Value,
        freeze: bool,
        event: &str,
    ) -> Result<Reply, String>;
    /// Undo of the last set.
    fn undo_last(&mut self) -> Result<Reply, String>;
    /// Stop holding `address`, when it is held.
    fn release(&mut self, address: u32) -> Result<(), String>;
    /// Put `address` back to its value from before this session's first
    /// change: the same checked write as `restore <address>`.
    fn put_original(&mut self, address: u32, value: Value) -> Result<Reply, String>;
    /// Why changing values stopped, when it has.
    fn stopped(&self) -> Option<String>;
    fn order(&self) -> Order;
}

/// The live session behind [`CheatSteps`]: the workshop's usual checked
/// writes, nothing else.
struct Live<'a> {
    w: &'a mut Workshop,
    s: &'a mut dyn WorkSession,
}

impl CheatSteps for Live<'_> {
    fn ready(&mut self) -> Result<(), String> {
        self.w.ready(self.s)
    }
    fn paused(&mut self) -> Result<bool, String> {
        // Nothing to pause or resume around a step where the game cannot
        // be paused.
        if self.s.holds_still_by_capture() {
            return Ok(true);
        }
        self.s.memory().is_paused().map_err(|e| e.to_string())
    }
    fn pause(&mut self) -> Result<(), String> {
        self.s.memory().pause().map_err(|e| e.to_string())
    }
    fn resume(&mut self) -> Result<(), String> {
        self.s.memory().resume().map_err(|e| e.to_string())
    }
    fn read(&mut self, address: u32, width: usize) -> Option<Vec<u8>> {
        match self.s.memory().read(u64::from(address), width) {
            Ok(r) if r.bytes.len() == width => Some(r.bytes),
            _ => None,
        }
    }
    fn put(
        &mut self,
        address: u32,
        value: Value,
        freeze: bool,
        event: &str,
    ) -> Result<Reply, String> {
        if freeze {
            self.w.freeze(self.s, address, value, event)
        } else {
            self.w.set(self.s, address, value, event)
        }
    }
    fn undo_last(&mut self) -> Result<Reply, String> {
        self.w.undo_write(self.s)
    }
    fn release(&mut self, address: u32) -> Result<(), String> {
        if self.w.frozen.contains_key(&address) {
            self.w.unfreeze(self.s, Some(address))?;
        }
        Ok(())
    }
    fn put_original(&mut self, address: u32, value: Value) -> Result<Reply, String> {
        match self.w.write(
            self.s,
            address,
            value,
            WriteKind::Restore,
            SessionState::Active,
        ) {
            Ok(_) => ok("restored".into(), json!({"written": true})),
            Err(why) => {
                let mut r = refused("release-restore", &why)?;
                if self.w.stopped.is_some() {
                    r.json["stopped"] = json!(true);
                }
                Ok(r)
            }
        }
    }
    fn stopped(&self) -> Option<String> {
        self.w.stopped.clone()
    }
    fn order(&self) -> Order {
        self.w.order
    }
}

/// Applies a cheat of several changes during play as well as paused: a
/// running game is paused for the moment it takes ([`run_cheat`], all or
/// nothing), then resumed, whether the cheat was applied or refused. A game
/// the player paused stays paused. If it cannot be paused, nothing is
/// written.
fn run_cheat_in_play(
    steps: &mut impl CheatSteps,
    name: &str,
    first: u32,
    values: &[(u32, Value)],
    freeze: bool,
    event: &str,
) -> Result<Reply, String> {
    paused_for(steps, event, |s| {
        run_cheat(s, name, first, values, freeze, event)
    })
}

/// Runs `f` with the game paused: a running game is paused for the moment
/// it takes and resumed after, whatever `f` answered; a game the player
/// paused stays paused; if it cannot be paused, `f` never runs.
fn paused_for<S: CheatSteps>(
    steps: &mut S,
    event: &str,
    f: impl FnOnce(&mut S) -> Result<Reply, String>,
) -> Result<Reply, String> {
    let was_paused = match steps.paused() {
        Ok(p) => p,
        Err(e) => {
            return refused(event, &format!("the game's state could not be read ({e})"));
        }
    };
    if !was_paused {
        let confirmed = steps.pause().and_then(|()| steps.paused());
        if confirmed != Ok(true) {
            // Never leave a game paused that the player left running.
            let _ = steps.resume();
            return refused(
                event,
                "the game could not be paused for the moment the cheat needs, so nothing was \
                 changed",
            );
        }
    }
    let result = f(steps);
    if was_paused {
        return result;
    }
    let resumed = steps.resume();
    match (result, resumed) {
        (Ok(mut r), Ok(())) => {
            r.json["paused_for_cheat"] = json!(true);
            Ok(r)
        }
        (Ok(mut r), Err(e)) => {
            r.text = format!(
                "{} The game stayed paused ({e}); press Play to go on.",
                r.text
            );
            r.json["paused_for_cheat"] = json!(true);
            r.json["resumed"] = json!(false);
            Ok(r)
        }
        (Err(e), _) => Err(e),
    }
}

/// Writes the planned `values` of cheat `name` in order, the game paused.
/// What each place holds just before is read first; if a change fails, the
/// places are put back to those values, newest first (the failed change
/// too: its first write may have landed), through the same checked writes:
/// a set by Undo, a held place by releasing it and setting the earlier
/// value. After a failure that stopped changing values nothing more is
/// written, and the reply says the changes stay in this session's scratch
/// game until it closes.
fn run_cheat(
    steps: &mut impl CheatSteps,
    name: &str,
    first: u32,
    values: &[(u32, Value)],
    freeze: bool,
    event: &str,
) -> Result<Reply, String> {
    if let Err(why) = steps.ready() {
        return refused(event, &why);
    }
    let mut before = Vec::with_capacity(values.len());
    for (address, v) in values {
        match steps.read(*address, v.width() as usize) {
            Some(b) => before.push(b),
            None => {
                return refused(
                    event,
                    &format!("{address:#06x} could not be read first, so nothing was changed"),
                );
            }
        }
    }
    let mut done: Vec<(u32, Vec<u8>)> = Vec::new();
    for (i, (address, value)) in values.iter().enumerate() {
        let r = steps.put(*address, *value, freeze, event)?;
        if r.json["written"] == true {
            done.push((*address, before[i].clone()));
            continue;
        }
        let stopped = r.json.get("stopped").cloned();
        let back = take_back(steps, freeze, &done, (*address, before[i].clone()));
        let text = format!(
            "\"{name}\" was not applied: change {} of {} ({address:#06x}) failed: {} {}",
            i + 1,
            values.len(),
            r.text,
            match &back {
                Ok(0) => "Nothing had been changed.".to_string(),
                Ok(n) => format!(
                    "{n} place{} put back to the value{} before this cheat, read back.",
                    if *n == 1 { " was" } else { "s were" },
                    if *n == 1 { "" } else { "s" }
                ),
                Err(why) => format!(
                    "The changes already made could not all be put back ({why}). They stay \
                     in this session's game, a scratch copy, until it closes; your real saves \
                     are not touched."
                ),
            }
        );
        let mut j = json!({"event": event, "written": false,
                           "refused": format!("change {} of {} failed", i + 1, values.len()),
                           "put_back": back.is_ok()});
        if let Some(s) = stopped {
            j["stopped"] = s;
        }
        return ok(text, j);
    }
    let list: Vec<String> = values
        .iter()
        .map(|(a, v)| format!("{a:#06x} to {}", number(v)))
        .collect();
    ok(
        format!(
            "{} {} places together, each read back: {}. The answer is for the whole cheat \
             (seen {first:#06x} yes|no).",
            if freeze { "Holding" } else { "Set" },
            values.len(),
            list.join(", ")
        ),
        json!({"event": event, "written": true, "held": freeze,
               "address": format!("{first:#06x}"), "changes": values.len()}),
    )
}

/// One place of a cheat being disabled with its original value put back.
#[derive(Debug, Clone, Copy)]
struct Back {
    address: u32,
    /// The cheat's own value there.
    cheat: Value,
    /// The value from before this session's first change.
    original: Value,
    held: bool,
}

/// "Disable and restore original values" (owner 2026-12-02), the game
/// paused: every place is read first; unless `discard` was given, a place
/// the game changed since the cheat set it is refused with a warning (the
/// original may discard progress; nothing estimates what was earned). Then
/// each place is released and put back, all or nothing: if one fails, the
/// failed place and each restored one go back to what they held (a held
/// place held again at the cheat's value) and the cheat stays on.
fn restore_cheat(
    steps: &mut impl CheatSteps,
    name: &str,
    places: &[Back],
    discard: bool,
) -> Result<Reply, String> {
    const EV: &str = "release-restore";
    if let Err(why) = steps.ready() {
        return refused(EV, &why);
    }
    let mut now = Vec::with_capacity(places.len());
    for p in places {
        match steps.read(p.address, p.cheat.width() as usize) {
            Some(b) => now.push(b),
            None => {
                return refused(EV, &format!("{:#06x} could not be read", p.address));
            }
        }
    }
    let changed: Vec<String> = places
        .iter()
        .zip(&now)
        .filter(|(p, b)| **b != p.cheat.bytes())
        .map(|(p, b)| format!("{:#06x} (now {})", p.address, shown(steps.order(), b)))
        .collect();
    if !discard && !changed.is_empty() {
        return refused(
            EV,
            &format!(
                "the game changed {} since \"{name}\" set it; putting back the value from \
                 before this session's first change may discard progress made since. To \
                 restore anyway, confirm with: release <n> restore discard",
                changed.join(", ")
            ),
        );
    }
    let mut done: Vec<usize> = Vec::new();
    for (i, p) in places.iter().enumerate() {
        let released = if p.held {
            steps.release(p.address)
        } else {
            Ok(())
        };
        let r = match released {
            Err(why) => refused(EV, &why)?,
            Ok(()) => match steps.put_original(p.address, p.original) {
                Ok(r) => r,
                Err(why) => refused(EV, &why)?,
            },
        };
        if r.json["written"] == true {
            done.push(i);
            continue;
        }
        let stopped = r.json.get("stopped").cloned();
        let back = reapply(steps, places, &now, &done, i);
        let text = format!(
            "\"{name}\" was not disabled: putting back {} of {} ({:#06x}) failed: {} {}",
            i + 1,
            places.len(),
            p.address,
            r.text,
            match &back {
                Ok(()) => "The cheat is still on: every place holds what it held before, read \
                           back."
                    .to_string(),
                Err(why) => format!(
                    "Not every place could be put back as it was ({why}). The changes stay \
                     in this session's game, a scratch copy, until it closes; your real saves \
                     are not touched."
                ),
            }
        );
        let mut j = json!({"event": EV, "written": false,
                           "refused": format!("place {} of {} failed", i + 1, places.len()),
                           "cheat_kept": back.is_ok()});
        if let Some(s) = stopped {
            j["stopped"] = s;
        }
        return ok(text, j);
    }
    let list: Vec<String> = places
        .iter()
        .map(|p| format!("{:#06x} to {}", p.address, number(&p.original)))
        .collect();
    ok(
        format!(
            "Disabled \"{name}\" and put back the original values, each read back: {}.{}",
            list.join(", "),
            if changed.is_empty() {
                String::new()
            } else {
                format!(
                    " As confirmed, this discarded what the game had changed at {}.",
                    changed.join(", ")
                )
            }
        ),
        json!({"event": EV, "written": true, "restored": places.len(),
               "places": places.iter().map(|p| format!("{:#06x}", p.address)).collect::<Vec<_>>(),
               "discarded": changed.len()}),
    )
}

/// The take-back of [`restore_cheat`]: the failed place first, then each
/// restored one, newest first, back to what it held just before (a held
/// place held again at the cheat's value).
fn reapply(
    steps: &mut impl CheatSteps,
    places: &[Back],
    now: &[Vec<u8>],
    done: &[usize],
    failed: usize,
) -> Result<(), String> {
    for &i in std::iter::once(&failed).chain(done.iter().rev()) {
        if let Some(why) = steps.stopped() {
            return Err(format!("changing values stopped: {why}"));
        }
        let p = &places[i];
        let v = if p.held {
            p.cheat
        } else {
            value_of(steps.order(), &now[i])
                .ok_or_else(|| format!("{:#06x}: the earlier value has an odd size", p.address))?
        };
        let r = steps.put(p.address, v, p.held, "take-back")?;
        if r.json["written"] != true {
            return Err(r.text);
        }
    }
    Ok(())
}

/// The take-back of [`run_cheat`]: the failed change first, then each made
/// one, newest first. The number of places put back, or why not.
fn take_back(
    steps: &mut impl CheatSteps,
    freeze: bool,
    done: &[(u32, Vec<u8>)],
    failed: (u32, Vec<u8>),
) -> Result<usize, String> {
    let mut put = 0;
    let failed = [failed];
    for (n, (a, before)) in failed.iter().chain(done.iter().rev()).enumerate() {
        let is_failed = n == 0;
        if let Some(why) = steps.stopped() {
            return Err(format!("changing values stopped: {why}"));
        }
        if freeze {
            steps.release(*a)?;
        }
        let now = steps
            .read(*a, before.len())
            .ok_or_else(|| format!("{a:#06x} could not be read"))?;
        // Undo keeps its own order: every set made is undone. A held place
        // or the failed change is left alone if it holds its earlier value.
        if now == *before && (freeze || is_failed) {
            continue;
        }
        let r = if !freeze && !is_failed {
            steps.undo_last()?
        } else {
            let v = value_of(steps.order(), before)
                .ok_or_else(|| format!("{a:#06x}: the earlier value has an odd size"))?;
            steps.put(*a, v, false, "take-back")?
        };
        if r.json["written"] != true {
            return Err(r.text);
        }
        put += 1;
    }
    Ok(put)
}

/// `0x5000 at 9, 0x5010 at 3`: every place of a cheat with its value.
fn places_text(c: &SavedCheat) -> String {
    c.ops()
        .iter()
        .map(|o| format!("{:#06x} at {}", o.address, o.value))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every place a saved cheat changes, first one first.
fn places_of(c: &SavedCheat) -> Vec<u32> {
    c.ops().iter().map(|o| o.address).collect()
}

/// The byte order 16- and 32-bit values use on this machine (Big for the
/// N64 and Mega Drive); little-endian where the profile says nothing.
fn machine_order(profile_id: &str) -> Option<Order> {
    super::profiles::by_id(profile_id).and_then(|p| Order::from_memscan(p.byte_order.0))
}

/// The stored type of a value, in this machine's byte order.
fn type_of(value: &Value) -> &'static str {
    match value {
        Value::U8(_) => "u8",
        Value::U16 {
            order: Order::Little,
            ..
        } => "u16le",
        Value::U16 {
            order: Order::Big, ..
        } => "u16be",
        Value::U32 {
            order: Order::Little,
            ..
        } => "u32le",
        Value::U32 {
            order: Order::Big, ..
        } => "u32be",
    }
}

/// A stored type and value as a value to write; `None` for an unknown type.
pub(super) fn stored_value(ty: &str, value: u32) -> Option<Value> {
    Some(match ty {
        "u8" => Value::U8(u8::try_from(value).ok()?),
        "u16le" | "u16be" => Value::U16 {
            value: u16::try_from(value).ok()?,
            order: if ty == "u16be" {
                Order::Big
            } else {
                Order::Little
            },
        },
        "u32le" | "u32be" => Value::U32 {
            value,
            order: if ty == "u32be" {
                Order::Big
            } else {
                Order::Little
            },
        },
        _ => return None,
    })
}

/// Adds the published console address after each whole `0x...` mention of
/// one of `at` (`0x33b21d` -> `0x33b21d (GameShark 8033B21D)`).
fn relabel(text: &str, profile_id: &str, at: &[u32]) -> String {
    let mut out = text.to_string();
    let mut done = BTreeSet::new();
    for &a in at {
        if !done.insert(a) {
            continue;
        }
        let plain = format!("{a:#06x}");
        let labelled = published::label(profile_id, a);
        if labelled == plain {
            continue;
        }
        let mut next = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find(&plain) {
            let end = i + plain.len();
            let whole = !rest[end..].starts_with(|c: char| c.is_ascii_hexdigit())
                && !rest[..i].ends_with(|c: char| c.is_ascii_alphanumeric());
            next.push_str(&rest[..end]);
            if whole && !rest[end..].starts_with(" (") {
                next.push_str(&labelled[plain.len()..]);
            }
            rest = &rest[end..];
        }
        next.push_str(rest);
        out = next;
    }
    out
}

fn ok(text: String, json: serde_json::Value) -> Result<Reply, String> {
    Ok(Reply { text, json })
}

/// W8: a core file's SHA-256 (hex), read once, at most 64 MiB.
fn file_sha(path: &Path) -> Result<String, String> {
    let meta =
        std::fs::metadata(path).map_err(|e| format!("RetroArch's core could not be read: {e}"))?;
    if !meta.is_file() || meta.len() > 64 << 20 {
        return Err("RetroArch's core is not a plain file of a usable size".into());
    }
    std::fs::read(path)
        .map(|b| native_export::sha_hex(&b))
        .map_err(|e| format!("RetroArch's core could not be read: {e}"))
}

/// A refusal: nothing was sent, the session goes on.
fn refused(event: &str, why: &str) -> Result<Reply, String> {
    ok(
        format!("Nothing was changed: {why}."),
        json!({"event": event, "written": false, "refused": why}),
    )
}

impl Workshop {
    /// Binds writing for this session when the profile may write (Fuse 48K
    /// only); any other profile gets a workshop that refuses every change.
    pub fn start(
        session: &mut dyn WorkSession,
        profile_id: &'static str,
        session_id: String,
        content: PathBuf,
        kept_logs: Result<PathBuf, String>,
        store_root: Result<PathBuf, String>,
    ) -> Self {
        let running_core = session.running_identity();
        let available = if profile_may_write(profile_id) {
            session.write_binding(&session_id, profile_id)
        } else {
            Err("changing values is not available for this machine yet".into())
        };
        Self {
            profile_id,
            order: machine_order(profile_id).unwrap_or(Order::Little),
            order_known: machine_order(profile_id).is_some(),
            session_id,
            available,
            originals: BTreeMap::new(),
            undo: Vec::new(),
            last_set: BTreeMap::new(),
            seen: BTreeMap::new(),
            content,
            kept_logs,
            store_root,
            key: None,
            stopped: None,
            frozen: BTreeMap::new(),
            last_tick: None,
            last_kind: BTreeMap::new(),
            keep_for_restart: BTreeMap::new(),
            put_back: BTreeMap::new(),
            state: None,
            live: None,
            next_chunk: 0,
            last_sample: None,
            state_unknown: false,
            trying: BTreeMap::new(),
            trying_places: BTreeMap::new(),
            library_roots: cheat_store::protected_library_folders,
            retroarch: native_export::discover_checked_target,
            retroarch_idle: super::running_guard::retroarch_idle,
            running_core,
            picked: BTreeSet::new(),
            shown: None,
            freeze_consent: false,
            reverifying: BTreeSet::new(),
        }
    }

    /// For the start reply: can values be changed here, and if not, why.
    pub fn availability(&self) -> serde_json::Value {
        match &self.available {
            Ok(()) => json!({"available": true}),
            Err(why) => json!({"available": false, "reason": why}),
        }
    }

    pub fn availability_line(&self) -> String {
        match &self.available {
            Ok(()) => "Changing values: available (the game must be paused; every change is \
                       checked before and read back after)."
                .into(),
            Err(why) => format!("Changing values: not available ({why})."),
        }
    }

    pub fn is_workshop(cmd: &Command) -> bool {
        matches!(
            cmd,
            Command::SetValue { .. }
                | Command::ReadAt { .. }
                | Command::RestoreOriginal { .. }
                | Command::UndoWrite
                | Command::Writes
                | Command::Seen { .. }
                | Command::Save { .. }
                | Command::Saved
                | Command::Apply(_)
                | Command::Release(_)
                | Command::ReleaseRestore { .. }
                | Command::Rename { .. }
                | Command::Delete(_)
                | Command::Export { .. }
                | Command::Import(_)
                | Command::Code { .. }
                | Command::RetroArchCht(_)
                | Command::Pick { .. }
                | Command::AllowFreezes
                | Command::ApplyPicked
                | Command::Reverify(_)
                | Command::Freeze { .. }
                | Command::Unfreeze { .. }
                | Command::SaveState
                | Command::RestoreState
        )
    }

    pub fn run(&mut self, session: &mut dyn WorkSession, cmd: &Command) -> Result<Reply, String> {
        // Published console addresses (8033B21D on the N64) become the
        // machine's own offsets here, at the edge; everything after works in
        // offsets, and replies name both.
        let cmd = self.translated(*cmd);
        let shown_at = match cmd {
            Command::SetValue { address, .. }
            | Command::ReadAt { address, .. }
            | Command::RestoreOriginal { address }
            | Command::Seen { address, .. }
            | Command::Save { address, .. }
            | Command::Freeze { address, .. }
            | Command::Unfreeze {
                address: Some(address),
            } => vec![address],
            _ => Vec::new(),
        };
        let mut reply = self.run_translated(session, &cmd)?;
        if published::for_profile(self.profile_id).is_some() {
            // Replies about saved cheats name every change of each one.
            let at = if matches!(
                cmd,
                Command::Saved
                    | Command::Apply(_)
                    | Command::Release(_)
                    | Command::ReleaseRestore { .. }
                    | Command::ApplyPicked
                    | Command::Reverify(_)
            ) {
                self.store()
                    .and_then(|(s, k)| s.list(&k))
                    .map(|cs| {
                        cs.iter()
                            .flat_map(|c| c.ops().into_iter().map(|o| o.address))
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                shown_at
            };
            reply.text = relabel(&reply.text, self.profile_id, &at);
        }
        Ok(reply)
    }

    /// A typed value of `width` bytes in this machine's byte order.
    fn typed(&self, value: u32, width: u8) -> Option<Value> {
        if width > 1 && !self.order_known {
            return None;
        }
        let ty = match (width, self.order) {
            (1, _) => "u8",
            (2, Order::Little) => "u16le",
            (2, Order::Big) => "u16be",
            (4, Order::Little) => "u32le",
            (4, Order::Big) => "u32be",
            _ => return None,
        };
        stored_value(ty, value)
    }

    fn translated(&self, cmd: Command) -> Command {
        let t = |a: u32| published::to_internal(self.profile_id, a);
        match cmd {
            Command::SetValue {
                address,
                value,
                width,
            } => Command::SetValue {
                address: t(address),
                value,
                width,
            },
            Command::ReadAt { address, width } => Command::ReadAt {
                address: t(address),
                width,
            },
            Command::RestoreOriginal { address } => Command::RestoreOriginal {
                address: t(address),
            },
            Command::Seen { address, seen } => Command::Seen {
                address: t(address),
                seen,
            },
            Command::Save { address, name } => Command::Save {
                address: t(address),
                name,
            },
            Command::Freeze {
                address,
                value,
                width,
            } => Command::Freeze {
                address: t(address),
                value,
                width,
            },
            Command::Unfreeze { address } => Command::Unfreeze {
                address: address.map(t),
            },
            other => other,
        }
    }

    fn run_translated(
        &mut self,
        session: &mut dyn WorkSession,
        cmd: &Command,
    ) -> Result<Reply, String> {
        match *cmd {
            Command::SetValue {
                address,
                value,
                width,
            } => match self.typed(value, width) {
                Some(v) => self.set(session, address, v, "set"),
                None => refused(
                    "set",
                    "the value does not fit its width, or this machine's byte order is not known",
                ),
            },
            Command::ReadAt { address, width } => self.read(session, address, width),
            Command::RestoreOriginal { address } => self.restore(session, address),
            Command::UndoWrite => self.undo_write(session),
            Command::Writes => Ok(self.writes()),
            Command::Seen { address, seen } => self.record_seen(address, seen),
            Command::Save { address, name } => self.save(session, address, name),
            Command::Saved => self.saved(),
            Command::Apply(n) => self.apply(session, n),
            Command::Release(n) => self.release(session, n),
            Command::ReleaseRestore { which, discard } => {
                self.release_restore(session, which, discard)
            }
            Command::Rename { which, name } => self.rename(which, name),
            Command::Delete(n) => self.delete(n),
            Command::Export { which, path } => self.export(which, path.as_path()),
            Command::Import(path) => self.import(path.as_path()),
            Command::Code { code, name, once } => self.code(code.as_str(), name, once),
            Command::Pick { which, on } => self.pick(which, on),
            Command::RetroArchCht(step) => self.retroarch_cht(step),
            Command::AllowFreezes => self.allow_freezes(),
            Command::ApplyPicked => self.apply_picked(session),
            Command::Reverify(n) => self.reverify(session, n),
            Command::Freeze {
                address,
                value,
                width,
            } => match self.typed(value, width) {
                Some(v) => self.freeze(session, address, v, "freeze"),
                None => refused(
                    "freeze",
                    "the value does not fit its width, or this machine's byte order is not known",
                ),
            },
            Command::Unfreeze { address } => self.unfreeze(session, address),
            Command::SaveState => self.save_state(session),
            Command::RestoreState => self.restore_state(session),
            _ => Err("not a workshop command".into()),
        }
    }

    /// Before any change: bound, not stopped, and the game confirmed paused.
    fn ready(&self, session: &mut (impl StateSession + ?Sized)) -> Result<(), String> {
        if let Err(why) = &self.available {
            return Err(format!(
                "changing values is not available in this session ({why})"
            ));
        }
        if let Some(why) = &self.stopped {
            return Err(format!("changing values is off for this session ({why})"));
        }
        match session.paused_now() {
            Ok(true) => Ok(()),
            Ok(false) => Err("pause the game first".into()),
            Err(e) => Err(format!("the game's state could not be read ({e})")),
        }
    }

    /// A place may be changed only where no other recorded original
    /// overlaps it with another start or width.
    fn overlap(&self, address: u32, width: u32) -> Option<u32> {
        // In u64: a place at the very top of the address range never wraps.
        let (address64, width64) = (u64::from(address), u64::from(width));
        self.originals.iter().find_map(|(&a, o)| {
            let start = u64::from(a);
            let end = start + o.bytes.len() as u64;
            let same = a == address && o.bytes.len() as u64 == width64;
            (!same && start < address64 + width64 && address64 < end).then_some(a)
        })
    }

    fn write(
        &mut self,
        session: &mut dyn WorkSession,
        address: u32,
        value: Value,
        kind: WriteKind,
        state: SessionState,
    ) -> Result<Vec<u8>, String> {
        let req = WriteRequest {
            session: self.session_id.clone(),
            address,
            value,
            kind,
        };
        let out = session.write_once(&req, state, Some(self.order), &[], true, BATCH_TIMEOUT);
        self.outcome(address, value, kind, out)
    }

    /// A write's outcome: the bytes found before it, or why not (a failure
    /// stops writing and keeps the evidence).
    fn outcome(
        &mut self,
        address: u32,
        value: Value,
        kind: WriteKind,
        out: WriteOutcome,
    ) -> Result<Vec<u8>, String> {
        match out {
            WriteOutcome::Written(ok) => Ok(ok.before),
            WriteOutcome::Refused(r) => Err(r.0),
            WriteOutcome::NotVerified { reason, replies } => {
                let text = format!(
                    "EmuWiz Cheat Workshop: a change was not sent (identity check failed)\n\
                     session: {}\nprofile: {}\nrequest: {:?} at {address:#x}, {value:?}\n\
                     reason: {reason}\nThe write lock is closed for the rest of this session.\n\
                     replies:\n  {}\n",
                    self.session_id,
                    self.profile_id,
                    kind,
                    replies.join("\n  ")
                );
                Err(self.stop(&reason, &text))
            }
            WriteOutcome::Failed { failure, evidence } => {
                let text = evidence.render(&format!("{:?}", SystemTime::now()));
                Err(self.stop(&failure.reason, &text))
            }
        }
    }

    /// A serious failure: writing is off, the evidence is kept.
    fn stop(&mut self, reason: &str, evidence: &str) -> String {
        self.stopped = Some(reason.to_string());
        let kept = match &self.kept_logs {
            Ok(dir) => kept_log::keep_evidence(dir, &self.session_id, evidence)
                .map(|p| format!("Evidence kept in {}.", p.display()))
                .unwrap_or_else(|e| format!("The evidence could not be kept ({e}).")),
            Err(e) => format!("There is no folder for evidence ({e})."),
        };
        format!(
            "STOPPED: {reason}. Changing values is now off for the rest of this session; to change \
values again, close this session and start a new one. {kept}"
        )
    }

    fn set(
        &mut self,
        session: &mut dyn WorkSession,
        address: u32,
        value: Value,
        event: &str,
    ) -> Result<Reply, String> {
        if let Err(why) = self.ready(session) {
            return refused(event, &why);
        }
        if let Some(why) = self.held_here(address, value.width()) {
            return refused(event, &why);
        }
        if let Some(other) = self.overlap(address, value.width()) {
            return refused(
                event,
                &format!("{other:#06x} was changed with another size; restore it first"),
            );
        }
        match self.write(
            session,
            address,
            value,
            WriteKind::SetOnce,
            SessionState::Active,
        ) {
            Ok(before) => {
                let original = self
                    .originals
                    .entry(address)
                    .or_insert(Original {
                        bytes: before.clone(),
                        at: SystemTime::now(),
                    })
                    .bytes
                    .clone();
                self.undo.push(Done {
                    address,
                    before: before.clone(),
                    value,
                });
                self.last_set.insert(address, value);
                self.last_kind.insert(address, KIND_SET_ONCE);
                self.seen.remove(&address);
                self.trying.remove(&address);
                let n = number(&value);
                ok(
                    format!(
                        "Set {address:#06x} to {n}, read back {n} (it was {}; original {}). \
                         Resume the game: did it change?",
                        shown(self.order, &before),
                        shown(self.order, &original)
                    ),
                    json!({"event": event, "written": true, "address": format!("{address:#06x}"),
                           "value": n, "before": shown(self.order, &before), "original": shown(self.order, &original)}),
                )
            }
            Err(why) if self.stopped.is_some() => ok(
                why.clone(),
                json!({"event": event, "written": false, "stopped": why}),
            ),
            Err(why) => refused(event, &why),
        }
    }

    fn read(
        &mut self,
        session: &mut dyn WorkSession,
        address: u32,
        width: u8,
    ) -> Result<Reply, String> {
        let len = usize::from(width);
        match session.memory().read(u64::from(address), len) {
            Ok(r) if r.bytes.len() == len => {
                let v = shown(self.order, &r.bytes);
                ok(
                    format!("{address:#06x} holds {v}."),
                    json!({"event": "read", "address": format!("{address:#06x}"), "value": v}),
                )
            }
            Ok(_) => refused("read", "the place could not be read whole"),
            Err(e) => refused("read", &format!("it could not be read ({e})")),
        }
    }

    fn restore(&mut self, session: &mut dyn WorkSession, address: u32) -> Result<Reply, String> {
        let Some(original) = self.originals.get(&address).cloned() else {
            return refused(
                "restore",
                &format!("{address:#06x} was not changed in this session"),
            );
        };
        if let Err(why) = self.ready(session) {
            return refused("restore", &why);
        }
        if let Some(why) = self.held_here(address, original.bytes.len() as u32) {
            return refused("restore", &why);
        }
        let Some(value) = value_of(self.order, &original.bytes) else {
            return refused("restore", "the original has an unusual size");
        };
        match self.write(
            session,
            address,
            value,
            WriteKind::Restore,
            SessionState::Active,
        ) {
            Ok(_) => {
                self.originals.remove(&address);
                self.undo.retain(|d| d.address != address);
                self.last_set.remove(&address);
                let when = original
                    .at
                    .elapsed()
                    .map(|d| format!("{} s ago", d.as_secs()))
                    .unwrap_or_default();
                ok(
                    format!(
                        "Restored {address:#06x} to its original {} (recorded {when}), read back.",
                        shown(self.order, &original.bytes)
                    ),
                    json!({"event": "restore", "written": true,
                           "address": format!("{address:#06x}"), "value": shown(self.order, &original.bytes)}),
                )
            }
            Err(why) if self.stopped.is_some() => ok(
                why.clone(),
                json!({"event": "restore", "written": false, "stopped": why}),
            ),
            Err(why) => refused("restore", &why),
        }
    }

    fn undo_write(&mut self, session: &mut dyn WorkSession) -> Result<Reply, String> {
        let Some(last) = self.undo.last().cloned() else {
            return refused("undo-write", "there is no change to take back");
        };
        if let Err(why) = self.ready(session) {
            return refused("undo-write", &why);
        }
        if let Some(why) = self.held_here(last.address, last.before.len() as u32) {
            return refused("undo-write", &why);
        }
        let Some(value) = value_of(self.order, &last.before) else {
            return refused("undo-write", "the earlier value has an unusual size");
        };
        match self.write(
            session,
            last.address,
            value,
            WriteKind::Restore,
            SessionState::Active,
        ) {
            Ok(_) => {
                self.took_back();
                let a = last.address;
                ok(
                    format!(
                        "Took back the change at {a:#06x}: it holds {} again, read back.",
                        shown(self.order, &last.before)
                    ),
                    json!({"event": "undo-write", "written": true,
                           "address": format!("{a:#06x}"), "value": shown(self.order, &last.before)}),
                )
            }
            Err(why) if self.stopped.is_some() => ok(
                why.clone(),
                json!({"event": "undo-write", "written": false, "stopped": why}),
            ),
            Err(why) => refused("undo-write", &why),
        }
    }

    /// The records after the last change was taken back.
    fn took_back(&mut self) {
        let Some(last) = self.undo.pop() else {
            return;
        };
        let a = last.address;
        let earlier = self.undo.iter().rev().find(|d| d.address == a);
        // While an earlier change can still be taken back, the place may be
        // given an edited value again: its original stays known.
        let untouched = earlier.is_none()
            && self
                .originals
                .get(&a)
                .is_some_and(|o| o.bytes == last.before);
        // A set value is kept only if it is what the place holds now; a
        // freeze or the game may have written it since.
        let holds = value_of(self.order, &last.before).map(|v| (number(&v), v.width()));
        match earlier.map(|d| d.value) {
            Some(v) if holds == Some((number(&v), v.width())) => {
                self.last_set.insert(a, v);
                self.last_kind.insert(a, KIND_SET_ONCE);
            }
            _ => {
                self.last_set.remove(&a);
            }
        }
        if untouched {
            self.originals.remove(&a);
        }
        // The answer, and the freeze's put-back count, were for the value
        // just taken back: the earlier one needs its own.
        self.seen.remove(&a);
        self.put_back.remove(&a);
        self.trying.remove(&a);
    }

    /// Why a one-off change cannot be made where a value is being held.
    fn held_here(&self, address: u32, width: u32) -> Option<String> {
        let end = u64::from(address) + u64::from(width);
        self.frozen.iter().find_map(|(&a, f)| {
            let a_end = u64::from(a) + u64::from(f.value.width());
            (u64::from(a) < end && u64::from(address) < a_end)
                .then(|| format!("{a:#06x} is being held: unfreeze it first"))
        })
    }

    /// W3: start holding a place at a value. The game may be running. The
    /// first write is made now, through the same protected path as every
    /// tick; the original is recorded from it, as for a set.
    fn freeze(
        &mut self,
        session: &mut dyn WorkSession,
        address: u32,
        value: Value,
        event: &str,
    ) -> Result<Reply, String> {
        if let Err(why) = &self.available {
            return refused(
                event,
                &format!("changing values is not available in this session ({why})"),
            );
        }
        if let Some(why) = &self.stopped {
            return refused(
                event,
                &format!("changing values is off for this session ({why})"),
            );
        }
        if let Some(why) = self.held_here(address, value.width()) {
            return refused(event, &why);
        }
        if let Some(other) = self.overlap(address, value.width()) {
            return refused(
                event,
                &format!("{other:#06x} was changed with another size; restore it first"),
            );
        }
        // A fresh CORE_RAM session only holds once a checked change has
        // arrived: make that change the same value, set once (paused), so a
        // saved freeze works from the start (codex P2 on #598).
        let needs = session.needs_first_write();
        let paused = if needs { self.ready(session) } else { Ok(()) };
        let proved = match prove_first(needs, paused, || {
            self.write(
                session,
                address,
                value,
                WriteKind::SetOnce,
                SessionState::Active,
            )
        }) {
            Ok(Some(before)) => {
                self.originals.entry(address).or_insert(Original {
                    bytes: before.clone(),
                    at: SystemTime::now(),
                });
                Some(before)
            }
            Ok(None) => None,
            Err(why) => return refused(event, &why),
        };
        // What the place held just before this freeze (shown as "it was";
        // the original is the value before this session's first change,
        // which differs once the place was changed before): what the
        // proving write found, or else read now.
        let before = proved.or_else(|| {
            session
                .memory()
                .read(u64::from(address), value.width() as usize)
                .ok()
                .map(|r| r.bytes)
                .filter(|b| b.len() == value.width() as usize)
        });
        if let Err(r) = session.hold(address, value) {
            return refused(event, &r.0);
        }
        self.frozen.insert(
            address,
            Frozen {
                value,
                since: Instant::now(),
                ticks: 0,
                corrected: 0,
            },
        );
        let before = before.or_else(|| self.original_bytes(address));
        if let Err(why) = self.tick_now(session) {
            let stopped = self.stopped.is_some();
            return ok(
                why.clone(),
                json!({"event": event, "written": false, "held": false,
                       if stopped { "stopped" } else { "refused" }: why}),
            );
        }
        let original = self.original_bytes(address).unwrap_or_default();
        let was = before.as_deref().unwrap_or(&original);
        self.last_set.insert(address, value);
        self.last_kind.insert(address, KIND_FREEZE);
        self.put_back.insert(address, 0);
        self.seen.remove(&address);
        self.trying.remove(&address);
        let n = number(&value);
        ok(
            format!(
                "Holding {address:#06x} at {n}, read back {n} (it was {}; original {}). Best \
                 effort: EmuWiz writes it again up to 20 times a second while the game runs, \
                 and the game can still change it in between. Play on: lose a life, say, and \
                 see whether it stays. Unfreeze stops it.",
                shown(self.order, was),
                shown(self.order, &original)
            ),
            json!({"event": event, "written": true, "held": true,
                   "address": format!("{address:#06x}"), "value": n,
                   "original": shown(self.order, &original)}),
        )
    }

    fn original_bytes(&self, address: u32) -> Option<Vec<u8>> {
        self.originals.get(&address).map(|o| o.bytes.clone())
    }

    /// W3: stop holding one place, or all. The value stays as it is now.
    fn unfreeze(
        &mut self,
        session: &mut dyn WorkSession,
        address: Option<u32>,
    ) -> Result<Reply, String> {
        let Some(address) = address else {
            let n = session.release_all();
            self.frozen.clear();
            return ok(
                format!(
                    "Stopped holding {n} values. They keep the values they have now; Restore \
                     original puts the originals back."
                ),
                json!({"event": "unfreeze", "released": n}),
            );
        };
        let Some(f) = self.frozen.remove(&address) else {
            return refused("unfreeze", &format!("{address:#06x} is not being held"));
        };
        session.release(address);
        let width = f.value.width() as usize;
        let now = match session.memory().read(u64::from(address), width) {
            Ok(r) if r.bytes.len() == width => shown(self.order, &r.bytes),
            _ => "?".into(),
        };
        let original = self
            .original_bytes(address)
            .map_or("?".into(), |b| shown(self.order, &b));
        ok(
            format!(
                "Stopped holding {address:#06x} (held {} s; put back {} times after the game \
                 changed it). It holds {now} now, and the game may change it again. Restore \
                 original puts back {original}.{}",
                f.since.elapsed().as_secs(),
                f.corrected,
                copy_hint(f.corrected, f.since.elapsed())
            ),
            json!({"event": "unfreeze", "released": 1, "address": format!("{address:#06x}"),
                   "value": now, "ticks": f.ticks, "corrected": f.corrected,
                   "original": original}),
        )
    }

    /// W3: how long until the next freeze tick is due; `None` when nothing
    /// is held. The driver waits at most this long for input.
    pub fn tick_due(&self) -> Option<Duration> {
        let freeze = (!self.frozen.is_empty()).then(|| self.freeze_due());
        let sample = self.sampling().then(|| self.sample_due());
        match (freeze, sample) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn freeze_due(&self) -> Duration {
        self.last_tick
            .map_or(Duration::ZERO, |t| FREEZE_TICK.saturating_sub(t.elapsed()))
    }

    fn sample_due(&self) -> Duration {
        self.last_sample
            .map_or(Duration::ZERO, |t| SAMPLE_TICK.saturating_sub(t.elapsed()))
    }

    /// W3: one freeze tick if one is due. `None` while all is well (ticks
    /// are quiet); a reply when holding stopped (a failure or a refusal).
    pub fn tick(&mut self, session: &mut dyn WorkSession) -> Option<Reply> {
        if self.sampling() && self.sample_due() == Duration::ZERO {
            self.sample_now(session);
        }
        if self.frozen.is_empty() || self.freeze_due() != Duration::ZERO {
            return None;
        }
        let why = self.tick_now(session).err()?;
        let stopped = self.stopped.is_some();
        Some(Reply {
            text: why.clone(),
            json: json!({"event": "freeze-stopped", "held": false,
                         if stopped { "stopped" } else { "refused" }: why}),
        })
    }

    /// One tick now: each held place in turn, one protected write each.
    /// Anything but a clean write releases every held place.
    fn tick_now(&mut self, session: &mut dyn WorkSession) -> Result<(), String> {
        self.last_tick = Some(Instant::now());
        for (h, out) in session.freeze_tick(BATCH_TIMEOUT, Some(self.order)) {
            match self.outcome(h.address, h.value, WriteKind::FreezeTick, out) {
                Ok(before) => {
                    self.originals.entry(h.address).or_insert(Original {
                        bytes: before.clone(),
                        at: SystemTime::now(),
                    });
                    if let Some(f) = self.frozen.get_mut(&h.address) {
                        f.ticks += 1;
                        if before != h.value.bytes() && f.ticks > 1 {
                            f.corrected += 1;
                            *self.put_back.entry(h.address).or_insert(0) += 1;
                        }
                    }
                }
                Err(why) => {
                    self.frozen.clear();
                    session.release_all();
                    return Err(if self.stopped.is_some() {
                        format!("{why} Every held value was released.")
                    } else {
                        format!("Holding stopped and every held value was released: {why}.")
                    });
                }
            }
        }
        Ok(())
    }

    /// The profile's writable regions: what a scratch state is checked by.
    fn ram(&self) -> RamMap {
        RamMap(write_allowlist(self.profile_id))
    }

    /// Every byte of [`Self::ram`], read while paused.
    fn read_ram(
        &self,
        mut read: impl FnMut(u32, usize) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<u8>, String> {
        let ram = self.ram();
        if ram.is_empty() {
            return Err("this machine has no writable memory map".into());
        }
        let mut out = Vec::with_capacity(ram.len());
        for (address, _, n) in ram.reads(SAMPLE_CHUNK) {
            let bytes = read(address, n)?;
            if bytes.len() != n {
                return Err("memory could not be read whole".into());
            }
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }

    /// One chunk of the running sample, the next one in turn.
    fn sample_chunk(&mut self, read: impl FnOnce(u32, usize) -> Option<Vec<u8>>) {
        let ram = self.ram();
        let reads = ram.reads(SAMPLE_CHUNK);
        if reads.is_empty() {
            return;
        }
        let k = self.next_chunk % reads.len();
        let (address, at, n) = reads[k];
        let (buf, done) = self
            .live
            .get_or_insert_with(|| (vec![0; ram.len()], vec![false; reads.len()]));
        if let Some(bytes) = read(address, n).filter(|b| b.len() == n) {
            buf[at..at + n].copy_from_slice(&bytes);
            done[k] = true;
        }
        self.next_chunk = (k + 1) % reads.len();
    }

    /// Every byte changed in this session and not put back, or why they
    /// cannot all be checked after a restore.
    fn edited(&self) -> Result<BTreeSet<u32>, String> {
        state_op::edited_bytes(
            self.ram(),
            self.originals
                .iter()
                .flat_map(|(&a, o)| (0..o.bytes.len() as u32).map(move |k| a + k)),
        )
    }

    /// The check bytes for a save: the paused RAM against the running
    /// sample, with everything edited in this session.
    fn check_bytes(
        &self,
        after: &[u8],
        edited: &BTreeSet<u32>,
    ) -> Result<Vec<(u32, u8)>, state_op::TooQuiet> {
        let ram = self.ram();
        let (sample, done) = self.live.as_ref().ok_or(state_op::TooQuiet)?;
        // Places not sampled yet count as unchanged (never as live).
        let mut before = after.to_vec();
        for ((_, at, n), _) in ram
            .reads(SAMPLE_CHUNK)
            .into_iter()
            .zip(done)
            .filter(|(_, d)| **d)
        {
            before[at..at + n].copy_from_slice(&sample[at..at + n]);
        }
        state_op::verification_set(ram, &before, after, edited)
    }

    /// How many check bytes read otherwise than recorded, in few reads.
    /// `Err`: some could not be read, so nothing can be said.
    fn differing(
        &self,
        set: &[(u32, u8)],
        mut read: impl FnMut(u32, usize) -> Option<Vec<u8>>,
    ) -> Result<usize, String> {
        let mut now = BTreeMap::new();
        for (start, n) in state_op::set_reads(self.ram(), set, SAMPLE_CHUNK) {
            let bytes = read(start, n)
                .filter(|b| b.len() == n)
                .ok_or("memory could not be read whole")?;
            now.extend((start..).zip(bytes));
        }
        Ok(set.iter().filter(|(a, v)| now.get(a) != Some(v)).count())
    }

    /// What a restore of `saved` is confirmed by: the bytes recorded at the
    /// save, and every byte edited now, with the value the save holds there.
    fn restore_set(&self, saved: &SavedState) -> Result<Vec<(u32, u8)>, String> {
        let ram = self.ram();
        let mut set = saved.set.clone();
        for a in self.edited()? {
            if set.iter().any(|(s, _)| *s == a) {
                continue;
            }
            let v = ram
                .index(a)
                .and_then(|i| saved.ram.get(i))
                .ok_or_else(|| format!("the saved value at {a:#06x} is not known"))?;
            set.push((a, *v));
        }
        if set.len() > state_op::MAX_SET_BYTES {
            return Err(format!(
                "{} bytes cannot all be checked after a restore (at most {}): restore some \
                 originals of places changed after the save first",
                set.len(),
                state_op::MAX_SET_BYTES
            ));
        }
        Ok(set)
    }

    /// Releases every freeze (§7: before any save or restore) and says so.
    /// What will be checked is settled, or refused, before this is called.
    fn release_for_state(&mut self, session: &mut (impl StateSession + ?Sized)) -> Option<String> {
        let n = session.release_held();
        self.frozen.clear();
        (n > 0).then(|| format!("Stopped holding {n} values first."))
    }

    fn save_state(&mut self, session: &mut (impl StateSession + ?Sized)) -> Result<Reply, String> {
        let held = self.frozen.len();
        let reply = self.save_state_steps(session)?;
        Ok(self.with_released(held, reply))
    }

    fn restore_state(
        &mut self,
        session: &mut (impl StateSession + ?Sized),
    ) -> Result<Reply, String> {
        let held = self.frozen.len();
        let reply = self.restore_state_steps(session)?;
        Ok(self.with_released(held, reply))
    }

    /// Values that were held (`held` of them) and are not now: the reply says
    /// so whatever came after, a refusal too, so that nothing goes on being
    /// shown as held.
    fn with_released(&self, held: usize, mut reply: Reply) -> Reply {
        let n = held - self.frozen.len().min(held);
        if n > 0 {
            reply.json["released"] = json!(n);
            if !reply.text.contains("Stopped holding") {
                reply.text = format!("Stopped holding {n} values first. {}", reply.text);
            }
        }
        reply
    }

    fn state_failure(&mut self, event: &str, f: StateFailure) -> Result<Reply, String> {
        match f {
            StateFailure::Refused(why) => refused(event, &why),
            StateFailure::Serious { reason, replies } => {
                let text = format!(
                    "EmuWiz Cheat Workshop: a scratch state operation failed\nsession: {}\n\
                     profile: {}\nreason: {reason}\nThe write lock is closed for the rest of this \
                     session.\nreplies:\n  {}\n",
                    self.session_id,
                    self.profile_id,
                    replies.join("\n  ")
                );
                let why = self.stop(&reason, &text);
                ok(
                    why.clone(),
                    json!({"event": event, "written": false, "stopped": why}),
                )
            }
        }
    }

    /// W4: sampling for the verification set runs while savestates are
    /// offered and writing is on.
    fn sampling(&self) -> bool {
        self.available.is_ok() && self.stopped.is_none() && profile_may_savestate(self.profile_id)
    }

    /// W4 §7: one chunk of the running sample, between commands (the
    /// driver's idle tick, like a freeze tick). Only while the game runs:
    /// one status and one read of at most [`SAMPLE_CHUNK`] bytes, so Pause
    /// never waits for more than that (owner 2026-11-27: Pause stays
    /// responsive; a whole-RAM read before a pause measured 567 ms).
    fn sample_now(&mut self, session: &mut dyn WorkSession) {
        self.last_sample = Some(Instant::now());
        if !session.holds_still_by_capture() && !matches!(session.memory().is_paused(), Ok(false)) {
            return;
        }
        self.sample_chunk(|address, n| {
            session
                .memory()
                .read(u64::from(address), n)
                .ok()
                .map(|r| r.bytes)
        });
    }

    /// W4 §7 Save, at exactly the paused frame: paused, freezes released;
    /// the paused RAM is compared with the sample taken while the game ran
    /// just before the pause; then, with no frame run, SAVE_STATE, the slot
    /// file confirmed and hashed, and the verification set read again.
    /// Never resumes or steps the game.
    fn save_state_steps(
        &mut self,
        session: &mut (impl StateSession + ?Sized),
    ) -> Result<Reply, String> {
        const EV: &str = "save-state";
        if !profile_may_savestate(self.profile_id) {
            return refused(EV, "scratch states are not available for this machine yet");
        }
        if let Err(why) = self.ready(session) {
            return refused(EV, &why);
        }
        let Some(sampled) = self
            .live
            .as_ref()
            .filter(|(_, d)| d.iter().any(|&x| x))
            .map(|(bytes, _)| bytes.len())
        else {
            return refused(
                EV,
                "EmuWiz has not yet seen the game running in this session, so it cannot pick \
                 the bytes that prove a restore: let the game play for a few seconds, then \
                 pause where you want to save. Nothing was saved and the game did not move",
            );
        };
        // Before anything is released or sent: all edits must be checkable.
        let edited = match self.edited() {
            Ok(e) => e,
            Err(why) => {
                return refused(
                    EV,
                    &format!("{why}. Nothing was saved and the game did not move"),
                );
            }
        };
        let released = self.release_for_state(session);
        let after = match self.read_ram(|address, n| session.read_at(address, n)) {
            Ok(r) if r.len() == sampled => r,
            Ok(_) => return refused(EV, "memory could not be read whole"),
            Err(why) => return refused(EV, &why),
        };
        let Ok(set) = self.check_bytes(&after, &edited) else {
            return refused(
                EV,
                "the game hardly changed its memory while EmuWiz watched it run, so a restore \
                 could not be proved later. Nothing was saved and the game did not move: let it \
                 play a few seconds, then pause again during play",
            );
        };
        let file = match session.save_slot() {
            Ok(f) => f,
            Err(f) => return self.state_failure(EV, f),
        };
        // Still paused and no frame run since `after`: the set must read the
        // same now, or the save is not trusted.
        let moved = self.differing(&set, |a, n| session.read_at(a, n).ok());
        if moved != Ok(0) {
            return refused(
                EV,
                "the game's memory moved during the save, so the state is not used; save \
                 again",
            );
        }
        let sha: String = file.sha256[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let text = format!(
            "{}Saved a scratch state ({} bytes, sha256 {sha}…) with {} check bytes. Restore \
             state goes back to it; a new save replaces it.",
            released.map(|r| r + " ").unwrap_or_default(),
            file.len,
            set.len()
        );
        let json = json!({"event": EV, "saved": true, "bytes": file.len, "check_bytes": set.len(),
                          "sha256": sha});
        self.state = Some(SavedState {
            file,
            set,
            ram: after,
            at: Instant::now(),
        });
        ok(text, json)
    }

    /// W4 §7 Restore: preconditions in order (paused, freezes released; the
    /// slot file's hash unchanged; at least 4 check bytes differ), then the
    /// load, confirmed only by reading back the whole set with the canary.
    /// Confirmed: every recorded original is cleared (another timeline).
    /// Not confirmed: writing is off and the game state is not known; only
    /// Stop or one more restore remain.
    fn restore_state_steps(
        &mut self,
        session: &mut (impl StateSession + ?Sized),
    ) -> Result<Reply, String> {
        const EV: &str = "restore-state";
        let Some(saved) = self.state.clone() else {
            return refused(EV, "no scratch state was saved in this session");
        };
        if let Err(why) = &self.available {
            return refused(EV, &format!("not available in this session ({why})"));
        }
        if self.stopped.is_some() && !self.state_unknown {
            let why = self.stopped.clone().unwrap_or_default();
            return refused(
                EV,
                &format!("changing values is off for this session ({why})"),
            );
        }
        let set = match self.restore_set(&saved) {
            Ok(set) => set,
            Err(why) => return refused(EV, &format!("{why}. Nothing was restored")),
        };
        let released = self.release_for_state(session);
        if session.paused_now() != Ok(true) {
            return refused(EV, "pause the game first");
        }
        match state_op::hash_file(&saved.file.path) {
            Ok(h) if h == saved.file.sha256 => {}
            Ok(_) => return refused(EV, "the saved state's file changed, so it is not used"),
            Err(why) => return refused(EV, &format!("the saved state's file: {why}")),
        }
        let differing = self.differing(&saved.set, |a, n| session.read_at(a, n).ok());
        let differing = match differing {
            Ok(n) => n,
            Err(why) => return refused(EV, &why),
        };
        if differing < MIN_DIFFERING {
            return refused(
                EV,
                "nothing has changed since the save, so a restore cannot be proved; play on a \
                 little first",
            );
        }
        let retry = self.state_unknown;
        match session.load_slot(&set, retry) {
            Ok(()) => {
                let cleared = self.originals.len();
                self.originals.clear();
                self.undo.clear();
                self.last_set.clear();
                self.last_kind.clear();
                self.seen.clear();
                self.put_back.clear();
                self.trying.clear();
                // Another timeline: the next save needs a new running sample.
                self.live = None;
                self.state_unknown = false;
                let mut text = format!(
                    "{}Restored the scratch state from {} s ago: all {} check bytes read back as \
                     saved.",
                    released.map(|r| r + " ").unwrap_or_default(),
                    saved.at.elapsed().as_secs(),
                    set.len()
                );
                if cleared > 0 {
                    text.push_str(
                        " Originals were cleared by the state restore: values changed before it \
                         are not put back.",
                    );
                }
                // Measured 2026-11-27 (W4): after a state load, RetroArch's
                // reads of the Spectrum ROM are no longer reliable (the
                // canary read as zeros, or ROM start changed, while the game
                // itself ran normally). The canary that guards every change
                // can then neither pass nor fail meaningfully, so changing
                // values ends here. Searching (read-only) goes on.
                let why = self.stop(
                    POST_LOAD,
                    &format!(
                        "EmuWiz Cheat Workshop: changing values ended after a confirmed scratch \
                         state restore\nsession: {}\nprofile: {}\nreason: {POST_LOAD}\n",
                        self.session_id, self.profile_id
                    ),
                );
                session.end_writes(POST_LOAD);
                text.push(' ');
                text.push_str(&why);
                text.push_str(" Searching still works.");
                ok(
                    text,
                    json!({"event": EV, "restored": true, "check_bytes": set.len(),
                           "originals_cleared": cleared, "game": "known", "stopped": why}),
                )
            }
            Err(StateFailure::Refused(why)) => refused(EV, &why),
            Err(f) => {
                self.state_unknown = true;
                let mut reply = self.state_failure(EV, f)?;
                reply.text.push_str(
                    " The game's state is not known: Stop, or try Restore state once more.",
                );
                reply.json["game"] = json!("unknown");
                reply.json["retry_restore"] = json!(true);
                Ok(reply)
            }
        }
    }

    fn writes(&self) -> Reply {
        let rows: Vec<serde_json::Value> = self
            .originals
            .iter()
            .map(|(a, o)| {
                json!({"address": format!("{a:#06x}"), "original": shown(self.order, &o.bytes),
                       "set": self.last_set.get(a).map(number),
                       "held": self.frozen.contains_key(a)})
            })
            .collect();
        let text = if rows.is_empty() {
            "Nothing was changed in this session.".to_string()
        } else {
            self.originals
                .iter()
                .map(|(a, o)| {
                    let now = self
                        .last_set
                        .get(a)
                        .map_or("?".into(), |v| number(v).to_string());
                    match self.frozen.get(a) {
                        Some(f) => format!(
                            "{a:#06x}: original {}, held at {now} ({} s, put back {} times)",
                            shown(self.order, &o.bytes),
                            f.since.elapsed().as_secs(),
                            f.corrected
                        ),
                        None => format!(
                            "{a:#06x}: original {}, now set to {now}",
                            shown(self.order, &o.bytes)
                        ),
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Reply {
            text,
            // W3 nit: Undo is offered only when its change is not held.
            json: json!({"event": "writes", "changes": rows, "undo": self.undo.len(),
            "undo_ready": self.undo.last().is_some_and(|d| {
                self.held_here(d.address, d.before.len() as u32).is_none()
            })}),
        }
    }

    fn record_seen(&mut self, address: u32, seen: Seen) -> Result<Reply, String> {
        if !self.last_set.contains_key(&address) {
            return refused(
                "seen",
                &format!("{address:#06x} was not set in this session"),
            );
        }
        // An answer at any place of a saved cheat being tried is that
        // cheat's answer (multi-line codes are tried at their first place).
        let address = self.tried_cheat_at(address).unwrap_or(address);
        if self.last_kind.get(&address) == Some(&KIND_FREEZE) {
            return self.record_freeze_seen(address, seen);
        }
        self.seen.insert(address, seen);
        if seen == Seen::Yes && self.trying.contains_key(&address) {
            return self.verify_tried(address, None);
        }
        let text = match seen {
            Seen::Yes => "Noted: the game changed. You can save this as a cheat.",
            Seen::No => {
                "Noted: nothing changed. It is not saved as a cheat: try another value or \
                 another place, or restore the original."
            }
            Seen::Unsure => {
                "Noted: not sure. Resume the game and look again; it can be saved only \
                 after you answer yes."
            }
        };
        ok(
            text.into(),
            json!({"event": "seen", "address": format!("{address:#06x}"),
                   "seen": format!("{seen:?}").to_lowercase()}),
        )
    }

    /// How often the game tried to change what is held at `address`: for a
    /// saved cheat being tried there, over every place it holds (a
    /// multi-line code whose first place the game never touches is still
    /// confirmed by the others); otherwise at that place only.
    /// The first place of the saved cheat being tried that changes
    /// `address`, if any.
    fn tried_cheat_at(&self, address: u32) -> Option<u32> {
        if self.trying.contains_key(&address) {
            return Some(address);
        }
        self.trying_places
            .iter()
            .find(|(first, places)| self.trying.contains_key(first) && places.contains(&address))
            .map(|(first, _)| *first)
    }

    fn tried_at(&self, address: u32) -> u64 {
        let one = |a: &u32| self.put_back.get(a).copied().unwrap_or(0);
        match self.trying_places.get(&address) {
            Some(places) if self.trying.contains_key(&address) => places.iter().map(one).sum(),
            _ => one(&address),
        }
    }

    /// W3, design rev 3 §8: a freeze has its own question, "Did the value
    /// stay fixed when the game tried to change it?". Yes is taken only
    /// once the game did try: a tick found another value there and put the
    /// held one back. Only that Yes enables Save.
    fn record_freeze_seen(&mut self, address: u32, seen: Seen) -> Result<Reply, String> {
        let tried = self.tried_at(address);
        if seen == Seen::Yes && tried == 0 {
            return refused(
                "seen",
                &format!(
                    "the game has not tried to change {address:#06x} yet (the freeze has not \
                     had to put it back), so it cannot be confirmed: play on until the game \
                     would change it, for example lose a life, then answer"
                ),
            );
        }
        self.seen.insert(address, seen);
        if seen == Seen::Yes && self.trying.contains_key(&address) {
            return self.verify_tried(address, Some(tried));
        }
        let text = match seen {
            Seen::Yes => format!(
                "Noted: the value stayed fixed when the game tried to change it (put back \
                 {}). You can save this as a cheat.",
                if tried == 1 {
                    "once".to_owned()
                } else {
                    format!("{tried} times")
                }
            ),
            Seen::No => "Noted: the value did not stay fixed. It is not saved as a cheat: \
                         unfreeze it, then try another place or restore the original."
                .into(),
            Seen::Unsure => "Noted: not sure. Play on and watch; it can be saved only after \
                             you answer yes."
                .into(),
        };
        ok(
            text,
            json!({"event": "seen", "address": format!("{address:#06x}"), "kind": KIND_FREEZE,
                   "seen": format!("{seen:?}").to_lowercase(), "put_back": tried}),
        )
    }

    fn store(&mut self) -> Result<(CheatStore, GameKey), String> {
        let root = self.store_root.clone()?;
        if self.key.is_none() {
            // A disc is keyed by its own identity (serial, game ID), read
            // within a small budget; anything else by its whole file.
            let disc = if self.profile_id == super::profiles::PCSX2_PROFILE_ID {
                Some("ps2")
            } else if self.profile_id == super::profiles::XEMU_PROFILE_ID {
                Some("xbox")
            } else {
                super::core_ram::binding(self.profile_id)
                    .map(|b| b.system)
                    .filter(|s| super::disc_key::platform_hint(s).is_some())
            };
            self.key = Some(match disc {
                Some(system) => GameKey::of_disc(
                    &self.content,
                    &super::disc_key::identify(&self.content, system)?,
                )?,
                None => GameKey::of_file(&self.content)?,
            });
        }
        let store = CheatStore::open(&root)?;
        Ok((store, self.key.clone().unwrap_or_else(|| unreachable!())))
    }

    fn region(address: u32, profile: &str) -> String {
        write_allowlist(profile)
            .iter()
            .find(|s| s.start <= address && u64::from(address) < s.end)
            .map_or_else(
                || "unknown".into(),
                |s| format!("RAM {:#06x}-{:#06x}", s.start, s.end - 1),
            )
    }

    fn save(
        &mut self,
        session: &mut dyn WorkSession,
        address: u32,
        name: Name,
    ) -> Result<Reply, String> {
        if let Err(why) = &self.available {
            return refused(
                "save",
                &format!("changing values is not available here ({why})"),
            );
        }
        let Some(value) = self.last_set.get(&address).copied() else {
            return refused(
                "save",
                &format!("{address:#06x} was not set in this session, so there is nothing to keep"),
            );
        };
        // Design rev 3: a cheat is named and saved only after the person
        // answered Yes to "Did the game change?" for this value. No, Not
        // sure or no answer never enables Save (owner 2026-11-27).
        let seen = self.seen.get(&address).copied();
        if seen != Some(Seen::Yes) {
            return refused(
                "save",
                &format!(
                    "{address:#06x} can be saved only after you saw it change the game: resume, \
                     look, then answer seen {address:#06x} yes (the answer so far: {})",
                    seen.map_or("none".into(), |s| format!("{s:?}").to_lowercase())
                ),
            );
        }
        let stage = Stage::BehaviourVerified;
        let n = number(&value);
        let kind = self
            .last_kind
            .get(&address)
            .copied()
            .unwrap_or(KIND_SET_ONCE);
        let tried = self.put_back.get(&address).copied().unwrap_or(0);
        if kind == KIND_FREEZE && tried == 0 {
            return refused(
                "save",
                &format!("{address:#06x}: the game never tried to change the frozen value"),
            );
        }
        // PlayStation 3: the game's heap is set up as it plays, and its
        // addresses are different each time the game starts. A value found
        // there works for this session only; it is never saved, so no
        // address that was not checked in a running session is used again.
        if self.profile_id == super::profiles::RPCS3_PROFILE_ID {
            use crate::patch_manager::rpcs3_keep::{KeepClass, keep_class, keep_notice};
            let width = match &value {
                Value::U8(_) => 1u8,
                Value::U16 { .. } => 2,
                Value::U32 { .. } => 4,
            };
            if keep_class(address, width) == KeepClass::SessionOnly {
                return refused(
                    "save",
                    &format!(
                        "{address:#010x} is not saved. {} It stays available here, in this \
                         session, with set and freeze.",
                        keep_notice(KeepClass::SessionOnly)
                    ),
                );
            }
        }
        let core_sha256 = session.running_identity().unwrap_or_default();
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("save", &why),
        };
        let cheat = SavedCheat {
            id: match SavedCheat::new_id() {
                Ok(id) => id,
                Err(why) => return refused("save", &why),
            },
            name: name.as_str().to_string(),
            description: String::new(),
            stage,
            evidence: if kind == KIND_FREEZE {
                format!(
                    "Held {address:#06x} at {n} in this session (best effort while the game \
                     ran, every write read back); the game changed it and the freeze put it \
                     back {tried} times; asked \"Did the value stay fixed when the game tried \
                     to change it?\", the answer was yes."
                )
            } else {
                format!(
                    "Set {address:#06x} to {n} and read back {n} in this session; asked \"Did \
                     the game change?\", the answer was yes."
                )
            },
            profile: self.profile_id.to_string(),
            region: Self::region(address, self.profile_id),
            address,
            ty: type_of(&value).into(),
            value: n,
            kind: kind.into(),
            enabled: false,
            core_sha256,
            saved_at: cheat_store::now_secs(),
            carried: None,
            also_verified: Vec::new(),
            more: Vec::new(),
        };
        let label = cheat.memory_label();
        // W3 nit (owner 2026-11-27): a freeze says what was confirmed for it.
        let seen_words = if kind == KIND_FREEZE {
            "it stayed fixed when the game tried to change it"
        } else {
            "you saw it change the game"
        };
        let added = store.add(&key, cheat);
        self.show_added();
        // PlayStation 3: say, at once and before anything else is tried,
        // whether this cheat can be kept for the next start.
        let keep_line = if self.profile_id == super::profiles::RPCS3_PROFILE_ID {
            use crate::patch_manager::rpcs3_keep::{KeepClass, keep_class, keep_notice};
            let width = match &value {
                Value::U8(_) => 1u8,
                Value::U16 { .. } => 2,
                Value::U32 { .. } => 4,
            };
            let class = keep_class(address, width);
            if added.is_ok() && class == KeepClass::AfterRestart {
                self.keep_for_restart
                    .insert(address, (width, number(&value)));
            }
            format!(" {}", keep_notice(class))
        } else {
            String::new()
        };
        match added {
            Ok(()) => ok(
                format!(
                    "Saved \"{}\" ({label}; {seen_words}). It is never applied by itself.{keep_line}",
                    name.as_str(),
                ),
                json!({"event": "save", "saved": true, "name": name.as_str(),
                       "stage": stage as u8, "label": label}),
            ),
            Err(why) => refused("save", &why),
        }
    }

    /// Saved cheats that can be kept for the next start, when the session
    /// closes: `(address, width in bytes, value)`.
    pub fn keeps_for_next_start(&self) -> Vec<(u32, u8, u32)> {
        self.keep_for_restart
            .iter()
            .map(|(address, (width, value))| (*address, *width, *value))
            .collect()
    }

    fn saved(&mut self) -> Result<Reply, String> {
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("saved", &why),
        };
        let cheats = match store.list(&key) {
            Ok(c) => c,
            Err(why) => return refused("saved", &why),
        };
        self.shown = Some(cheats.iter().map(|c| c.id.clone()).collect());
        let rows: Vec<serde_json::Value> = cheats
            .iter()
            .enumerate()
            .map(|(i, c)| {
                json!({"n": i + 1, "name": c.name, "label": c.memory_label(),
                       "stage": c.stage as u8, "stage_words": c.stage_words(),
                       "kind": c.kind, "profile": c.profile, "evidence": c.evidence,
                       "carried": c.carried, "imported": c.stage == Stage::Imported,
                       "offered": self.offered(c), "id": c.id,
                       "playable": self.playable(c).is_ok(),
                       "picked": self.picked.contains(&c.id),
                       "reverify": self.may_reverify(c).is_ok(),
                       "other_versions": c.also_verified.len()})
            })
            .collect();
        let text = if cheats.is_empty() {
            "No cheats are saved for this game.".to_string()
        } else {
            let mut t = cheats
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    format!(
                        "{}{}. {} ({}; {}){}",
                        if self.picked.contains(&c.id) {
                            "[chosen] "
                        } else {
                            ""
                        },
                        i + 1,
                        c.name,
                        c.memory_label(),
                        c.stage_words(),
                        if self.offered(c) {
                            String::new()
                        } else {
                            format!(" {}", cheat_store::NOT_OFFERED)
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            t.push_str(
                "\nSaved cheats are never applied by themselves: use apply <n>. An imported \
                 cheat is only a candidate until you try it here and answer yes.",
            );
            t
        };
        let mut json = json!({"event": "saved", "cheats": rows});
        if let Some(why) = store.read_only() {
            json["read_only"] = json!(why);
        }
        ok(text, json)
    }

    fn apply(&mut self, session: &mut dyn WorkSession, which: Which) -> Result<Reply, String> {
        let (_, _, c) = match self.one_saved("apply", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        let c = &c;
        if c.profile != self.profile_id {
            return refused("apply", "that cheat was saved for another machine");
        }
        // §9.3, the same check for Apply and Try it, before anything is sent.
        if !self.offered(c) {
            return ok(
                cheat_store::NOT_OFFERED.into(),
                json!({"event": "apply", "written": false, "not_offered": true,
                       "refused": cheat_store::NOT_OFFERED}),
            );
        }
        let mut reply = self.put_cheat(session, c, "apply")?;
        if reply.json["written"] == true {
            if c.stage == Stage::Imported {
                self.trying.insert(c.address, c.id.clone());
                self.trying_places.insert(c.address, places_of(c));
                self.reverifying.remove(&c.id);
                let ask = if c.kind == KIND_FREEZE {
                    "Play on until the game would change it (lose a life, say), then answer \
                     whether the value stayed fixed"
                } else {
                    "Resume the game, then answer whether it changed"
                };
                reply.text = format!(
                    "Trying imported \"{}\" (not verified here yet): {} {ask}; only a yes \
                     verifies it.",
                    c.name, reply.text
                );
                reply.json["trying"] = json!(true);
            } else {
                reply.text = format!("Applied \"{}\": {}", c.name, reply.text);
            }
            reply.json["name"] = json!(c.name);
        }
        Ok(reply)
    }

    /// `release <n>`: stops holding every value of saved cheat n together.
    fn release(&mut self, session: &mut dyn WorkSession, which: Which) -> Result<Reply, String> {
        let (_, _, c) = match self.one_saved("release", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        let mut reply = self.release_cheat(session, &c)?;
        reply.json["name"] = json!(c.name);
        Ok(reply)
    }

    /// `release <n> restore [discard]`: disables saved cheat n and puts its
    /// original values back (owner 2026-12-02; plain `release` stays the
    /// default and writes nothing back).
    fn release_restore(
        &mut self,
        session: &mut dyn WorkSession,
        which: Which,
        discard: bool,
    ) -> Result<Reply, String> {
        let (_, _, c) = match self.one_saved("release-restore", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        let mut reply = self.restore_cheat(session, &c, discard)?;
        reply.json["name"] = json!(c.name);
        Ok(reply)
    }

    /// CALIBURN: "Disable and restore original values" for `c` (live
    /// controls call this). Checked first: changing values is on, every
    /// place has a recorded original of the cheat's size, no other held
    /// value overlaps, and a one-time cheat needs `discard`. Then
    /// [`restore_cheat`] with the game paused for the moment.
    pub(crate) fn restore_cheat(
        &mut self,
        session: &mut dyn WorkSession,
        c: &SavedCheat,
        discard: bool,
    ) -> Result<Reply, String> {
        let places = match self.restore_plan(c, discard) {
            Ok(p) => p,
            Err(reply) => return reply,
        };
        let mut live = Live {
            w: self,
            s: session,
        };
        let reply = paused_for(&mut live, "release-restore", |s| {
            restore_cheat(s, &c.name, &places, discard)
        })?;
        if reply.json["written"] == true {
            for p in &places {
                self.originals.remove(&p.address);
                self.undo.retain(|d| d.address != p.address);
                self.last_set.remove(&p.address);
            }
        }
        Ok(reply)
    }

    /// The checks of [`Self::restore_cheat`] that need no game: the places,
    /// or the refusal.
    fn restore_plan(
        &self,
        c: &SavedCheat,
        discard: bool,
    ) -> Result<Vec<Back>, Result<Reply, String>> {
        const EV: &str = "release-restore";
        if let Some(why) = &self.stopped {
            return Err(refused(EV, &format!("changing values stopped: {why}")));
        }
        if let Err(why) = &self.available {
            return Err(refused(
                EV,
                &format!("changing values is not available in this session ({why})"),
            ));
        }
        if c.profile != self.profile_id {
            return Err(refused(EV, "that cheat was saved for another machine"));
        }
        if c.kind != KIND_FREEZE && !discard {
            return Err(refused(
                EV,
                &format!(
                    "\"{}\" changed its values once, and the game may have changed them since \
                     (money earned, items used); putting back the values from before this \
                     session's first change may discard that progress. To restore anyway, \
                     confirm with: release <n> restore discard",
                    c.name
                ),
            ));
        }
        let own = places_of(c);
        let mut places = Vec::new();
        for o in c.ops() {
            let Some(cheat) = stored_value(&o.ty, o.value) else {
                return Err(refused(
                    EV,
                    &format!("{:#06x}: type {} is not known", o.address, o.ty),
                ));
            };
            let Some(original) = self.originals.get(&o.address) else {
                return Err(refused(
                    EV,
                    &format!(
                        "the value at {:#06x} from before this session's first change is not \
                         known (it was not changed in this session, or was already put back)",
                        o.address
                    ),
                ));
            };
            let Some(original) =
                value_of(self.order, &original.bytes).filter(|v| v.width() == cheat.width())
            else {
                return Err(refused(
                    EV,
                    &format!(
                        "{:#06x}: the recorded original has another size than the cheat's change",
                        o.address
                    ),
                ));
            };
            let end = u64::from(o.address) + u64::from(cheat.width());
            if let Some(a) = self.frozen.iter().find_map(|(&a, f)| {
                let a_end = u64::from(a) + u64::from(f.value.width());
                (!own.contains(&a) && u64::from(a) < end && u64::from(o.address) < a_end)
                    .then_some(a)
            }) {
                return Err(refused(
                    EV,
                    &format!(
                        "{:#06x} overlaps {a:#06x}, held by another cheat or freeze: release \
                         that first",
                        o.address
                    ),
                ));
            }
            places.push(Back {
                address: o.address,
                cheat,
                original,
                held: self.frozen.contains_key(&o.address),
            });
        }
        Ok(places)
    }

    /// CALIBURN: releases every held value of `c` together (the shared
    /// engine's release-all for one cheat; live controls call this). Each
    /// value stays as it is now, and the game may change it again.
    pub(crate) fn release_cheat(
        &mut self,
        session: &mut dyn WorkSession,
        c: &SavedCheat,
    ) -> Result<Reply, String> {
        let held: Vec<u32> = c
            .ops()
            .iter()
            .map(|o| o.address)
            .filter(|a| self.frozen.contains_key(a))
            .collect();
        if held.is_empty() {
            return refused("release", &format!("\"{}\" is not being held", c.name));
        }
        let mut now = Vec::new();
        for &a in &held {
            let r = self.unfreeze(session, Some(a))?;
            now.push(format!(
                "{a:#06x} {}",
                r.json["value"].as_str().unwrap_or("?")
            ));
        }
        ok(
            format!(
                "Stopped holding \"{}\" ({} place{}): now {}. The game may change them again; \
                 apply holds them again.",
                c.name,
                held.len(),
                if held.len() == 1 { "" } else { "s" },
                now.join(", ")
            ),
            json!({"event": "release", "released": held.len()}),
        )
    }

    /// §9.3: recorded with the running core, or one measured compatible,
    /// or (W6) re-verified here on it, for this cheat only; or both cores'
    /// addresses were proved the same.
    fn offered(&self, c: &SavedCheat) -> bool {
        let Some(running) = self.running_core.as_deref() else {
            return false;
        };
        c.verified_for(Some(running))
            || self.store_root.as_ref().is_ok_and(|root| {
                super::retroarch_stdin::build_check::carries_over(
                    &c.profile,
                    &c.core_sha256,
                    running,
                    &super::verified_builds::VerifiedBuilds::at(root),
                )
            })
    }

    /// W6: may this cheat be chosen for play here? Verified, this machine,
    /// offered for the running core. `Err`: why not, in words.
    fn playable(&self, c: &SavedCheat) -> Result<(), String> {
        if c.profile != self.profile_id {
            return Err("that cheat was saved for another machine".into());
        }
        if self.profile_id == super::profiles::RPCS3_PROFILE_ID {
            use crate::patch_manager::rpcs3_keep::{KeepClass, keep_class};
            let width = match c.ty.as_str() {
                "u8" => 1u8,
                "u16le" | "u16be" => 2,
                _ => 4,
            };
            if keep_class(c.address, width) == KeepClass::SessionOnly {
                return Err(
                    "that place is in the game's heap, whose addresses change each \
                            time the game starts, so it is not used again"
                        .into(),
                );
            }
        }
        if c.stage != Stage::BehaviourVerified {
            return Err(if c.stage == Stage::Imported {
                "an imported cheat is not verified here: try it first".into()
            } else {
                "only a cheat seen to work in the game can be chosen".into()
            });
        }
        if !self.offered(c) {
            return Err(cheat_store::NOT_OFFERED.into());
        }
        Ok(())
    }

    /// W6: may this cheat be (re-)verified on the running core? Verified
    /// or imported, this machine, the running core known and not already
    /// offered for it. (An imported cheat for this core uses Try it.)
    fn may_reverify(&self, c: &SavedCheat) -> Result<(), String> {
        if c.profile != self.profile_id {
            return Err("that cheat was saved for another machine".into());
        }
        if c.stage == Stage::WriteTested {
            return Err("only a verified or imported cheat can be verified here".into());
        }
        if self.running_core.is_none() {
            return Err("the running emulator's fingerprint is not known".into());
        }
        if self.offered(c) {
            return Err("that cheat is already offered for this emulator version".into());
        }
        Ok(())
    }

    /// CALIBURN: applies every change of saved cheat `c`, or none. One
    /// change: the usual set or freeze. Several ([`Self::plan_cheat`]): all
    /// are checked first, so a cheat that cannot be applied whole writes
    /// nothing; then [`run_cheat`] writes them in order through the same gate
    /// and, if one fails, puts back what was changed, newest first.
    pub(crate) fn put_cheat(
        &mut self,
        session: &mut dyn WorkSession,
        c: &SavedCheat,
        event: &str,
    ) -> Result<Reply, String> {
        if c.ops().len() == 1 {
            let value = Self::value_for(c);
            return if c.kind == KIND_FREEZE {
                self.freeze(session, c.address, value, event)
            } else {
                self.set(session, c.address, value, event)
            };
        }
        let values = match self.plan_cheat(c, event) {
            Ok(v) => v,
            Err(reply) => return reply,
        };
        let freeze = c.kind == KIND_FREEZE;
        let mut live = Live {
            w: self,
            s: session,
        };
        run_cheat_in_play(&mut live, &c.name, c.address, &values, freeze, event)
    }

    /// Every check a cheat of several changes must pass before anything is
    /// written: known type, this machine's byte order (known), width the
    /// machine was shown to change, aligned, writable memory, not held by
    /// another, no size clash, and for a freeze the hold limit. The values,
    /// or the refusal.
    fn plan_cheat(
        &self,
        c: &SavedCheat,
        event: &str,
    ) -> Result<Vec<(u32, Value)>, Result<Reply, String>> {
        let ops = c.ops();
        let mut values = Vec::with_capacity(ops.len());
        for o in &ops {
            let Some(v) = stored_value(&o.ty, o.value) else {
                return Err(refused(
                    event,
                    &format!("{:#06x}: type {} is not known", o.address, o.ty),
                ));
            };
            if v.width() > 1 && !self.order_known {
                return Err(refused(event, "this machine's byte order is not known"));
            }
            if o.address % v.width() != 0 {
                return Err(refused(
                    event,
                    &format!(
                        "{:#06x}: a wider value must be at an aligned place",
                        o.address
                    ),
                ));
            }
            if let Value::U16 { order, .. } | Value::U32 { order, .. } = v
                && order != self.order
            {
                return Err(refused(
                    event,
                    "a value in it uses another byte order than this machine",
                ));
            }
            if v.width() > super::write::profile_max_width(self.profile_id) {
                return Err(refused(
                    event,
                    "a value in it is wider than this machine changes",
                ));
            }
            if !write_allowlist(self.profile_id)
                .iter()
                .any(|r| r.contains(&super::write::Span::of(o.address, v.width())))
            {
                return Err(refused(
                    event,
                    &format!("{:#06x} is not a place that may be changed", o.address),
                ));
            }
            if let Some(why) = self.held_here(o.address, v.width()) {
                return Err(refused(event, &why));
            }
            if let Some(other) = self.overlap(o.address, v.width()) {
                return Err(refused(
                    event,
                    &format!("{other:#06x} was changed with another size; restore it first"),
                ));
            }
            values.push((o.address, v));
        }
        if c.kind == KIND_FREEZE {
            let most = super::write::MAX_ACTIVE_ENTRIES;
            if self.frozen.len() + values.len() > most {
                return Err(refused(
                    event,
                    &format!(
                        "it holds {} places together and {} are held already; at most {most} \
                         can be held at once",
                        values.len(),
                        self.frozen.len()
                    ),
                ));
            }
        }
        Ok(values)
    }

    /// Every change of `c` is held now at the cheat's value.
    fn all_held(&self, c: &SavedCheat) -> bool {
        c.ops().iter().all(|o| {
            self.frozen.contains_key(&o.address)
                && self.last_set.get(&o.address).map(number) == Some(o.value)
        })
    }

    fn value_for(c: &SavedCheat) -> Value {
        stored_value(&c.ty, c.value).unwrap_or(Value::U8(c.value as u8))
    }

    /// W6: choose (or not) verified cheat `n` for this session.
    fn pick(&mut self, which: Which, on: bool) -> Result<Reply, String> {
        let (_, _, c) = match self.one_saved("pick", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        if !on {
            self.picked.remove(&c.id);
            return ok(
                format!("\"{}\" is not chosen.", c.name),
                json!({"event": "pick", "id": c.id, "picked": false}),
            );
        }
        if let Err(why) = self.playable(&c) {
            return refused("pick", &why);
        }
        self.picked.insert(c.id.clone());
        ok(
            format!(
                "\"{}\" is chosen for this session; it is applied only when you press Apply \
                 cheats now (apply-picked).",
                c.name
            ),
            json!({"event": "pick", "id": c.id, "picked": true}),
        )
    }

    /// W6: consent, for this session only, to holding the chosen freezes.
    fn allow_freezes(&mut self) -> Result<Reply, String> {
        self.freeze_consent = true;
        ok(
            "Chosen freeze cheats may be held in this session: best effort, up to 20 writes a \
             second while the game runs; the game can still change the value in between. This \
             ends with the session."
                .into(),
            json!({"event": "allow-freezes", "freeze_consent": true}),
        )
    }

    /// W6: apply the chosen cheats now, in list order, each through the
    /// usual checked write (game paused). Freezes only with this session's
    /// consent. Stops at the first change that is not made.
    fn apply_picked(&mut self, session: &mut dyn WorkSession) -> Result<Reply, String> {
        if self.picked.is_empty() {
            return refused("apply-picked", "choose the cheats to use first");
        }
        let cheats = match self.store().and_then(|(s, k)| s.list(&k)) {
            Ok(c) => c,
            Err(why) => return refused("apply-picked", &why),
        };
        let mut applied = Vec::new();
        let mut skipped = Vec::new();
        let mut lines = Vec::new();
        let mut written = false;
        let chosen: Vec<SavedCheat> = cheats
            .into_iter()
            .filter(|c| self.picked.contains(&c.id))
            .collect();
        for c in &chosen {
            // Checked again: the list may have changed since it was chosen.
            if let Err(why) = self.playable(c) {
                skipped.push(json!({"name": c.name, "why": why}));
                lines.push(format!("Not applied: \"{}\": {why}.", c.name));
                continue;
            }
            if c.kind == KIND_FREEZE && !self.freeze_consent {
                let why = "a freeze needs your consent in this session";
                skipped.push(json!({"name": c.name, "why": why}));
                lines.push(format!("Not applied: \"{}\": {why}.", c.name));
                continue;
            }
            if c.kind == KIND_FREEZE && self.all_held(c) {
                lines.push(format!("Already held: \"{}\".", c.name));
                continue;
            }
            let reply = self.put_cheat(session, c, "apply-picked")?;
            if reply.json["written"] == true {
                written = true;
                applied.push(json!(c.name));
                lines.push(format!("Applied \"{}\": {}", c.name, reply.text));
            } else {
                lines.push(format!("Stopped at \"{}\": {}", c.name, reply.text));
                let mut j = json!({"event": "apply-picked", "written": written,
                                   "applied": applied, "skipped": skipped,
                                   "refused": format!("\"{}\" was not applied", c.name)});
                if let Some(s) = reply.json.get("stopped") {
                    j["stopped"] = s.clone();
                }
                return ok(lines.join("\n"), j);
            }
        }
        if applied.is_empty() && !written && lines.iter().all(|l| l.starts_with("Not applied")) {
            return ok(
                lines.join("\n"),
                json!({"event": "apply-picked", "written": false, "applied": applied,
                       "skipped": skipped, "refused": "no chosen cheat could be applied"}),
            );
        }
        ok(
            lines.join("\n"),
            json!({"event": "apply-picked", "written": written, "applied": applied,
                   "skipped": skipped}),
        )
    }

    /// W6 (F-w6-reverify): write verified cheat `n` on this (other) core
    /// build, through the usual checked write, and ask. Only a Yes under the
    /// usual rules records this core for THIS cheat (`verify_tried`).
    fn reverify(&mut self, session: &mut dyn WorkSession, which: Which) -> Result<Reply, String> {
        let (_, _, c) = match self.one_saved("reverify", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        if let Err(why) = self.may_reverify(&c) {
            return refused("reverify", &why);
        }
        let mut reply = self.put_cheat(session, &c, "reverify")?;
        if reply.json["written"] == true {
            self.trying.insert(c.address, c.id.clone());
            self.trying_places.insert(c.address, places_of(&c));
            self.reverifying.insert(c.id.clone());
            let ask = if c.kind == KIND_FREEZE {
                "Play on until the game would change it (lose a life, say), then answer whether \
                 the value stayed fixed"
            } else {
                "Resume the game, then answer whether it changed"
            };
            reply.text = format!(
                "{} \"{}\" on this emulator version: {} {ask}; only a yes records this \
                 version, for this cheat only.",
                if c.stage == Stage::Imported {
                    "Verifying imported"
                } else {
                    "Re-verifying"
                },
                c.name,
                reply.text
            );
            reply.json["trying"] = json!(true);
            reply.json["reverify"] = json!(true);
            reply.json["name"] = json!(c.name);
        }
        Ok(reply)
    }

    /// The saved cheat a command means, with the store; `Err` is the refusal
    /// to send. A number means what `saved` last showed in this session (if
    /// it never showed anything, the list as it is). One that is gone since,
    /// deleted in another window say, is refused: never the next one.
    fn one_saved(
        &mut self,
        event: &str,
        which: Which,
    ) -> Result<(CheatStore, GameKey, SavedCheat), Result<Reply, String>> {
        let (store, key) = self.store().map_err(|w| refused(event, &w))?;
        let cheats = store.list(&key).map_err(|w| refused(event, &w))?;
        let id = match which {
            Which::Id(id) => Some(id.as_str().to_string()),
            Which::N(n) => match &self.shown {
                Some(shown) => shown.get(n.wrapping_sub(1)).cloned(),
                None => cheats.get(n.wrapping_sub(1)).map(|c| c.id.clone()),
            },
        };
        let Some(id) = id else {
            return Err(refused(event, "there is no saved cheat with that number"));
        };
        match cheats.into_iter().find(|c| c.id.eq_ignore_ascii_case(&id)) {
            Some(c) => Ok((store, key, c)),
            None => {
                let why = "that cheat is no longer saved; show the saved cheats again";
                Err(refused(event, why).map(|mut r| {
                    r.json["gone"] = json!(true);
                    r
                }))
            }
        }
    }

    /// This session added cheats: they get the numbers after those shown.
    /// Numbers already shown keep their meaning.
    fn show_added(&mut self) {
        let Ok(cheats) = self.store().and_then(|(s, k)| s.list(&k)) else {
            return;
        };
        if let Some(shown) = &mut self.shown {
            for c in cheats {
                if !shown.contains(&c.id) {
                    shown.push(c.id);
                }
            }
        }
    }

    /// W5: the imported cheat tried at `address` was answered Yes, under the
    /// usual rules: stage 1 -> 3 with this session's evidence (journaled).
    fn verify_tried(&mut self, address: u32, put_back: Option<u64>) -> Result<Reply, String> {
        let Some(id) = self.trying.get(&address).cloned() else {
            return refused("seen", "nothing imported was tried there");
        };
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("seen", &why),
        };
        let c = match store.list(&key) {
            Ok(list) => list.into_iter().find(|c| c.id == id),
            Err(why) => return refused("seen", &why),
        };
        let Some(c) = c else {
            self.trying.remove(&address);
            return refused("seen", "the imported cheat is no longer saved");
        };
        // The values there must still be the cheat's own, every one of them.
        if c.ops()
            .iter()
            .any(|o| self.last_set.get(&o.address).map(number) != Some(o.value))
        {
            self.trying.remove(&address);
            return refused("seen", "the value there is no longer the imported cheat's");
        }
        if self.reverifying.contains(&id) {
            return self.reverified(&store, &key, &c, address, put_back);
        }
        let evidence = match put_back {
            Some(n) => format!(
                "Imported; tried here: held {} (every write read back); the game changed it \
                 and the freeze put it back {n} times; asked \"Did the value stay fixed when \
                 the game tried to change it?\", the answer was yes.",
                places_text(&c)
            ),
            None => format!(
                "Imported; tried here: set {} and read every one back; asked \"Did the game \
                 change?\", the answer was yes.",
                places_text(&c)
            ),
        };
        match store.verify(&key, &id, &evidence) {
            Ok(()) => {
                self.trying.remove(&address);
                ok(
                    format!(
                        "Verified \"{}\" here: {}. It is now a working cheat (still never \
                         applied by itself).",
                        c.name,
                        if put_back.is_some() {
                            "the value stayed fixed when the game tried to change it"
                        } else {
                            "you saw it change the game"
                        }
                    ),
                    json!({"event": "seen", "address": format!("{address:#06x}"),
                           "seen": "yes", "verified": true, "name": c.name,
                           "stage": Stage::BehaviourVerified as u8}),
                )
            }
            Err(why) => refused("seen", &why),
        }
    }

    /// W6: the Yes of a re-verification: one record for this cheat and the
    /// running core; the cheat's own core, stage and evidence stay.
    fn reverified(
        &mut self,
        store: &CheatStore,
        key: &GameKey,
        c: &SavedCheat,
        address: u32,
        put_back: Option<u64>,
    ) -> Result<Reply, String> {
        let Some(core) = self.running_core.clone() else {
            return refused("seen", "the running emulator's fingerprint is not known");
        };
        let how = if c.stage == Stage::Imported {
            "Imported; verified here on core"
        } else {
            "Re-verified here on core"
        };
        let evidence = match put_back {
            Some(n) => format!(
                "{how} {}: held {} (every write read back); the game changed it and the \
                 freeze put it back {n} times; asked \"Did the value stay fixed when the game \
                 tried to change it?\", the answer was yes.",
                &core[..12],
                places_text(c)
            ),
            None => format!(
                "{how} {}: set {} and read every one back; asked \"Did the game change?\", \
                 the answer was yes.",
                &core[..12],
                places_text(c)
            ),
        };
        self.trying.remove(&address);
        self.reverifying.remove(&c.id);
        match store.reverify(key, &c.id, &core, &evidence) {
            Ok(()) => ok(
                if c.stage == Stage::Imported {
                    format!(
                        "Verified imported \"{}\" on this emulator version: it is now a \
                         working cheat here (still never applied by itself). Only this cheat; \
                         what its file said is kept.",
                        c.name
                    )
                } else {
                    format!(
                        "Re-verified \"{}\" on this emulator version: it is offered here \
                         again. Only this cheat; its earlier record and evidence are kept.",
                        c.name
                    )
                },
                json!({"event": "seen", "address": format!("{address:#06x}"), "seen": "yes",
                       "verified": true, "reverified": true, "name": c.name}),
            ),
            Err(why) => refused("seen", &why),
        }
    }

    /// W5: renames saved cheat `n`; id, stage and evidence stay.
    fn rename(&mut self, which: Which, name: Name) -> Result<Reply, String> {
        let (store, key, c) = match self.one_saved("rename", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        match store.rename(&key, &c.id, name.as_str()) {
            Ok(()) => ok(
                format!(
                    "Renamed \"{}\" to \"{}\" ({}; {}).",
                    c.name,
                    name.as_str(),
                    c.memory_label(),
                    c.stage_words()
                ),
                json!({"event": "rename", "renamed": true, "id": c.id, "name": name.as_str()}),
            ),
            Err(why) => refused("rename", &why),
        }
    }

    /// W5: deletes saved cheat `n` (journaled).
    fn delete(&mut self, which: Which) -> Result<Reply, String> {
        let (store, key, c) = match self.one_saved("delete", which) {
            Ok(x) => x,
            Err(r) => return r,
        };
        match store.delete(&key, &c.id) {
            Ok(()) => {
                self.trying.retain(|_, id| *id != c.id);
                self.picked.remove(&c.id);
                self.reverifying.remove(&c.id);
                ok(
                    format!("Deleted \"{}\" ({}).", c.name, c.memory_label()),
                    json!({"event": "delete", "deleted": true, "name": c.name}),
                )
            }
            Err(why) => refused("delete", &why),
        }
    }

    /// W5: writes cheat `n` (or all, `None`) to a new file at `path`; an
    /// existing file is never replaced.
    fn export(&mut self, which: Option<Which>, path: &Path) -> Result<Reply, String> {
        let ids = match which {
            None => Vec::new(),
            Some(which) => match self.one_saved("export", which) {
                Ok((_, _, c)) => vec![c.id],
                Err(r) => return r,
            },
        };
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("export", &why),
        };
        let (text, count) = match store.export(&key, &ids) {
            Ok(x) => x,
            Err(why) => return refused("export", &why),
        };
        let path = match self.export_path(path) {
            Ok(p) => p,
            Err(why) => return refused("export", &why),
        };
        match cheat_store::write_export_file(&path, text.as_bytes()) {
            Ok(()) => ok(
                format!(
                    "Exported {count} cheat{} to {}.",
                    if count == 1 { "" } else { "s" },
                    path.display()
                ),
                json!({"event": "export", "exported": count,
                       "path": path.display().to_string()}),
            ),
            Err(why) => refused("export", &why),
        }
    }

    /// W5: where an export may go (the shared core rule): out of every game
    /// library folder and the played game's own folder; a bare file name
    /// goes to the dedicated export folder.
    fn export_path(&self, path: &Path) -> Result<PathBuf, String> {
        let root = self.store_root.clone()?;
        let default_dir = cheat_store::default_export_dir(&root)?;
        let mut protected = (self.library_roots)()
            .map_err(|e| format!("{e}; so the export cannot be checked and was not written"))?;
        if let Some(folder) = self.content.parent().filter(|p| !p.as_os_str().is_empty()) {
            protected.push(folder.to_path_buf());
        }
        cheat_store::export_destination(path, &default_dir, &protected)
    }

    /// W8: this game's verified Game Boy freeze cheats as RetroArch's own
    /// cheat file. [`ChtStep::Plan`] only shows. The other steps plan again
    /// (nothing from the preview is trusted), keep a copy in EmuWiz's export
    /// folder and go through the cheat installer (journal). `Write` makes a
    /// new file and never replaces one; `Update` (W8.1) adds to the file
    /// already there, only when it and the result are exactly the previewed
    /// ones, after an exact backup. New cheats are turned off; nothing is
    /// applied.
    fn retroarch_cht(&mut self, step: ChtStep) -> Result<Reply, String> {
        const EV: &str = "retroarch_cht";
        let Some(rule) = native_export::rule_for(self.profile_id) else {
            return refused(
                EV,
                "RetroArch cheat files are made for original Game Boy, Mega Drive, SNES, PC Engine, \
                 Master System and Game Gear games only, for now",
            );
        };
        if !rule.allows(&self.content) {
            return refused(
                EV,
                "this game file is not a plain game of this machine (for the Game Boy: an \
                 original Game Boy game)",
            );
        }
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused(EV, &why),
        };
        let cheats = match store.list(&key) {
            Ok(c) => c,
            Err(why) => return refused(EV, &why),
        };
        let target = match (self.retroarch)(rule) {
            Ok(t) => t,
            Err(why) => return refused(EV, &why),
        };
        let core_sha = match target.core_file.as_deref().map(file_sha) {
            Some(Ok(h)) => h,
            Some(Err(why)) => return refused(EV, &why),
            None => {
                return refused(
                    EV,
                    "RetroArch's own core for this machine was not found, so the cheats cannot be \
                     checked against it",
                );
            }
        };
        let plan = match native_export::plan(&cheats, &self.content, &target, Some(&core_sha)) {
            Ok(p) => p,
            Err(why) => return refused(EV, &why),
        };
        let mut text = vec![format!(
            "RetroArch cheat file for this game: {}",
            plan.destination.display()
        )];
        let row = |c: &SavedCheat| json!({"id": c.id, "name": c.name, "address": c.address, "value": c.value});
        let skipped = |list: &[native_export::Skipped]| {
            list.iter()
                .map(|(c, why)| json!({"id": c.id, "name": c.name, "why": why}))
                .collect::<Vec<_>>()
        };
        let what = |c: &SavedCheat| format!("  {}: holds {}", c.name, places_text(c));
        let mut json = json!({
            "event": EV,
            "written": false,
            "destination": plan.destination.display().to_string(),
            "included": plan.chosen.included.iter().map(row).collect::<Vec<_>>(),
            "left_out": skipped(&plan.chosen.left_out),
        });
        let mut adding: &[SavedCheat] = &plan.chosen.included;
        match &plan.existing {
            Existing::Absent => json["file"] = json!("absent"),
            Existing::Unreadable(why) => {
                json["file"] = json!("unreadable");
                text.push(format!(
                    "A file is already there that EmuWiz cannot read with certainty: {why}."
                ));
                adding = &[];
            }
            Existing::Present(m) => {
                json["file"] = json!(if m.additions.is_empty() {
                    "same"
                } else {
                    "update"
                });
                json["file_sha256"] = json!(m.previous_sha256);
                json["result_sha256"] = json!(native_export::sha_hex(plan.text.as_bytes()));
                json["kept"] = json!(
                    m.kept
                        .iter()
                        .map(|(name, on)| json!({"name": name, "on": on}))
                        .collect::<Vec<_>>()
                );
                json["additions"] = json!(m.additions.iter().map(row).collect::<Vec<_>>());
                json["duplicates"] = json!(skipped(&m.duplicates));
                json["conflicts"] = json!(skipped(&m.conflicts));
                text.push(format!(
                    "Already in the file, kept exactly as they are ({}):",
                    m.kept.len()
                ));
                for (name, on) in &m.kept {
                    text.push(format!("  {name} ({})", if *on { "on" } else { "off" }));
                }
                if m.not_compared > 0 {
                    text.push(format!(
                        "  {} of them cannot be compared with yours (codes, or other kinds).",
                        m.not_compared
                    ));
                }
                for (title, list) in [
                    ("Already there (not added again):", &m.duplicates),
                    ("Conflicts (not added):", &m.conflicts),
                ] {
                    if !list.is_empty() {
                        text.push(title.into());
                        for (c, why) in list {
                            text.push(format!("  {}: {why}.", c.name));
                        }
                    }
                }
                adding = &m.additions;
            }
        }
        if adding.is_empty() {
            text.push(
                if matches!(plan.existing, Existing::Absent) {
                    "No saved cheat can go into it."
                } else {
                    "No saved cheat would be added."
                }
                .into(),
            );
        } else {
            text.push(
                "Goes in, turned off (turn one on in RetroArch: Quick Menu > Cheats):".into(),
            );
            text.extend(adding.iter().map(what));
        }
        if !plan.chosen.left_out.is_empty() {
            text.push("Not exported:".into());
            for (c, why) in &plan.chosen.left_out {
                text.push(format!("  {}: {why}.", c.name));
            }
        }
        let updating = matches!(step, ChtStep::Update { .. });
        let idle = (self.retroarch_idle)(&plan.cheat_root);
        json["retroarch_closed"] = json!(idle.is_ok());
        let blocked = match (&step, &plan.existing) {
            (_, Existing::Unreadable(_)) => {
                Some("The file already there is left exactly as it is.".to_string())
            }
            (ChtStep::Update { .. }, Existing::Absent) => {
                Some("The file is no longer there. Prepare it again.".into())
            }
            (ChtStep::Update { file, result }, Existing::Present(m)) => {
                if fingerprint_hex(file) != m.previous_sha256 {
                    Some(
                        "The file changed after the preview (RetroArch rewrites it when it \
                         closes). Prepare it again."
                            .into(),
                    )
                } else if fingerprint_hex(result) != native_export::sha_hex(plan.text.as_bytes()) {
                    Some("The saved cheats changed after the preview. Prepare it again.".into())
                } else if m.additions.is_empty() {
                    Some("There is nothing to add.".into())
                } else {
                    None
                }
            }
            (ChtStep::Write, Existing::Present(m)) if !m.additions.is_empty() => Some(
                "A file is already there. It is never replaced; new cheats are added to it only \
                 with an update you confirm."
                    .into(),
            ),
            (_, Existing::Present(m)) if m.additions.is_empty() => {
                Some("There is nothing to add to the file already there.".into())
            }
            (_, Existing::Absent) if plan.chosen.included.is_empty() => {
                Some("Nothing can be written.".into())
            }
            _ => None,
        };
        // Last, so a plan names the file's own state first; asked again by
        // `install` right before the installer.
        let blocked = blocked.or(if step == ChtStep::Plan {
            None
        } else {
            idle.as_ref().err().cloned()
        });
        if step == ChtStep::Plan {
            if blocked.is_none()
                && let Err(why) = &idle
            {
                text.push(format!("It cannot be written now: {why}."));
            }
            text.push(match (&blocked, &plan.existing) {
                (Some(why), _) => why.clone(),
                (None, Existing::Present(m)) => format!(
                    "Nothing is changed until you confirm the update. The file is backed up \
                     first. Close this game in RetroArch before updating: RetroArch rewrites the \
                     file when it closes. Fingerprints: file {}, result {}.",
                    m.previous_sha256,
                    native_export::sha_hex(plan.text.as_bytes())
                ),
                (None, _) => "Nothing is written until you choose to write it.".into(),
            });
            return ok(text.join("\n"), json);
        }
        if let Some(why) = blocked {
            text.push(format!("Nothing was written: {why}"));
            json["refused"] = json!(why);
            return ok(text.join("\n"), json);
        }
        let written = (|| -> Result<(PathBuf, Option<PathBuf>), String> {
            let root = self.store_root.clone()?;
            let data = root
                .parent()
                .ok_or("the cheat store has no parent folder")?;
            let dir = cheat_store::default_export_dir(&root)?.join("retroarch");
            cheat_store::real_dir(&dir)?;
            let now = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let run_id = format!("cheat-install-{:x}-{}", now.as_nanos(), std::process::id());
            let stem = plan.file_name.trim_end_matches(".cht");
            let source = dir.join(format!("{stem}-{run_id}.cht"));
            cheat_store::write_export_file(&source, plan.text.as_bytes())?;
            let outcome = native_export::install(
                &plan,
                &source,
                &key.sha_hex(),
                data,
                &run_id,
                now.as_secs(),
                updating,
                &self.retroarch_idle,
            )?;
            let entry = outcome
                .run
                .entries
                .first()
                .ok_or("the cheat installer reported nothing")?;
            if !entry.applied {
                return Err(format!(
                    "the cheat installer did not write it ({}: {})",
                    entry.reason_code,
                    entry.detail.join("; ")
                ));
            }
            if let Some(e) = &outcome.journal_error {
                return Err(format!(
                    "the file was changed, but its record could not be completed: {e}"
                ));
            }
            Ok((source, outcome.journal_path))
        })();
        match written {
            Ok((copy, journal)) => {
                // Measured in W8: RetroArch rewrites the file when it
                // closes and saves a cheat that was turned on as on. History
                // then takes out only our cheats; the CLI rollback refuses.
                let undo = journal.as_ref().map_or_else(
                    || "The install record could not be named, so it cannot be undone here.".into(),
                    |j| {
                        format!(
                            "RetroArch rewrites the file when it closes and remembers a cheat \
                             you turned on, so it stays on next time until you turn it off. \
                             Undo it in History & Undo (RetroArch cheat files), also after you \
                             have played. From a terminal it works only until RetroArch has \
                             rewritten the file (after that it refuses and changes nothing): \
                             emuwiz-cli retroarch-cheat-rollback \"{}\" --cheat-destination-root \"{}\" --yes",
                            j.display(),
                            plan.cheat_root.display()
                        )
                    },
                );
                let n = adding.len();
                let s = if n == 1 { "" } else { "s" };
                let kept = if updating {
                    "Every cheat already there was kept as it was, and the file before the \
                     update is backed up. "
                } else {
                    ""
                };
                if (self.retroarch_idle)(&plan.cheat_root).is_err() {
                    text.push(
                        "RetroArch was started meanwhile and may write its own version back when \
                         it closes; check the file then."
                            .into(),
                    );
                }
                text.push(format!(
                    "{} {n} cheat{s}, all turned off. {kept}RetroArch loads the file when the \
                     game starts; turn a cheat on in Quick Menu > Cheats. A copy is kept at {}. \
                     {undo}",
                    if updating { "Added" } else { "Wrote" },
                    copy.display()
                ));
                json["written"] = json!(true);
                json["copy"] = json!(copy.display().to_string());
                json["journal"] = json!(journal.map(|j| j.display().to_string()));
                ok(text.join("\n"), json)
            }
            Err(why) => {
                text.push(if why.starts_with("the file was changed") {
                    format!("Check History & Undo: {why}.")
                } else {
                    format!("Nothing was written: {why}.")
                });
                json["refused"] = json!(why);
                ok(text.join("\n"), json)
            }
        }
    }

    /// W5: imports a cheat file for this game; nothing is applied.
    /// A published code (N64 GameShark, DS Action Replay), classified by
    /// [`published::code_writes`]: each plain one-byte write becomes a
    /// set-once cheat at stage 1, "imported, not verified here", through the
    /// same import checks as a file. Nothing is applied.
    fn code(&mut self, code: &str, name: Option<Name>, once: bool) -> Result<Reply, String> {
        let words: Vec<&str> = code.split_whitespace().collect();
        let lines: Vec<String> = words.chunks(2).map(|p| p.join(" ")).collect();
        let writes = match published::code_writes(self.profile_id, &lines.join("\n")) {
            Ok(w) => w,
            Err(why) => return refused("code", &format!("the code was not added: {why}")),
        };
        let format = published::for_profile(self.profile_id).map_or("published", |p| p.format);
        let base = name.map_or_else(
            || format!("{format} {}", lines[0]),
            |n| n.as_str().to_string(),
        );
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("code", &why),
        };
        // One cheat holding every line of the code, applied and verified as
        // a whole.
        let mut name = base;
        while cheat_store::check_name(&name).is_err() && !name.is_empty() {
            name.pop();
        }
        let first = &writes[0];
        let mut evidence = format!(
            "From a {format} code of {} line{} ({}); not tried here.",
            writes.len(),
            if writes.len() == 1 { "" } else { "s" },
            writes
                .iter()
                .map(|w| w.line.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        );
        truncate_at_char(&mut evidence, cheat_store::MAX_EVIDENCE_BYTES);
        let mut carried = format!(
            "published {format} code: {}",
            writes
                .iter()
                .map(|w| w.line.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        );
        truncate_at_char(&mut carried, 512);
        let cheats = vec![SavedCheat {
            id: match SavedCheat::new_id() {
                Ok(id) => id,
                Err(why) => return refused("code", &why),
            },
            name,
            description: String::new(),
            stage: Stage::Imported,
            evidence,
            profile: self.profile_id.to_string(),
            region: Self::region(first.offset, self.profile_id),
            address: first.offset,
            ty: first.ty.into(),
            value: first.value,
            // Held by default: a cartridge rewrites its codes continuously.
            kind: if once { KIND_SET_ONCE } else { KIND_FREEZE }.into(),
            enabled: false,
            core_sha256: self.running_core.clone().unwrap_or_default(),
            saved_at: cheat_store::now_secs(),
            carried: Some(carried),
            also_verified: Vec::new(),
            more: writes[1..]
                .iter()
                .map(|w| cheat_store::Op {
                    address: w.offset,
                    ty: w.ty.into(),
                    value: w.value,
                })
                .collect(),
        }];
        let text = cheat_store::export_text(&key, &cheats);
        let report = match store.import(&key, text.as_bytes()) {
            Ok(r) => r,
            Err(why) => return refused("code", &why),
        };
        self.show_added();
        let mut out = vec![if report.added.is_empty() {
            "The code was not added.".to_string()
        } else {
            format!(
                "Added the {format} code as one cheat of {} change{} that {}, \"imported, not \
                 verified here\"; nothing was applied.",
                writes.len(),
                if writes.len() == 1 { "" } else { "s" },
                if once {
                    "sets its values once"
                } else {
                    "holds its values while it is on (as the cartridge does; code once ... sets \
                     them one time instead)"
                }
            )
        }];
        for w in &writes {
            out.push(format!(
                "  {} -> sets {} to {} ({}-bit)",
                w.line,
                published::label(self.profile_id, w.offset),
                w.value,
                w.width() * 8
            ));
        }
        for (name, why) in &report.refused {
            out.push(format!("Not added: \"{name}\": {why}."));
        }
        if !report.added.is_empty() {
            out.push(
                "Try it with apply <n> (see saved), then answer whether it worked; only a yes \
                 verifies it."
                    .into(),
            );
        }
        ok(
            out.join("\n"),
            json!({"event": "code", "added": report.added, "refused":
                   report.refused.iter().map(|(n, w)| json!({"name": n, "why": w}))
                       .collect::<Vec<_>>()}),
        )
    }

    fn import(&mut self, path: &Path) -> Result<Reply, String> {
        let text = match cheat_store::read_import_file(path) {
            Ok(t) => t,
            Err(why) => return refused("import", &why),
        };
        let (store, key) = match self.store() {
            Ok(s) => s,
            Err(why) => return refused("import", &why),
        };
        let report = match store.import(&key, &text) {
            Ok(r) => r,
            Err(why) => return refused("import", &why),
        };
        self.show_added();
        let mut lines = vec![format!(
            "Imported {} cheat{} as \"imported, not verified here\"; nothing was applied.",
            report.added.len(),
            if report.added.len() == 1 { "" } else { "s" }
        )];
        if !report.skipped.is_empty() {
            lines.push(format!(
                "Already here, skipped: {}.",
                report.skipped.join(", ")
            ));
        }
        for (name, why) in &report.refused {
            lines.push(format!("Not imported: \"{name}\": {why}."));
        }
        if !report.added.is_empty() {
            lines.push(
                "Try one with apply <n>, then answer whether it worked; only a yes verifies it."
                    .into(),
            );
        }
        let refused_rows: Vec<serde_json::Value> = report
            .refused
            .iter()
            .map(|(n, w)| json!({"name": n, "why": w}))
            .collect();
        ok(
            lines.join("\n"),
            json!({"event": "import", "added": report.added, "skipped": report.skipped,
                   "refused": refused_rows}),
        )
    }

    /// At close (owner 2026-12-02, restoration policy): every held value
    /// is released and nothing is written back. One-time changes and what
    /// the game did since stay as they are: progress made after a cheat is
    /// never undone automatically (explicit `release <n> restore` remains).
    /// A Cheat Finder session is an isolated, disposable test session: its
    /// game copy, saves and states live in its scratch folder, which is
    /// removed at close; the real game, saves and RetroArch config are never
    /// opened for writing. `None` when nothing was changed or held.
    pub fn release_at_close(&mut self, session: &mut dyn WorkSession) -> Option<String> {
        // R5 step 1 / §5.3: stop holding first. Ticks run only between
        // commands on this same thread, so none is in flight here: once
        // released, nothing more is written for a held value.
        let released = session.release_all();
        self.frozen.clear();
        close_notice(released, self.originals.len())
    }
}

/// What closing says after releasing `released` holds with `changed`
/// places changed this session; `None` when there was nothing.
fn close_notice(released: usize, changed: usize) -> Option<String> {
    if released == 0 && changed == 0 {
        return None;
    }
    let held = match released {
        0 => String::new(),
        1 => "Stopped holding 1 value. ".into(),
        n => format!("Stopped holding {n} values. "),
    };
    Some(format!(
        "{held}Values changed in this session were left as they are (nothing is put back at \
         close, so no progress is undone). This was an isolated test session: its game copy \
         and saves are discarded now; your real game and saves were never touched."
    ))
}

/// Before holding in a fresh CORE_RAM session (`needs`): the same value set
/// once, paused, so it is known that changes arrive. `Some` is the bytes found
/// before that write; `None` when nothing had to be set.
fn prove_first(
    needs: bool,
    paused: Result<(), String>,
    set: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<Option<Vec<u8>>, String> {
    if !needs {
        return Ok(None);
    }
    paused?;
    set().map(Some)
}

/// A place the game rewrites all the time is mostly a copy of the real
/// value (measured: Bombfusion on the CPC, 1782 times in 149 s while the
/// lives went on falling), so holding it does not hold what is on screen.
fn copy_hint(corrected: u64, held: Duration) -> &'static str {
    if corrected >= 30 && corrected >= held.as_secs().saturating_mul(4) {
        " The game writes this place again all the time, so it may be only a copy: if what you \
         see still changes, try another place from the list."
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_rewritten_all_the_time_is_called_a_possible_copy() {
        let after = |n, secs| copy_hint(n, Duration::from_secs(secs));
        assert!(after(1782, 149).contains("only a copy"));
        // Lives put back once per death, and a timer once per second.
        assert_eq!(after(3, 87), "");
        assert_eq!(after(60, 60), "");
        assert_eq!(after(10, 1), "");
    }

    fn no_library() -> Result<Vec<PathBuf>, String> {
        Ok(Vec::new())
    }

    fn no_retroarch(_: &'static native_export::ExportRule) -> Result<RetroArchTarget, String> {
        Err("no RetroArch in this test".into())
    }

    fn idle() -> Workshop {
        Workshop {
            profile_id: "spectrum-48k-fuse",
            order: Order::Little,
            order_known: true,
            session_id: "session-0123456789abcdef".into(),
            available: Ok(()),
            originals: BTreeMap::new(),
            undo: Vec::new(),
            last_set: BTreeMap::new(),
            seen: BTreeMap::new(),
            content: PathBuf::new(),
            kept_logs: Err("none".into()),
            store_root: Err("none".into()),
            key: None,
            stopped: None,
            frozen: BTreeMap::new(),
            last_tick: None,
            last_kind: BTreeMap::new(),
            keep_for_restart: BTreeMap::new(),
            put_back: BTreeMap::new(),
            state: None,
            live: None,
            next_chunk: 0,
            last_sample: None,
            state_unknown: false,
            trying: BTreeMap::new(),
            trying_places: BTreeMap::new(),
            library_roots: no_library,
            retroarch: no_retroarch,
            retroarch_idle: |_| Ok(()),
            running_core: None,
            picked: BTreeSet::new(),
            shown: None,
            freeze_consent: false,
            reverifying: BTreeSet::new(),
        }
    }

    /// A session nothing is asked of.
    mod quiet {
        use std::time::Duration;

        use archivefs_memscan::MemoryBackend;

        use crate::cheat_finder::retroarch_stdin::session::Held;
        use crate::cheat_finder::state_op::{SlotFile, StateFailure};
        use crate::cheat_finder::work_session::WorkSession;
        use crate::cheat_finder::write::{
            ActiveEntry, Order, Refusal, SessionState, Value, WriteRequest,
        };
        use crate::cheat_finder::write_op::WriteOutcome;

        pub struct Quiet;
        impl WorkSession for Quiet {
            fn memory(&mut self) -> &mut dyn MemoryBackend {
                unreachable!()
            }
            fn running_identity(&self) -> Option<String> {
                None
            }
            fn write_binding(&mut self, _: &str, _: &str) -> Result<(), String> {
                Err("not in this test".into())
            }
            fn write_once(
                &mut self,
                _: &WriteRequest,
                _: SessionState,
                _: Option<Order>,
                _: &[ActiveEntry],
                _: bool,
                _: Duration,
            ) -> WriteOutcome {
                unreachable!()
            }
            fn needs_first_write(&self) -> bool {
                unreachable!()
            }
            fn hold(&mut self, _: u32, _: Value) -> Result<(), Refusal> {
                unreachable!()
            }
            fn release(&mut self, _: u32) -> Option<Held> {
                unreachable!()
            }
            fn release_all(&mut self) -> usize {
                unreachable!()
            }
            fn freeze_tick(&mut self, _: Duration, _: Option<Order>) -> Vec<(Held, WriteOutcome)> {
                unreachable!()
            }
            fn save_state(&mut self, _: Duration) -> Result<SlotFile, StateFailure> {
                unreachable!()
            }
            fn load_state(
                &mut self,
                _: &[(u32, u8)],
                _: bool,
                _: Duration,
            ) -> Result<(), StateFailure> {
                unreachable!()
            }
            fn close_writes(&mut self, _: &str) {}
        }
    }

    /// A real session asks the core which folder it reads.
    #[test]
    fn a_session_exports_only_to_a_core_that_was_asked() {
        let w = Workshop::start(
            &mut quiet::Quiet,
            "spectrum-48k-fuse",
            "session-0123456789abcdef".into(),
            PathBuf::new(),
            Err("none".into()),
            Err("none".into()),
        );
        assert!(std::ptr::fn_addr_eq(
            w.retroarch,
            native_export::discover_checked_target
                as fn(&'static native_export::ExportRule) -> Result<RetroArchTarget, String>,
        ));
    }

    #[test]
    fn a_fresh_ram_session_sets_a_freeze_once_before_holding_it() {
        // Codex P2 on #598: a saved freeze in a fresh CORE_RAM session was
        // always refused, because holding needs a proved change first.
        let mut called = false;
        let out = prove_first(true, Ok(()), || {
            called = true;
            Ok(vec![7])
        });
        assert_eq!(out, Ok(Some(vec![7])));
        assert!(called, "the value is set once first");
        // Already proved (or not a CORE_RAM session): nothing extra is sent.
        assert_eq!(prove_first(false, Ok(()), || panic!("no write")), Ok(None));
        // Not paused, or the write refused: no hold, and the reason is given.
        assert_eq!(
            prove_first(true, Err("pause the game first".into()), || panic!(
                "no write"
            )),
            Err("pause the game first".into())
        );
        assert_eq!(
            prove_first(true, Ok(()), || Err("refused".into())),
            Err("refused".into())
        );
    }

    fn frozen(value: Value) -> Frozen {
        Frozen {
            value,
            since: Instant::now(),
            ticks: 0,
            corrected: 0,
        }
    }

    #[test]
    fn ticks_are_due_only_while_something_is_held_and_never_faster_than_the_bound() {
        let mut w = idle();
        // W4: the running sample ticks every 100 ms while savestates are
        // offered and writing is on; never once writing is off.
        assert_eq!(w.tick_due(), Some(Duration::ZERO), "first sample at once");
        w.last_sample = Some(Instant::now());
        let due = w.tick_due().unwrap();
        assert!(due > FREEZE_TICK && due <= SAMPLE_TICK, "{due:?}");
        w.stopped = Some("closed".into());
        assert_eq!(w.tick_due(), None, "writing off: no sampling, nothing held");
        w.stopped = None;
        w.frozen.insert(0x85cc, frozen(Value::U8(7)));
        assert_eq!(w.tick_due(), Some(Duration::ZERO), "first tick at once");
        w.last_tick = Some(Instant::now());
        let due = w.tick_due().unwrap();
        assert!(due > Duration::ZERO && due <= FREEZE_TICK, "{due:?}");
        assert_eq!(FREEZE_TICK, Duration::from_millis(50), "§5.2: 20 a second");
        w.last_tick = Instant::now().checked_sub(FREEZE_TICK);
        assert_eq!(w.tick_due(), Some(Duration::ZERO));
    }

    #[test]
    fn a_held_place_refuses_one_off_changes_that_overlap_it() {
        let mut w = idle();
        w.frozen.insert(
            0x8000,
            frozen(Value::U16 {
                value: 1,
                order: Order::Little,
            }),
        );
        for (a, width) in [(0x8000, 1), (0x8001, 1), (0x7fff, 2), (0x8000, 2)] {
            let why = w.held_here(a, width).unwrap_or_default();
            assert!(why.contains("unfreeze it first"), "{a:#x}/{width}: {why}");
        }
        assert_eq!(w.held_here(0x8002, 1), None);
        assert_eq!(w.held_here(0x7ffe, 2), None);
    }

    #[test]
    fn a_freeze_is_confirmed_only_after_the_game_tried_to_change_it() {
        let mut w = idle();
        let a = 0x85cc;
        w.last_set.insert(a, Value::U8(7));
        w.last_kind.insert(a, KIND_FREEZE);
        w.put_back.insert(a, 0);
        // Yes before the game tried: refused, nothing recorded.
        let r = w.record_seen(a, Seen::Yes).unwrap();
        assert_eq!(
            r.json["refused"].as_str().map(|t| t.contains("not tried")),
            Some(true)
        );
        assert_eq!(w.seen.get(&a), None);
        // No and Not sure are recorded but never enable Save.
        for s in [Seen::No, Seen::Unsure] {
            let r = w.record_seen(a, s).unwrap();
            assert_eq!(r.json["kind"], KIND_FREEZE);
            assert_eq!(w.seen.get(&a), Some(&s));
        }
        // The game changed it and a tick put it back: now Yes is taken.
        w.put_back.insert(a, 1);
        let r = w.record_seen(a, Seen::Yes).unwrap();
        assert!(r.text.contains("stayed fixed"), "{}", r.text);
        assert_eq!(w.seen.get(&a), Some(&Seen::Yes));
        // A set-once place keeps the W2 question.
        w.last_set.insert(0x8000, Value::U8(1));
        w.last_kind.insert(0x8000, KIND_SET_ONCE);
        let r = w.record_seen(0x8000, Seen::Yes).unwrap();
        assert!(r.text.contains("the game changed"), "{}", r.text);
    }

    #[test]
    fn an_answer_for_a_value_that_was_taken_back_is_not_kept() {
        let mut w = idle();
        let a = 0x85cc;
        // Set to 7, then to 9; the person saw 9 change the game.
        for (before, value) in [(6, 7), (7, 9)] {
            w.undo.push(Done {
                address: a,
                before: vec![before],
                value: Value::U8(value),
            });
            w.last_set.insert(a, Value::U8(value));
        }
        w.last_kind.insert(a, KIND_SET_ONCE);
        w.put_back.insert(a, 1);
        w.record_seen(a, Seen::Yes).unwrap();
        assert_eq!(w.seen.get(&a), Some(&Seen::Yes));
        w.took_back();
        // 7 is set again, and nobody has said anything about 7.
        assert_eq!(w.last_set.get(&a).map(number), Some(7));
        assert_eq!(w.seen.get(&a), None);
        assert_eq!(w.put_back.get(&a), None);
    }

    #[test]
    fn an_edited_place_stays_known_until_every_change_is_taken_back() {
        let a = 0x85cc;
        let mut w = idle();
        // Holds 5: set to 7, back to 5, then to 9.
        w.originals.insert(
            a,
            Original {
                bytes: vec![5],
                at: SystemTime::now(),
            },
        );
        for (before, value) in [(5, 7), (7, 5), (5, 9)] {
            w.undo.push(Done {
                address: a,
                before: vec![before],
                value: Value::U8(value),
            });
        }
        w.last_set.insert(a, Value::U8(9));
        // The first undo writes 5, the original; the second writes 7 again.
        w.took_back();
        w.took_back();
        assert_eq!(w.last_set.get(&a).map(number), Some(7));
        assert!(w.edited().unwrap().contains(&a), "7 is an edit");
        assert_eq!(w.originals[&a].bytes, [5], "and can still be put back");
        w.took_back();
        assert!(w.edited().unwrap().is_empty());
        assert!(w.last_set.is_empty() && w.undo.is_empty());
    }

    #[test]
    fn undo_never_leaves_a_set_value_that_is_not_in_memory() {
        let a = 0x85cc;
        // (changes made as before/value, does a set value remain)
        for (changes, remains) in [
            // A freeze wrote 9 in between (freezes are not in the undo list).
            (vec![(9, 8)], None),
            (vec![(5, 7), (9, 8)], None),
            // The game wrote 6 in between.
            (vec![(5, 7), (6, 9)], None),
            // Only sets: the earlier one is in memory again.
            (vec![(5, 7), (7, 9)], Some(7)),
        ] {
            let mut w = idle();
            w.originals.insert(
                a,
                Original {
                    bytes: vec![5],
                    at: SystemTime::now(),
                },
            );
            w.last_kind.insert(a, KIND_FREEZE);
            for &(before, value) in &changes {
                w.undo.push(Done {
                    address: a,
                    before: vec![before],
                    value: Value::U8(value),
                });
                w.last_set.insert(a, Value::U8(value));
            }
            w.took_back();
            assert_eq!(w.last_set.get(&a).map(number), remains, "{changes:?}");
            if remains.is_some() {
                assert_eq!(w.last_kind.get(&a), Some(&KIND_SET_ONCE));
            }
            assert!(w.edited().unwrap().contains(&a), "{changes:?}");
        }
    }

    #[test]
    fn a_restore_also_checks_what_was_edited_after_the_save() {
        let mut w = idle();
        let ram = w.ram();
        let mut memory = vec![0u8; ram.len()];
        memory[ram.index(0xfffe).unwrap()] = 0x21;
        memory[ram.index(0xffff).unwrap()] = 0x43;
        let saved = SavedState {
            file: SlotFile {
                path: PathBuf::new(),
                sha256: [0; 32],
                len: 1,
            },
            set: (0x4000..0x4020).map(|a| (a, 1)).collect(),
            ram: memory,
            at: Instant::now(),
        };
        let edit = |w: &mut Workshop, a: u32, n: usize| {
            w.originals.insert(
                a,
                Original {
                    bytes: vec![0xee; n],
                    at: SystemTime::now(),
                },
            );
        };
        assert_eq!(w.restore_set(&saved).unwrap(), saved.set, "nothing edited");
        // Edited after the save, at the top; one that the set has already.
        edit(&mut w, 0xfffe, 2);
        edit(&mut w, 0x4003, 1);
        let set = w.restore_set(&saved).unwrap();
        assert_eq!(set[..32], saved.set[..]);
        assert_eq!(set[32..], [(0xfffe, 0x21), (0xffff, 0x43)], "as saved");
        // More than one read-back can hold: refused, nothing cut.
        for k in 0..126 {
            edit(&mut w, 0x9000 + k, 1);
        }
        assert_eq!(w.restore_set(&saved).unwrap().len(), 160);
        edit(&mut w, 0xb000, 1);
        let why = w.restore_set(&saved).unwrap_err();
        assert!(why.contains("restore some originals"), "{why}");
    }

    /// A 48K machine's whole RAM, as the sampler and a save read it.
    fn ram_at(memory: &[u8]) -> impl Fn(u32, usize) -> Vec<u8> + '_ {
        |a, n| memory[a as usize..a as usize + n].to_vec()
    }

    /// The running sample of `before`, one whole turn, then the check bytes
    /// for a save at `after`.
    fn check_bytes_for(
        w: &mut Workshop,
        before: &[u8],
        after: &[u8],
    ) -> Result<Vec<(u32, u8)>, state_op::TooQuiet> {
        for _ in 0..48 {
            w.sample_chunk(|a, n| Some(ram_at(before)(a, n)));
        }
        let paused = w.read_ram(|a, n| Ok(ram_at(after)(a, n))).unwrap();
        w.check_bytes(&paused, &w.edited().unwrap())
    }

    #[test]
    fn a_game_that_changes_only_one_region_can_be_saved_and_is_checked_there() {
        for (start, end) in [(0x4000, 0x8000), (0x8000, 0xc000), (0xc000, 0x1_0000)] {
            let before = vec![0u8; 0x1_0000];
            let mut after = before.clone();
            for a in (start..end).step_by(0x100) {
                after[a] = 5;
            }
            let set = check_bytes_for(&mut idle(), &before, &after)
                .unwrap_or_else(|_| panic!("{start:#x}: refused"));
            assert_eq!(set.len(), state_op::MAX_CHECK_BYTES);
            assert!(
                set.iter()
                    .all(|&(a, v)| (start..end).contains(&(a as usize)) && v == 5),
                "{set:x?}"
            );
        }
        // Nothing changed anywhere: still refused.
        let quiet = vec![0u8; 0x1_0000];
        assert_eq!(
            check_bytes_for(&mut idle(), &quiet, &quiet),
            Err(state_op::TooQuiet)
        );
    }

    #[test]
    fn live_bytes_of_every_region_are_checked_not_only_the_first() {
        let before = vec![0u8; 0x1_0000];
        let mut after = before.clone();
        for a in (0x4000..0x1_0000).step_by(0x40) {
            after[a] = 1;
        }
        let set = check_bytes_for(&mut idle(), &before, &after).unwrap();
        for page in [0x4000u32, 0x8000, 0xc000] {
            let n = set.iter().filter(|(a, _)| a & 0xc000 == page).count();
            assert!(n >= 8, "{page:#x}: {n} of {}", set.len());
        }
    }

    #[test]
    fn every_edited_byte_is_checked_in_any_region() {
        let mut w = idle();
        for (a, n) in [(0x4001, 1), (0x85cc, 1), (0xc000, 2), (0xfffe, 2)] {
            w.originals.insert(
                a,
                Original {
                    bytes: vec![0; n],
                    at: SystemTime::now(),
                },
            );
        }
        let before = vec![0u8; 0x1_0000];
        let mut after = before.clone();
        // Live only in the first region; the edits themselves did not change
        // between the sample and the pause.
        for a in (0x4100..0x8000).step_by(0x100) {
            after[a] = 1;
        }
        let set = check_bytes_for(&mut w, &before, &after).unwrap();
        let checked: Vec<u32> = set.iter().take(6).map(|(a, _)| *a).collect();
        assert_eq!(checked, [0x4001, 0x85cc, 0xc000, 0xc001, 0xfffe, 0xffff]);
    }

    #[test]
    fn a_session_with_many_edits_checks_all_of_them_or_refuses_the_save() {
        let edit = |w: &mut Workshop, a: u32, n: usize| {
            w.originals.insert(
                a,
                Original {
                    bytes: vec![0; n],
                    at: SystemTime::now(),
                },
            );
        };
        let before = vec![0u8; 0x1_0000];
        let mut after = before.clone();
        for a in (0x4000..0x1_0000).step_by(0x40) {
            after[a] = 1;
        }
        // 20 two-byte edits, most of them above 0x8000: 40 edited bytes.
        let mut w = idle();
        for k in 0..20 {
            edit(&mut w, 0x7ffe - 2 + k * 0x601, 2);
        }
        let set = check_bytes_for(&mut w, &before, &after).unwrap();
        for a in w.edited().unwrap() {
            assert!(set.iter().any(|(s, _)| *s == a), "{a:#06x} is not checked");
        }
        // A wrong value at the highest edit is seen by the plain reads too.
        let top = *w.edited().unwrap().last().unwrap() as usize;
        assert!(top > 0xc000, "{top:#x}");
        assert_eq!(w.differing(&set, |a, n| Some(ram_at(&after)(a, n))), Ok(0));
        let mut wrong = after.clone();
        wrong[top] ^= 0x55;
        assert_eq!(w.differing(&set, |a, n| Some(ram_at(&wrong)(a, n))), Ok(1));
        // One block that cannot be read, or comes back short, says nothing:
        // it is not a change (which would let a restore start) and not a
        // match (which would let a save be trusted).
        let block = |a: u32| a & !0x3ff == 0xc000;
        let unread = |a: u32, n: usize| (!block(a)).then(|| ram_at(&after)(a, n));
        assert!(w.differing(&set, unread).is_err());
        let short = |a: u32, n: usize| Some(ram_at(&after)(a, n - usize::from(block(a))));
        assert!(w.differing(&set, short).is_err());
        // More than can be read back in one write: refused, nothing cut.
        for k in 0..130 {
            edit(&mut w, 0x4001 + k * 3, 1);
        }
        let why = w.edited().unwrap_err();
        assert!(why.contains("restore"), "{why}");
    }

    /// A session at a paused frame: 64 KiB of memory, one slot, and a log of
    /// everything that was asked of it. A load puts `slot` back, except that
    /// `wrong` then holds another value.
    struct FakeSession {
        memory: Vec<u8>,
        held: usize,
        slot: Option<(PathBuf, Vec<u8>)>,
        wrong: Option<u32>,
        loaded_with: Vec<(u32, u8)>,
        log: Vec<&'static str>,
        /// What goes wrong.
        playing: bool,
        unreadable: bool,
        save_refused: bool,
    }

    impl StateSession for FakeSession {
        fn paused_now(&mut self) -> Result<bool, String> {
            Ok(!self.playing)
        }

        fn read_at(&mut self, address: u32, n: usize) -> Result<Vec<u8>, String> {
            self.log.push("read");
            if self.unreadable {
                return Err("memory could not be read".into());
            }
            Ok(ram_at(&self.memory)(address, n))
        }

        fn release_held(&mut self) -> usize {
            self.log.push("release");
            std::mem::take(&mut self.held)
        }

        fn save_slot(&mut self) -> Result<SlotFile, StateFailure> {
            self.log.push("save");
            if self.save_refused {
                return Err(StateFailure::Refused("the slot is not free".into()));
            }
            let (path, kept) = self.slot.as_mut().unwrap();
            kept.clone_from(&self.memory);
            std::fs::write(&*path, b"state").unwrap();
            Ok(SlotFile {
                path: path.clone(),
                sha256: state_op::hash_file(path).unwrap(),
                len: 5,
            })
        }

        /// As the real one: confirmed only if every check byte reads as asked.
        fn load_slot(&mut self, set: &[(u32, u8)], _retry: bool) -> Result<(), StateFailure> {
            self.log.push("load");
            self.loaded_with = set.to_vec();
            self.memory.clone_from(&self.slot.as_ref().unwrap().1);
            if let Some(a) = self.wrong {
                self.memory[a as usize] ^= 0xff;
            }
            match set.iter().find(|(a, v)| self.memory[*a as usize] != *v) {
                None => Ok(()),
                Some((a, _)) => Err(StateFailure::Serious {
                    reason: format!("{a:#06x} does not hold its saved value"),
                    replies: Vec::new(),
                }),
            }
        }

        fn end_writes(&mut self, _reason: &str) {
            self.log.push("end");
        }
    }

    /// A workshop that watched the game run, with `edits` bytes changed, and
    /// its paused session (two values held) in `dir`.
    fn paused_session(dir: &Path, edits: usize) -> (Workshop, FakeSession) {
        let mut w = idle();
        let before = vec![0u8; 0x1_0000];
        for _ in 0..48 {
            w.sample_chunk(|a, n| Some(ram_at(&before)(a, n)));
        }
        let mut memory = before;
        for a in (0x4000..0x1_0000).step_by(0x40) {
            memory[a] = 1;
        }
        // The highest places first.
        for k in 0..edits {
            change(&mut w, &mut memory, 0xffff - k as u32 * 0x101);
        }
        let s = FakeSession {
            memory,
            held: 2,
            slot: Some((dir.join("game.state"), Vec::new())),
            wrong: None,
            loaded_with: Vec::new(),
            log: Vec::new(),
            playing: false,
            unreadable: false,
            save_refused: false,
        };
        w.frozen.insert(0x5000, frozen(Value::U8(1)));
        (w, s)
    }

    fn change(w: &mut Workshop, memory: &mut [u8], a: u32) {
        w.originals.insert(
            a,
            Original {
                bytes: vec![memory[a as usize]],
                at: SystemTime::now(),
            },
        );
        memory[a as usize] = 0xaa;
    }

    #[test]
    fn a_restore_is_confirmed_by_every_edit_also_those_made_after_the_save() {
        // The edits: before the save (0xffff), after it (0x9003, 0xfff0).
        for wrong in [None, Some(0xffff), Some(0x9003), Some(0xfff0)] {
            let d = tempfile::tempdir().unwrap();
            let (mut w, mut s) = paused_session(d.path(), 40);
            let r = w.save_state(&mut s).unwrap();
            assert_eq!(r.json["saved"], true, "{}", r.text);
            let at_save = r.json["check_bytes"].as_u64().unwrap();
            assert_eq!(at_save, 40 + 16);
            // Played on (the game changed), and two more places were changed.
            for a in (0x4000..0x8000).step_by(0x40) {
                s.memory[a] = 2;
            }
            for a in [0x9003, 0xfff0] {
                change(&mut w, &mut s.memory, a);
            }
            s.wrong = wrong;
            let r = w.restore_state(&mut s).unwrap();
            for a in [0xffff, 0x9003, 0xfff0] {
                assert!(
                    s.loaded_with.iter().any(|(x, _)| *x == a),
                    "{a:#06x} is not read back"
                );
            }
            if let Some(a) = wrong {
                assert!(
                    r.text.contains(&format!("{a:#06x} does not hold")),
                    "{}",
                    r.text
                );
                assert_eq!(r.json["game"], "unknown");
                assert!(w.stopped.is_some() && w.state_unknown);
                assert!(!w.originals.is_empty(), "nothing is forgotten");
            } else {
                assert_eq!(r.json["restored"], true, "{}", r.text);
                assert_eq!(r.json["check_bytes"], at_save + 2, "as the text says");
                assert!(
                    r.text.contains(&format!("all {} check", at_save + 2)),
                    "{}",
                    r.text
                );
            }
        }
    }

    #[test]
    fn every_state_reply_that_released_values_says_so_also_a_refusal() {
        let held = |w: &mut Workshop| {
            w.frozen.insert(0x5000, frozen(Value::U8(1)));
        };
        // (refused, the reply): all were sent with one value held.
        let says = |refused: bool, r: &Reply, w: &Workshop| {
            assert_eq!(r.json["refused"].is_string(), refused, "{}", r.text);
            assert_eq!(r.json["released"], 1, "{}", r.text);
            assert_eq!(r.text.matches("Stopped holding").count(), 1, "{}", r.text);
            assert!(w.frozen.is_empty());
        };
        // Saves: memory unreadable, the slot refused, saved.
        for (unreadable, save_refused) in [(true, false), (false, true), (false, false)] {
            let d = tempfile::tempdir().unwrap();
            let (mut w, mut s) = paused_session(d.path(), 1);
            (s.held, s.unreadable, s.save_refused) = (1, unreadable, save_refused);
            let r = w.save_state(&mut s).unwrap();
            says(unreadable || save_refused, &r, &w);
        }
        // Restores: playing, unreadable, nothing changed, the file changed,
        // not confirmed, restored.
        for case in 0..6 {
            let d = tempfile::tempdir().unwrap();
            let (mut w, mut s) = paused_session(d.path(), 1);
            assert_eq!(w.save_state(&mut s).unwrap().json["saved"], true);
            held(&mut w);
            s.held = 1;
            if case != 2 {
                for a in (0x4000..0x8000).step_by(0x40) {
                    s.memory[a] = 2;
                }
            }
            match case {
                0 => s.playing = true,
                1 => s.unreadable = true,
                3 => std::fs::write(d.path().join("game.state"), b"other").unwrap(),
                4 => s.wrong = Some(0xffff),
                _ => {}
            }
            let r = w.restore_state(&mut s).unwrap();
            says(case < 4, &r, &w);
            assert_eq!(r.json["restored"] == true, case == 5, "{}", r.text);
        }
        // Refused before anything was released, or nothing was held: no word.
        let d = tempfile::tempdir().unwrap();
        let (mut w, mut s) = paused_session(d.path(), state_op::MAX_EDITED_BYTES + 1);
        let r = w.save_state(&mut s).unwrap();
        assert!(r.json.get("released").is_none() && w.frozen.len() == 1);
        let (mut w, mut s) = paused_session(d.path(), 1);
        w.frozen.clear();
        s.held = 0;
        let r = w.save_state(&mut s).unwrap();
        assert!(r.json["saved"] == true && r.json.get("released").is_none());
    }

    #[test]
    fn the_most_edits_are_saved_and_one_more_is_refused_with_nothing_touched() {
        let most = state_op::MAX_EDITED_BYTES;
        let d = tempfile::tempdir().unwrap();
        let (mut w, mut s) = paused_session(d.path(), most);
        let r = w.save_state(&mut s).unwrap();
        assert_eq!(r.json["saved"], true, "{}", r.text);
        assert_eq!(r.json["check_bytes"], most + 16);
        assert_eq!(s.held, 0, "released before the save");
        // A change after that save: the restore refuses, nothing is touched.
        (s.held, s.log) = (2, Vec::new());
        for a in (0x4000..0x8000).step_by(0x40) {
            s.memory[a] = 2;
        }
        change(&mut w, &mut s.memory, 0x9003);
        let memory = s.memory.clone();
        let r = w.restore_state(&mut s).unwrap();
        assert!(r.text.contains("Nothing was restored"), "{}", r.text);
        assert_eq!((s.held, s.log.len()), (2, 0), "{:?}", s.log);
        assert!(s.memory == memory && w.state.is_some() && w.stopped.is_none());

        // One more edit than the most, from the start: no save at all.
        let d = tempfile::tempdir().unwrap();
        let (mut w, mut s) = paused_session(d.path(), most + 1);
        let memory = s.memory.clone();
        let r = w.save_state(&mut s).unwrap();
        assert!(
            r.text.contains("145 changed bytes") && r.text.contains("at most 144"),
            "{}",
            r.text
        );
        assert_eq!((s.held, s.log.len()), (2, 0), "{:?}", s.log);
        assert!(s.memory == memory && w.state.is_none() && w.stopped.is_none());
        assert_eq!(w.frozen.len(), 1, "still held");
        assert_eq!(w.originals.len(), most + 1);
        assert!(!d.path().join("game.state").exists());
        // Put one back, as the refusal says: it saves.
        let a = *w.originals.keys().next().unwrap();
        s.memory[a as usize] = w.originals.remove(&a).unwrap().bytes[0];
        assert_eq!(w.save_state(&mut s).unwrap().json["saved"], true);
    }

    #[test]
    fn places_not_sampled_yet_are_never_live() {
        // Only the first chunk was seen: the rest differs from the zeroed
        // buffer, and that must not count as a change.
        let memory = vec![7u8; 0x1_0000];
        let mut w = idle();
        w.sample_chunk(|a, n| Some(ram_at(&memory)(a, n)));
        let paused = w.read_ram(|a, n| Ok(ram_at(&memory)(a, n))).unwrap();
        assert_eq!(
            w.check_bytes(&paused, &BTreeSet::new()),
            Err(state_op::TooQuiet)
        );
        // A short read is refused whole; a failed one is not taken.
        assert!(w.read_ram(|_, n| Ok(vec![0; n - 1])).is_err());
        let mut w = idle();
        w.sample_chunk(|_, _| None);
        assert!(w.live.as_ref().unwrap().1.iter().all(|d| !d));
    }

    /// W5: a workshop bound to a real (scratch) store and content file.
    fn nr(n: usize) -> Which {
        Which::N(n)
    }

    fn with_store(d: &std::path::Path) -> Workshop {
        let content = d.join("game/Jet Set Willy.z80");
        std::fs::create_dir_all(d.join("game")).unwrap();
        std::fs::create_dir_all(d.join("data")).unwrap();
        std::fs::write(&content, b"not a real game, only its bytes").unwrap();
        Workshop {
            content,
            store_root: Ok(d.join("data/cheat-workshop")),
            ..idle()
        }
    }

    #[test]
    fn a_published_code_is_added_as_an_imported_candidate_at_its_offset() {
        let d = tempfile::tempdir().unwrap();
        let mut w = Workshop {
            profile_id: "nintendo-64-parallel-n64",
            ..with_store(d.path())
        };
        let code = Name::new("Lives 99").unwrap();
        let r = w.code("8033B21D 0063", Some(code), true).unwrap();
        assert_eq!(r.json["added"].as_array().unwrap().len(), 1, "{r:?}");
        assert!(
            r.text.contains("0x33b21d (GameShark 8033B21D)"),
            "{}",
            r.text
        );
        let (store, key) = w.store().unwrap();
        let saved = store.list(&key).unwrap();
        let c = &saved[0];
        assert_eq!((c.address, c.value, c.ty.as_str()), (0x33_B21D, 0x63, "u8"));
        assert_eq!(
            (c.stage, c.enabled, c.kind.as_str()),
            (Stage::Imported, false, KIND_SET_ONCE)
        );
        assert_eq!(c.name, "Lives 99");
        // Two lines, 8- and 16-bit: ONE cheat holding both, in the
        // machine's byte order; a code with a condition is refused whole.
        let r = w.code("8033B21D 0063 A133B21E 0880", None, false).unwrap();
        assert_eq!(r.json["added"].as_array().unwrap().len(), 1, "{r:?}");
        assert!(
            r.text.contains("one cheat of 2 changes that holds"),
            "{}",
            r.text
        );
        let saved = store.list(&key).unwrap();
        let two = saved
            .iter()
            .find(|c| c.name == "GameShark 8033B21D 0063")
            .unwrap();
        assert_eq!(
            two.ops()
                .iter()
                .map(|o| (o.address, o.ty.as_str(), o.value))
                .collect::<Vec<_>>(),
            [(0x33_B21D, "u8", 0x63), (0x33_B21E, "u16be", 0x0880)]
        );
        // Held by default, as the cartridge applies it.
        assert_eq!(two.kind, KIND_FREEZE);
        // The saved list names every change by its GameShark address too.
        let at: Vec<u32> = two.ops().iter().map(|o| o.address).collect();
        let listed = relabel(&w.saved().unwrap().text, w.profile_id, &at);
        assert!(
            listed.contains("0x33b21e (GameShark 8033B21E) to 2176"),
            "{listed}"
        );
        let r = w.code("D033AFA1 0020 8033B21D 0063", None, false).unwrap();
        assert_eq!(r.json["written"], false);
        assert!(r.text.contains("condition"), "{}", r.text);
        assert_eq!(store.list(&key).unwrap().len(), 2);
        // Another machine has no code format.
        let mut zx = with_store(&d.path().join("zx"));
        let r = zx.code("8033B21D 0063", None, false).unwrap();
        assert_eq!(r.json["written"], false);
    }

    /// A session for [`run_cheat`]: memory, a log of every step, and what
    /// goes wrong (a change refused before sending, one whose first write
    /// lands and then fails, or changing values stopping).
    struct Steps {
        memory: Vec<u8>,
        log: Vec<String>,
        undo: Vec<(u32, Vec<u8>)>,
        held: BTreeSet<u32>,
        refuse_at: Option<u32>,
        land_then_fail_at: Option<u32>,
        stop_at: Option<u32>,
        stopped: Option<String>,
        paused: bool,
        cannot_pause: bool,
    }

    impl Steps {
        fn new() -> Self {
            Self {
                memory: (0..64u8).collect(),
                log: Vec::new(),
                undo: Vec::new(),
                held: BTreeSet::new(),
                refuse_at: None,
                land_then_fail_at: None,
                stop_at: None,
                stopped: None,
                paused: true,
                cannot_pause: false,
            }
        }
        fn bytes(&self, a: u32, n: usize) -> Vec<u8> {
            self.memory[a as usize..a as usize + n].to_vec()
        }
    }

    impl CheatSteps for Steps {
        fn ready(&mut self) -> Result<(), String> {
            if self.paused {
                Ok(())
            } else {
                Err("pause the game first".into())
            }
        }
        fn paused(&mut self) -> Result<bool, String> {
            Ok(self.paused)
        }
        fn pause(&mut self) -> Result<(), String> {
            self.log.push("pause".into());
            if self.cannot_pause {
                return Err("no reply".into());
            }
            self.paused = true;
            Ok(())
        }
        fn resume(&mut self) -> Result<(), String> {
            self.log.push("resume".into());
            self.paused = false;
            Ok(())
        }
        fn read(&mut self, a: u32, n: usize) -> Option<Vec<u8>> {
            Some(self.bytes(a, n))
        }
        fn put(&mut self, a: u32, v: Value, freeze: bool, event: &str) -> Result<Reply, String> {
            self.log.push(format!("{event} {a}"));
            let b = v.bytes();
            if self.refuse_at == Some(a) && event != "take-back" {
                return refused(event, "refused before sending");
            }
            let was = self.bytes(a, b.len());
            self.memory[a as usize..a as usize + b.len()].copy_from_slice(&b);
            if self.stop_at == Some(a) {
                self.stopped = Some("the read-back did not match".into());
                let mut r = refused(event, "stopped")?;
                r.json["stopped"] = json!(true);
                return Ok(r);
            }
            if self.land_then_fail_at == Some(a) && event != "take-back" {
                return refused(event, "the hold failed after its first write");
            }
            if freeze {
                self.held.insert(a);
            } else if event != "take-back" {
                self.undo.push((a, was));
            }
            ok("ok".into(), json!({"written": true}))
        }
        fn undo_last(&mut self) -> Result<Reply, String> {
            let (a, was) = self.undo.pop().ok_or("nothing to undo")?;
            self.log.push(format!("undo {a}"));
            self.memory[a as usize..a as usize + was.len()].copy_from_slice(&was);
            ok("ok".into(), json!({"written": true}))
        }
        fn release(&mut self, a: u32) -> Result<(), String> {
            if self.held.remove(&a) {
                self.log.push(format!("release {a}"));
            }
            Ok(())
        }
        fn put_original(&mut self, a: u32, v: Value) -> Result<Reply, String> {
            self.log.push(format!("original {a}"));
            if self.refuse_at == Some(a) {
                return refused("release-restore", "refused before sending");
            }
            let b = v.bytes();
            self.memory[a as usize..a as usize + b.len()].copy_from_slice(&b);
            ok("ok".into(), json!({"written": true}))
        }
        fn stopped(&self) -> Option<String> {
            self.stopped.clone()
        }
        fn order(&self) -> Order {
            Order::Big
        }
    }

    fn three() -> Vec<(u32, Value)> {
        vec![
            (4, Value::U8(0xAA)),
            (
                8,
                Value::U16 {
                    value: 0xBBCC,
                    order: Order::Big,
                },
            ),
            (
                12,
                Value::U32 {
                    value: 0xDDEE_FF11,
                    order: Order::Big,
                },
            ),
        ]
    }

    /// Owner 2026-12-02: closing releases holds and writes nothing back,
    /// and says the session was a disposable test session.
    #[test]
    fn closing_puts_nothing_back_and_says_the_session_was_disposable() {
        assert_eq!(close_notice(0, 0), None);
        let n = close_notice(2, 3).unwrap();
        assert!(n.starts_with("Stopped holding 2 values."), "{n}");
        assert!(
            n.contains("left as they are") && n.contains("no progress is undone"),
            "{n}"
        );
        assert!(
            n.contains("isolated test session") && n.contains("never touched"),
            "{n}"
        );
        assert!(!n.contains("Put back"), "{n}");
        let once = close_notice(0, 1).unwrap();
        assert!(once.starts_with("Values changed"), "{once}");
    }

    /// Two held places of one cheat: 4 (u8, original 4) and 8 (u16, original
    /// 0x0809), held now at 0x63 and 0x03E7.
    fn held_two(s: &mut Steps) -> Vec<Back> {
        let big = |value| Value::U16 {
            value,
            order: Order::Big,
        };
        let places = vec![
            Back {
                address: 4,
                cheat: Value::U8(0x63),
                original: Value::U8(4),
                held: true,
            },
            Back {
                address: 8,
                cheat: big(0x03E7),
                original: big(0x0809),
                held: true,
            },
        ];
        for p in &places {
            let b = p.cheat.bytes();
            s.memory[p.address as usize..p.address as usize + b.len()].copy_from_slice(&b);
            s.held.insert(p.address);
        }
        places
    }

    /// Owner 2026-12-02: "Disable and restore original values" releases and
    /// puts back every place, pausing a running game for the moment.
    #[test]
    fn disable_and_restore_puts_every_original_back_and_resumes() {
        let mut s = Steps::new();
        let places = held_two(&mut s);
        s.paused = false;
        let r = paused_for(&mut s, "release-restore", |s| {
            restore_cheat(s, "Lives", &places, false)
        })
        .unwrap();
        assert_eq!(r.json["written"], true, "{}", r.text);
        assert_eq!(r.json["restored"], 2);
        assert_eq!((s.bytes(4, 1), s.bytes(8, 2)), (vec![4], vec![8, 9]));
        assert!(s.held.is_empty());
        assert_eq!(
            s.log,
            [
                "pause",
                "release 4",
                "original 4",
                "release 8",
                "original 8",
                "resume"
            ]
        );
        assert!(!s.paused, "a running game runs on");
    }

    /// A value the game changed since the cheat set it is not restored
    /// without the explicit confirmation; with it, it is, and said so.
    #[test]
    fn a_value_the_game_changed_needs_the_discard_confirmation() {
        let mut s = Steps::new();
        let places = held_two(&mut s);
        s.memory[8] = 0x05; // the game changed the second place
        let r = restore_cheat(&mut s, "Coins", &places, false).unwrap();
        assert_eq!(r.json["written"], false);
        assert!(r.text.contains("may discard progress"), "{}", r.text);
        assert!(r.text.contains("release <n> restore discard"), "{}", r.text);
        assert_eq!(s.bytes(4, 1), vec![0x63], "nothing was changed");
        assert_eq!(s.held.len(), 2, "still held");
        let r = restore_cheat(&mut s, "Coins", &places, true).unwrap();
        assert_eq!(r.json["written"], true, "{}", r.text);
        assert_eq!(r.json["discarded"], 1);
        assert!(r.text.contains("discarded"), "{}", r.text);
        assert_eq!((s.bytes(4, 1), s.bytes(8, 2)), (vec![4], vec![8, 9]));
    }

    /// All or nothing: the second put-back fails, so the first place is held
    /// again at the cheat's value and the cheat stays on.
    #[test]
    fn a_failed_restore_puts_the_cheat_back_on() {
        let mut s = Steps::new();
        let places = held_two(&mut s);
        s.refuse_at = Some(8);
        let r = restore_cheat(&mut s, "Lives", &places, false).unwrap();
        assert_eq!(r.json["written"], false, "{}", r.text);
        assert_eq!(r.json["cheat_kept"], true, "{}", r.text);
        assert!(r.text.contains("still on"), "{}", r.text);
        assert_eq!(
            (s.bytes(4, 1), s.bytes(8, 2)),
            (vec![0x63], vec![0x03, 0xE7])
        );
        assert_eq!(s.held, BTreeSet::from([4, 8]), "both held again");
    }

    /// The checks before any write: one-time cheats need the confirmation,
    /// an unknown original or another hold overlapping refuses, and plain
    /// `release` stays a separate command that writes nothing back.
    #[test]
    fn restore_is_refused_without_an_original_or_over_another_hold() {
        let d = tempfile::tempdir().unwrap();
        let mut w = with_store(d.path());
        w.available = Ok(());
        let cheat = |kind: &str, more: Vec<cheat_store::Op>| SavedCheat {
            id: SavedCheat::new_id().unwrap(),
            name: "Lives".into(),
            description: String::new(),
            stage: Stage::BehaviourVerified,
            evidence: String::new(),
            profile: w.profile_id.into(),
            region: String::new(),
            address: 0x5000,
            ty: "u8".into(),
            value: 9,
            kind: kind.into(),
            enabled: false,
            core_sha256: String::new(),
            saved_at: 0,
            carried: None,
            also_verified: Vec::new(),
            more,
        };
        let two = cheat(
            KIND_FREEZE,
            vec![cheat_store::Op {
                address: 0x5010,
                ty: "u8".into(),
                value: 3,
            }],
        );
        let refusal = |r: Result<Vec<Back>, Result<Reply, String>>| match r {
            Err(reply) => reply.unwrap().text,
            Ok(_) => panic!("not refused"),
        };
        // No original recorded at 0x5010.
        w.originals.insert(
            0x5000,
            Original {
                bytes: vec![1],
                at: SystemTime::now(),
            },
        );
        assert!(refusal(w.restore_plan(&two, false)).contains("0x5010 from before"));
        w.originals.insert(
            0x5010,
            Original {
                bytes: vec![2],
                at: SystemTime::now(),
            },
        );
        let held = |value| Frozen {
            value,
            since: Instant::now(),
            ticks: 0,
            corrected: 0,
        };
        w.frozen.insert(0x5000, held(Value::U8(9)));
        let ok = w.restore_plan(&two, false).unwrap();
        assert_eq!(
            ok.iter().map(|b| (b.address, b.held)).collect::<Vec<_>>(),
            [(0x5000, true), (0x5010, false)]
        );
        // Another hold overlapping 0x5010 (a u16 at 0x500F).
        w.frozen.insert(
            0x500F,
            held(Value::U16 {
                value: 1,
                order: Order::Big,
            }),
        );
        assert!(refusal(w.restore_plan(&two, false)).contains("held by another"));
        w.frozen.remove(&0x500F);
        // A one-time cheat needs the explicit confirmation.
        let once = cheat(KIND_SET_ONCE, Vec::new());
        assert!(refusal(w.restore_plan(&once, false)).contains("may discard that progress"));
        assert!(w.restore_plan(&once, true).is_ok());
        // An original of another size than the change is refused.
        w.originals.insert(
            0x5000,
            Original {
                bytes: vec![1, 2],
                at: SystemTime::now(),
            },
        );
        assert!(refusal(w.restore_plan(&once, true)).contains("another size"));
        // Changing values stopped: refused.
        w.stopped = Some("read-back mismatch".into());
        assert!(refusal(w.restore_plan(&two, false)).contains("stopped"));
    }

    /// Codex review of #633: a held multi-line code whose first place
    /// stays constant while the game fights a later one is confirmed by
    /// that later place; the game trying nowhere still refuses the yes.
    #[test]
    fn a_held_multi_line_cheat_is_confirmed_by_any_of_its_places() {
        let d = tempfile::tempdir().unwrap();
        let mut w = with_store(d.path());
        let c = SavedCheat {
            id: SavedCheat::new_id().unwrap(),
            name: "Two".into(),
            description: String::new(),
            stage: Stage::Imported,
            evidence: String::new(),
            profile: w.profile_id.into(),
            region: String::new(),
            address: 0x5000,
            ty: "u8".into(),
            value: 9,
            kind: KIND_FREEZE.into(),
            enabled: false,
            core_sha256: String::new(),
            saved_at: 0,
            carried: None,
            also_verified: Vec::new(),
            more: vec![cheat_store::Op {
                address: 0x5010,
                ty: "u8".into(),
                value: 3,
            }],
        };
        w.trying.insert(c.address, c.id.clone());
        w.trying_places.insert(c.address, places_of(&c));
        // Nobody tried: no confirmation.
        assert_eq!(w.tried_at(0x5000), 0);
        let r = w.record_freeze_seen(0x5000, Seen::Yes).unwrap();
        assert_eq!(r.json["written"], false, "{}", r.text);
        // The game fights only the second place: counted for the cheat.
        w.put_back.insert(0x5010, 3);
        assert_eq!(w.tried_at(0x5000), 3);
        // A place not being tried as a cheat counts only itself.
        w.put_back.insert(0x6000, 1);
        assert_eq!(w.tried_at(0x6000), 1);
        // An answer at the second place is the cheat's answer.
        assert_eq!(w.tried_cheat_at(0x5010), Some(0x5000));
        assert_eq!(w.tried_cheat_at(0x5000), Some(0x5000));
        assert_eq!(w.tried_cheat_at(0x6000), None);
        assert_eq!(places_text(&c), "0x5000 at 9, 0x5010 at 3");
        w.trying.clear();
        assert_eq!(w.tried_at(0x5000), 0, "no longer being tried");
        assert_eq!(w.tried_cheat_at(0x5010), None);
    }

    #[test]
    fn a_cheat_of_several_changes_is_all_or_nothing() {
        // All made, in order, each value whole.
        let mut s = Steps::new();
        let r = run_cheat(&mut s, "c", 4, &three(), false, "apply").unwrap();
        assert_eq!(r.json["written"], true, "{}", r.text);
        assert_eq!(s.log, ["apply 4", "apply 8", "apply 12"]);
        assert_eq!(s.bytes(8, 2), [0xBB, 0xCC]);
        assert_eq!(s.bytes(12, 4), [0xDD, 0xEE, 0xFF, 0x11]);
        // Not paused: nothing is read or written.
        let mut s = Steps::new();
        s.paused = false;
        let r = run_cheat(&mut s, "c", 4, &three(), true, "apply").unwrap();
        assert_eq!(r.json["written"], false);
        assert!(s.log.is_empty());
    }

    #[test]
    fn during_play_the_game_is_paused_for_the_cheat_and_resumed() {
        // Running: paused, applied whole, resumed.
        let mut s = Steps::new();
        s.paused = false;
        let r = run_cheat_in_play(&mut s, "c", 4, &three(), true, "apply").unwrap();
        assert_eq!(r.json["written"], true, "{}", r.text);
        assert_eq!(s.log, ["pause", "apply 4", "apply 8", "apply 12", "resume"]);
        assert!(!s.paused, "running again");
        // Running and failing partway: put back, then resumed.
        let mut s = Steps::new();
        let start = s.memory.clone();
        s.paused = false;
        s.refuse_at = Some(12);
        let r = run_cheat_in_play(&mut s, "c", 4, &three(), false, "apply").unwrap();
        assert_eq!(
            (r.json["written"].clone(), r.json["put_back"].clone()),
            (json!(false), json!(true))
        );
        assert_eq!(s.log.last().map(String::as_str), Some("resume"));
        assert_eq!(s.memory, start);
        assert!(!s.paused);
        // Paused by the player: stays paused, no pause or resume sent.
        let mut s = Steps::new();
        run_cheat_in_play(&mut s, "c", 4, &three(), true, "apply").unwrap();
        assert!(!s.log.iter().any(|l| l == "pause" || l == "resume"));
        assert!(s.paused);
        // Cannot pause: nothing written, the game left running.
        let mut s = Steps::new();
        s.paused = false;
        s.cannot_pause = true;
        let start = s.memory.clone();
        let r = run_cheat_in_play(&mut s, "c", 4, &three(), true, "apply").unwrap();
        assert_eq!(r.json["written"], false);
        assert!(r.text.contains("could not be paused"), "{}", r.text);
        assert_eq!(s.log, ["pause", "resume"]);
        assert_eq!(s.memory, start);
        assert!(!s.paused);
    }

    #[test]
    fn a_set_refused_partway_puts_back_the_made_ones_newest_first() {
        let mut s = Steps::new();
        let start = s.memory.clone();
        s.refuse_at = Some(12);
        let r = run_cheat(&mut s, "c", 4, &three(), false, "apply").unwrap();
        assert_eq!(r.json["written"], false);
        assert_eq!(r.json["put_back"], true);
        assert!(r.text.contains("2 places were put back"), "{}", r.text);
        assert_eq!(
            s.log,
            ["apply 4", "apply 8", "apply 12", "undo 8", "undo 4"]
        );
        assert_eq!(s.memory, start, "every byte as before the cheat");
    }

    #[test]
    fn a_hold_that_fails_after_landing_is_put_back_too_and_to_the_value_before_the_cheat() {
        let mut s = Steps::new();
        // Changed earlier in the session: the cheat's "before" is this, not
        // the session's first original.
        s.memory[8] = 0x77;
        let start = s.memory.clone();
        s.land_then_fail_at = Some(12);
        let r = run_cheat(&mut s, "c", 4, &three(), true, "apply").unwrap();
        assert_eq!(r.json["put_back"], true, "{}", r.text);
        // The failed change first (its first write landed), then 8, then 4.
        assert_eq!(
            s.log,
            [
                "apply 4",
                "apply 8",
                "apply 12",
                "take-back 12",
                "release 8",
                "take-back 8",
                "release 4",
                "take-back 4"
            ]
        );
        assert!(s.held.is_empty());
        assert_eq!(s.memory, start);
    }

    #[test]
    fn after_a_stop_nothing_more_is_written_and_the_reply_says_where_the_changes_stay() {
        let mut s = Steps::new();
        s.stop_at = Some(8);
        let r = run_cheat(&mut s, "c", 4, &three(), false, "apply").unwrap();
        assert_eq!(r.json["written"], false);
        assert_eq!(r.json["put_back"], false);
        assert_eq!(s.log, ["apply 4", "apply 8"], "nothing after the stop");
        assert!(
            r.text.contains("scratch copy, until it closes"),
            "{}",
            r.text
        );
        assert!(!r.text.contains("Stop puts back"), "{}", r.text);
    }

    #[test]
    fn every_change_is_checked_before_any_is_written() {
        let d = tempfile::tempdir().unwrap();
        let w = Workshop {
            profile_id: "nintendo-64-parallel-n64",
            order: Order::Big,
            order_known: true,
            ..with_store(d.path())
        };
        let mut c = SavedCheat {
            id: SavedCheat::new_id().unwrap(),
            name: "two".into(),
            description: String::new(),
            stage: Stage::Imported,
            evidence: String::new(),
            profile: "nintendo-64-parallel-n64".into(),
            region: String::new(),
            address: 0x33_B21D,
            ty: "u8".into(),
            value: 99,
            kind: KIND_SET_ONCE.into(),
            enabled: false,
            core_sha256: String::new(),
            saved_at: 0,
            carried: None,
            also_verified: Vec::new(),
            more: vec![cheat_store::Op {
                address: 0x33_B218,
                ty: "u16be".into(),
                value: 50,
            }],
        };
        assert_eq!(w.plan_cheat(&c, "apply").unwrap().len(), 2);
        // Each bad second change refuses the whole cheat before any write.
        for (address, ty, why) in [
            (0x33_B219, "u16be", "aligned"),
            (0x33_B218, "u32be", "wider"),
            (0x33_B218, "u16le", "byte order"),
            (0x80_0000, "u8", "may be changed"),
        ] {
            c.more[0].address = address;
            c.more[0].ty = ty.into();
            let Err(r) = w.plan_cheat(&c, "apply") else {
                panic!("{address:#x} {ty}")
            };
            let r = r.unwrap();
            assert_eq!(r.json["written"], false);
            assert!(r.text.contains(why), "{why}: {}", r.text);
        }
        // Unknown byte order: nothing wider than a byte.
        let w = Workshop {
            order_known: false,
            ..w
        };
        c.more[0] = cheat_store::Op {
            address: 0x33_B218,
            ty: "u16be".into(),
            value: 50,
        };
        assert!(w.plan_cheat(&c, "apply").is_err());
        assert!(w.typed(50, 2).is_none() && w.typed(50, 1).is_some());
    }

    #[test]
    fn typed_console_addresses_reach_the_same_offset_and_replies_name_both() {
        let w = Workshop {
            profile_id: "nintendo-64-parallel-n64",
            ..idle()
        };
        for typed in [0x8033_B21D, 0xA033_B21D, 0x33_B21D] {
            match w.translated(Command::SetValue {
                address: typed,
                value: 99,
                width: 1,
            }) {
                Command::SetValue { address, .. } => assert_eq!(address, 0x33_B21D),
                other => panic!("{other:?}"),
            }
        }
        match w.translated(Command::Unfreeze { address: None }) {
            Command::Unfreeze { address } => assert_eq!(address, None),
            other => panic!("{other:?}"),
        }
        let p = "nintendo-64-parallel-n64";
        assert_eq!(
            relabel(
                "Set 0x33b21d to 99 (it was 4); 0x33b21d0 and x0x33b21d stay.",
                p,
                &[0x33_B21D]
            ),
            "Set 0x33b21d (GameShark 8033B21D) to 99 (it was 4); 0x33b21d0 and x0x33b21d stay."
        );
        assert_eq!(
            relabel("0x33b21d (GameShark 8033B21D)", p, &[0x33_B21D, 0x33_B21D]),
            "0x33b21d (GameShark 8033B21D)",
            "never twice"
        );
        assert_eq!(relabel("0x85cc", "spectrum-48k-fuse", &[0x85cc]), "0x85cc");
    }

    fn cheat_for(name: &str, kind: &str) -> SavedCheat {
        SavedCheat {
            id: SavedCheat::new_id().unwrap(),
            name: name.into(),
            description: String::new(),
            stage: Stage::BehaviourVerified,
            evidence: "seen elsewhere".into(),
            profile: "spectrum-48k-fuse".into(),
            region: "RAM 0x8000-0xbfff".into(),
            address: 0x85cc,
            ty: "u8".into(),
            value: 6,
            kind: kind.into(),
            enabled: false,
            core_sha256: String::new(),
            saved_at: 1,
            carried: None,
            also_verified: Vec::new(),
            more: Vec::new(),
        }
    }

    static RA_TARGET: std::sync::Mutex<Option<RetroArchTarget>> = std::sync::Mutex::new(None);

    fn test_retroarch(_: &'static native_export::ExportRule) -> Result<RetroArchTarget, String> {
        RA_TARGET
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| "none".to_string())
    }

    /// W8 (owner 2026-11-28): the RetroArch file for a Game Boy game holds
    /// only verified freezes, says why set-once cheats are not in it, is
    /// written turned off through the installer, and never replaces a file.
    #[test]
    fn a_retroarch_cheat_file_holds_verified_game_boy_freezes_only_and_is_never_replaced() {
        let d = tempfile::tempdir().unwrap();
        // A Spectrum session is refused.
        let mut spectrum = with_store(d.path());
        let r = spectrum.retroarch_cht(ChtStep::Plan).unwrap();
        assert!(
            r.json["refused"]
                .as_str()
                .unwrap()
                .contains("original Game Boy"),
            "{r:?}"
        );

        let content = d.path().join("game/THE HUMANS.gb");
        let mut rom = vec![0u8; 0x8000];
        rom[0x104..0x134].copy_from_slice(&crate::cheat_finder::profiles::GAME_BOY_HEADER_LOGO);
        std::fs::write(&content, &rom).unwrap();
        let core = d.path().join("gambatte_libretro.so");
        std::fs::write(&core, b"a stand-in core").unwrap();
        let core_sha = native_export::sha_hex(b"a stand-in core");
        let root = d.path().join("ra-cheats");
        std::fs::create_dir_all(&root).unwrap();
        *RA_TARGET.lock().unwrap() = Some(RetroArchTarget {
            rule: native_export::rule_for(native_export::GAME_BOY_PROFILE).unwrap(),
            cheat_root: root.clone(),
            core_file: Some(core),
            cores: Vec::new(),
            applies_on_load: None,
        });
        let mut w = Workshop {
            profile_id: native_export::GAME_BOY_PROFILE,
            content,
            retroarch: test_retroarch,
            ..with_store(d.path())
        };
        let (store, key) = w.store().unwrap();
        for (name, kind) in [
            ("More level time", KIND_SET_ONCE),
            ("Level time held", KIND_FREEZE),
        ] {
            let mut c = cheat_for(name, kind);
            c.profile = native_export::GAME_BOY_PROFILE.into();
            c.address = 0xcfe1;
            c.value = 2;
            c.core_sha256 = core_sha.clone();
            store.add(&key, c).unwrap();
        }
        let before = std::fs::read(
            d.path()
                .join("data/cheat-workshop/games")
                .join(format!("{}.json", key.sha_hex())),
        )
        .unwrap();
        // The plan writes nothing and says why the set-once cheat stays out.
        let r = w.retroarch_cht(ChtStep::Plan).unwrap();
        assert_eq!(r.json["written"], false);
        assert_eq!(r.json["file"], "absent");
        assert_eq!(r.json["included"].as_array().unwrap().len(), 1);
        assert_eq!(r.json["left_out"][0]["name"], "More level time");
        assert!(r.text.contains("every frame"), "{}", r.text);
        let dest = root.join("Gambatte/THE HUMANS.cht");
        assert!(!dest.exists());
        // Written: turned off, through the installer, with a kept copy.
        let r = w.retroarch_cht(ChtStep::Write).unwrap();
        assert_eq!(r.json["written"], true, "{r:?}");
        let text = std::fs::read_to_string(&dest).unwrap();
        assert!(
            text.contains("cheat0_desc = \"Level time held\"")
                && text.contains("cheat0_address = \"4065\"")
        );
        assert!(!text.contains("\"true\""));
        assert!(text.starts_with("cheats = 1\n"));
        assert_eq!(
            std::fs::read_to_string(r.json["copy"].as_str().unwrap()).unwrap(),
            text
        );
        assert!(r.json["journal"].as_str().is_some());
        assert!(
            r.text.contains("emuwiz-cli retroarch-cheat-rollback")
                && r.text.contains(r.json["journal"].as_str().unwrap())
                && r.text.contains("stays on next time")
                && r.text.contains("refuses and changes nothing")
                && r.text.contains("History & Undo"),
            "{}",
            r.text
        );
        // Again: already there, nothing written.
        let r = w.retroarch_cht(ChtStep::Write).unwrap();
        assert_eq!(r.json["written"], false);
        assert_eq!(r.json["file"], "same");
        // A file that cannot be read with certainty: never replaced.
        std::fs::write(&dest, "cheats = 2\n").unwrap();
        let r = w.retroarch_cht(ChtStep::Write).unwrap();
        assert_eq!(r.json["written"], false);
        assert_eq!(r.json["file"], "unreadable");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "cheats = 2\n");
        // W8.1: another readable file (RetroArch's layout, a cheat of the
        // person's own, on): `write` never touches it.
        let own = "cheat0_address = \"16\"\ncheat0_cheat_type = \"1\"\n\
                   cheat0_desc = \"Mine\"\ncheat0_enable = \"true\"\ncheat0_handler = \"1\"\n\
                   cheat0_memory_search_size = \"3\"\ncheat0_repeat_add_to_address = \"1\"\n\
                   cheat0_repeat_count = \"1\"\ncheat0_value = \"9\"\ncheats = \"1\"\n";
        std::fs::write(&dest, own).unwrap();
        let r = w.retroarch_cht(ChtStep::Write).unwrap();
        assert!(
            r.json["refused"]
                .as_str()
                .unwrap()
                .contains("never replaced")
        );
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), own);
        // The plan shows both sides and the fingerprints.
        let r = w.retroarch_cht(ChtStep::Plan).unwrap();
        assert_eq!(r.json["file"], "update");
        assert_eq!(r.json["kept"], json!([{"name": "Mine", "on": true}]));
        assert_eq!(r.json["additions"][0]["name"], "Level time held");
        let step = |r: &Reply| {
            let print = |k: &str| {
                crate::cheat_finder::script::parse_fingerprint(r.json[k].as_str().unwrap()).unwrap()
            };
            ChtStep::Update {
                file: print("file_sha256"),
                result: print("result_sha256"),
            }
        };
        let previewed = step(&r);
        // The file changes after the preview: refused, left alone.
        let edited = own.replace("\"true\"", "\"false\"");
        std::fs::write(&dest, &edited).unwrap();
        let no = w.retroarch_cht(previewed).unwrap();
        assert!(
            no.json["refused"]
                .as_str()
                .unwrap()
                .contains("changed after the preview"),
            "{no:?}"
        );
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), edited);
        // The saved cheats were only read.
        let after = std::fs::read(
            d.path()
                .join("data/cheat-workshop/games")
                .join(format!("{}.json", key.sha_hex())),
        )
        .unwrap();
        assert_eq!(before, after);
        // RetroArch is running: shown in the plan, refused, nothing staged.
        std::fs::write(&dest, own).unwrap();
        w.retroarch_idle = |_| Err(super::super::running_guard::RUNNING.into());
        let shown = w.retroarch_cht(ChtStep::Plan).unwrap();
        assert_eq!(shown.json["retroarch_closed"], false);
        assert!(shown.text.contains("cannot be written now"), "{shown:?}");
        let copies = || {
            std::fs::read_dir(d.path().join("data/cheat-exports/retroarch"))
                .unwrap()
                .count()
        };
        let before = copies();
        let no = w.retroarch_cht(previewed).unwrap();
        assert!(
            no.json["refused"]
                .as_str()
                .unwrap()
                .contains("Close RetroArch"),
            "{no:?}"
        );
        assert_eq!(copies(), before);
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), own);
        w.retroarch_idle = |_| Ok(());
        // The saved cheats change after the preview: refused too.
        std::fs::write(&dest, own).unwrap();
        let mut extra = cheat_for("Tribesmen held", KIND_FREEZE);
        extra.profile = native_export::GAME_BOY_PROFILE.into();
        extra.address = 0xc100;
        extra.value = 9;
        extra.core_sha256 = core_sha.clone();
        store.add(&key, extra).unwrap();
        let no = w.retroarch_cht(previewed).unwrap();
        assert!(
            no.json["refused"]
                .as_str()
                .unwrap()
                .contains("saved cheats changed"),
            "{no:?}"
        );
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), own);
        // Previewed again and confirmed: added off, the old one kept on.
        let r = w.retroarch_cht(ChtStep::Plan).unwrap();
        let r = w.retroarch_cht(step(&r)).unwrap();
        assert_eq!(r.json["written"], true, "{r:?}");
        let now = std::fs::read_to_string(&dest).unwrap();
        assert!(now.starts_with(&own.replace("cheats = \"1\"", "cheats = \"3\"")));
        assert_eq!(now.matches("_enable = \"true\"").count(), 1);
        assert!(now.contains(
            "cheat2_desc = \"Tribesmen held\"\ncheat2_code = \"\"\ncheat2_enable = \"false\""
        ));
        let backups: Vec<_> = std::fs::read_dir(d.path().join("data/cheat-install-backups"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read_to_string(backups[0].path()).unwrap(), own);
        // Undo through the same records History shows.
        let data = d.path().join("data");
        let (records, _) = super::super::native_undo::records(&data);
        let run = records
            .iter()
            .find(|r| r.update)
            .map(|r| r.run_id.clone())
            .unwrap();
        super::super::native_undo::undo(&data, &run, &root, &|_| Ok(())).unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), own);
        *RA_TARGET.lock().unwrap() = None;
    }

    fn stages(w: &mut Workshop) -> Vec<(String, u64, bool)> {
        let r = w.saved().unwrap();
        r.json["cheats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["name"].as_str().unwrap().to_string(),
                    c["stage"].as_u64().unwrap(),
                    c["imported"] == true,
                )
            })
            .collect()
    }

    #[test]
    fn imported_cheats_stay_candidates_until_a_yes_here_under_the_usual_rules() {
        let d = tempfile::tempdir().unwrap();
        // Made elsewhere: another store, the same game; exported.
        let mut home = with_store(&d.path().join("home"));
        let set = cheat_for("Six lives", KIND_SET_ONCE);
        let mut freeze = cheat_for("Infinite lives", KIND_FREEZE);
        freeze.address = 0x85cd;
        let (store, key) = home.store().unwrap();
        store.add(&key, set.clone()).unwrap();
        store.add(&key, freeze.clone()).unwrap();
        let file = d.path().join("export.json");
        let r = home.export(None, &file).unwrap();
        assert_eq!(r.json["exported"], 2);
        let again = home.export(None, &file).unwrap();
        assert!(
            again.json["refused"]
                .as_str()
                .unwrap()
                .contains("already exists")
        );
        // Never beside the played game; a name alone goes to the export
        // folder; an unreadable library list refuses (shared core rule).
        let beside = home.content.with_file_name("cheats.json");
        let r = home.export(None, &beside).unwrap();
        assert!(
            r.json["refused"].as_str().unwrap().contains("game library"),
            "{r:?}"
        );
        assert!(!beside.exists());
        let r = home.export(Some(nr(1)), Path::new("one.json")).unwrap();
        assert_eq!(r.json["exported"], 1, "{r:?}");
        assert!(d.path().join("home/data/cheat-exports/one.json").exists());
        fn unreadable() -> Result<Vec<PathBuf>, String> {
            Err("your game folders could not be read (test)".into())
        }
        home.library_roots = unreadable;
        let r = home.export(None, &d.path().join("x.json")).unwrap();
        assert!(
            r.json["refused"]
                .as_str()
                .unwrap()
                .contains("cannot be checked"),
            "{r:?}"
        );
        assert!(!d.path().join("x.json").exists());
        home.library_roots = no_library;
        // Imported here: candidates, nothing applied, never enabled.
        let mut w = with_store(&d.path().join("away"));
        let r = w.import(&file).unwrap();
        assert!(r.text.contains("nothing was applied"), "{}", r.text);
        assert_eq!(
            stages(&mut w),
            vec![
                ("Six lives".to_string(), 1, true),
                ("Infinite lives".to_string(), 1, true)
            ]
        );
        assert!(w.frozen.is_empty() && w.last_set.is_empty() && w.originals.is_empty());
        // Tried (as apply does after its protected write): No and Not sure
        // leave it a candidate.
        w.last_set.insert(0x85cc, Value::U8(6));
        w.last_kind.insert(0x85cc, KIND_SET_ONCE);
        w.trying.insert(0x85cc, set.id.clone());
        for s in [Seen::No, Seen::Unsure] {
            w.record_seen(0x85cc, s).unwrap();
            assert_eq!(stages(&mut w)[0].1, 1);
        }
        // The value there changed by hand since: Yes does not verify it.
        w.last_set.insert(0x85cc, Value::U8(9));
        let r = w.record_seen(0x85cc, Seen::Yes).unwrap();
        assert!(r.json.get("refused").is_some());
        assert_eq!(stages(&mut w)[0].1, 1);
        // Tried again with its own value: Yes verifies it.
        w.last_set.insert(0x85cc, Value::U8(6));
        w.trying.insert(0x85cc, set.id.clone());
        let r = w.record_seen(0x85cc, Seen::Yes).unwrap();
        assert_eq!(r.json["verified"], true, "{}", r.text);
        assert_eq!(stages(&mut w)[0], ("Six lives".to_string(), 3, false));
        // A freeze: Yes is refused until the game changed it and the freeze
        // put it back; then it verifies.
        w.last_set.insert(0x85cd, Value::U8(6));
        w.last_kind.insert(0x85cd, KIND_FREEZE);
        w.put_back.insert(0x85cd, 0);
        w.trying.insert(0x85cd, freeze.id.clone());
        let r = w.record_seen(0x85cd, Seen::Yes).unwrap();
        assert!(r.json["refused"].as_str().unwrap().contains("not tried"));
        assert_eq!(stages(&mut w)[1].1, 1);
        w.put_back.insert(0x85cd, 2);
        let r = w.record_seen(0x85cd, Seen::Yes).unwrap();
        assert_eq!(r.json["verified"], true, "{}", r.text);
        assert!(r.text.contains("stayed fixed"));
        let (store, key) = w.store().unwrap();
        let got = store.list(&key).unwrap();
        assert!(
            got[1].evidence.contains("put it back 2 times"),
            "{}",
            got[1].evidence
        );
        assert!(got.iter().all(|c| !c.enabled && c.carried.is_some()));
        // Rename keeps id, stage and evidence; delete removes one.
        let before = got[1].clone();
        w.rename(nr(2), Name::new("Lives held").unwrap()).unwrap();
        let after = store.list(&key).unwrap()[1].clone();
        assert_eq!(
            after,
            SavedCheat {
                name: "Lives held".into(),
                description: String::new(),
                ..before
            }
        );
        w.delete(nr(1)).unwrap();
        assert_eq!(stages(&mut w), vec![("Lives held".to_string(), 3, false)]);
        assert!(w.delete(nr(5)).unwrap().json.get("refused").is_some());
    }

    #[test]
    fn saved_cheats_say_which_are_offered_for_the_running_core_and_keep_their_identity() {
        let d = tempfile::tempdir().unwrap();
        let mut w = with_store(d.path());
        let here = "5d07fc75358a76be".repeat(4);
        w.running_core = Some(here.clone());
        let (store, key) = w.store().unwrap();
        for (name, core) in [
            ("Same", here.clone()),
            ("Other", "ab".repeat(32)),
            ("None", String::new()),
        ] {
            let mut c = cheat_for(name, KIND_SET_ONCE);
            c.core_sha256 = core;
            store.add(&key, c).unwrap();
        }
        let file = std::fs::read(
            d.path()
                .join("data/cheat-workshop/games")
                .join(format!("{}.json", key.sha_hex())),
        )
        .unwrap();
        let r = w.saved().unwrap();
        let offered: Vec<bool> = r.json["cheats"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["offered"] == true)
            .collect();
        assert_eq!(offered, vec![true, false, false]);
        assert!(r.text.contains(cheat_store::NOT_OFFERED), "{}", r.text);
        let cheats = store.list(&key).unwrap();
        assert!(w.offered(&cheats[0]) && !w.offered(&cheats[1]) && !w.offered(&cheats[2]));
        // An unknown running core offers nothing.
        w.running_core = None;
        assert!(!w.offered(&cheats[0]));
        // Listing never rewrites what was recorded.
        let again = std::fs::read(
            d.path()
                .join("data/cheat-workshop/games")
                .join(format!("{}.json", key.sha_hex())),
        )
        .unwrap();
        assert_eq!(file, again);
        assert_eq!(cheats[2].core_sha256, "");
    }

    #[test]
    fn a_number_shown_before_another_window_changed_the_list_never_means_another_cheat() {
        let d = tempfile::tempdir().unwrap();
        let mut w = with_store(d.path());
        let mut other = with_store(d.path());
        let core = "ab".repeat(32);
        w.running_core = Some(core.clone());
        let (store, key) = w.store().unwrap();
        for (i, name) in ["A", "B", "C"].into_iter().enumerate() {
            let mut c = cheat_for(name, KIND_SET_ONCE);
            c.core_sha256 = core.clone();
            c.address = 0x9000 + i as u32;
            store.add(&key, c).unwrap();
        }
        // This window shows A, B, C; the other deletes A, then B.
        assert!(w.saved().unwrap().text.contains("2. B"));
        other.saved().unwrap();
        other.delete(nr(1)).unwrap();
        let left = || {
            store
                .list(&key)
                .unwrap()
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(left(), ["B", "C"]);
        // 2 still means B, 1 is gone.
        let gone = w.delete(nr(1)).unwrap();
        assert!(gone.json["refused"].is_string(), "{}", gone.text);
        assert_eq!(left(), ["B", "C"]);
        w.rename(nr(2), Name::new("B again").unwrap()).unwrap();
        assert_eq!(left(), ["B again", "C"]);
        assert_eq!(w.pick(nr(2), true).unwrap().json["picked"], true);
        let picked = store
            .list(&key)
            .unwrap()
            .into_iter()
            .find(|c| w.picked.contains(&c.id));
        assert_eq!(picked.unwrap().name, "B again");
        let one = w.export(Some(nr(3)), &d.path().join("c.json")).unwrap();
        assert_eq!(one.json["exported"], 1, "{}", one.text);
        assert!(
            std::fs::read_to_string(d.path().join("c.json"))
                .unwrap()
                .contains("\"C\"")
        );
        w.delete(nr(2)).unwrap();
        assert_eq!(left(), ["C"]);
        // Gone now: never the cheat that took its place.
        for r in [
            w.delete(nr(2)).unwrap(),
            w.rename(nr(2), Name::new("X").unwrap()).unwrap(),
            w.pick(nr(2), true).unwrap(),
            w.export(Some(nr(2)), &d.path().join("x.json")).unwrap(),
        ] {
            assert!(r.json["refused"].is_string(), "{}", r.text);
            assert!(r.json["gone"] == true, "{}", r.text);
        }
        assert_eq!(left(), ["C"]);
        assert!(!d.path().join("x.json").exists());
        // Shown again, 1 is C.
        w.saved().unwrap();
        w.delete(nr(1)).unwrap();
        assert!(left().is_empty());
    }

    #[test]
    fn play_choices_are_session_only_and_offered_cheats_only_and_reverify_records_one_cheat() {
        let d = tempfile::tempdir().unwrap();
        let mut w = with_store(d.path());
        let old = "5d".repeat(32);
        let new = "ab".repeat(32);
        w.running_core = Some(new.clone());
        let (store, key) = w.store().unwrap();
        let mut here = cheat_for("Here", KIND_SET_ONCE);
        here.core_sha256 = new.clone();
        let mut older = cheat_for("Older", KIND_SET_ONCE);
        older.core_sha256 = old.clone();
        older.address = 0x85cd;
        let mut freeze = cheat_for("Hold", KIND_FREEZE);
        freeze.core_sha256 = old.clone();
        freeze.address = 0x85ce;
        let mut other_machine = cheat_for("128K", KIND_SET_ONCE);
        other_machine.core_sha256 = new.clone();
        other_machine.profile = "spectrum-128k-fuse".into();
        other_machine.address = 0x85d0;
        for c in [&here, &older, &freeze, &other_machine] {
            store.add(&key, (*c).clone()).unwrap();
        }
        // Choosing: only verified, this machine, offered for this core.
        assert_eq!(w.pick(nr(1), true).unwrap().json["picked"], true);
        for (n, why) in [(2, "different emulator"), (4, "another machine")] {
            let r = w.pick(nr(n), true).unwrap();
            assert!(
                r.json["refused"].as_str().unwrap().contains(why),
                "{n}: {r:?}"
            );
        }
        let r = w.saved().unwrap();
        let rows = r.json["cheats"].as_array().unwrap();
        let flag = |k: &str| rows.iter().map(|c| c[k] == true).collect::<Vec<_>>();
        assert_eq!(flag("picked"), vec![true, false, false, false]);
        assert_eq!(flag("playable"), vec![true, false, false, false]);
        assert_eq!(flag("reverify"), vec![false, true, true, false]);
        assert!(r.text.contains("[chosen] 1. Here"), "{}", r.text);
        w.pick(nr(1), false).unwrap();
        assert!(w.picked.is_empty());
        // Session only: nothing about choices or consent is stored.
        let file = d
            .path()
            .join("data/cheat-workshop/games")
            .join(format!("{}.json", key.sha_hex()));
        let bytes = std::fs::read(&file).unwrap();
        w.pick(nr(1), true).unwrap();
        w.allow_freezes().unwrap();
        assert!(w.freeze_consent);
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert!(!with_store(d.path()).freeze_consent && with_store(d.path()).picked.is_empty());
        // Re-verify "Older" (set-once): No leaves it; Yes records this core
        // for that cheat only, keeping its own record and evidence.
        w.last_set.insert(0x85cd, Value::U8(6));
        w.last_kind.insert(0x85cd, KIND_SET_ONCE);
        w.trying.insert(0x85cd, older.id.clone());
        w.reverifying.insert(older.id.clone());
        w.record_seen(0x85cd, Seen::No).unwrap();
        assert!(store.list(&key).unwrap()[1].also_verified.is_empty());
        let r = w.record_seen(0x85cd, Seen::Yes).unwrap();
        assert_eq!(r.json["reverified"], true, "{}", r.text);
        let list = store.list(&key).unwrap();
        assert_eq!(list[1].core_sha256, old);
        assert_eq!(list[1].evidence, older.evidence);
        assert_eq!(list[1].stage, Stage::BehaviourVerified);
        assert!(
            list[1].also_verified[0]
                .evidence
                .contains("Re-verified here on core abababababab")
        );
        assert!(w.offered(&list[1]) && w.playable(&list[1]).is_ok());
        // Never blanket: the freeze recorded with the same old core is
        // still not offered.
        assert!(!w.offered(&list[2]));
        // A freeze re-verify needs the game to have changed it and the
        // freeze to have put it back.
        w.last_set.insert(0x85ce, Value::U8(6));
        w.last_kind.insert(0x85ce, KIND_FREEZE);
        w.put_back.insert(0x85ce, 0);
        w.trying.insert(0x85ce, freeze.id.clone());
        w.reverifying.insert(freeze.id.clone());
        let r = w.record_seen(0x85ce, Seen::Yes).unwrap();
        assert!(
            r.json["refused"].as_str().unwrap().contains("not tried"),
            "{r:?}"
        );
        assert!(store.list(&key).unwrap()[2].also_verified.is_empty());
        w.put_back.insert(0x85ce, 3);
        let r = w.record_seen(0x85ce, Seen::Yes).unwrap();
        assert_eq!(r.json["reverified"], true, "{}", r.text);
        assert!(
            store.list(&key).unwrap()[2].also_verified[0]
                .evidence
                .contains("put it back 3")
        );
        // An unknown running core: nothing offered, nothing to re-verify.
        w.running_core = None;
        let list = store.list(&key).unwrap();
        assert!(w.pick(nr(1), true).unwrap().json.get("refused").is_some());
        assert!(w.may_reverify(&list[1]).is_err());
    }

    #[test]
    fn an_imported_cheat_for_another_core_is_verified_here_only_by_a_yes_and_for_itself_only() {
        let d = tempfile::tempdir().unwrap();
        let old = "5d".repeat(32);
        let new = "ab".repeat(32);
        // Made elsewhere on another core build, exported.
        let mut home = with_store(&d.path().join("home"));
        let (store, key) = home.store().unwrap();
        let mut hold = cheat_for("Hold", KIND_FREEZE);
        hold.core_sha256 = old.clone();
        let mut set = cheat_for("Set", KIND_SET_ONCE);
        set.core_sha256 = old.clone();
        set.address = 0x85cd;
        store.add(&key, hold.clone()).unwrap();
        store.add(&key, set.clone()).unwrap();
        let file = d.path().join("x.json");
        home.export(None, &file).unwrap();
        // Imported here, where another core runs.
        let mut w = with_store(&d.path().join("away"));
        w.running_core = Some(new.clone());
        w.import(&file).unwrap();
        let (store, key) = w.store().unwrap();
        let before = store.list(&key).unwrap();
        let r = w.saved().unwrap();
        let rows = r.json["cheats"].as_array().unwrap();
        assert!(
            rows.iter()
                .all(|c| c["imported"] == true && c["offered"] == false)
        );
        assert!(
            rows.iter()
                .all(|c| c["reverify"] == true && c["playable"] == false)
        );
        // Managed play stays closed until verified here.
        assert!(w.pick(nr(1), true).unwrap().json.get("refused").is_some());
        // The freeze: Yes is refused until the game changed it and the
        // freeze put it back.
        w.last_set.insert(0x85cc, Value::U8(6));
        w.last_kind.insert(0x85cc, KIND_FREEZE);
        w.put_back.insert(0x85cc, 0);
        w.trying.insert(0x85cc, hold.id.clone());
        w.reverifying.insert(hold.id.clone());
        let r = w.record_seen(0x85cc, Seen::Yes).unwrap();
        assert!(
            r.json["refused"].as_str().unwrap().contains("not tried"),
            "{r:?}"
        );
        assert_eq!(store.list(&key).unwrap(), before);
        w.put_back.insert(0x85cc, 2);
        let r = w.record_seen(0x85cc, Seen::Yes).unwrap();
        assert_eq!(r.json["reverified"], true, "{}", r.text);
        assert!(r.text.contains("Verified imported"), "{}", r.text);
        let after = store.list(&key).unwrap();
        assert_eq!(after[0].stage, Stage::BehaviourVerified);
        assert!(
            after[0]
                .evidence
                .starts_with("Imported; verified here on core abababababab")
        );
        assert_eq!(
            after[0].carried, before[0].carried,
            "the file's claim is kept"
        );
        assert_eq!(after[0].core_sha256, old);
        assert!(w.playable(&after[0]).is_ok());
        // The other imported cheat: still a candidate, still not offered.
        assert_eq!(after[1], before[1]);
        assert!(w.playable(&after[1]).is_err());
    }
}
