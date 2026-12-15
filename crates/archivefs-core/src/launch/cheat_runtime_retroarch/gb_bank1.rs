//! Game Boy work RAM bank 1 (0xD000-0xDFFF) cheats in Play with cheats
//! (owner 2026-12-03, CALIBURN). Such a cheat is offered only from EmuWiz's
//! own library, for an original Game Boy game, verified on this exact core
//! file (which the Cheat Finder can only do with the measured memory map).
//!
//! The launch, measured in a sandbox with RetroArch 1.21.0 and gambatte
//! (ledger `caliburn/demos/gb-bank1-short-connection-20261203`):
//! 1. the bank-1 entries are written into the launch's cheat file turned
//!    OFF ([`switch_off`]);
//! 2. RetroArch is started with its stdin commands on and a short command
//!    connection ([`super::super::process_spawn::OutputCapture::CommandChannel`]);
//! 3. once the game runs ([`check_and_enable`]): the game is this file
//!    (`GET_STATUS`: Game Boy, the file's CRC-32), work RAM is mapped as
//!    measured (0xC000 and 0xD000 each exactly one 0x1000 descriptor, no
//!    descriptor at 0xE000), and only then each entry is turned on
//!    (`CHEAT_INDEX_PLUS` to its index, `CHEAT_TOGGLE`, one at a time and
//!    each seen in RetroArch's log: [`super::live`]) and read back at its
//!    real address;
//! 4. the connection goes on to [`super::live`], or is closed; RetroArch
//!    keeps holding the cheats.
//!
//! Anything not confirmed leaves those cheats off, with the reason; the
//! launch and every other cheat are unaffected. Only `GET_STATUS`,
//! `READ_CORE_MEMORY` and the two cheat commands are ever sent (CHRONOS: no
//! command that writes files).
//!
//! Hardware mode ([`hardware_mode`]): gambatte's `gambatte_gb_hwmode` is
//! read, never written, from the person's option files in RetroArch's own
//! order (per-game `.opt`, per-folder `.opt`, then the core's options).
//! "Auto" and "GB" run an original Game Boy game as one. Another mode set
//! for this game or folder leaves the bank-1 cheats out; set for the core,
//! the launch uses its own copy of those options with only that setting
//! changed ([`options_copy_text`]), and says that option changes made
//! during this session are not kept.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::live::{Switches, parse_switch};
use crate::cheat_finder::retroarch_stdin::protocol::{
    CONTENTLESS, MemoryReply, Parsed, Status, parse_memory, parse_status,
};
use crate::launch::process_spawn::CommandChannel;
use crate::patch_manager::parse_cht_bytes;

/// Where handler-1 address 0 is on an original Game Boy (measured).
pub const WIRE_BASE: u32 = 0xC000;
/// gambatte's folder for per-game and per-folder option files.
pub const CORE_FOLDER: &str = "Gambatte";
/// The option that picks the machine gambatte runs as.
pub const HWMODE_KEY: &str = "gambatte_gb_hwmode";
/// How long the game may take to start before the cheats are left off.
pub const START_WAIT: Duration = Duration::from_secs(15);
/// How long one reply may take.
const REPLY_WAIT: Duration = Duration::from_secs(3);

/// Said once per launch that used its own copy of the core options.
pub const OPTIONS_COPY_NOTE: &str = "Game Boy hardware was set to \"GB\" for this session only, \
     so the money and item cheats in work RAM bank 1 can be used; core option changes made \
     during this session are not kept.";

/// The receipt note when the bank-1 cheats were turned on.
pub const ON_NOTE: &str = "The Game Boy work RAM bank 1 cheats were turned on after checking \
     the game's memory map.";
/// Start of the receipt note when some could not be turned back off.
pub const MAYBE_ON_NOTE: &str = "Game Boy work RAM bank 1 cheats could not be confirmed, and some \
     may still be on until the game is closed: ";
/// Start of the receipt note when they were left off; the reason follows.
pub const LEFT_OFF_NOTE: &str = "Game Boy work RAM bank 1 cheats were left off: ";

/// One bank-1 entry of the launch's cheat file, to turn on after the check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toggle {
    /// Its index in the launch's cheat file (RetroArch's numbering).
    pub index: u32,
    /// Its real address on the Game Boy.
    pub real: u32,
    pub value: u8,
    pub name: String,
}

