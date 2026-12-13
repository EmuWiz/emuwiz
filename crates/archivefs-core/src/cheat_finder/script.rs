//! Finder commands, typed at the `finder>` prompt or read from a script
//! file (Tier B: parsing only, nothing is run here).
//!
//! Every command reads memory or moves the game in time (pause, play,
//! single frames). None writes memory, freezes a value, or saves or loads
//! a state: words that ask for that are refused with a plain explanation.
//!
//! Script files hold one command per line; blank lines and text after `#`
//! are ignored.

use std::fmt;

use archivefs_memscan::{ByteOrder, Value, ValueType};

/// Largest `step`: about 2.5 minutes of a 60 Hz game.
pub const MAX_STEP: u32 = 10_000;
/// Default and largest number of candidates `list` shows.
pub const DEFAULT_LIST: usize = 20;
pub const MAX_LIST: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Start {
    Unknown,
    Exact(Value),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Compare {
    Same,
    Changed,
    Increased,
    Decreased,
    IncreasedBy(Value),
    DecreasedBy(Value),
    Exact(Value),
}

/// A SHA-256 as typed in a command.
pub type Fingerprint = [u8; 32];

/// W8: one step of the RetroArch cheat file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChtStep {
    /// The plan only.
    Plan,
    /// Written new, every cheat turned off; never replaces a file.
    Write,
    /// W8.1: add to the file already there, exactly as previewed: the
    /// existing file's SHA-256 and the result's.
    Update {
        file: Fingerprint,
        result: Fingerprint,
    },
}

/// 64 lowercase hex digits.
pub fn parse_fingerprint(h: &str) -> Option<Fingerprint> {
    if h.len() != 64 || !h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

pub fn fingerprint_hex(f: &Fingerprint) -> String {
    f.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// Take the first snapshot and start a search.
    Start {
        ty: ValueType,
        start: Start,
    },
    /// Take a snapshot and keep the candidates that moved this way.
    Compare(Compare),
    /// Byte order for multi-byte values where the profile does not know it.
    Order(ByteOrder),
    Play,
    Pause,
    Step(u32),
    List(usize),
    /// Take back the last answer (one only): the places, and the snapshot
    /// the next answer is compared with, are as they were before it.
    Undo,
    Help,
    Quit,
    // ---- Phase 2 W2: the workshop (Fuse 48K only; every write passes the
    // session binding, the identity pre-check and the read-back). ----
    /// `set <address> <value> [u8|u16|u32]`: one set-once write, paused.
    /// `width` is 1, 2 or 4 bytes.
    SetValue {
        address: u32,
        value: u32,
        width: u8,
    },
    /// `read <address> [u8|u16|u32]`: read the value again (reads only).
    ReadAt {
        address: u32,
        width: u8,
    },
    /// `restore <address>`: write back the value recorded before this
    /// session's first change there.
    RestoreOriginal {
        address: u32,
    },
    /// `undo-write`: write back the value before the last change.
    UndoWrite,
    /// `writes`: what this session changed.
    Writes,
    /// `seen <address> yes|no|unsure`: did the game change?
    Seen {
        address: u32,
        seen: Seen,
    },
    /// `save <address> <name>`: keep the last value set there, only after
    /// `seen <address> yes`.
    Save {
        address: u32,
        name: Name,
    },
    // ---- Phase 2 W3: holding a value (best effort, while the game runs). ----
    /// `freeze <address> <value> [u8|u16|u32]`: hold a place at a value.
    Freeze {
        address: u32,
        value: u32,
        width: u8,
    },
    /// `unfreeze <address>|all`: stop holding (`None`: every place).
    Unfreeze {
        address: Option<u32>,
    },
    // ---- Phase 2 W4: one scratch savestate (§7). ----
    /// `save-state`: save the game's state in this session's scratch slot.
    SaveState,
    /// `restore-state` (or `load-state`): go back to it, confirmed.
    RestoreState,
    /// `saved`: the cheats kept for this game (never applied by themselves).
    Saved,
    /// `apply <n>`: set saved cheat n once, now, through the same checks.
    Apply(Which),
    /// `release <n>`: stop holding every value of saved cheat n, together.
    Release(Which),
    /// `release <n> restore [discard]`: disable saved cheat n and put each
    /// of its places back to its value from before this session's first
    /// change, all or nothing. `discard`: the explicit confirmation needed
    /// where that may discard progress (a one-time cheat, or a value the
    /// game changed since).
    ReleaseRestore {
        which: Which,
        discard: bool,
    },
    // ---- Phase 2 W5: managing saved cheats. ----
    /// `rename <n> <name>`: rename saved cheat n (id, stage, evidence kept).
    Rename {
        which: Which,
        name: Name,
    },
    /// `delete <n>`: delete saved cheat n (journaled).
    Delete(Which),
    /// `export <n>|all <file>`: write saved cheats to a new file.
    Export {
        which: Option<Which>,
        path: PathArg,
    },
    /// `import <file>`: add a file's cheats as "imported, not verified here".
    Import(PathArg),
    /// `code [once|hold] <words> [= <name>]`: a published code (N64
    /// GameShark, DS Action Replay) added as "imported, not verified here";
    /// the words are kept as typed and read in pairs, one pair per code
    /// line. Held (rewritten continuously, as the cartridge does) unless
    /// `once` is given.
    Code {
        code: PathArg,
        name: Option<Name>,
        once: bool,
    },
    /// W8 `retroarch-cht [write | update <file> <result>]`: this game's
    /// verified Game Boy freeze cheats as a RetroArch cheat file.
    RetroArchCht(ChtStep),
    // ---- Phase 2 W6: play with saved cheats (this session only). ----
    /// `pick <n>` / `unpick <n>`: choose verified cheat n for this session.
    Pick {
        which: Which,
        on: bool,
    },
    /// `allow-freezes`: consent, for this session, to holding the chosen
    /// freeze cheats (best effort).
    AllowFreezes,
    /// `apply-picked`: apply the chosen cheats now (game paused).
    ApplyPicked,
    /// `reverify <n>`: try verified cheat n on this (other) emulator
    /// version; only a yes records it, for that cheat only.
    Reverify(Which),
}

impl Command {
    /// For a `start`: the width a workshop change uses with this search
    /// (`u16` for a u16 search, else `u8`); `None` for other commands.
    pub fn search_width(&self) -> Option<&'static str> {
        match self {
            Self::Start {
                ty: ValueType::U16, ..
            } => Some("u16"),
            Self::Start { .. } => Some("u8"),
            _ => None,
        }
    }
}

