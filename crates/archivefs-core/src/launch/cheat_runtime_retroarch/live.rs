//! Cheats switched on and off, or used once, while a Play with cheats game
//! is running (owner 2026-12-13, EXCALIBUR). No restart, and no write of
//! EmuWiz's own: RetroArch holds or lets go of entries of the launch's own
//! cheat file, through its own cheat commands.
//!
//! Measured with RetroArch 1.21.0 (ledger `2026-12-13-excalibur-classic`):
//! - it takes ONE cheat command per frame, and the same command again only
//!   after a frame without it; commands sent together are lost. Two
//!   `GET_STATUS` round trips after each command gave 60 of 60 right, one
//!   gave 30 of 60 ([`Switches`] waits for the log line and then both);
//! - it logs every switch it really made, `Cheat: #0 [on]: name` (the words
//!   are translated, the shape is not), also while paused. While its own
//!   menu is open it takes no cheat command and logs nothing;
//! - an entry switched on while paused is applied when the game goes on.
//!
//! So a cheat is shown as on only when RetroArch logged the switch AND the
//! running game's memory holds the value; off when RetroArch logged that.
//! A one-time cheat is an entry switched on, seen in memory, and switched
//! off again (a few frames). Only `GET_STATUS`, one-byte memory reads and
//! the three cheat commands are ever sent (CHRONOS: nothing that writes
//! files), and every such launch has taken the pre-cheat backup.
//!
//! Limit: a cheat the person switches in RetroArch's own menu is not seen
//! until it is next switched here.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::gb_bank1::{Conn, Link, ask};
use crate::cheat_finder::core_ram::{self, RamRead, RamReply, parse_ram};
use crate::cheat_finder::native_export::ChtWrite;
use crate::cheat_finder::retroarch_stdin::protocol::{
    ContentStatus, MemoryReply, Status, parse_memory, parse_status,
};
use crate::patch_manager::parse_cht_bytes;
use crate::sram_provenance::CheatsUsed;

/// How long RetroArch may take to log a switch.
const ACK_WAIT: Duration = Duration::from_millis(800);
/// How long the running (not paused) game may take to hold a value.
const HOLD_WAIT: Duration = Duration::from_secs(2);
/// How often a switch that waits for the game is looked at.
const TICK: Duration = Duration::from_millis(50);
/// How often the connection is drained when there is nothing to do.
const IDLE: Duration = Duration::from_millis(500);

/// Said when RetroArch took no cheat command.
pub const NOT_TAKEN: &str =
    "RetroArch did not take the switch. If its menu is open, close it and try again.";
/// Said when the entry went on but the game's memory never held the value.
pub const NOT_HELD: &str = "The game did not keep the value, so the cheat was switched off again.";
/// Said when another game was loaded inside RetroArch.
pub const OTHER_GAME: &str =
    "Another game is running in RetroArch now, so these cheats cannot be switched.";

/// One of the person's saved cheats in the launch's cheat file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveCheat {
    /// Its id in the person's cheat library.
    pub id: String,
    pub name: String,
    /// Used once on request, never held.
    pub once: bool,
    /// Already on when the game starts.
    pub start_on: bool,
    pub profile: String,
    /// Its entries in the cheat file.
    pub writes: Vec<ChtWrite>,
    /// What the game's memory holds while it is on: (machine address, byte).
    pub bytes: Vec<(u32, u8)>,
}

/// What a page shows for one cheat.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveState {
    pub id: String,
    pub name: String,
    pub once: bool,
    pub on: bool,
    /// Asked for and not confirmed yet (also while the game is paused).
    pub changing: bool,
    /// Why the last request did not work, in one plain sentence.
    pub problem: Option<String>,
    /// How often a one-time cheat was used in this session.
    pub used: u32,
    /// The connection to the game was lost, so nobody knows whether it is
    /// on. Never shown as off.
    pub unknown: bool,
}

/// What a person can ask for; the number is the cheat's place in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveRequest {
    On(usize),
    Off(usize),
    Once(usize),
}

#[derive(Debug, Default)]
struct Shared {
    cheats: Vec<LiveState>,
    ended: bool,
}