/// Rewrites the launch's cheat file so the entries at `wires` (handler-1
/// addresses) are turned off, and returns them. Every wire must be exactly
/// one-byte entries in bank 1, or nothing is changed.
pub fn switch_off(text: &str, wires: &[u32]) -> Result<(String, Vec<Toggle>), String> {
    let doc = parse_cht_bytes(text.as_bytes())
        .map_err(|e| format!("the launch's cheat file could not be read ({e:?})"))?;
    let mut toggles = Vec::new();
    for e in &doc.entries {
        let one = |key: &str| {
            let mut found = e.extra_fields.iter().filter(|(k, _)| k == key);
            let (_, v) = found.next()?;
            if found.next().is_some() {
                return None;
            }
            match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => v.parse::<u32>().ok(),
            }
        };
        let Some(address) = one("address") else {
            continue;
        };
        if !wires.contains(&address) {
            continue;
        }
        let real = address
            .checked_add(WIRE_BASE)
            .filter(|r| (0xC000..0xE000).contains(r))
            .ok_or("a cheat marked for the memory-map check is not in work RAM")?;
        let value = one("value")
            .and_then(|v| u8::try_from(v).ok())
            .filter(|_| one("handler") == Some(1) && one("memory_search_size") == Some(3))
            .ok_or("a work RAM bank 1 cheat is not one plain byte")?;
        toggles.push(Toggle {
            index: e.index,
            real,
            value,
            name: e.description.clone().unwrap_or_default(),
        });
    }
    let mut want: Vec<u32> = wires.to_vec();
    want.sort_unstable();
    want.dedup();
    let mut got: Vec<u32> = toggles.iter().map(|t| t.real - WIRE_BASE).collect();
    got.sort_unstable();
    got.dedup();
    if got != want {
        return Err(
            "the work RAM bank 1 cheats were not all found in the launch's cheat file".into(),
        );
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let key = line.split('=').next().unwrap_or("").trim();
        let off = toggles
            .iter()
            .any(|t| key == format!("cheat{}_enable", t.index));
        if off {
            out.push_str(&line.replacen("true", "false", 1));
        } else {
            out.push_str(line);
        }
    }
    Ok((out, toggles))
}

/// The game's effective `gambatte_gb_hwmode`, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HardwareMode {
    /// Not set, "Auto" or "GB": an original Game Boy game runs as one.
    Original,
    /// Another mode, set for this game or its folder: the cheats are left out.
    ForThisGame(String),
    /// Another mode set for the core in `file`: the launch uses its own copy.
    ForTheCore { value: String, file: PathBuf },
}

/// Where RetroArch keeps the person's option files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionFiles {
    /// RetroArch's `config` folder (per-game and per-folder `.opt`).
    pub config_dir: PathBuf,
    /// `global_core_options = "true"`: the file `core_options_path` names
    /// (or `retroarch-core-options.cfg` beside the settings).
    pub global: bool,
    pub core_options_path: PathBuf,
}

fn setting<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().rev().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"'))
    })
}

fn home_path(value: &str, home: Option<&Path>) -> Option<PathBuf> {
    let path = match (value.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        (Some(_), None) => return None,
        _ => PathBuf::from(value),
    };
    path.is_absolute().then_some(path)
}

/// The option files of a person's settings (`seed`, from `real`).
pub fn option_files(seed: &str, real: &Path, home: Option<&Path>) -> Option<OptionFiles> {
    let beside = real.parent()?;
    let config_dir = match setting(seed, "rgui_config_directory").filter(|v| !v.is_empty()) {
        Some(v) if v != "default" => home_path(v, home)?,
        _ => beside.join("config"),
    };
    let core_options_path = match setting(seed, "core_options_path").filter(|v| !v.is_empty()) {
        Some(v) => home_path(v, home)?,
        None => beside.join("retroarch-core-options.cfg"),
    };
    Some(OptionFiles {
        config_dir,
        global: setting(seed, "global_core_options") == Some("true"),
        core_options_path,
    })
}

fn read_small(path: &Path) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} could not be read: {e}", path.display())),
        Ok(m) if !m.is_file() || m.len() > 1024 * 1024 => {
            return Err(format!("{} is not a plain options file", path.display()));
        }
        Ok(_) => {}
    }
    std::fs::read_to_string(path)
        .map(Some)
        .map_err(|e| format!("{} could not be read: {e}", path.display()))
}