/// The person's answer to "Did the game change?" (design §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Yes,
    No,
    Unsure,
}

/// The stable id of a saved cheat (32 hex digits), kept by value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheatId([u8; 32]);

impl CheatId {
    pub fn parse(text: &str) -> Option<Self> {
        let b: [u8; 32] = text.as_bytes().try_into().ok()?;
        b.iter().all(u8::is_ascii_hexdigit).then_some(Self(b))
    }

    pub fn as_str(&self) -> &str {
        // ASCII only, by `parse`.
        std::str::from_utf8(&self.0).unwrap_or("")
    }
}

/// Which saved cheat a command means: a number as `saved` last showed it in
/// this session, or (`id:<id>`) the cheat itself. Another window may change
/// the list in between, so neither ever means "whatever is there now".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    N(usize),
    Id(CheatId),
}

impl Which {
    fn parse(word: &str) -> Option<Self> {
        match word.strip_prefix("id:") {
            Some(id) => CheatId::parse(id).map(Self::Id),
            None => word.parse().ok().filter(|n| *n >= 1).map(Self::N),
        }
    }
}

/// A cheat name kept by value, so a [`Command`] stays `Copy`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Name {
    len: u8,
    bytes: [u8; crate::cheat_finder::cheat_store::MAX_NAME_BYTES],
}

/// W5: a file path given to export or import (kept inline so commands
/// stay `Copy`): up to [`MAX_PATH_BYTES`] bytes, no control characters.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PathArg {
    len: u16,
    bytes: [u8; MAX_PATH_BYTES],
}

pub const MAX_PATH_BYTES: usize = 1024;

impl PathArg {
    pub fn new(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("give a file".into());
        }
        if text.len() > MAX_PATH_BYTES {
            return Err(format!("a file path is at most {MAX_PATH_BYTES} bytes"));
        }
        if text.chars().any(char::is_control) {
            return Err("a file path cannot hold control characters".into());
        }
        let mut bytes = [0u8; MAX_PATH_BYTES];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self {
            len: text.len() as u16,
            bytes,
        })
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    pub fn as_path(&self) -> &std::path::Path {
        std::path::Path::new(self.as_str())
    }
}

impl std::fmt::Debug for PathArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PathArg({:?})", self.as_str())
    }
}

impl Name {
    pub fn new(text: &str) -> Result<Self, String> {
        crate::cheat_finder::cheat_store::check_name(text)?;
        let mut bytes = [0u8; crate::cheat_finder::cheat_store::MAX_NAME_BYTES];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Ok(Self {
            len: text.len() as u8,
            bytes,
        })
    }