/// The page's side: reads the state, sends requests, never waits.
#[derive(Debug)]
pub struct LiveControls {
    shared: Arc<Mutex<Shared>>,
    requests: Sender<LiveRequest>,
    used: CheatsUsed,
    pub(super) hardcore: bool,
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl LiveControls {
    /// Every cheat's state now. Once the connection has ended each one is
    /// `unknown`.
    pub fn states(&self) -> Vec<LiveState> {
        let shared = lock(&self.shared);
        let mut cheats = shared.cheats.clone();
        if shared.ended {
            for c in &mut cheats {
                c.unknown = true;
                c.changing = false;
                c.problem = None;
            }
        }
        cheats
    }

    /// The launch's cheats when the connection could not be opened: none of
    /// them can be switched, and their state is not known.
    pub(crate) fn lost(cheats: &[LiveCheat], used: CheatsUsed) -> Self {
        let cheats = cheats
            .iter()
            .map(|c| LiveState {
                id: c.id.clone(),
                name: c.name.clone(),
                once: c.once,
                ..LiveState::default()
            })
            .collect();
        Self {
            shared: Arc::new(Mutex::new(Shared {
                cheats,
                ended: true,
            })),
            requests: mpsc::channel().0,
            used,
            hardcore: false,
        }
    }

    /// Whether a cheat was on, or asked for, at any time in this run.
    pub fn used(&self) -> bool {
        self.used.get()
    }

    /// Whether the first cheat switched on will end hardcore achievements:
    /// RetroArch stops them for the session when a cheat is applied, and not
    /// before.
    pub fn ends_hardcore(&self) -> bool {
        self.hardcore && !self.used()
    }

    pub fn request(&self, request: LiveRequest) {
        let (LiveRequest::On(i) | LiveRequest::Off(i) | LiveRequest::Once(i)) = request;
        let mut shared = lock(&self.shared);
        let Some(cheat) = shared.cheats.get_mut(i).filter(|c| !c.changing) else {
            return;
        };
        if !matches!(request, LiveRequest::Off(_)) {
            self.used.set();
        }
        if self.requests.send(request).is_ok() {
            cheat.changing = true;
            cheat.problem = None;
        } else {
            shared.ended = true;
        }
    }
}

/// `Cheat: #1 [on]: name`: the entry and RetroArch's word for its state.
pub(crate) fn parse_switch(line: &str) -> Option<(u32, String)> {
    let rest = &line[line.find(": #")? + 3..];
    let (index, rest) = rest.split_once(" [")?;
    let (word, _) = rest.split_once(']')?;
    Some((index.parse().ok()?, word.to_string()))
}

/// RetroArch's selected cheat entry, moved and switched one command at a
/// time, each confirmed by RetroArch's own log.
#[derive(Debug)]
pub(crate) struct Switches {
    at: u32,
    /// RetroArch's words for off and on; English until learned.
    words: [String; 2],
}

impl Default for Switches {
    fn default() -> Self {
        Switches {
            at: 0,
            words: ["off".into(), "on".into()],
        }
    }
}

impl Switches {
    /// Sends one cheat command; `None` when RetroArch did not take it.
    fn press(
        &mut self,
        link: &mut impl Link,
        command: &str,
    ) -> Result<Option<(u32, String)>, String> {
        // Lines of earlier switches are not this one's.
        while link.switched(Instant::now())?.is_some() {}
        link.send(command)?;
        let taken = link.switched(Instant::now() + ACK_WAIT)?;
        if let Some((index, _)) = &taken {
            self.at = *index;
        }
        // Two frames before the next command, also after a lost one.
        for _ in 0..2 {
            ask(link, "GET_STATUS", parse_status)?;
        }
        Ok(taken)
    }

