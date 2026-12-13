//! Follows the open page of a Pico book while its game runs.
//!
//! The page is a register of the console that PicoDrive does not put in the
//! memory it lets RetroArch (and so a network command) read. It does announce
//! every page turn, though: each one is a libretro message (`Page 3`), and
//! RetroArch writes those to its detailed log. EmuWiz already asks RetroArch
//! for that log and reads it as it is written
//! ([`crate::launch::retroarch_launch_diagnostics`]), so the page is read from
//! there: no setting, no open port, and nothing sent to the game.
//!
//! A saved state restores the page without announcing it, so after loading
//! one the shown page can be behind until the next turn.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What is known about a game's book right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    pub playing: bool,
    /// The page the console has open; 0 is the closed book. `None` while the
    /// game is not running or has gone past the book (the test page).
    pub page: Option<u8>,
    /// The pen is on the book, which is when PicoDrive shows the page itself.
    pub book_on_screen: bool,
    /// Why the last launch had no pages, when it should have had some.
    pub note: Option<String>,
    rom: PathBuf,
}

static STATES: Mutex<Option<HashMap<String, State>>> = Mutex::new(None);

fn with<T>(change: impl FnOnce(&mut HashMap<String, State>) -> T) -> Option<T> {
    let mut states = STATES.lock().ok()?;
    Some(change(states.get_or_insert_with(HashMap::new)))
}

/// The state of the game remembered under `key` ([`super::game_key`]).
pub fn state(key: &str) -> State {
    with(|states| states.get(key).cloned())
        .flatten()
        .unwrap_or_default()
}

pub(super) fn note(key: &str, note: String) {
    with(|states| states.entry(key.into()).or_default().note = Some(note));
}

/// The game is about to be started from `rom`, with its pages beside it.
pub(super) fn begin(key: &str, rom: &Path) {
    with(|states| {
        let fresh = State {
            rom: rom.to_path_buf(),
            ..State::default()
        };
        states.insert(key.into(), fresh);
    });
}

/// Passes an emulator's output through unchanged, following the page when
/// `arguments` start a game prepared by [`begin`].
pub(crate) fn follow<R: Read>(output: R, arguments: &[OsString]) -> Follow<R> {
    let key = with(|states| {
        states
            .iter_mut()
            .find(|(_, state)| {
                !state.rom.as_os_str().is_empty()
                    && arguments
                        .iter()
                        .any(|argument| argument == state.rom.as_os_str())
            })
            .map(|(key, state)| {
                state.playing = true;
                state.page = Some(0);
                (key.clone(), state.rom.clone())
            })
    })
    .flatten();
    Follow {
        output,
        key,
        line: Vec::new(),
    }
}

pub(crate) struct Follow<R> {
    output: R,
    /// The game followed and the copy it was started from.
    key: Option<(String, PathBuf)>,
    line: Vec<u8>,
}

/// Longer lines are never page messages.
const MAX_LINE: usize = 512;

impl<R: Read> Read for Follow<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.output.read(buffer)?;
        if let Some((key, _)) = &self.key {
            for &byte in &buffer[..read] {
                if byte == b'\n' {
                    if let Some(message) = message(&self.line) {
                        with(|states| {
                            if let Some(state) = states.get_mut(key) {
                                heard(state, message);
                            }
                        });
                    }
                    self.line.clear();
                } else if self.line.len() < MAX_LINE {
                    self.line.push(byte);
                }
            }
        }
        Ok(read)
    }
}

impl<R> Drop for Follow<R> {
    fn drop(&mut self) {
        if let Some((key, rom)) = self.key.take() {
            with(|states| {
                // The game may have been started again meanwhile.
                if let Some(state) = states.get_mut(&key).filter(|state| state.rom == rom) {
                    state.playing = false;
                    state.page = None;
                    state.book_on_screen = false;
                    state.rom = PathBuf::new();
                }
            });
        }
    }
}

/// The text of a core message in a RetroArch log line, for example
/// `[INFO] [Environ] SET_MESSAGE: Page 3`.
fn message(line: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(line).ok()?;
    let (before, message) = line.split_once("SET_MESSAGE: ")?;
    before.contains("[Environ]").then(|| message.trim_end())
}

fn heard(state: &mut State, message: &str) {
    if let Some(page) = message.strip_prefix("Page ") {
        if let Ok(page) = page.parse() {
            state.page = Some(page);
        }
    } else if message == "Test Page" {
        state.page = None;
    } else if let Some(input) = message.strip_prefix("Input: ") {
        state.book_on_screen = input == "Pen on Storyware";
    }
}

#[cfg(test)]
pub(super) fn heard_line(state: &mut State, line: &str) {
    if let Some(message) = message(line.as_bytes()) {
        heard(state, message);
    }
}