/// Reads (never writes) the game's effective hardware mode.
pub fn hardware_mode(files: &OptionFiles, content: &Path) -> Result<HardwareMode, String> {
    let original = |v: &str| v.is_empty() || v.eq_ignore_ascii_case("auto") || v == "GB";
    let folder = files.config_dir.join(CORE_FOLDER);
    let stem = content
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned());
    let parent = content
        .parent()
        .and_then(Path::file_name)
        .map(|s| s.to_string_lossy().into_owned());
    for name in [stem, parent].into_iter().flatten() {
        if let Some(text) = read_small(&folder.join(format!("{name}.opt")))?
            && let Some(v) = setting(&text, HWMODE_KEY)
        {
            return Ok(if original(v) {
                HardwareMode::Original
            } else {
                HardwareMode::ForThisGame(v.to_string())
            });
        }
    }
    let core = if files.global {
        files.core_options_path.clone()
    } else {
        folder.join(format!("{CORE_FOLDER}.opt"))
    };
    Ok(
        match read_small(&core)?
            .as_deref()
            .and_then(|t| setting(t, HWMODE_KEY))
        {
            Some(v) if !original(v) => HardwareMode::ForTheCore {
                value: v.to_string(),
                file: core,
            },
            _ => HardwareMode::Original,
        },
    )
}

/// The launch's own copy of the core's options: every line kept, only the
/// hardware mode set to "GB".
pub fn options_copy_text(original: &str) -> String {
    let mut out: String = original
        .lines()
        .filter(|l| l.split('=').next().map(str::trim) != Some(HWMODE_KEY))
        .flat_map(|l| [l, "\n"])
        .collect();
    out.push_str(&format!("{HWMODE_KEY} = \"GB\"\n"));
    out
}

/// What the person is told when a bank-1 cheat is left off.
pub fn left_off(why: &str) -> String {
    format!("it is in Game Boy work RAM bank 1 and was left off: {why}")
}

/// The short connection: commands in, reply lines out.
pub(crate) trait Link {
    fn send(&mut self, command: &str) -> Result<(), String>;
    /// The next reply line (without its newline), or `None` at `deadline`.
    fn line(&mut self, deadline: Instant) -> Result<Option<String>, String>;
    /// The next cheat switch RetroArch logged, or `None` at `deadline`.
    fn switched(&mut self, deadline: Instant) -> Result<Option<(u32, String)>, String>;
}

pub(crate) struct Conn {
    stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
    switches: std::sync::mpsc::Receiver<String>,
    pending: Vec<u8>,
}

impl Link for Conn {
    fn send(&mut self, command: &str) -> Result<(), String> {
        self.stdin
            .write_all(format!("{command}\n").as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("RetroArch stopped taking commands ({e})"))
    }

    fn line(&mut self, deadline: Instant) -> Result<Option<String>, String> {
        loop {
            if let Some(at) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=at).collect();
                return Ok(Some(String::from_utf8_lossy(&line).trim_end().to_string()));
            }
            // RetroArch sends this one reply without a newline (measured).
            if self.pending.starts_with(CONTENTLESS.as_bytes()) {
                self.pending.drain(..CONTENTLESS.len());
                return Ok(Some(CONTENTLESS.to_string()));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let mut poll = libc::pollfd {
                fd: self.stdout.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().clamp(1, 1000) as libc::c_int;
            // SAFETY: one valid pollfd for an fd this value owns.
            if unsafe { libc::poll(&mut poll, 1, ms) } <= 0 {
                continue;
            }
            let mut buf = [0u8; 16 * 1024];
            let n = self
                .stdout
                .read(&mut buf)
                .map_err(|e| format!("RetroArch's replies could not be read ({e})"))?;
            if n == 0 {
                return Err("RetroArch closed its replies".into());
            }
            if self.pending.len() + n > 1024 * 1024 {
                return Err("RetroArch's replies were too long".into());
            }
            self.pending.extend_from_slice(&buf[..n]);
        }
    }

    fn switched(&mut self, deadline: Instant) -> Result<Option<(u32, String)>, String> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.switches.recv_timeout(left) {
                Ok(line) => {
                    if let Some(switch) = parse_switch(&line) {
                        return Ok(Some(switch));
                    }
                }
                Err(_) => return Ok(None),
            }
        }
    }
}

pub(crate) fn ask<T>(
    link: &mut impl Link,
    command: &str,
    parse: impl Fn(&str) -> Parsed<T>,
) -> Result<T, String> {
    link.send(command)?;
    let deadline = Instant::now() + REPLY_WAIT;
    loop {
        let Some(line) = link.line(deadline)? else {
            return Err("RetroArch did not answer in time".into());
        };
        match parse(&line) {
            Parsed::Reply(r) => return Ok(r),
            Parsed::Malformed(m) => {
                return Err(format!("RetroArch's reply was not understood ({m})"));
            }
            Parsed::NotThisReply => {}
        }
    }
}