    /// Switches entry `index`, last known as `was`, to `want`. `Ok(false)`:
    /// RetroArch took no command and the entry is as it was.
    pub(crate) fn set(
        &mut self,
        link: &mut impl Link,
        index: u32,
        was: bool,
        want: bool,
    ) -> Result<bool, String> {
        if was == want {
            return Ok(true);
        }
        for _ in 0..=self.at.abs_diff(index) {
            let command = match self.at.cmp(&index) {
                std::cmp::Ordering::Less => "CHEAT_INDEX_PLUS",
                std::cmp::Ordering::Greater => "CHEAT_INDEX_MINUS",
                std::cmp::Ordering::Equal => break,
            };
            if self.press(link, command)?.is_none() {
                return Ok(false);
            }
        }
        if self.at != index {
            return Err("RetroArch's cheat list is not the one this game was started with".into());
        }
        // Twice only when the entry was not as last known (switched in
        // RetroArch's own menu): the first press then undid that.
        let mut now = was;
        for _ in 0..2 {
            let Some((at, word)) = self.press(link, "CHEAT_TOGGLE")? else {
                return Ok(now == want);
            };
            if at != index {
                return Err("RetroArch switched another cheat".into());
            }
            now = match self.words.iter().position(|w| *w == word) {
                Some(known) => known == 1,
                None => {
                    self.words[usize::from(!now)] = word;
                    !now
                }
            };
            if now == want {
                return Ok(true);
            }
        }
        Err("RetroArch did not say whether the cheat is on".into())
    }
}

/// Finds each cheat's entries in the launch's cheat file, and writes which
/// of them are on when the game starts. Entries in `later` are written off
/// (the Game Boy memory-map check turns them on). Every entry must be one of
/// `cheats`', so nothing unknown can start turned on.
pub(crate) fn arrange(
    text: &str,
    cheats: &[LiveCheat],
    later: &[u32],
) -> Result<(String, Vec<Vec<u32>>), String> {
    let doc = parse_cht_bytes(text.as_bytes())
        .map_err(|e| format!("the launch's cheat file could not be read ({e:?})"))?;
    let mut free: Vec<(u32, ChtWrite)> = Vec::new();
    for e in &doc.entries {
        let one = |key: &str| {
            e.extra_fields
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        let number = |key: &str| one(key).and_then(|v| v.parse::<u32>().ok());
        let write = number("address")
            .zip(number("value"))
            .zip(number("memory_search_size").and_then(|s| u8::try_from(s).ok()))
            .map(|((address, value), size)| ChtWrite {
                address,
                size,
                big_endian: one("big_endian") == Some("true"),
                value,
            })
            .ok_or("an entry of the launch's cheat file is not a plain value")?;
        free.push((e.index, write));
    }
    let mut places = Vec::with_capacity(cheats.len());
    let mut on = Vec::new();
    for c in cheats {
        let mut mine = Vec::with_capacity(c.writes.len());
        for w in &c.writes {
            let at = free.iter().position(|(_, f)| f == w).ok_or_else(|| {
                format!(
                    "\u{201c}{}\u{201d} is not in the launch's cheat file",
                    c.name
                )
            })?;
            mine.push(free.remove(at).0);
        }
        mine.sort_unstable();
        if c.start_on && !c.once {
            on.extend(mine.iter().copied().filter(|i| !later.contains(i)));
        }
        places.push(mine);
    }
    if !free.is_empty() {
        return Err("the launch's cheat file has an entry of no saved cheat".into());
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let key = line.split('=').next().unwrap_or("").trim();
        match key
            .strip_prefix("cheat")
            .and_then(|k| k.strip_suffix("_enable"))
            .and_then(|n| n.parse::<u32>().ok())
        {
            Some(i) => out.push_str(&format!("{key} = \"{}\"\n", on.contains(&i))),
            None => out.push_str(line),
        }
    }
    Ok((out, places))
}

/// The launch's own settings a live session needs. RetroArch's cheat
/// hotkeys are cleared for this launch: pressed by accident (they are plain
/// letters by default) they would switch cheats behind the page's back.
/// None of these is ever written back to the person's settings.
pub(crate) fn settings(contents: &str) -> String {
    let mut own: Vec<(String, &str)> = vec![
        ("stdin_cmd_enable".into(), "true"),
        ("log_verbosity".into(), "true"),
        ("frontend_log_level".into(), "1"),
        ("log_to_file".into(), "false"),
    ];
    for action in ["index_plus", "index_minus", "toggle"] {
        for part in ["", "_btn", "_axis", "_mbtn"] {
            own.push((format!("input_cheat_{action}{part}"), "nul"));
        }
    }
    let mut out: String = contents
        .lines()
        .filter(|l| {
            let key = l.split('=').next().map_or("", str::trim);
            !own.iter().any(|(k, _)| k == key)
        })
        .flat_map(|l| [l, "\n"])
        .collect();
    for (key, value) in own {
        out.push_str(&format!("{key} = \"{value}\"\n"));
    }
    out
}

/// One byte of the running game's memory, read as its machine needs.
fn byte(link: &mut impl Link, profile: &str, address: u32) -> Result<Option<u8>, String> {
    Ok(match core_ram::binding(profile) {
        Some(binding) => {
            let Some(read) = binding
                .wire(u64::from(address))
                .and_then(|at| RamRead::probe(at).ok())
            else {
                return Ok(None);
            };
            match ask(link, read.line().trim_end(), parse_ram)? {
                RamReply::Bytes { offset, bytes } if offset == read.offset() => {
                    bytes.first().copied()
                }
                _ => None,
            }
        }
        None => match ask(
            link,
            &format!("READ_CORE_MEMORY {address:x} 1"),
            parse_memory,
        )? {
            MemoryReply::Bytes { address: at, bytes } if at == address => bytes.first().copied(),
            _ => None,
        },
    })
}

struct Cheat {
    spec: LiveCheat,
    places: Vec<u32>,
    /// RetroArch's last known state of each place.
    held: Vec<bool>,
    /// Never switched in this session, with the reason.
    blocked: Option<String>,
}

/// Switched on, and waiting for the game's memory to hold it.
struct Waiting {
    cheat: usize,
    /// Since when the game has been running without holding the value.
    since: Option<Instant>,
}

pub(crate) struct Worker {
    cheats: Vec<Cheat>,
    switches: Switches,
    game: Option<ContentStatus>,
    waiting: Option<Waiting>,
    shared: Arc<Mutex<Shared>>,
}

impl Worker {
    /// `bank1`: why this session's work RAM bank 1 cheats stay off, if so;
    /// `later` are their places.
    pub(crate) fn new(
        specs: Vec<LiveCheat>,
        places: Vec<Vec<u32>>,
        switches: Switches,
        later: &[u32],
        bank1: Option<&str>,
    ) -> Self {
        let cheats: Vec<Cheat> = specs
            .into_iter()
            .zip(places)
            .map(|(spec, places)| {
                let waits = places.iter().any(|p| later.contains(p));
                let blocked = bank1.filter(|_| waits).map(str::to_string);
                let on = spec.start_on && !spec.once && blocked.is_none();
                Cheat {
                    held: vec![on; places.len()],
                    places,
                    spec,
                    blocked,
                }
            })
            .collect();
        let shared = Shared {
            cheats: cheats
                .iter()
                .map(|c| LiveState {
                    id: c.spec.id.clone(),
                    name: c.spec.name.clone(),
                    once: c.spec.once,
                    on: c.held.iter().any(|h| *h),
                    problem: c.blocked.clone(),
                    ..LiveState::default()
                })
                .collect(),
            ended: false,
        };
        Worker {
            cheats,
            switches,
            game: None,
            waiting: None,
            shared: Arc::new(Mutex::new(shared)),
        }
    }

    fn show(&self, i: usize, change: impl FnOnce(&mut LiveState)) {
        if let Some(state) = lock(&self.shared).cheats.get_mut(i) {
            change(state);
        }
    }

    /// The request is answered: the cheat is on or off, and perhaps why.
    fn answer(&self, i: usize, problem: Option<&str>) {
        let on = self.cheats[i].held.iter().any(|h| *h);
        self.show(i, |s| {
            s.on = on;
            s.changing = false;
            s.problem = problem.map(str::to_string);
        });
    }

    /// Switches every entry of cheat `i`; `Ok(false)`: not all were taken.
    fn switch(&mut self, link: &mut impl Link, i: usize, want: bool) -> Result<bool, String> {
        let cheat = &mut self.cheats[i];
        for (place, held) in cheat.places.iter().zip(&mut cheat.held) {
            if !self.switches.set(link, *place, *held, want)? {
                return Ok(false);
            }
            *held = want;
        }
        Ok(true)
    }

    /// The game this session was started with is the one running.
    /// `Some(paused)`, or `None` for another game or none.
    fn same_game(&mut self, link: &mut impl Link) -> Result<Option<bool>, String> {
        let Status::Content(now) = ask(link, "GET_STATUS", parse_status)? else {
            return Ok(None);
        };
        let first = self.game.get_or_insert_with(|| now.clone());
        Ok((first.system == now.system
            && first.basename == now.basename
            && first.crc32 == now.crc32)
            .then_some(now.paused))
    }

    pub(crate) fn handle(
        &mut self,
        link: &mut impl Link,
        request: LiveRequest,
    ) -> Result<(), String> {
        let (LiveRequest::On(i) | LiveRequest::Off(i) | LiveRequest::Once(i)) = request;
        let Some(cheat) = self.cheats.get(i) else {
            return Ok(());
        };
        if let Some(why) = &cheat.blocked {
            self.answer(i, Some(why));
            return Ok(());
        }
        if self.same_game(link)?.is_none() {
            self.answer(i, Some(OTHER_GAME));
            return Ok(());
        }
        // A one-time cheat is never held, whichever way it is asked for.
        if matches!(request, LiveRequest::Off(_)) {
            let taken = self.switch(link, i, false)?;
            self.answer(i, (!taken).then_some(NOT_TAKEN));
            return Ok(());
        }
        // Two held values for one place would fight, and neither is true.
        let mine = &self.cheats[i].spec.bytes;
        let other = self.cheats.iter().enumerate().find(|(j, c)| {
            *j != i
                && c.held.iter().any(|h| *h)
                && c.spec
                    .bytes
                    .iter()
                    .any(|(a, _)| mine.iter().any(|(b, _)| a == b))
        });
        if let Some((_, other)) = other {
            let why = format!(
                "\u{201c}{}\u{201d} already holds the same value. Switch it off first.",
                other.spec.name
            );
            self.answer(i, Some(&why));
            return Ok(());
        }
        if self.switch(link, i, true)? {
            self.waiting = Some(Waiting {
                cheat: i,
                since: None,
            });
        } else {
            // Never part of a cheat: what went on is switched back.
            self.switch(link, i, false)?;
            self.answer(i, Some(NOT_TAKEN));
        }
        Ok(())
    }

    /// Looks once whether the game holds the waiting cheat's value.
    pub(crate) fn tick(&mut self, link: &mut impl Link) -> Result<(), String> {
        let Some(Waiting { cheat: i, since }) = self.waiting else {
            return Ok(());
        };
        let Some(paused) = self.same_game(link)? else {
            self.waiting = None;
            self.answer(i, Some(OTHER_GAME));
            return Ok(());
        };
        if paused {
            // It is applied when the game goes on.
            self.waiting = Some(Waiting {
                cheat: i,
                since: None,
            });
            return Ok(());
        }
        let mut held = true;
        for k in 0..self.cheats[i].spec.bytes.len() {
            let spec = &self.cheats[i].spec;
            let (address, want) = spec.bytes[k];
            held &= byte(link, &spec.profile, address)? == Some(want);
        }
        let once = self.cheats[i].spec.once;
        // The first look after a pause may come before the game's next
        // frame, so a value is believed from the second look on.
        let Some(start) = since else {
            self.waiting = Some(Waiting {
                cheat: i,
                since: Some(Instant::now()),
            });
            return Ok(());
        };
        if !held && start.elapsed() < HOLD_WAIT {
            return Ok(());
        }
        if held && !once {
            self.waiting = None;
            self.answer(i, None);
            return Ok(());
        }
        // Used once, or never held: off again. Not taken (RetroArch's menu
        // was just opened): tried again at the next look.
        if !self.switch(link, i, false)? {
            self.show(i, |s| {
                s.on = true;
                s.problem = Some(NOT_TAKEN.into());
            });
            return Ok(());
        }
        self.waiting = None;
        if held {
            self.show(i, |s| s.used += 1);
        }
        self.answer(i, (!held).then_some(NOT_HELD));
        Ok(())
    }

    fn run(
        &mut self,
        link: &mut impl Link,
        requests: &Receiver<LiveRequest>,
    ) -> Result<(), String> {
        // The game this session belongs to is the first one that runs.
        while self.same_game(link)?.is_none() {
            std::thread::sleep(Duration::from_millis(300));
        }
        loop {
            if self.waiting.is_some() {
                // One thing at a time: later requests keep "changing".
                self.tick(link)?;
                std::thread::sleep(TICK);
                continue;
            }
            match requests.recv_timeout(IDLE) {
                Ok(request) => self.handle(link, request)?,
                // Nobody can ask any more: the cheats stay as they are.
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
                // Notices that RetroArch has closed.
                Err(RecvTimeoutError::Timeout) => {
                    while link.line(Instant::now())?.is_some() {}
                    while link.switched(Instant::now())?.is_some() {}
                }
            }
        }
    }

    /// Keeps the connection on its own thread until RetroArch closes or the
    /// returned controls are dropped.
    pub(crate) fn start(mut self, mut conn: Conn, used: CheatsUsed) -> LiveControls {
        let (requests, incoming) = mpsc::channel();
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            // Any error means RetroArch no longer answers as expected; the
            // page then shows no switches rather than guessed ones.
            let _ = self.run(&mut conn, &incoming);
            lock(&self.shared).ended = true;
            conn.close();
        });
        LiveControls {
            shared,
            requests,
            used,
            hardcore: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn states(&self) -> Vec<LiveState> {
        lock(&self.shared).cheats.clone()
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
