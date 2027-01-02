//! Game Details after a start that ended with an error, in plain words.
//!
//! The plain sentence never contains anything the program printed: it says
//! that the emulator started and then stopped with an error, and adds a reason
//! only for the few messages whose meaning is certain (the three host
//! signatures Daedalus knows for any emulator). What the program printed goes
//! only into the technical text: its last lines, with the private details
//! EmuWiz recognises removed (this is no guarantee that nothing private
//! remains, and it is for the player's own screen only).
//!
//! A normal close, and a stop asked for by the player or by EmuWiz
//! (SIGTERM, SIGINT), give nothing at all: some emulators end a normal session
//! with a failing status, so a failing status alone is not proof of a fault
//! after the player has had the game open.

use archivefs_core::daedalus::{
    evidence::LogStream,
    redact::{Redactor, output_tail_for_display},
    signatures::{self, HOST_EMULATOR, HOST_SIGNATURES},
    text,
};
use archivefs_core::launch::process_spawn::ProcessExitReport;

/// How many of the last lines of output the technical text keeps.
const SHOWN_OUTPUT_LINES: usize = 40;

/// What Game Details says about a start that ended with an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EndedWords {
    /// One plain sentence (or two, with a certain reason). Never program text.
    pub(crate) sentence: String,
    /// For the Technical details box only: how it ended and the last lines it
    /// printed.
    pub(crate) technical: String,
}

/// The line that starts the technical part of [`EndedWords::as_text`].
pub(crate) const HOW_IT_ENDED: &str = "\nHow it ended: ";

impl EndedWords {
    /// Both parts in one text, the way a launch state keeps a failure: the
    /// sentence first, then the technical part. [`sentence_of`] splits it
    /// again, so nothing the program printed is ever read as plain words.
    pub(crate) fn as_text(&self) -> String {
        format!("{}\n{}", self.sentence, self.technical)
    }
}

/// The line that starts the technical part of a text made by [`with_detail`].
pub(crate) const TECHNICAL_DETAIL: &str = "\nTechnical detail: ";

/// A plain sentence with the program's or the system's own text after it, for
/// a start that was refused or failed: the technical part is never read as
/// words by [`sentence_of`].
pub(crate) fn with_detail(sentence: &str, detail: &str) -> String {
    format!("{sentence}{TECHNICAL_DETAIL}{detail}")
}

/// The plain sentence at the start of a text made by [`EndedWords::as_text`]
/// or [`with_detail`]; any other text is returned whole.
pub(crate) fn sentence_of(text: &str) -> &str {
    let end = [HOW_IT_ENDED, TECHNICAL_DETAIL]
        .iter()
        .filter_map(|mark| text.find(mark))
        .min();
    match end {
        Some(at) => &text[..at],
        None => text,
    }
}

/// The text a launch state keeps for a start that ended with an error, or
/// `None` for a normal close or a stop that was asked for.
pub(crate) fn failure_text(emulator: &str, report: &ProcessExitReport) -> Option<String> {
    of_failed_exit(emulator, report).map(|words| words.as_text())
}

/// The text for a start that ended almost at once with a SUCCESS status
/// although it printed the one message that always ends a program: a refused
/// request to the display. An AppImage's own start program can hand on
/// "success" for a program inside it that crashed (PPSSPP, seen 2027-01-01).
/// `None` for everything else, so an ordinary quick close stays quiet.
pub(crate) fn hidden_failure_text(emulator: &str, report: &ProcessExitReport) -> Option<String> {
    let succeeded = matches!(&report.status, Ok(status) if status.success());
    (succeeded && display_refused(&report.stderr)).then(|| {
        EndedWords {
            sentence: format!(
                "{emulator} started, then stopped with an error. {}",
                display_words(emulator)
            ),
            technical: technical_of(report, &Redactor::for_current_user()),
        }
        .as_text()
    })
}

/// Xlib's fixed first line of the message it prints right before it ends the
/// program.
fn display_refused(output: &[u8]) -> bool {
    String::from_utf8_lossy(output)
        .lines()
        .any(|line| line.starts_with("X Error of failed request:"))
}

fn display_words(emulator: &str) -> String {
    format!(
        "The display refused something {emulator} asked for; its picture settings may need changing."
    )
}

/// The words for one ended start. `emulator` is a display name chosen by
/// EmuWiz, never text from the output. `None` for a normal close and for a
/// stop the player or EmuWiz asked for.
pub(crate) fn of_failed_exit(emulator: &str, report: &ProcessExitReport) -> Option<EndedWords> {
    of_failed_exit_for(emulator, report, &Redactor::for_current_user())
}

fn of_failed_exit_for(
    emulator: &str,
    report: &ProcessExitReport,
    redactor: &Redactor,
) -> Option<EndedWords> {
    let readable = match &report.status {
        Ok(status) if status.success() => return None,
        Ok(status) if asked_to_stop(status) => return None,
        Ok(_) => true,
        Err(_) => false,
    };
    let sentence = if readable {
        match known_reason(emulator, &report.stderr) {
            Some(reason) => format!("{emulator} started, then stopped with an error. {reason}"),
            None => format!("{emulator} started, then stopped with an error."),
        }
    } else {
        format!("{emulator} ended, and EmuWiz could not tell how.")
    };
    Some(EndedWords {
        sentence,
        technical: technical_of(report, redactor),
    })
}

