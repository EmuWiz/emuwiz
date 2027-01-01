//! `gaming-mode`: say by hand that somebody is playing.
//!
//! For a game EmuWiz cannot see (on another computer that uses this one's
//! drives, or a program it does not know). While it is on, identification
//! and the other heavy background work wait exactly as they do for a game
//! EmuWiz found by itself, and go on where they stopped afterwards. It ends
//! by `gaming-mode off`, by the switch in the window, or by itself.
//!
//! It writes one small file in EmuWiz's data folder and nothing else: no
//! library, no game, no save, no emulator setting.
use archivefs_core::dat::gaming_guard::{
    GAMING_MODE_DEFAULT, GAMING_MODE_LONGEST, GamingModeFor, NOT_PAUSED, PAUSED_WORK,
    gaming_mode_left, gaming_mode_words, set_gaming_mode,
};
use std::time::{Duration, SystemTime};

pub const HELP: &str =
    "  gaming-mode [status]       Say whether gaming mode is on and when it ends. Changes nothing.
  gaming-mode on [--hours N] Pause identification and other heavy background work as for a running
                             game, for N hours (default 4, at most 12). It ends by itself.
  gaming-mode on --until-off The same, with no end: it stays on until it is switched off.
  gaming-mode off            End it now. The work goes on where it stopped.";

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Help,
    Status,
    On(GamingModeFor),
    Off,
}

fn parse(args: &[String]) -> Result<Request, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["status"] => Ok(Request::Status),
        ["help"] | ["--help"] | ["-h"] => Ok(Request::Help),
        ["off"] => Ok(Request::Off),
        ["on"] => Ok(Request::On(GamingModeFor::Time(GAMING_MODE_DEFAULT))),
        ["on", "--until-off"] => Ok(Request::On(GamingModeFor::UntilSwitchedOff)),
        ["on", "--hours", hours] => {
            let longest = GAMING_MODE_LONGEST.as_secs() / 3600;
            match hours.parse::<u64>() {
                Ok(hours) if (1..=longest).contains(&hours) => Ok(Request::On(
                    GamingModeFor::Time(Duration::from_secs(hours * 3600)),
                )),
                _ => Err(format!("--hours takes a whole number from 1 to {longest}")),
            }
        }
        _ => Err(format!("usage:\n{HELP}")),
    }
}

fn status(left: Option<GamingModeFor>) -> String {
    match left {
        Some(left) => format!(
            "On: {}.\nWaiting: {PAUSED_WORK}.\nAs usual: {NOT_PAUSED}.",
            gaming_mode_words(left)
        ),
        None => "Off. Background work waits only for games EmuWiz finds by itself.".to_string(),
    }
}

pub fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let request = parse(&args)?;
    if request == Request::Help {
        println!("{HELP}");
        return Ok(());
    }
    let data = archivefs_core::app_dirs::data_dir().map_err(|error| error.to_string())?;
    let now = SystemTime::now();
    match request {
        Request::On(long) => set_gaming_mode(&data, Some(long), now)?,
        Request::Off => set_gaming_mode(&data, None, now)?,
        Request::Status | Request::Help => {}
    }
    println!("{}", status(gaming_mode_left(&data, now)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(words: &[&str]) -> Result<Request, String> {
        parse(
            &words
                .iter()
                .map(|word| word.to_string())
                .collect::<Vec<_>>(),
        )
    }

    /// Every form the help names, and nothing is switched on by a mistyped
    /// or unknown word.
    #[test]
    fn the_forms_in_the_help_are_understood_and_anything_else_changes_nothing() {
        assert_eq!(asked(&[]), Ok(Request::Status));
        assert_eq!(asked(&["status"]), Ok(Request::Status));
        assert_eq!(asked(&["--help"]), Ok(Request::Help));
        assert_eq!(asked(&["off"]), Ok(Request::Off));
        assert_eq!(
            asked(&["on"]),
            Ok(Request::On(GamingModeFor::Time(GAMING_MODE_DEFAULT)))
        );
        assert_eq!(
            asked(&["on", "--hours", "2"]),
            Ok(Request::On(GamingModeFor::Time(Duration::from_secs(7200))))
        );
        assert_eq!(
            asked(&["on", "--until-off"]),
            Ok(Request::On(GamingModeFor::UntilSwitchedOff))
        );
        for wrong in [
            &["on", "--hours", "0"][..],
            &["on", "--hours", "13"],
            &["on", "--hours"],
            &["on", "forever"],
            &["enable"],
        ] {
            assert!(asked(wrong).is_err(), "{wrong:?}");
        }
        let on = status(Some(GamingModeFor::Time(Duration::from_secs(3 * 3600))));
        assert!(
            on.starts_with("On: gaming mode is on (you switched it on; it ends by itself in 3 h)"),
            "{on}"
        );
        assert!(
            on.contains("As usual: browsing, starting games, cheats, saves"),
            "{on}"
        );
        assert!(status(None).starts_with("Off."));
    }
}