    pub fn as_str(&self) -> &str {
        // Built only from a `&str` of this length.
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

/// `85cc`, `0x85cc`, `$85cc` or `8033B21D`: a hexadecimal address of up to
/// 32 bits. Where a value may be read or written is decided by the running
/// machine, never here; a published console address (N64 GameShark, DS
/// Action Replay) is translated to the machine's own offset by
/// `cheat_finder::published`.
pub fn parse_address(word: &str) -> Result<u32, String> {
    let digits = word
        .strip_prefix("0x")
        .or_else(|| word.strip_prefix("0X"))
        .or_else(|| word.strip_prefix('$'))
        .unwrap_or(word);
    match u32::from_str_radix(digits, 16) {
        Ok(a) => Ok(a),
        Err(_) if digits.len() > 8 && digits.chars().all(|c| c.is_ascii_hexdigit()) => {
            Err(format!("{word} is longer than 32 bits"))
        }
        Err(_) => Err(format!("\"{word}\" is not a hexadecimal address")),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// Not a finder command.
    Unknown(String),
    /// A command that would change the game; the finder only reads.
    ReadOnly(String),
    /// Right command, wrong or missing argument.
    Usage {
        command: &'static str,
        usage: &'static str,
        problem: String,
    },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(word) => write!(
                f,
                "\"{word}\" is not a finder command. Type \"help\" to see the commands."
            ),
            Self::ReadOnly(word) => write!(
                f,
                "\"{word}\" is not something the finder does: it never pokes, resets, or loads a \
                 file. To change one value, pause the game and use set; to hold one, use freeze; \
                 save-state keeps a scratch state."
            ),
            Self::Usage {
                command,
                usage,
                problem,
            } => write!(f, "{command}: {problem}. Use: {usage}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// The help text shown by `help`.
pub const HELP: &str = "\
Commands (each step reads the game's memory once: where the emulator can pause, the game is
paused for that moment; otherwise it keeps running and a capture of its memory is taken):
  start <type> unknown      begin a search when you don't know the value
  start <type> exact <n>    begin a search for places holding n
  same                      keep places that did not change
  changed                   keep places that changed
  increased / decreased     keep places that went up / down
  increased-by <n>          keep places that went up by exactly n
  decreased-by <n>          keep places that went down by exactly n
  exact <n>                 keep places that now hold n
  order little|big          byte order to use where it is not known
  play                      let the game run
  pause                     pause the game
  step <frames>             run this many frames, then pause
  list [count]              show the places still matching
  undo                      take back your last answer (one only)
Changing a value (Spectrum 48K or 128K; an original Game Boy game on gambatte; a plain Mega Drive,
SNES, PC Engine, Master System or Game Gear cartridge; game paused; checked before and
after; single bytes except on the Spectrum):
  set <address> <n> [u8|u16]   set a place to n once (address in hex)
  read <address> [u8|u16]      read a place again
  restore <address>            put back the value it had before this session
  undo-write                   put back the value before your last change
  writes                       what this session changed
  seen <address> yes|no|unsure did the game change? (after freeze: did the value stay
                               fixed when the game tried to change it?)
  save <address> <name>        after seen yes: keep the value set there as a cheat
  saved                        the cheats kept for this game
  apply <n>                    use kept cheat n now (never by itself); for an imported
                               cheat this is the try: answer seen, only yes verifies it
  rename <n> <name>            rename kept cheat n (what it does and how it was proved stay)
  delete <n>                   delete kept cheat n
  export <n>|all <file>        write kept cheats to a new file (never replaces one)
  import <file>                add a file's cheats as imported, not verified here
  code [once] <code> [= <name>] add a published code (N64 GameShark 8033B21D 0063, DS Action
                               Replay 2213ABCD 00000063; several lines are one cheat) as
                               imported, not verified here; held while on, as the cartridge
                               does, or set one time with once. Plain 8-, 16- and 32-bit
                               writes only; a code with any other line is refused whole.
                               Addresses can also be typed as the console's own (set
                               8033B21D 99 is set 33b21d 99 on the N64).
  release <n>                  stop holding every value of kept cheat n (they keep the
                               values they have now; the game may change them again)
  release <n> restore [discard]
                               disable kept cheat n and put back each value from before
                               this session's first change, all or nothing; a one-time
                               cheat or a value the game changed since needs discard
                               (that may undo progress made since)
  retroarch-cht [write]        original Game Boy: show (or, with write, make) RetroArch's
                               cheat file for this game: verified freeze cheats only, all
                               turned off; never replaces a file
  retroarch-cht update <file> <result>
                               add new cheats (off) to the file already there, with the two
                               fingerprints its plan shows; backed up; every cheat in it stays
Playing with kept cheats (this session only; nothing is applied by itself):
  pick <n> | unpick <n>        choose verified cheat n for this session, or not
  allow-freezes                allow the chosen freeze cheats to be held (best effort)
  apply-picked                 apply the chosen cheats now (game paused)
  reverify <n>                 try cheat n on this emulator version; answer seen, only yes
                               records it for this version, for that cheat only
Holding a value (where changing values is available; best effort, while the game runs):
  freeze <address> <n> [u8|u16|u32] keep writing n there, up to 20 times a second
  unfreeze <address>|all       stop holding (the value stays as it is)
A scratch state (Spectrum 48K only, game paused; this session only):
  save-state                   keep the game's state now (one; a new save replaces it)
                               (at most 144 changed bytes; with more nothing is saved:
                               restore some originals first)
  restore-state                go back to it, checked; changes since are undone
  help                      show this
  quit                      close the finder
Types: u8 i8 u16 i16 u32 i32 u64 i64 f32 f64 (u = never negative).";

const START_USAGE: &str = "start <type> unknown | start <type> exact <n>";

/// Words people might try that would change the game.
const WRITE_WORDS: [&str; 5] = ["write", "poke", "lock", "load", "reset"];

/// Parses one line. `Ok(None)` for a blank or comment-only line. `ty` is
/// the current search's type, needed to read a number for `exact`,
/// `increased-by` and `decreased-by` (`None` before `start`).
pub fn parse_line(line: &str, ty: Option<ValueType>) -> Result<Option<Command>, ParseError> {
    let line = line.split('#').next().unwrap_or("").trim();
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some((&first, rest)) = words.split_first() else {
        return Ok(None);
    };
    let word = first.to_ascii_lowercase();
    if WRITE_WORDS.contains(&word.as_str()) {
        return Err(ParseError::ReadOnly(first.to_string()));
    }
    let no_args = |command: &'static str, cmd: Command| -> Result<Option<Command>, ParseError> {
        if rest.is_empty() {
            Ok(Some(cmd))
        } else {
            Err(ParseError::Usage {
                command,
                usage: command,
                problem: "this command takes nothing after it".into(),
            })
        }
    };
    let compare_value = |command: &'static str, usage: &'static str| match (rest, ty) {
        (_, None) => Err(ParseError::Usage {
            command,
            usage,
            problem: "start a search first".into(),
        }),
        ([n], Some(ty)) => parse_value(n, ty).map_err(|problem| ParseError::Usage {
            command,
            usage,
            problem,
        }),
        _ => Err(ParseError::Usage {
            command,
            usage,
            problem: "give exactly one number".into(),
        }),
    };
    let cmd = match word.as_str() {
        "start" => return parse_start(rest).map(Some),
        "same" | "unchanged" => return no_args("same", Command::Compare(Compare::Same)),
        "changed" => return no_args("changed", Command::Compare(Compare::Changed)),
        "increased" => return no_args("increased", Command::Compare(Compare::Increased)),
        "decreased" => return no_args("decreased", Command::Compare(Compare::Decreased)),
        "play" | "resume" => return no_args("play", Command::Play),
        "pause" => return no_args("pause", Command::Pause),
        "help" | "?" => return no_args("help", Command::Help),
        "undo" => return no_args("undo", Command::Undo),
        "quit" | "exit" => return no_args("quit", Command::Quit),
        "increased-by" => Command::Compare(Compare::IncreasedBy(compare_value(
            "increased-by",
            "increased-by <n>",
        )?)),
        "decreased-by" => Command::Compare(Compare::DecreasedBy(compare_value(
            "decreased-by",
            "decreased-by <n>",
        )?)),
        "exact" => Command::Compare(Compare::Exact(compare_value("exact", "exact <n>")?)),
        "retroarch-cht" => Command::RetroArchCht(match rest {
            [] => ChtStep::Plan,
            [w] if w.eq_ignore_ascii_case("write") => ChtStep::Write,
            [w, file, result]
                if w.eq_ignore_ascii_case("update")
                    && parse_fingerprint(file).is_some()
                    && parse_fingerprint(result).is_some() =>
            {
                ChtStep::Update {
                    file: parse_fingerprint(file).unwrap_or_default(),
                    result: parse_fingerprint(result).unwrap_or_default(),
                }
            }
            _ => {
                return Err(ParseError::Usage {
                    command: "retroarch-cht",
                    usage: "retroarch-cht [write | update <file> <result>]",
                    problem: "give nothing to see the plan, write for a new file, or update \
                              with the two fingerprints the plan shows"
                        .into(),
                });
            }
        }),
        "order" => Command::Order(match rest {
            [o] if o.eq_ignore_ascii_case("little") => ByteOrder::Little,
            [o] if o.eq_ignore_ascii_case("big") => ByteOrder::Big,
            _ => {
                return Err(ParseError::Usage {
                    command: "order",
                    usage: "order little|big",
                    problem: "say little or big".into(),
                });
            }
        }),
        "step" => Command::Step(match rest {
            [] => 1,
            [n] => match n.parse::<u32>() {
                Ok(n) if (1..=MAX_STEP).contains(&n) => n,
                _ => {
                    return Err(ParseError::Usage {
                        command: "step",
                        usage: "step <frames>",
                        problem: format!("frames must be a whole number from 1 to {MAX_STEP}"),
                    });
                }
            },
            _ => {
                return Err(ParseError::Usage {
                    command: "step",
                    usage: "step <frames>",
                    problem: "give one number".into(),
                });
            }
        }),
        "list" => Command::List(match rest {
            [] => DEFAULT_LIST,
            [n] => match n.parse::<usize>() {
                Ok(n) if (1..=MAX_LIST).contains(&n) => n,
                _ => {
                    return Err(ParseError::Usage {
                        command: "list",
                        usage: "list [count]",
                        problem: format!("count must be a whole number from 1 to {MAX_LIST}"),
                    });
                }
            },
            _ => {
                return Err(ParseError::Usage {
                    command: "list",
                    usage: "list [count]",
                    problem: "give at most one number".into(),
                });
            }
        }),
        "set" | "read" | "restore" | "undo-write" | "writes" | "seen" | "save" | "saved"
        | "apply" | "freeze" | "unfreeze" | "save-state" | "restore-state" | "load-state"
        | "pick" | "unpick" | "allow-freezes" | "apply-picked" | "reverify" | "release" => {
            return parse_workshop(word.as_str(), rest, ty).map(Some);
        }
        "rename" | "delete" | "export" | "import" => {
            return parse_library(word.as_str(), line).map(Some);
        }
        "code" => return parse_code(line).map(Some),
        _ => return Err(ParseError::Unknown(first.to_string())),
    };
    Ok(Some(cmd))
}

fn parse_workshop(word: &str, rest: &[&str], ty: Option<ValueType>) -> Result<Command, ParseError> {
    let (command, usage): (&'static str, &'static str) = match word {
        "set" => ("set", "set <address> <n> [u8|u16|u32]"),
        "read" => ("read", "read <address> [u8|u16|u32]"),
        "restore" => ("restore", "restore <address>"),
        "undo-write" => ("undo-write", "undo-write"),
        "writes" => ("writes", "writes"),
        "seen" => ("seen", "seen <address> yes|no|unsure"),
        "save" => ("save", "save <address> <name>"),
        "saved" => ("saved", "saved"),
        "freeze" => ("freeze", "freeze <address> <n> [u8|u16|u32]"),
        "release" => ("release", "release <n> [restore [discard]]"),
        "unfreeze" => ("unfreeze", "unfreeze <address>|all"),
        "save-state" => ("save-state", "save-state"),
        "restore-state" | "load-state" => ("restore-state", "restore-state"),
        "pick" => ("pick", "pick <n>"),
        "unpick" => ("unpick", "unpick <n>"),
        "allow-freezes" => ("allow-freezes", "allow-freezes"),
        "apply-picked" => ("apply-picked", "apply-picked"),
        "reverify" => ("reverify", "reverify <n>"),
        _ => ("apply", "apply <n>"),
    };
    let nth = |n: &str| match Which::parse(n) {
        Some(w) => Ok(w),
        None => Err(usage_err_of(
            command,
            usage,
            "n is the number shown by saved",
        )),
    };
    let usage_err = |problem: String| ParseError::Usage {
        command,
        usage,
        problem,
    };
    let address = |w: &str| parse_address(w).map_err(usage_err);
    // The width in bytes: given, else the search's type (u16/u32 for a
    // u16/u32 search). Whether the machine changes that width is the
    // gate's decision.
    let width = |given: Option<&&str>| -> Result<u8, ParseError> {
        match given.map(|w| w.to_ascii_lowercase()) {
            Some(w) if w == "u8" => Ok(1),
            Some(w) if w == "u16" => Ok(2),
            Some(w) if w == "u32" => Ok(4),
            Some(w) => Err(usage_err(format!(
                "{w}: only u8, u16 or u32 can be changed"
            ))),
            None => Ok(match ty {
                Some(ValueType::U16) => 2,
                Some(ValueType::U32) => 4,
                _ => 1,
            }),
        }
    };
    Ok(match (word, rest) {
        (w @ ("set" | "freeze"), [a, n, more @ ..]) if more.len() <= 1 => {
            let width = width(more.first())?;
            let max: u32 = match width {
                1 => 0xff,
                2 => 0xffff,
                _ => u32::MAX,
            };
            let value = match n.parse::<u32>() {
                Ok(v) if v <= max => v,
                _ => {
                    return Err(usage_err(format!(
                        "n must be a whole number from 0 to {max}"
                    )));
                }
            };
            let address = address(a)?;
            if w == "set" {
                Command::SetValue {
                    address,
                    value,
                    width,
                }
            } else {
                Command::Freeze {
                    address,
                    value,
                    width,
                }
            }
        }
        ("unfreeze", [a]) if a.eq_ignore_ascii_case("all") => Command::Unfreeze { address: None },
        ("unfreeze", [a]) => Command::Unfreeze {
            address: Some(address(a)?),
        },
        ("read", [a, more @ ..]) if more.len() <= 1 => Command::ReadAt {
            address: address(a)?,
            width: width(more.first())?,
        },
        ("restore", [a]) => Command::RestoreOriginal {
            address: address(a)?,
        },
        ("undo-write", []) => Command::UndoWrite,
        ("save-state", []) => Command::SaveState,
        ("restore-state" | "load-state", []) => Command::RestoreState,
        ("writes", []) => Command::Writes,
        ("saved", []) => Command::Saved,
        ("seen", [a, s]) => Command::Seen {
            address: address(a)?,
            seen: match s.to_ascii_lowercase().as_str() {
                "yes" => Seen::Yes,
                "no" => Seen::No,
                "unsure" | "not-sure" => Seen::Unsure,
                _ => return Err(usage_err("say yes, no or unsure".into())),
            },
        },
        ("save", [a, name @ ..]) if !name.is_empty() => Command::Save {
            address: address(a)?,
            name: Name::new(&name.join(" ")).map_err(usage_err)?,
        },
        ("apply", [n]) => Command::Apply(nth(n)?),
        ("release", [n]) => Command::Release(nth(n)?),
        ("release", [n, r]) if r.eq_ignore_ascii_case("restore") => Command::ReleaseRestore {
            which: nth(n)?,
            discard: false,
        },
        ("release", [n, r, d])
            if r.eq_ignore_ascii_case("restore") && d.eq_ignore_ascii_case("discard") =>
        {
            Command::ReleaseRestore {
                which: nth(n)?,
                discard: true,
            }
        }
        ("pick", [n]) => Command::Pick {
            which: nth(n)?,
            on: true,
        },
        ("unpick", [n]) => Command::Pick {
            which: nth(n)?,
            on: false,
        },
        ("allow-freezes", []) => Command::AllowFreezes,
        ("apply-picked", []) => Command::ApplyPicked,
        ("reverify", [n]) => Command::Reverify(nth(n)?),
        _ => return Err(usage_err("see the usage".into())),
    })
}

fn usage_err_of(command: &'static str, usage: &'static str, problem: &str) -> ParseError {
    ParseError::Usage {
        command,
        usage,
        problem: problem.into(),
    }
}

/// W5: the saved-cheat commands. A file path is the rest of the raw line,
/// so spaces in it survive.
fn parse_library(word: &str, line: &str) -> Result<Command, ParseError> {
    let (command, usage): (&'static str, &'static str) = match word {
        "rename" => ("rename", "rename <n> <name>"),
        "delete" => ("delete", "delete <n>"),
        "export" => ("export", "export <n>|all <file>"),
        _ => ("import", "import <file>"),
    };
    let usage_err = |problem: String| ParseError::Usage {
        command,
        usage,
        problem,
    };
    // The raw text after the command word (and after one more word).
    let after = |text: &str| -> (String, String) {
        let t = text.trim_start();
        match t.find(char::is_whitespace) {
            Some(i) => (t[..i].to_string(), t[i..].trim().to_string()),
            None => (t.to_string(), String::new()),
        }
    };
    let (_, rest) = after(line);
    let number =
        |w: &str| Which::parse(w).ok_or_else(|| usage_err("n is the number shown by saved".into()));
    Ok(match word {
        "rename" => {
            let (n, name) = after(&rest);
            Command::Rename {
                which: number(&n)?,
                name: Name::new(&name).map_err(usage_err)?,
            }
        }
        "delete" => {
            let (n, more) = after(&rest);
            if !more.is_empty() {
                return Err(usage_err("give just the number".into()));
            }
            Command::Delete(number(&n)?)
        }
        "export" => {
            let (n, file) = after(&rest);
            Command::Export {
                which: if n.eq_ignore_ascii_case("all") {
                    None
                } else {
                    Some(number(&n)?)
                },
                path: PathArg::new(&file).map_err(usage_err)?,
            }
        }
        _ => Command::Import(PathArg::new(&rest).map_err(usage_err)?),
    })
}

/// `code <words> [= <name>]`: the code is the raw text before ` = `; its
/// words must come in pairs (one code line each). The name is optional.
fn parse_code(line: &str) -> Result<Command, ParseError> {
    let usage_err = |problem: String| ParseError::Usage {
        command: "code",
        usage: "code [once|hold] <code> [= <name>]",
        problem,
    };
    let t = line.trim_start();
    let rest = t.find(char::is_whitespace).map_or("", |i| &t[i..]);
    // Held by default, as a cartridge applies it; `once` sets it one time.
    let (once, rest) = {
        let r = rest.trim_start();
        match r.split_once(char::is_whitespace) {
            Some((w, after)) if w.eq_ignore_ascii_case("once") => (true, after),
            Some((w, after)) if w.eq_ignore_ascii_case("hold") => (false, after),
            _ => (false, rest),
        }
    };
    let (code, name) = match rest.split_once(" = ") {
        Some((c, n)) => (c.trim(), Some(n.trim())),
        None => (rest.trim(), None),
    };
    let words = code.split_whitespace().count();
    if words == 0 || words % 2 != 0 {
        return Err(usage_err(
            "a code is pairs of hexadecimal words, such as 8033B21D 0063".into(),
        ));
    }
    if code
        .split_whitespace()
        .any(|w| !w.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(usage_err("every word of a code is hexadecimal".into()));
    }
    Ok(Command::Code {
        code: PathArg::new(code).map_err(usage_err)?,
        name: name.map(Name::new).transpose().map_err(usage_err)?,
        once,
    })
}

fn parse_start(rest: &[&str]) -> Result<Command, ParseError> {
    let usage = |problem: String| ParseError::Usage {
        command: "start",
        usage: START_USAGE,
        problem,
    };
    let (ty_word, mode) = match rest {
        [t, m, ..] => (*t, *m),
        _ => return Err(usage("give a type and unknown or exact <n>".into())),
    };
    let ty = parse_type(ty_word).ok_or_else(|| usage(format!("\"{ty_word}\" is not a type")))?;
    let start = match (mode.to_ascii_lowercase().as_str(), &rest[2..]) {
        ("unknown", []) => Start::Unknown,
        ("exact", [n]) => Start::Exact(parse_value(n, ty).map_err(usage)?),
        _ => {
            return Err(usage(
                "after the type say unknown, or exact and one number".into(),
            ));
        }
    };
    Ok(Command::Start { ty, start })
}

pub fn parse_type(word: &str) -> Option<ValueType> {
    Some(match word.to_ascii_lowercase().as_str() {
        "u8" => ValueType::U8,
        "i8" => ValueType::I8,
        "u16" => ValueType::U16,
        "i16" => ValueType::I16,
        "u32" => ValueType::U32,
        "i32" => ValueType::I32,
        "u64" => ValueType::U64,
        "i64" => ValueType::I64,
        "f32" => ValueType::F32,
        "f64" => ValueType::F64,
        _ => return None,
    })
}

/// A number for `ty`: decimal, or `0x` hex for integers. Refuses anything
/// that does not fit the type, rather than wrapping it.
pub fn parse_value(text: &str, ty: ValueType) -> Result<Value, String> {
    let int = || -> Result<i128, String> {
        let (neg, digits) = match text.strip_prefix('-') {
            Some(d) => (true, d),
            None => (false, text),
        };
        let magnitude = match digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
        {
            Some(hex) => i128::from_str_radix(hex, 16),
            None => digits.parse::<i128>(),
        }
        .map_err(|_| format!("\"{text}\" is not a whole number"))?;
        Ok(if neg { -magnitude } else { magnitude })
    };
    let fit = |what: &str| format!("{text} does not fit in {what}");
    Ok(match ty {
        ValueType::U8 => Value::U8(u8::try_from(int()?).map_err(|_| fit("u8 (0 to 255)"))?),
        ValueType::I8 => Value::I8(i8::try_from(int()?).map_err(|_| fit("i8 (-128 to 127)"))?),
        ValueType::U16 => Value::U16(u16::try_from(int()?).map_err(|_| fit("u16 (0 to 65535)"))?),
        ValueType::I16 => Value::I16(i16::try_from(int()?).map_err(|_| fit("i16"))?),
        ValueType::U32 => Value::U32(u32::try_from(int()?).map_err(|_| fit("u32"))?),
        ValueType::I32 => Value::I32(i32::try_from(int()?).map_err(|_| fit("i32"))?),
        ValueType::U64 => Value::U64(u64::try_from(int()?).map_err(|_| fit("u64"))?),
        ValueType::I64 => Value::I64(i64::try_from(int()?).map_err(|_| fit("i64"))?),
        ValueType::F32 => Value::F32(parse_float(text)? as f32),
        ValueType::F64 => Value::F64(parse_float(text)?),
    })
}

fn parse_float(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(v),
        _ => Err(format!("\"{text}\" is not a finite number")),
    }
}

/// Parses a whole script. Type-dependent numbers are read with the type of
/// the most recent `start`. Stops at the first bad line, giving its number.
pub fn parse_script(text: &str) -> Result<Vec<(usize, Command)>, (usize, ParseError)> {
    let mut out = Vec::new();
    let mut ty = None;
    for (i, line) in text.lines().enumerate() {
        match parse_line(line, ty) {
            Ok(Some(cmd)) => {
                if let Command::Start { ty: t, .. } = cmd {
                    ty = Some(t);
                }
                out.push((i + 1, cmd));
            }
            Ok(None) => {}
            Err(e) => return Err((i + 1, e)),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(line: &str, ty: Option<ValueType>) -> Command {
        parse_line(line, ty).unwrap().unwrap()
    }

    #[test]
    fn every_command_parses() {
        let u8t = Some(ValueType::U8);
        assert_eq!(
            one("start u16 unknown", None),
            Command::Start {
                ty: ValueType::U16,
                start: Start::Unknown
            }
        );
        assert_eq!(
            one("START U8 exact 0x10", None),
            Command::Start {
                ty: ValueType::U8,
                start: Start::Exact(Value::U8(16))
            }
        );
        assert_eq!(one("same", u8t), Command::Compare(Compare::Same));
        assert_eq!(one("unchanged", u8t), Command::Compare(Compare::Same));
        assert_eq!(one("changed", u8t), Command::Compare(Compare::Changed));
        assert_eq!(one("increased", u8t), Command::Compare(Compare::Increased));
        assert_eq!(one("decreased", u8t), Command::Compare(Compare::Decreased));
        assert_eq!(
            one("increased-by 1", u8t),
            Command::Compare(Compare::IncreasedBy(Value::U8(1)))
        );
        assert_eq!(
            one("decreased-by 2", u8t),
            Command::Compare(Compare::DecreasedBy(Value::U8(2)))
        );
        assert_eq!(
            one("exact 3", u8t),
            Command::Compare(Compare::Exact(Value::U8(3)))
        );
        assert_eq!(one("order big", None), Command::Order(ByteOrder::Big));
        assert_eq!(one("play", None), Command::Play);
        assert_eq!(one("pause", None), Command::Pause);
        assert_eq!(one("step", None), Command::Step(1));
        assert_eq!(one("step 4", None), Command::Step(4));
        assert_eq!(one("list", None), Command::List(DEFAULT_LIST));
        assert_eq!(one("list 5", None), Command::List(5));
        assert_eq!(one("help", None), Command::Help);
        assert_eq!(one("undo", None), Command::Undo);
        assert_eq!(one("quit", None), Command::Quit);
        assert_eq!(parse_line("   # only a comment", None), Ok(None));
        assert_eq!(parse_line("", None), Ok(None));
        assert_eq!(one("step 3 # trailing note", None), Command::Step(3));
    }

    #[test]
    fn saved_cheat_commands_parse_with_paths_kept_whole() {
        match one("rename 2 Infinite lives", None) {
            Command::Rename { which, name } => {
                assert_eq!(which, Which::N(2));
                assert_eq!(name.as_str(), "Infinite lives");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(one("delete 3", None), Command::Delete(Which::N(3)));
        let id = CheatId::parse(&"0a".repeat(16)).unwrap();
        let named = format!("delete id:{}", id.as_str());
        assert_eq!(one(&named, None), Command::Delete(Which::Id(id)));
        for bad in ["delete id:", "delete id:0a", "delete id:zz", "delete 0"] {
            assert!(parse_line(bad, None).is_err(), "{bad}");
        }
        match one("export all /tmp/my cheats/jsw.json", None) {
            Command::Export { which, path } => {
                assert_eq!(which, None);
                assert_eq!(path.as_str(), "/tmp/my cheats/jsw.json");
            }
            other => panic!("{other:?}"),
        }
        match one("export 1 out.json", None) {
            Command::Export { which, path } => {
                assert_eq!(which, Some(Which::N(1)));
                assert_eq!(path.as_str(), "out.json");
            }
            other => panic!("{other:?}"),
        }
        match one("import  /tmp/a b.json ", None) {
            Command::Import(path) => assert_eq!(path.as_str(), "/tmp/a b.json"),
            other => panic!("{other:?}"),
        }
        for bad in [
            "rename 0 x",
            "rename 1",
            "delete",
            "delete 1 2",
            "export all",
            "import",
            "export x f",
        ] {
            assert!(parse_line(bad, None).is_err(), "{bad}");
        }
        assert!(HELP.contains("import <file>") && HELP.contains("rename <n> <name>"));
        assert!(HELP.contains("code [once] <code> [= <name>]"));
        assert!(HELP.contains("release <n>"));
    }

    #[test]
    fn workshop_commands_parse_with_the_searchs_width() {
        assert_eq!(
            one("set 85cc 2", Some(ValueType::U8)),
            Command::SetValue {
                address: 0x85cc,
                value: 2,
                width: 1
            }
        );
        assert_eq!(
            one("set 0x8000 513", Some(ValueType::U16)),
            Command::SetValue {
                address: 0x8000,
                value: 513,
                width: 2
            }
        );
        assert_eq!(
            one("set $5c78 7 u16", None),
            Command::SetValue {
                address: 0x5c78,
                value: 7,
                width: 2
            }
        );
        assert_eq!(
            one("read 85cc", None),
            Command::ReadAt {
                address: 0x85cc,
                width: 1
            }
        );
        // CALIBURN: 32-bit values, typed or from a u32 search.
        assert_eq!(
            one("set 0213abcc 99999 u32", None),
            Command::SetValue {
                address: 0x0213_abcc,
                value: 99_999,
                width: 4
            }
        );
        assert_eq!(
            one("read 0208b360", Some(ValueType::U32)),
            Command::ReadAt {
                address: 0x0208_b360,
                width: 4
            }
        );
        assert!(parse_line("set 85cc 4294967296 u32", None).is_err());
        assert!(parse_line("set 85cc 65536 u16", None).is_err());
        assert!(parse_line("read 85cc u64", None).is_err());
        assert_eq!(
            one("restore 85CC", None),
            Command::RestoreOriginal { address: 0x85cc }
        );
        assert_eq!(one("undo-write", None), Command::UndoWrite);
        assert_eq!(one("writes", None), Command::Writes);
        assert_eq!(one("saved", None), Command::Saved);
        assert_eq!(one("apply 2", None), Command::Apply(Which::N(2)));
        assert_eq!(one("release 2", None), Command::Release(Which::N(2)));
        assert_eq!(
            one("release 2 restore", None),
            Command::ReleaseRestore {
                which: Which::N(2),
                discard: false
            }
        );
        assert_eq!(
            one("release 2 restore discard", None),
            Command::ReleaseRestore {
                which: Which::N(2),
                discard: true
            }
        );
        assert_eq!(
            one("pick 2", None),
            Command::Pick {
                which: Which::N(2),
                on: true
            }
        );
        assert_eq!(
            one("unpick 3", None),
            Command::Pick {
                which: Which::N(3),
                on: false
            }
        );
        assert_eq!(one("allow-freezes", None), Command::AllowFreezes);
        assert_eq!(one("apply-picked", None), Command::ApplyPicked);
        assert_eq!(one("reverify 1", None), Command::Reverify(Which::N(1)));
        assert!(parse_line("pick 0", None).is_err() && parse_line("reverify", None).is_err());
        assert!(HELP.contains("apply-picked") && HELP.contains("reverify <n>"));
        assert_eq!(
            one("seen 85cc Yes", None),
            Command::Seen {
                address: 0x85cc,
                seen: Seen::Yes
            }
        );
        for (word, address) in [
            ("0xfffe24", 0xff_fe24),
            ("$7e0010", 0x7e_0010),
            ("1f0001", 0x1f_0001),
        ] {
            match one(&format!("restore {word}"), None) {
                Command::RestoreOriginal { address: got } => assert_eq!(got, address),
                other => panic!("{other:?}"),
            }
        }
        match one("save 85cc Lives  stay at 2", None) {
            Command::Save { address, name } => {
                assert_eq!(address, 0x85cc);
                assert_eq!(name.as_str(), "Lives stay at 2");
            }
            other => panic!("{other:?}"),
        }
        for bad in [
            "set 85cc 256",
            "set 85cc 70000 u16",
            "set 100000000 1",
            "set zz 1",
            "set 85cc 1 i32",
            "set 85cc",
            "restore",
            "seen 85cc maybe",
            "save 85cc",
            "apply 0",
            "undo-write now",
        ] {
            assert!(
                matches!(
                    parse_line(bad, Some(ValueType::U8)),
                    Err(ParseError::Usage { .. })
                ),
                "{bad}"
            );
        }
        let long = format!("save 85cc {}", "x".repeat(49));
        assert!(parse_line(&long, None).is_err());
    }

    #[test]
    fn freeze_and_unfreeze_are_parsed() {
        assert_eq!(
            one("freeze 85cc 7", Some(ValueType::U8)),
            Command::Freeze {
                address: 0x85cc,
                value: 7,
                width: 1
            }
        );
        assert_eq!(
            one("freeze 0x8000 513 u16", None),
            Command::Freeze {
                address: 0x8000,
                value: 513,
                width: 2
            }
        );
        assert!(parse_line("freeze 85cc 300 u8", None).is_err());
        assert!(parse_line("freeze 85cc", None).is_err());
        assert_eq!(
            one("unfreeze 85cc", None),
            Command::Unfreeze {
                address: Some(0x85cc)
            }
        );
        assert_eq!(
            one("unfreeze ALL", None),
            Command::Unfreeze { address: None }
        );
        assert!(HELP.contains("freeze <address> <n>"));
        assert_eq!(one("save-state", None), Command::SaveState);
        assert_eq!(one("restore-state", None), Command::RestoreState);
        assert_eq!(one("load-state", None), Command::RestoreState);
        assert!(parse_line("save-state 3", None).is_err());
        assert!(HELP.contains("save-state") && HELP.contains("restore-state"));
        let most = crate::cheat_finder::state_op::MAX_EDITED_BYTES;
        assert!(HELP.contains(&format!("at most {most} changed bytes")));
    }

    #[test]
    fn words_that_would_change_the_game_are_refused() {
        for word in WRITE_WORDS {
            let line = format!("{word} 0x5c78 3");
            match parse_line(&line, Some(ValueType::U8)) {
                Err(ParseError::ReadOnly(w)) => assert_eq!(w, word),
                other => panic!("{word}: {other:?}"),
            }
        }
        let text = parse_line("POKE 1 2", None).unwrap_err().to_string();
        assert!(
            text.contains("never pokes") && text.contains("use set") && text.contains("freeze"),
            "{text}"
        );
    }

    #[test]
    fn numbers_must_fit_the_type() {
        assert_eq!(parse_value("255", ValueType::U8), Ok(Value::U8(255)));
        assert!(parse_value("256", ValueType::U8).is_err());
        assert!(parse_value("-1", ValueType::U8).is_err());
        assert_eq!(parse_value("-128", ValueType::I8), Ok(Value::I8(-128)));
        assert!(parse_value("-129", ValueType::I8).is_err());
        assert_eq!(
            parse_value("0xFFFF", ValueType::U16),
            Ok(Value::U16(0xFFFF))
        );
        assert!(parse_value("0x10000", ValueType::U16).is_err());
        assert_eq!(parse_value("1.5", ValueType::F32), Ok(Value::F32(1.5)));
        assert!(parse_value("nan", ValueType::F64).is_err());
        assert!(parse_value("inf", ValueType::F64).is_err());
        assert!(parse_value("three", ValueType::U8).is_err());
    }

    #[test]
    fn bad_lines_explain_themselves() {
        let e = parse_line("exact 3", None).unwrap_err().to_string();
        assert!(e.contains("start a search first"), "{e}");
        let e = parse_line("start u8", None).unwrap_err().to_string();
        assert!(e.contains("Use: start <type>"), "{e}");
        let e = parse_line("start u12 unknown", None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a type"), "{e}");
        let e = parse_line("step 0", None).unwrap_err().to_string();
        assert!(e.contains("from 1 to"), "{e}");
        let e = parse_line("step 10001", None).unwrap_err().to_string();
        assert!(e.contains("from 1 to"), "{e}");
        let e = parse_line("same please", None).unwrap_err().to_string();
        assert!(e.contains("takes nothing"), "{e}");
        let e = parse_line("dance", None).unwrap_err().to_string();
        assert!(e.contains("not a finder command"), "{e}");
    }

    #[test]
    fn a_script_uses_the_type_of_its_latest_start() {
        let script = "\
# Gate 4a
start u16 unknown
step 1
increased-by 1
start u8 exact 7
decreased-by 1
";
        let cmds = parse_script(script).unwrap();
        assert_eq!(cmds.len(), 5);
        assert_eq!(cmds[0].0, 2, "line numbers are kept");
        assert_eq!(
            cmds[2].1,
            Command::Compare(Compare::IncreasedBy(Value::U16(1)))
        );
        assert_eq!(
            cmds[4].1,
            Command::Compare(Compare::DecreasedBy(Value::U8(1)))
        );
        let err = parse_script("start u8 unknown\nexact 300\n").unwrap_err();
        assert_eq!(err.0, 2);
    }
}

#[cfg(test)]
mod w8_tests {
    use super::*;

    #[test]
    fn retroarch_cht_is_a_plan_unless_write_is_said() {
        let one = |l: &str| parse_line(l, None);
        assert_eq!(
            one("retroarch-cht").unwrap(),
            Some(Command::RetroArchCht(ChtStep::Plan))
        );
        assert_eq!(
            one("retroarch-cht write").unwrap(),
            Some(Command::RetroArchCht(ChtStep::Write))
        );
        assert!(one("retroarch-cht now").is_err());
        assert!(one("retroarch-cht write again").is_err());
        // W8.1: an update names the previewed file and result exactly.
        let (a, b) = ("ab".repeat(32), "cd".repeat(32));
        assert_eq!(
            one(&format!("retroarch-cht update {a} {b}")).unwrap(),
            Some(Command::RetroArchCht(ChtStep::Update {
                file: [0xab; 32],
                result: [0xcd; 32],
            }))
        );
        assert!(one("retroarch-cht update").is_err());
        assert!(one(&format!("retroarch-cht update {a}")).is_err());
        assert!(one(&format!("retroarch-cht update {a} xyz")).is_err());
        assert!(HELP.contains("retroarch-cht [write]"));
    }

    #[test]
    fn published_addresses_and_codes_parse() {
        match parse_line("set 8033B21D 99", None).unwrap().unwrap() {
            Command::SetValue { address, .. } => assert_eq!(address, 0x8033_B21D),
            other => panic!("{other:?}"),
        }
        match parse_line("read 0x0213abcd", None).unwrap().unwrap() {
            Command::ReadAt { address, .. } => assert_eq!(address, 0x0213_ABCD),
            other => panic!("{other:?}"),
        }
        match parse_line("code 8033B21D 0063 A033B21E 0008 = Lives 99", None)
            .unwrap()
            .unwrap()
        {
            Command::Code { code, name, once } => {
                assert_eq!(code.as_str(), "8033B21D 0063 A033B21E 0008");
                assert_eq!(name.unwrap().as_str(), "Lives 99");
                assert!(!once, "held unless once is asked for");
            }
            other => panic!("{other:?}"),
        }
        match parse_line("code 2213ABCD 00000063", None).unwrap().unwrap() {
            Command::Code { code, name, once } => {
                assert_eq!(code.as_str(), "2213ABCD 00000063");
                assert!(name.is_none());
                assert!(!once);
            }
            other => panic!("{other:?}"),
        }
        for (line, want_once) in [
            ("code once 2213ABCD 00000063", true),
            ("code ONCE 2213ABCD 00000063 = x", true),
            ("code hold 2213ABCD 00000063", false),
        ] {
            match parse_line(line, None).unwrap().unwrap() {
                Command::Code { code, once, .. } => {
                    assert_eq!(code.as_str(), "2213ABCD 00000063", "{line}");
                    assert_eq!(once, want_once, "{line}");
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(parse_line("code once", None).is_err());
        for bad in ["code", "code 8033B21D", "code 8033B21D 00zz", "code = x"] {
            assert!(
                matches!(
                    parse_line(bad, None),
                    Err(ParseError::Usage {
                        command: "code",
                        ..
                    })
                ),
                "{bad}"
            );
        }
        assert!(parse_address("100000000").unwrap_err().contains("32 bits"));
    }
}