/// How it ended and the last lines it printed, redacted, for the technical box.
fn technical_of(report: &ProcessExitReport, redactor: &Redactor) -> String {
    let how_it_ended = match &report.status {
        Ok(status) => status.to_string(),
        Err(error) => format!("EmuWiz could not read how it ended: {error}"),
    };
    let printed = if report.stderr.is_empty() {
        "It printed nothing.".to_string()
    } else {
        output_tail_for_display(&report.stderr, redactor, SHOWN_OUTPUT_LINES)
            .trim_end()
            .to_string()
    };
    format!("How it ended: {}\n{printed}", redactor.text(&how_it_ended))
}

/// A text for a launch state, with a sentence of Daedalus's own (the same
/// words as the Launch page) and the technical part from the exit report.
pub(crate) fn failure_text_with(sentence: &str, report: Option<&ProcessExitReport>) -> String {
    let technical = match report {
        Some(report) => technical_of(report, &Redactor::for_current_user()),
        None => "How it ended: EmuWiz has no exit report for it.".to_string(),
    };
    format!("{sentence}\n{technical}")
}

/// Asked to close by the player, a launcher or EmuWiz: not a fault.
#[cfg(unix)]
fn asked_to_stop(status: &std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    matches!(status.signal(), Some(libc::SIGTERM | libc::SIGINT))
}

#[cfg(not(unix))]
fn asked_to_stop(_status: &std::process::ExitStatus) -> bool {
    false
}