fn read(link: &mut impl Link, address: u32, len: u32) -> Result<MemoryReply, String> {
    ask(
        link,
        &format!("READ_CORE_MEMORY {address:x} {len}"),
        parse_memory,
    )
}

impl Conn {
    pub(crate) fn new(channel: CommandChannel) -> Self {
        Conn {
            stdin: channel.stdin,
            stdout: channel.stdout,
            switches: channel.switches,
            pending: Vec::new(),
        }
    }

    /// Closes the connection (stdin first; standard output is then read to
    /// its end on a background thread, so RetroArch is never left writing
    /// into a full pipe). RetroArch keeps what it holds.
    pub(crate) fn close(self) {
        let Conn {
            stdin, mut stdout, ..
        } = self;
        drop(stdin);
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        });
    }
}

/// Step 3 of the module: the check, then each cheat turned on and read
/// back. `Ok`: every toggle confirmed.
pub(crate) fn run(
    link: &mut impl Link,
    switches: &mut Switches,
    content_crc32: u32,
    toggles: &[Toggle],
) -> Result<(), Failure> {
    let start = Instant::now();
    let status = loop {
        match ask(link, "GET_STATUS", parse_status)? {
            Status::Content(s) => break s,
            Status::Contentless if start.elapsed() < START_WAIT => {
                std::thread::sleep(Duration::from_millis(300));
            }
            Status::Contentless => return Err("the game did not start in time".into()),
        }
    };
    if status.system != "game_boy" {
        return Err(format!(
            "RetroArch reports system {:?}, not the Game Boy",
            status.system
        )
        .into());
    }
    if status.crc32 == 0 || status.crc32 != content_crc32 {
        return Err("RetroArch's game is not the file these cheats were saved for".into());
    }
    // The map the Cheat Finder measured: two separate 4 KiB descriptors.
    let not_measured = || "the game's memory map is not the measured one".to_string();
    for at in [0xC000u32, 0xD000] {
        match read(link, at, 0x1001)? {
            MemoryReply::Bytes { address, bytes } if address == at && bytes.len() == 0x1000 => {}
            _ => return Err(not_measured().into()),
        }
    }
    if !matches!(read(link, 0xE000, 1)?, MemoryReply::Refused { .. }) {
        return Err(not_measured().into());
    }
    // Entries RetroArch switched on.
    let mut on: Vec<u32> = Vec::new();
    let result = (|| {
        for t in toggles {
            // Counted first: a connection lost here leaves it unknown.
            on.push(t.index);
            if !switches.set(link, t.index, false, true)? {
                on.pop();
                return Err("RetroArch did not take the switch".to_string());
            }
            // RetroArch applies a cheat on its next frame.
            let end = Instant::now() + Duration::from_secs(2);
            loop {
                match read(link, t.real, 1)? {
                    MemoryReply::Bytes { bytes, .. } if bytes == [t.value] => break,
                    _ if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
                    _ => {
                        return Err(format!(
                            "\u{201c}{}\u{201d} could not be confirmed on",
                            t.name
                        ));
                    }
                }
            }
        }
        Ok(())
    })();
    let Err(why) = result else {
        return Ok(());
    };
    // Never leave part of a cheat running while saying it is off: every
    // entry switched on is switched back (Codex, #734).
    for index in on.into_iter().rev() {
        if switches.set(link, index, true, false) != Ok(true) {
            return Err(Failure::MaybeOn(why));
        }
    }
    Err(Failure::Off(why))
}

/// Why the bank-1 cheats are not on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Nothing was turned on, or everything turned on was turned back off.
    Off(String),
    /// Some entries were turned on and could not be turned back off.
    MaybeOn(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Failure::Off(why)
    }
}

impl From<&str> for Failure {
    fn from(why: &str) -> Self {
        Failure::Off(why.into())
    }
}

/// The content file's CRC-32, as RetroArch reports it in `GET_STATUS`.
pub fn content_crc32(content: &Path) -> Result<u32, String> {
    let bytes =
        std::fs::read(content).map_err(|e| format!("the game file could not be read: {e}"))?;
    let mut crc = flate2::Crc::new();
    crc.update(&bytes);
    Ok(crc.sum())
}

#[cfg(test)]
#[path = "gb_bank1_tests.rs"]
mod tests;
