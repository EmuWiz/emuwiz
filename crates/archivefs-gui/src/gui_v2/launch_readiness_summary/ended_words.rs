//! Plain words for an emulator that was started and then stopped with an error.
//!
//! The emulator's own output stays in Technical details. The sentence says
//! only what EmuWiz knows: that it started and stopped with an error, and,
//! for the three host messages Daedalus recognises exactly (a missing system
//! library, a Flatpak app that is not installed, a sandbox that could not be
//! set up), that cause. Nothing printed by the emulator, no folder and no
//! name from it, ever goes into the sentence.

use archivefs_core::daedalus::{
    evidence::LogStream,
    signatures::{self, HOST_EMULATOR, HOST_SIGNATURES},
    text,
};

/// What `early_exit_explanation` writes before the emulator's last lines.
const LAST_SAID: &str = "It last said: ";

/// What `exit_line` writes between the exit status and the emulator's output.
const OUTPUT_SEPARATOR: &str = " · ";

/// The emulator's name at the start of a rendered end ("RPCS3 closed 3
/// second(s) after it started", "mGBA failed: exit status: 1"), if it has one.
fn emulator_name(technical: &str) -> Option<&str> {
    [" closed ", " failed: ", " exited "]
        .iter()
        .filter_map(|marker| technical.find(marker))
        .min()
        .map(|end| technical[..end].trim())
        .filter(|name| !name.is_empty() && name.len() <= 40 && !name.contains(['\n', ':', '|']))
}

/// The lines the emulator printed, as the rendered end holds them.
fn printed_lines(technical: &str) -> Vec<&str> {
    let output = technical
        .split_once(LAST_SAID)
        .or_else(|| technical.split_once(OUTPUT_SEPARATOR))
        .map_or("", |(_, output)| output);
    output
        .split(" | ")
        .flat_map(|part| part.split('\n'))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

/// The sentence for a cause Daedalus recognises exactly, from the emulator's
/// printed lines; `None` for anything else.
fn known_cause(who: &str, technical: &str) -> Option<String> {
    let lines = printed_lines(technical).join("\n");
    let scan = signatures::scan(
        &text::examine(lines.as_bytes()),
        HOST_SIGNATURES,
        HOST_EMULATOR,
        LogStream::Stderr,
    );
    let event = scan.events.first()?;
    Some(match event.signature.as_str() {
        "host.loader.shared_library_missing" => {
            format!(
                "{who} could not run because a system library it needs is missing on this computer."
            )
        }
        "host.flatpak.app_not_installed" => {
            format!("{who} is set to run as a Flatpak app, and that app is not installed.")
        }
        "host.bwrap.setup_failed" => format!("The sandbox {who} runs in could not be set up."),
        _ => return None,
    })
}

/// What EmuWiz can say in words about an emulator that started and stopped
/// with an error: the known cause if the output holds one of the three,
/// otherwise only that it stopped with an error.
pub(super) fn stopped(technical: &str) -> String {
    let who = emulator_name(technical).unwrap_or("The emulator");
    known_cause(who, technical)
        .unwrap_or_else(|| format!("{who} started, then stopped with an error."))
}

/// Only the known cause, for a case that has words of its own already.
pub(super) fn stopped_for_known_cause(technical: &str) -> Option<String> {
    let who = emulator_name(technical).unwrap_or("The emulator");
    known_cause(who, technical)
}