/// A reason in plain words, only for a message whose meaning is certain. The
/// words are fixed here: nothing from the output (no library name, no folder)
/// is copied into them.
fn known_reason(emulator: &str, output: &[u8]) -> Option<String> {
    let examined = text::examine(output);
    let scan = signatures::scan(&examined, HOST_SIGNATURES, HOST_EMULATOR, LogStream::Stderr);
    scan.events
        .iter()
        .find_map(|event| match event.signature.as_str() {
            "host.loader.shared_library_missing" => Some(format!(
                "A system library that {emulator} needs is missing on this computer."
            )),
            "host.flatpak.app_not_installed" => Some(format!(
                "{emulator} is set up to run as a Flatpak app, and that app is not installed."
            )),
            "host.bwrap.setup_failed" => Some(format!(
                "The protected space {emulator} runs in could not be set up."
            )),
            _ => None,
        })
        .or_else(|| display_refused(output).then(|| display_words(emulator)))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    fn exited(raw: i32, output: &str) -> ProcessExitReport {
        ProcessExitReport {
            status: Ok(ExitStatus::from_raw(raw)),
            stderr: output.as_bytes().to_vec(),
        }
    }

    fn redactor() -> Redactor {
        Redactor::new(Some("/home/alex"), Some("alex"))
    }

    fn words(output: &str) -> EndedWords {
        of_failed_exit_for("mGBA", &exited(256, output), &redactor()).expect("an error end")
    }

    #[test]
    fn an_unknown_message_gives_the_general_sentence_and_stays_in_the_technical_text() {
        let said = words("cannot open the thing\nbad frobnicator 7\n");
        assert_eq!(said.sentence, "mGBA started, then stopped with an error.");
        assert!(said.technical.contains("bad frobnicator 7"), "{said:?}");
        assert!(!said.sentence.contains("frobnicator"));
    }

    #[test]
    fn a_certain_message_adds_its_reason_without_copying_the_output() {
        let library = words(
            "./needs_lib: error while loading shared libraries: libsecretx.so.1: cannot open shared object file: No such file or directory\n",
        );
        assert!(library.sentence.contains("system library"), "{library:?}");
        assert!(!library.sentence.contains("libsecretx"), "{library:?}");

        let flatpak = words("error: app/org.example.Secret/x86_64/master not installed\n");
        assert!(flatpak.sentence.contains("Flatpak"), "{flatpak:?}");
        assert!(!flatpak.sentence.contains("org.example"), "{flatpak:?}");

        let sandbox =
            words("bwrap: Can't find source path /secret/place: No such file or directory\n");
        assert!(
            sandbox.sentence.contains("could not be set up"),
            "{sandbox:?}"
        );
        assert!(!sandbox.sentence.contains("/secret"), "{sandbox:?}");
    }

    #[test]
    fn a_path_in_the_output_is_never_in_the_sentence_and_is_hidden_in_the_technical_text() {
        let said = words("cannot open /home/alex/games/Hidden Game.gba\n");
        assert_eq!(said.sentence, "mGBA started, then stopped with an error.");
        assert!(!said.technical.contains("/home/alex"), "{said:?}");
        assert!(!said.technical.contains("alex"), "{said:?}");
    }

    #[test]
    fn a_normal_close_says_nothing() {
        assert_eq!(
            of_failed_exit_for("mGBA", &exited(0, "bye\n"), &redactor()),
            None
        );
    }

    /// PPSSPP's AppImage, 2027-01-01: the program inside was aborted after a
    /// display error, and the AppImage's start program ended with 0. EmuWiz
    /// said "without reporting an error".
    #[test]
    fn a_display_error_behind_a_success_status_is_still_an_error() {
        let printed = "X Error of failed request:  BadValue (integer parameter out of range for operation)\n  Major opcode of failed request:  130 (MIT-SHM)\n";
        let text = hidden_failure_text("PPSSPP", &exited(0, printed)).expect("an error");
        assert!(
            sentence_of(&text)
                .starts_with("PPSSPP started, then stopped with an error. The display refused")
        );
        assert!(!sentence_of(&text).contains("BadValue"));
        assert!(text.contains("BadValue"), "{text}");
        // The same reason when the status does say it failed.
        assert!(words(printed).sentence.contains("The display refused"));
        // An ordinary close stays quiet, whatever else it printed.
        for quiet in ["", "bye\n", "error: no shader cache yet\n"] {
            assert_eq!(hidden_failure_text("PPSSPP", &exited(0, quiet)), None);
        }
        assert_eq!(hidden_failure_text("PPSSPP", &exited(256, printed)), None);
    }

    #[test]
    fn a_stop_the_player_or_emuwiz_asked_for_says_nothing() {
        for signal in [libc::SIGTERM, libc::SIGINT] {
            assert_eq!(
                of_failed_exit_for("mGBA", &exited(signal, "terminated\n"), &redactor()),
                None,
                "signal {signal}"
            );
        }
    }

    #[test]
    fn a_crash_is_an_error_end() {
        let said = of_failed_exit_for("mGBA", &exited(libc::SIGSEGV, ""), &redactor()).unwrap();
        assert_eq!(said.sentence, "mGBA started, then stopped with an error.");
        assert!(said.technical.contains("It printed nothing."), "{said:?}");
    }

    #[test]
    fn a_status_that_could_not_be_read_says_so_in_plain_words() {
        let report = ProcessExitReport {
            status: Err(std::io::Error::other("wait failed")),
            stderr: Vec::new(),
        };
        let said = of_failed_exit_for("mGBA", &report, &redactor()).unwrap();
        assert_eq!(said.sentence, "mGBA ended, and EmuWiz could not tell how.");
        assert!(said.technical.contains("wait failed"), "{said:?}");
    }

    #[test]
    fn only_the_last_lines_are_kept_in_the_technical_text() {
        let output: String = (0..100).map(|n| format!("line {n}\n")).collect();
        let said = words(&output);
        assert!(said.technical.contains("line 99"), "{said:?}");
        assert!(!said.technical.contains("line 0\n"), "{said:?}");
        assert!(
            said.technical.contains("earlier output is not shown"),
            "{said:?}"
        );
        assert!(!said.sentence.contains("line"), "{said:?}");
    }

    #[test]
    fn the_sentence_is_split_off_again_and_other_text_is_left_whole() {
        let said = words("cannot open the thing\n");
        assert_eq!(sentence_of(&said.as_text()), said.sentence);
        assert!(said.as_text().contains("cannot open the thing"));
        assert_eq!(
            sentence_of("Spawn failed: no such file"),
            "Spawn failed: no such file"
        );
    }

    #[test]
    fn the_text_a_launch_state_keeps_is_made_only_for_an_error_end() {
        assert_eq!(failure_text("mGBA", &exited(0, "")), None);
        assert_eq!(failure_text("mGBA", &exited(libc::SIGTERM, "")), None);
        assert!(failure_text("mGBA", &exited(256, "x\n")).is_some());
    }

    #[test]
    fn a_sentence_of_daedalus_keeps_its_words_and_gets_the_technical_part_from_the_report() {
        let text = failure_text_with("The launch failed.", Some(&exited(256, "oops\n")));
        assert_eq!(sentence_of(&text), "The launch failed.");
        assert!(text.contains("oops"), "{text}");
        let without = failure_text_with("The launch failed.", None);
        assert_eq!(sentence_of(&without), "The launch failed.");
        let notice = super::super::failure_notice::FailureNotice {
            headline: "The launch failed, and the evidence does not show why".into(),
            lines: vec!["Exited with status 1 (as reported).".into()],
            next_step: None,
        };
        assert_eq!(
            notice.plain_sentence(),
            "The launch failed, and the evidence does not show why. Exited with status 1 (as reported)."
        );
    }

    #[test]
    fn a_message_that_only_looks_like_a_host_message_keeps_the_general_sentence() {
        let said = words("error: something else not installed\nwarning: nothing\n");
        assert_eq!(said.sentence, "mGBA started, then stopped with an error.");
    }

    #[test]
    fn a_sentence_with_detail_is_split_at_the_detail() {
        let text = with_detail("Dolphin failed to launch.", "Spawn(Custom { kind: Other })");
        assert_eq!(sentence_of(&text), "Dolphin failed to launch.");
        assert!(text.contains("Spawn(Custom"), "{text}");
    }
}
