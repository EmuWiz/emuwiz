//! The page's state machine, without a window or a session.

use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::finder::{Mode, Reply, StartFailure};
use archivefs_core::cheat_finder::lane::{EndReason, LaneEvent};
use archivefs_core::cheat_finder::script::{ChtStep, Command, Which, parse_line};
use serde_json::json;

use super::*;

const LIB: &str = "/usr/lib/x86_64-linux-gnu/libretro";

fn core(name: &str) -> PathBuf {
    Path::new(LIB).join(format!("{name}_libretro.so"))
}

fn spectrum_page() -> FinderPage {
    FinderPage::new(7, Availability::for_launch(&core("fuse"), &[]))
}

fn scan(
    round: u64,
    survivors: u64,
    rounds: &[(&str, u64)],
    candidates: serde_json::Value,
) -> Reply {
    Reply {
        text: format!("{survivors} places"),
        json: json!({
            "event": "scan",
            "round": round,
            "survivors": survivors,
            "undo_available": round > 0,
            "candidates": candidates,
            "rounds": rounds
                .iter()
                .enumerate()
                .map(|(i, (c, n))| json!({"round": i, "command": c, "survivors": n}))
                .collect::<Vec<_>>(),
        }),
    }
}

fn ok(text: &str) -> Reply {
    Reply {
        text: text.into(),
        json: json!({"event": text}),
    }
}

fn answer(session: u64, reply: Reply) -> LaneEvent {
    LaneEvent::Answer {
        session,
        request: 1,
        result: Ok(reply),
    }
}

fn cmd(line: &str) -> Command {
    parse_line(line, None).unwrap().unwrap()
}

/// Session `session` starts: the page resumes the game by itself (the
/// start leaves it paused), and Setup shows it running once confirmed.
fn set_up(page: &mut FinderPage, session: u64) {
    let follow = page.on_event(LaneEvent::Started {
        session,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert_eq!(follow, Some(Effect::Send(Command::Play)));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_line(), "Game: resuming…");
    page.on_event(answer(session, ok("play")));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Running);
}

/// A page whose session 3 has started and taken its first snapshot (round
/// 0, 48,769 places) and is playing.
fn playing() -> FinderPage {
    let mut page = spectrum_page();
    assert!(matches!(
        page.act(Action::Start),
        Some(Effect::Start { .. })
    ));
    page.started_as(3);
    set_up(&mut page, 3);
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 unknown")))
    );
    // The snapshot paused the game; the page lets it run again by itself.
    let follow = page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert_eq!(follow, Some(Effect::Send(Command::Play)));
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    page
}

#[test]
fn the_profile_comes_from_the_launched_core_and_is_never_better_than_it() {
    // Fuse: 48K first, 128K offered.
    let Availability::Search { profile, other, .. } = Availability::for_launch(&core("fuse"), &[])
    else {
        panic!("fuse searches");
    };
    assert!(profile.id.contains("48k"), "{}", profile.id);
    assert!(other.is_some_and(|o| o.id.contains("128k")));
    // mgba: not working yet, so neither search nor probe is offered; no
    // gambatte for a file that is not a Game Boy cartridge.
    let mgba = Availability::for_launch(&core("mgba"), b"not a cartridge");
    assert!(
        matches!(
            mgba,
            Availability::NotWorkingYet {
                alternative: None,
                ..
            }
        ),
        "{mgba:?}"
    );
    let mut page = FinderPage::new(1, mgba);
    assert_eq!(page.act(Action::Start), None);
    assert_eq!(page.profile, None);
    // Amiga: probe only; Atari ST: not supported; anything else: no profile.
    assert!(matches!(
        Availability::for_launch(&core("puae"), &[]),
        Availability::ProbeOnly { .. }
    ));
    assert!(matches!(
        Availability::for_launch(&core("hatari"), &[]),
        Availability::NotSupported { .. }
    ));
    assert_eq!(
        Availability::for_launch(&core("nestopia"), &[]),
        Availability::NoProfile
    );
}

#[test]
fn use_128k_switches_the_profile_before_the_start() {
    let mut page = spectrum_page();
    page.act(Action::UseOtherProfile);
    let Some(Effect::Start { profile, mode }) = page.act(Action::Start) else {
        panic!("start");
    };
    assert!(profile.id.contains("128k"), "{}", profile.id);
    assert_eq!(mode, Mode::Find);
}

#[test]
fn a_full_round_pauses_answers_and_resumes_with_one_request_at_a_time() {
    let mut page = playing();
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    // Only one request in flight: a second click does nothing.
    assert_eq!(page.act(Action::PauseAndAnswer), None);
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Answer);
    let sent = page.act(Action::Answer(Answer::WentDownByOne));
    let Some(Effect::Send(Command::Compare(_))) = sent else {
        panic!("{sent:?}");
    };
    let candidates = json!([
        {"address": "0x8000", "history": [5, 5], "down_by_one_each_time": false, "bank_known": true},
        {"address": "0x74d9", "history": [3, 2], "down_by_one_each_time": true, "bank_known": true},
    ]);
    page.on_event(answer(
        3,
        scan(
            1,
            6,
            &[("start u8 unknown", 48_769), ("decreased-by 1", 6)],
            candidates,
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(
        page.result_line.as_deref(),
        Some("6 places left (was 48,769)")
    );
    assert_eq!(
        page.rounds
            .iter()
            .map(|r| r.answer.as_str())
            .collect::<Vec<_>>(),
        ["First snapshot", "Went down by exactly 1"]
    );
    // "Went down by exactly 1 each time" is listed first.
    assert_eq!(page.candidates[0].address, "0x74d9");
    assert!(page.candidates[0].down_by_one_each_time);
    assert_eq!(page.candidates[0].history, ["3", "2"]);
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
}

#[test]
fn skip_resumes_with_no_scan() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.act(Action::Skip), Some(Effect::Send(Command::Play)));
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.rounds.len(), 1);
}

#[test]
fn undo_says_the_next_answer_covers_everything_since_the_check_before_it() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            65,
            &[("start u8 unknown", 48_769), ("decreased", 65)],
            json!([]),
        ),
    ));
    assert!(page.undo_available);
    assert_eq!(page.act(Action::Undo), Some(Effect::Send(Command::Undo)));
    page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert!(page.undone);
    assert!(UNDO_NOTE.contains("everything since the check before it"));
    assert_eq!(page.rounds.len(), 1);
    // The next answer clears the note.
    page.act(Action::KeepPlaying);
    page.on_event(answer(3, ok("play")));
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            65,
            &[("start u8 unknown", 48_769), ("decreased", 65)],
            json!([]),
        ),
    ));
    assert!(!page.undone);
}

#[test]
fn an_event_of_another_session_never_enters_this_search() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    // Session 2 (an earlier one) answers: ignored, still waiting.
    page.on_event(answer(2, scan(5, 1, &[("decreased", 1)], json!([]))));
    assert!(page.waiting);
    assert_eq!(page.rounds.len(), 1);
    assert_eq!(page.screen, Screen::Playing);
    page.on_event(LaneEvent::Ended {
        session: 2,
        why: EndReason::Asked,
        closing: ok("closed"),
    });
    assert!(page.running());
}

#[test]
fn a_number_search_starts_with_exact_n_and_a_bad_number_is_refused() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(1);
    set_up(&mut page, 1);
    page.act(Action::LookFor(LookingFor::Number));
    page.act(Action::SetNumber("70000".into()));
    assert_eq!(page.act(Action::FirstSnapshot), None);
    assert!(page.error.is_some());
    page.act(Action::SetNumber(" 3 ".into()));
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 exact 3")))
    );
}

#[test]
fn the_end_says_what_happened_and_keeps_a_kept_folder_visible() {
    let mut page = playing();
    page.on_event(LaneEvent::Ended {
        session: 3,
        why: EndReason::ChildExited,
        closing: Reply {
            text: "RetroArch could not be confirmed stopped; scratch kept in /s/session-1".into(),
            json: json!({"event": "closed", "scratch_removed": false}),
        },
    });
    let Screen::Closed {
        notice, scratch, ..
    } = &page.screen
    else {
        panic!("{:?}", page.screen);
    };
    assert_eq!(*scratch, Scratch::Kept);
    assert!(
        notice.starts_with("The game window was closed."),
        "{notice}"
    );
    assert!(notice.contains("/s/session-1"), "{notice}");
    assert!(!page.running());
}

#[test]
fn a_failed_start_shows_why_and_the_closing_note() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    page.on_event(LaneEvent::StartFailed {
        session: 4,
        failure: StartFailure {
            reason: "The core could not be loaded.".into(),
            closing: Some(ok("Scratch data discarded.")),
            diagnostics: None,
            kept_log: None,
        },
    });
    let Screen::Closed { notice, .. } = &page.screen else {
        panic!("{:?}", page.screen);
    };
    assert!(notice.contains("could not be loaded") && notice.contains("discarded"));
}

/// Practical acceptance 2026-11-26: the GUI kept none of RetroArch's
/// output. A failed start shows it under Advanced details (selectable
/// text) and says where it was kept on disk.
#[test]
fn a_failed_start_shows_retroarchs_output_and_where_it_was_kept() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    page.on_event(LaneEvent::StartFailed {
        session: 4,
        failure: StartFailure {
            reason: "RetroArch did not set up a finder session: it crashed.".into(),
            closing: Some(ok(
                "Scratch data was discarded. RetroArch's output was kept in /k/session-1.log.",
            )),
            diagnostics: Some("--- RetroArch standard error (last lines):\nGameMode ERROR".into()),
            kept_log: Some(Box::new(Ok(PathBuf::from("/k/session-1.log")))),
        },
    });
    let details = page.details.as_deref().unwrap_or_default();
    assert!(
        details.starts_with("What RetroArch reported before it stopped:")
            && details.contains("GameMode ERROR"),
        "{details}"
    );
    let Screen::Closed { notice, .. } = &page.screen else {
        panic!("{:?}", page.screen);
    };
    assert!(notice.contains("kept in /k/session-1.log"), "{notice}");
    // Start again forgets the old output.
    page.act(Action::StartAgain);
    assert!(page.details.is_none());
}

#[test]
fn probe_only_reports_and_closes_at_once() {
    let mut page = FinderPage::new(9, Availability::for_launch(&core("puae"), &[]));
    let Some(Effect::Start { mode, .. }) = page.act(Action::Start) else {
        panic!("probe start");
    };
    assert_eq!(mode, Mode::Probe);
    page.started_as(1);
    let follow = page.on_event(LaneEvent::Started {
        session: 1,
        reply: ok("memory: 512 KiB chip RAM"),
        owned: Vec::new(),
    });
    assert_eq!(follow, Some(Effect::Close));
    assert!(matches!(page.screen, Screen::Probed(_)));
}

#[test]
fn stop_is_always_possible_while_the_game_runs() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    assert!(page.waiting);
    // Even with a request out, Stop goes through.
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    // Before a start there is nothing to stop.
    assert_eq!(spectrum_page().act(Action::Close), None);
}

#[test]
fn thousands_groups_digits() {
    assert_eq!(thousands(6), "6");
    assert_eq!(thousands(48_769), "48,769");
    assert_eq!(thousands(1_234_567), "1,234,567");
}

fn ended(session: u64, removed: bool) -> LaneEvent {
    LaneEvent::Ended {
        session,
        why: EndReason::Asked,
        closing: Reply {
            text: "closed".into(),
            json: json!({"event": "closed", "scratch_removed": removed}),
        },
    }
}

#[test]
fn stop_while_starting_ignores_the_late_start() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(1);
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    let late = page.on_event(LaneEvent::Started {
        session: 1,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert_eq!(late, None);
    assert_eq!(page.screen, Screen::Starting);
    assert!(page.closing && page.waiting);
    // Nothing can be sent while it closes.
    assert_eq!(page.act(Action::FirstSnapshot), None);
    page.on_event(ended(1, true));
    assert!(matches!(
        page.screen,
        Screen::Closed {
            scratch: Scratch::Removed,
            ..
        }
    ));
}

#[test]
fn stop_with_an_answer_on_its_way_never_brings_a_button_back() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(3);
    set_up(&mut page, 3);
    page.act(Action::FirstSnapshot);
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    // The snapshot's answer arrives: no play follow-up, same screen.
    let follow = page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert_eq!(follow, None);
    assert_eq!(page.screen, Screen::Setup);
    assert!(page.waiting && page.rounds.is_empty());
    // A refusal from the slot while closing changes nothing either.
    page.refused("The game is closing.");
    assert!(page.closing && page.waiting && page.error.is_none());
    page.on_event(ended(3, false));
    assert!(matches!(
        page.screen,
        Screen::Closed {
            scratch: Scratch::Kept,
            ..
        }
    ));
    assert!(!page.closing && !page.waiting);
}

#[test]
fn a_failed_start_says_removed_only_when_the_engine_said_so() {
    let failed = |closing: Option<Reply>| {
        let mut page = spectrum_page();
        page.act(Action::Start);
        page.started_as(4);
        page.on_event(LaneEvent::StartFailed {
            session: 4,
            failure: StartFailure {
                reason: "no".into(),
                closing,
                diagnostics: None,
                kept_log: None,
            },
        });
        match page.screen {
            Screen::Closed { scratch, .. } => scratch,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(failed(None), Scratch::NothingStarted);
    let with = |json| {
        Some(Reply {
            text: "x".into(),
            json,
        })
    };
    assert_eq!(
        failed(with(json!({"event": "closed", "scratch_removed": true}))),
        Scratch::Removed
    );
    assert_eq!(
        failed(with(json!({"event": "closed", "scratch_removed": false}))),
        Scratch::Kept
    );
    // No word from the engine is never read as removed.
    assert_eq!(failed(with(json!({"event": "closed"}))), Scratch::Kept);
}

#[test]
fn the_probe_report_stays_after_the_probe_closes() {
    let mut page = FinderPage::new(9, Availability::for_launch(&core("puae"), &[]));
    page.act(Action::Start);
    page.started_as(1);
    page.on_event(LaneEvent::Started {
        session: 1,
        reply: ok("memory: 512 KiB chip RAM"),
        owned: Vec::new(),
    });
    page.on_event(ended(1, true));
    let Screen::Closed { probe, .. } = &page.screen else {
        panic!("{:?}", page.screen);
    };
    assert_eq!(probe.as_deref(), Some("memory: 512 KiB chip RAM"));
}

#[test]
fn stop_from_elsewhere_puts_a_running_page_in_its_closing_state() {
    let mut page = playing();
    page.stopping();
    assert!(page.closing && page.waiting);
    // A page that is not running is left alone.
    let mut before = spectrum_page();
    before.stopping();
    assert!(!before.closing && !before.waiting);
}

// ---------------- pause and resume (practical acceptance 2026-11-26) ----------------

fn failed(session: u64, why: &str) -> LaneEvent {
    LaneEvent::Answer {
        session,
        request: 1,
        result: Err(why.into()),
    }
}

/// Setup: the game runs after the start, and Pause game / Resume game work
/// there without leaving Setup; the state shown is only what was confirmed.
#[test]
fn setup_pauses_and_resumes_without_leaving_the_screen() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(2);
    set_up(&mut page, 2);
    assert_eq!(page.game_line(), "Game: running");
    // Already running: Resume game does nothing.
    assert_eq!(page.act(Action::ResumeGame), None);
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    assert_eq!(page.game_line(), "Game: pausing…");
    // Not confirmed yet: still the old confirmed state underneath.
    assert_eq!(page.game_state, GameState::Running);
    page.on_event(answer(2, ok("pause")));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Paused);
    assert_eq!(page.game_line(), "Game: paused by Cheat Finder");
    assert_eq!(page.act(Action::PauseGame), None);
    assert_eq!(
        page.act(Action::ResumeGame),
        Some(Effect::Send(Command::Play))
    );
    assert_eq!(page.game_line(), "Game: resuming…");
    page.on_event(answer(2, ok("play")));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Running);
    // The first snapshot still works from either state.
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 unknown")))
    );
}

/// Playing: Pause game keeps Playing (Pause and answer still goes to the
/// question); Keep playing is unchanged.
#[test]
fn playing_pauses_and_resumes_and_keep_playing_is_unchanged() {
    let mut page = playing();
    assert_eq!(page.game_state, GameState::Running);
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.game_state, GameState::Paused);
    // Pause and answer from a paused game still asks the question.
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Answer);
    // Answer and Result keep it paused: no Pause/Resume there.
    assert_eq!(page.act(Action::ResumeGame), None);
    assert!(
        page.game_line().contains("until you answer"),
        "{}",
        page.game_line()
    );
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            9,
            &[("start u8 unknown", 48_769), ("decreased", 9)],
            json!([]),
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(page.game_state, GameState::Paused);
    assert_eq!(page.act(Action::ResumeGame), None);
    assert!(
        page.game_line().contains("Keep playing"),
        "{}",
        page.game_line()
    );
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.game_state, GameState::Running);
}

/// One command at a time: nothing else is sent while pause, resume or a
/// snapshot is on its way (Stop still is).
#[test]
fn pause_resume_and_snapshots_never_overlap() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    // The resume after the start is on its way.
    page.on_event(LaneEvent::Started {
        session: 4,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert!(page.waiting);
    for action in [Action::PauseGame, Action::ResumeGame, Action::FirstSnapshot] {
        assert_eq!(page.act(action.clone()), None, "{action:?}");
    }
    page.on_event(answer(4, ok("play")));
    page.act(Action::FirstSnapshot);
    assert_eq!(
        page.game_line(),
        "Game: the finder is taking a snapshot (it pauses the game)…"
    );
    for action in [Action::PauseGame, Action::ResumeGame] {
        assert_eq!(page.act(action.clone()), None, "{action:?}");
    }
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
}

/// A failed pause or resume is shown, and the state becomes "not known"
/// (never the state that was asked for); both buttons come back.
#[test]
fn a_failed_command_never_reports_a_game_state() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(5);
    page.on_event(LaneEvent::Started {
        session: 5,
        reply: ok("started"),
        owned: Vec::new(),
    });
    // The automatic resume fails.
    page.on_event(failed(5, "PAUSE_TOGGLE did not resume the game."));
    assert_eq!(page.screen, Screen::Setup);
    assert_eq!(page.game_state, GameState::Unknown);
    assert!(
        page.game_line().starts_with("Game: not known"),
        "{}",
        page.game_line()
    );
    let error = page.error.clone().unwrap_or_default();
    assert!(
        error.contains("did not resume") && error.contains("not known"),
        "{error}"
    );
    // Either may be tried again.
    assert_eq!(
        page.act(Action::ResumeGame),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(failed(5, "no reply"));
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(failed(5, "no reply"));
    assert_eq!(page.game_state, GameState::Unknown);
    assert_eq!(page.screen, Screen::Setup);
}

/// A pause or resume reply that arrives after Stop, or after the session
/// ended, changes nothing and brings no button back.
#[test]
fn late_pause_or_resume_replies_never_revive_the_session() {
    let mut page = playing();
    page.act(Action::PauseGame);
    assert_eq!(page.act(Action::Close), Some(Effect::Close));
    assert_eq!(page.on_event(answer(3, ok("pause"))), None);
    assert_eq!(page.screen, Screen::Playing);
    assert_eq!(page.game_state, GameState::Running);
    assert_eq!(page.game_line(), "Game: closing…");
    page.on_event(ended(3, true));
    assert!(matches!(page.screen, Screen::Closed { .. }));
    // After the end: a late reply (or start) is ignored too.
    assert_eq!(page.on_event(answer(3, ok("play"))), None);
    assert_eq!(
        page.on_event(LaneEvent::Started {
            session: 3,
            reply: ok("started"),
            owned: Vec::new(),
        }),
        None
    );
    assert!(matches!(page.screen, Screen::Closed { .. }));
    assert_eq!(page.act(Action::ResumeGame), None);
    assert_eq!(page.act(Action::PauseGame), None);
}

/// Undo never touches the game, so it never turns "not known" into
/// "paused" (a failed Keep playing, then Undo).
#[test]
fn undo_after_a_failed_resume_never_claims_paused() {
    let mut page = playing();
    page.act(Action::PauseAndAnswer);
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            9,
            &[("start u8 unknown", 48_769), ("decreased", 9)],
            json!([]),
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(failed(3, "PAUSE_TOGGLE did not resume the game."));
    assert_eq!(page.game_state, GameState::Unknown);
    assert_eq!(page.act(Action::Undo), Some(Effect::Send(Command::Undo)));
    page.on_event(answer(
        3,
        scan(0, 48_769, &[("start u8 unknown", 48_769)], json!([])),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(page.game_state, GameState::Unknown);
    assert!(
        page.game_line().starts_with("Game: not known"),
        "{}",
        page.game_line()
    );
}

/// A refused Pause game / Resume game leaves nothing behind: the next
/// "Pause and answer" still opens the question.
#[test]
fn a_refused_toggle_does_not_change_the_next_pause_and_answer() {
    let mut page = playing();
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.refused("The finder is busy.");
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    assert_eq!(page.screen, Screen::Answer);
}

#[test]
fn scroll_lock_is_optional_troubleshooting_never_a_setup_step() {
    // Owner (G4 2026-11-26): sessions use Game Focus "detect"; Scroll Lock is
    // offered only when keys are missing, and its costs are stated.
    assert!(
        GAME_FOCUS_HINT.starts_with("If the game ignores some keys, you can press Scroll Lock")
    );
    assert!(GAME_FOCUS_HINT.contains("holds the mouse"));
    assert!(GAME_FOCUS_HINT.contains("Press Scroll Lock again to turn it off"));
    assert!(!GAME_FOCUS_HINT.contains("so all keys reach the game"));
    for step in SETUP_STEPS {
        assert!(
            !step.contains("Scroll Lock") && !step.contains("Game Focus"),
            "{step}"
        );
        assert!(!step.contains("RetroArch's"), "{step}");
    }
}

// ---------------- W2 workshop ----------------

/// A page on the Result screen with one candidate, paused, in a session
/// whose start said `writing`.
fn result_with_one_place(writing: serde_json::Value) -> FinderPage {
    let mut page = playing();
    page.writing = Some(if writing["available"] == true {
        Ok(())
    } else {
        Err(writing["reason"].as_str().unwrap_or("").to_string())
    });
    assert_eq!(
        page.act(Action::PauseAndAnswer),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    page.act(Action::Answer(Answer::WentDown));
    page.on_event(answer(
        3,
        scan(
            1,
            1,
            &[("start u8 unknown", 48_769), ("decreased", 1)],
            json!([{"address": "0x85cc", "history": [7, 6]}]),
        ),
    ));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(page.game_state, GameState::Paused);
    page
}

fn reply(json: serde_json::Value) -> Reply {
    Reply {
        text: json["text"].as_str().unwrap_or("finder words").to_string(),
        json,
    }
}

/// Found live (Sonic, 2026-12-02): after "Keep playing" the change panel was
/// still drawn and "Yes, it changed" did nothing. It is now only where its
/// clicks work, and comes back on the next Result screen.
#[test]
fn the_change_panel_is_only_where_its_clicks_work() {
    let mut page = result_with_one_place(json!({"available": true}));
    assert!(page.workshop_shown());
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Playing);
    assert!(page.workshop_open(), "the session may still write");
    assert!(!page.workshop_shown(), "but the panel is not drawn here");
    assert_eq!(page.act(Action::Seen(Seen::Yes)), None);
}

#[test]
fn set_value_sends_one_finder_command_and_shows_the_finders_record() {
    let mut page = result_with_one_place(json!({"available": true}));
    assert!(page.workshop_open());
    // No value typed: nothing is sent.
    assert_eq!(page.act(Action::SetAt("0x85cc".into())), None);
    assert!(page.error.is_some());
    page.act(Action::SetValueText("2".into()));
    assert_eq!(
        page.act(Action::SetAt("0x85cc".into())),
        Some(Effect::Send(cmd("set 0x85cc 2 u8")))
    );
    // One request at a time.
    assert_eq!(page.act(Action::UndoWrite), None);
    let follow = page.on_event(answer(
        3,
        reply(
            json!({"event": "set", "written": true, "address": "0x85cc", "value": 2,
                     "before": "6", "original": "6", "text": "Set 0x85cc to 2, read back 2"}),
        ),
    ));
    // The table is refreshed from the finder's own record.
    assert_eq!(follow, Some(Effect::Send(Command::Writes)));
    assert_eq!(page.last_set.as_deref(), Some("0x85cc"));
    assert_eq!(
        page.workshop_line,
        Some(("Set 0x85cc to 2, read back 2".into(), false))
    );
    page.on_event(answer(
        3,
        reply(json!({"event": "writes", "changes": [{"address": "0x85cc", "original": "6", "set": 2}]})),
    ));
    assert_eq!(
        page.changed,
        vec![ChangedRow {
            address: "0x85cc".into(),
            original: "6".into(),
            set: Some(2),
            held: false
        }]
    );
    // Resume to look, pause again: allowed here while the workshop is open.
    assert_eq!(
        page.act(Action::ResumeGame),
        Some(Effect::Send(Command::Play))
    );
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.screen, Screen::Result);
    assert_eq!(page.game_state, GameState::Running);
    // Changes need a pause: refused on the page, nothing sent.
    assert_eq!(page.act(Action::RestoreAt("0x85cc".into())), None);
    assert!(
        page.error
            .as_deref()
            .unwrap_or("")
            .contains("Pause the game")
    );
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(3, ok("pause")));
    // Save needs "Yes, it changed": not before, not after No or Not sure.
    page.act(Action::SetCheatName("Fewer lives".into()));
    assert_eq!(page.act(Action::SaveCheat), None, "no answer yet");
    for (seen, word) in [(Seen::No, "no"), (Seen::Unsure, "unsure")] {
        assert_eq!(
            page.act(Action::Seen(seen)),
            Some(Effect::Send(cmd(&format!("seen 0x85cc {word}"))))
        );
        page.on_event(answer(3, reply(json!({"event": "seen", "seen": word}))));
        assert_eq!(page.act(Action::SaveCheat), None, "{word}");
    }
    page.cheat_name.clear();
    // Did the game change? Then save with a name.
    assert_eq!(
        page.act(Action::Seen(Seen::Yes)),
        Some(Effect::Send(cmd("seen 0x85cc yes")))
    );
    page.on_event(answer(3, reply(json!({"event": "seen", "seen": "yes"}))));
    assert_eq!(page.seen, Some(Seen::Yes));
    assert_eq!(page.act(Action::SaveCheat), None, "no name yet");
    page.act(Action::SetCheatName("Fewer lives".into()));
    assert_eq!(
        page.act(Action::SaveCheat),
        Some(Effect::Send(cmd("save 0x85cc Fewer lives")))
    );
    page.on_event(answer(3, reply(json!({"event": "save", "saved": true}))));
    // Saved cheats are listed; applying is a click, and needs a pause.
    assert_eq!(
        page.act(Action::ShowSaved),
        Some(Effect::Send(Command::Saved))
    );
    page.on_event(answer(
        3,
        reply(json!({"event": "saved", "cheats": [
            {"n": 1, "id": sid(1), "name": "Fewer lives", "label": "Sets 0x85cc to 2", "stage": 3,
             "offered": true}]})),
    ));
    assert_eq!(page.saved.as_ref().map(Vec::len), Some(1));
    assert!(page.saved.as_ref().unwrap()[0].seen_to_work);
    assert_eq!(
        page.act(Action::ApplySaved(cid(1))),
        Some(Effect::Send(Command::Apply(Which::Id(cid(1)))))
    );
    page.on_event(answer(
        3,
        reply(json!({"event": "apply", "written": false,
        "refused": "pause", "text": "Nothing was changed: pause the game first."})),
    ));
    assert_eq!(
        page.workshop_line.as_ref().map(|l| l.1),
        Some(true),
        "a refusal is a warning"
    );
    // Restore original, then the Phase 1 buttons still work.
    assert_eq!(
        page.act(Action::RestoreAt("0x85cc".into())),
        Some(Effect::Send(cmd("restore 0x85cc")))
    );
    let follow = page.on_event(answer(
        3,
        reply(json!({"event": "restore", "written": true, "address": "0x85cc", "value": "6"})),
    ));
    assert_eq!(follow, Some(Effect::Send(Command::Writes)));
    assert_eq!(page.last_set, None);
    page.on_event(answer(3, reply(json!({"event": "writes", "changes": []}))));
    assert!(page.changed.is_empty());
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
}

#[test]
fn a_stopped_change_turns_writing_off_on_the_page() {
    let mut page = result_with_one_place(json!({"available": true}));
    page.act(Action::SetValueText("2".into()));
    page.act(Action::SetAt("0x85cc".into()));
    let follow = page.on_event(answer(
        3,
        reply(
            json!({"event": "set", "written": false, "stopped": "identity check",
                     "text": "STOPPED: identity check. Changing values is now off."}),
        ),
    ));
    assert!(page.writing_stopped);
    assert_eq!(follow, Some(Effect::Send(Command::Writes)));
    assert_eq!(page.workshop_line.as_ref().map(|l| l.1), Some(true));
}

#[test]
fn without_writing_the_result_screen_is_as_in_phase_1() {
    let mut page = result_with_one_place(json!({"available": false, "reason": "128K"}));
    assert!(!page.workshop_open());
    page.act(Action::SetValueText("2".into()));
    assert_eq!(page.act(Action::SetAt("0x85cc".into())), None);
    assert_eq!(
        page.act(Action::ResumeGame),
        None,
        "Result keeps the game paused"
    );
    assert_eq!(
        page.act(Action::KeepPlaying),
        Some(Effect::Send(Command::Play))
    );
}

#[test]
fn the_start_reply_says_whether_values_can_be_changed() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(4);
    page.on_event(LaneEvent::Started {
        session: 4,
        reply: reply(json!({"event": "started", "writing": {"available": true}})),
        owned: Vec::new(),
    });
    assert_eq!(page.writing, Some(Ok(())));
    let mut other = spectrum_page();
    other.act(Action::Start);
    other.started_as(5);
    other.on_event(LaneEvent::Started {
        session: 5,
        reply: reply(json!({"event": "started", "writing": {"available": false,
                            "reason": "not the machine the profile was measured on"}})),
        owned: Vec::new(),
    });
    assert_eq!(
        other.writing,
        Some(Err("not the machine the profile was measured on".into()))
    );
}

#[test]
fn freeze_needs_no_pause_and_a_stopped_tick_shows_every_freeze_released() {
    let mut page = result_with_one_place(json!({"available": true}));
    // Running: Freeze is allowed (a freeze is best effort while it runs).
    page.act(Action::ResumeGame);
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.game_state, GameState::Running);
    assert_eq!(
        page.act(Action::FreezeAt("0x85cc".into())),
        None,
        "no value"
    );
    page.act(Action::SetValueText("7".into()));
    assert_eq!(
        page.act(Action::FreezeAt("0x85cc".into())),
        Some(Effect::Send(cmd("freeze 0x85cc 7 u8")))
    );
    let follow = page.on_event(answer(
        3,
        reply(json!({"event": "freeze", "written": true, "held": true,
                     "address": "0x85cc", "value": 7, "original": "6",
                     "text": "Holding 0x85cc at 7"})),
    ));
    assert_eq!(follow, Some(Effect::Send(Command::Writes)));
    assert_eq!(
        page.last_set.as_deref(),
        Some("0x85cc"),
        "asked: did it change?"
    );
    assert!(page.last_freeze, "the freeze question");
    // The table refresh the freeze asked for comes back first.
    page.on_event(answer(
        3,
        reply(json!({"event": "writes", "changes": [
            {"address": "0x85cc", "original": "6", "set": 7, "held": true}]})),
    ));
    // A freeze Yes the finder refused (the game never tried) is no answer:
    // Save stays off.
    page.act(Action::SetCheatName("Infinite lives".into()));
    assert_eq!(
        page.act(Action::Seen(Seen::Yes)),
        Some(Effect::Send(cmd("seen 0x85cc yes")))
    );
    page.on_event(answer(
        3,
        reply(json!({"event": "seen", "written": false, "refused": "not tried yet"})),
    ));
    assert_eq!(page.seen, None);
    assert_eq!(page.act(Action::SaveCheat), None);
    assert!(page.error.as_deref().unwrap_or("").contains("stayed fixed"));
    page.act(Action::Seen(Seen::Yes));
    page.on_event(answer(
        3,
        reply(json!({"event": "seen", "kind": "freeze", "seen": "yes", "put_back": 1})),
    ));
    assert_eq!(page.seen, Some(Seen::Yes));
    assert_eq!(
        page.act(Action::SaveCheat),
        Some(Effect::Send(cmd("save 0x85cc Infinite lives")))
    );
    page.on_event(answer(3, reply(json!({"event": "save", "saved": true}))));
    page.on_event(answer(
        3,
        reply(json!({"event": "writes", "changes": [
            {"address": "0x85cc", "original": "6", "set": 7, "held": true}]})),
    ));
    assert!(page.changed[0].held);
    // Unfreeze is offered while running too; the table is refreshed after.
    assert_eq!(
        page.act(Action::UnfreezeAt("0x85cc".into())),
        Some(Effect::Send(Command::Unfreeze {
            address: Some(0x85cc)
        }))
    );
    let follow = page.on_event(answer(
        3,
        reply(json!({"event": "unfreeze", "released": 1, "address": "0x85cc"})),
    ));
    assert_eq!(follow, Some(Effect::Send(Command::Writes)));
    page.on_event(answer(
        3,
        reply(json!({"event": "writes", "changes": [
            {"address": "0x85cc", "original": "6", "set": 7, "held": false}]})),
    ));
    assert!(!page.changed[0].held);
    // A tick that failed between commands: writing off, nothing held.
    page.changed[0].held = true;
    let notice = page.on_event(LaneEvent::Notice {
        session: 3,
        reply: reply(json!({"event": "freeze-stopped", "held": false,
                            "stopped": "read back 6",
                            "text": "STOPPED: read back 6. Every held value was released."})),
    });
    assert_eq!(notice, None);
    assert!(page.writing_stopped);
    assert!(!page.changed[0].held);
    assert_eq!(page.workshop_line.as_ref().map(|l| l.1), Some(true));
}

#[test]
fn a_scratch_state_is_saved_paused_and_restored_only_after_the_question() {
    let mut page = result_with_one_place(json!({"available": true}));
    assert_eq!(page.act(Action::RestoreState), None, "nothing saved yet");
    assert!(!page.confirm_restore);
    page.act(Action::ResumeGame);
    page.on_event(answer(3, ok("play")));
    assert_eq!(page.act(Action::SaveState), None, "needs a pause");
    page.act(Action::PauseGame);
    page.on_event(answer(3, ok("pause")));
    assert_eq!(
        page.act(Action::SaveState),
        Some(Effect::Send(Command::SaveState))
    );
    page.on_event(answer(
        3,
        reply(
            json!({"event": "save-state", "saved": true, "check_bytes": 32,
                     "text": "Saved a scratch state"}),
        ),
    ));
    assert_eq!(page.state_saved.as_deref(), Some("Saved a scratch state"));
    // Restore asks first; Cancel sends nothing.
    assert_eq!(page.act(Action::RestoreState), None);
    assert!(page.confirm_restore);
    assert_eq!(page.act(Action::CancelRestore), None);
    assert!(!page.confirm_restore);
    page.act(Action::RestoreState);
    assert_eq!(
        page.act(Action::ConfirmRestore),
        Some(Effect::Send(Command::RestoreState))
    );
    // Not confirmed: the state is not known, writing is off; only one more
    // restore (or Stop) is offered.
    page.on_event(answer(
        3,
        reply(
            json!({"event": "restore-state", "written": false, "stopped": "not confirmed",
                     "game": "unknown", "retry_restore": true}),
        ),
    ));
    assert!(page.writing_stopped && page.restore_retry);
    assert_eq!(page.game_state, GameState::Unknown);
    page.on_event(answer(3, reply(json!({"event": "writes", "changes": []}))));
    assert_eq!(page.act(Action::SetAt("0x85cc".into())), None);
    page.act(Action::RestoreState);
    assert_eq!(
        page.act(Action::ConfirmRestore),
        Some(Effect::Send(Command::RestoreState)),
        "one more restore, though the state is not known"
    );
    let follow = page.on_event(answer(
        3,
        reply(
            json!({"event": "restore-state", "restored": true, "check_bytes": 32,
                     "originals_cleared": 1, "game": "known",
                     "stopped": "after a state load"}),
        ),
    ));
    assert_eq!(follow, Some(Effect::Send(Command::Writes)));
    assert!(!page.restore_retry);
    assert!(
        page.writing_stopped,
        "W4: changing values ends after a restore"
    );
    assert_eq!(page.game_state, GameState::Paused);
    assert_eq!(page.last_set, None);
    // W3 nit: Undo follows the finder's word on whether it can be undone.
    page.on_event(answer(
        3,
        reply(json!({"event": "writes", "changes": [], "undo": 1, "undo_ready": false})),
    ));
    assert!(!page.undo_ready);
}

#[test]
fn saved_cheats_are_renamed_deleted_exported_and_imported_only_by_clicks() {
    let mut page = result_with_one_place(json!({"available": true}));
    assert_eq!(page.game_state, GameState::Paused);
    assert_eq!(
        page.act(Action::ShowSaved),
        Some(Effect::Send(Command::Saved))
    );
    let listed = reply(json!({"event": "saved", "cheats": [
            {"n": 1, "id": sid(1), "name": "Six lives", "label": "Sets 0x85cc to 6", "stage": 1,
             "stage_words": "imported, not verified here", "imported": true,
             "carried": "stage 3: seen elsewhere", "offered": true},
            {"n": 2, "id": sid(2), "name": "Lives", "label": "Holds 0x85cc at 6", "stage": 3,
             "stage_words": "seen to stay fixed in the game", "offered": true},
            {"n": 3, "id": sid(3), "name": "Other build", "label": "Sets 0x85cc to 9", "stage": 3,
             "stage_words": "seen to change the game", "offered": false}]}));
    page.on_event(answer(3, listed.clone()));
    let rows = page.saved.clone().unwrap();
    assert!(rows[0].imported && !rows[0].seen_to_work);
    assert_eq!(rows[0].carried.as_deref(), Some("stage 3: seen elsewhere"));
    assert!(!rows[1].imported && rows[1].seen_to_work);
    // §9.3: recorded for another core build: nothing is sent, and why is shown.
    assert!(!rows[2].offered);
    assert_eq!(page.act(Action::ApplySaved(cid(3))), None);
    assert_eq!(page.error.as_deref(), Some(NOT_OFFERED));
    page.error = None;
    // Importing or listing applies nothing; trying is the person's click.
    assert_eq!(
        page.act(Action::ApplySaved(cid(1))),
        Some(Effect::Send(Command::Apply(Which::Id(cid(1)))))
    );
    page.on_event(answer(
        3,
        reply(json!({"event": "apply", "written": true,
        "address": "0x85cc", "trying": true, "text": "Trying imported"})),
    ));
    assert_eq!(page.last_set.as_deref(), Some("0x85cc"));
    page.on_event(answer(3, reply(json!({"event": "writes", "changes": []}))));
    // A verified Yes shows the list again.
    page.act(Action::Seen(Seen::Yes));
    assert_eq!(
        page.on_event(answer(
            3,
            reply(json!({"event": "seen", "seen": "yes",
            "verified": true, "text": "Verified"}))
        )),
        Some(Effect::Send(Command::Saved))
    );
    page.on_event(answer(3, listed.clone()));
    // Rename: a field, then the command; the list is shown again.
    assert_eq!(page.act(Action::RenameSaved(cid(2))), None);
    assert_eq!(page.renaming, Some((cid(2), "Lives".to_string())));
    page.act(Action::SetRenameText("  ".into()));
    assert_eq!(page.act(Action::ConfirmRename), None, "empty name");
    page.act(Action::RenameSaved(cid(2)));
    page.act(Action::SetRenameText("Lives held".into()));
    match page.act(Action::ConfirmRename) {
        Some(Effect::Send(Command::Rename { which, name })) => {
            assert_eq!(which, Which::Id(cid(2)));
            assert_eq!(name.as_str(), "Lives held")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(page.renaming, None);
    assert_eq!(
        page.on_event(answer(
            3,
            reply(json!({"event": "rename", "renamed": true}))
        )),
        Some(Effect::Send(Command::Saved))
    );
    page.on_event(answer(3, listed.clone()));
    // Delete asks first; Cancel sends nothing.
    assert_eq!(page.act(Action::DeleteSaved(cid(2))), None);
    assert_eq!(page.deleting, Some(cid(2)));
    assert_eq!(page.act(Action::CancelDelete), None);
    assert_eq!(page.deleting, None);
    page.act(Action::DeleteSaved(cid(2)));
    assert_eq!(
        page.act(Action::ConfirmDelete),
        Some(Effect::Send(Command::Delete(Which::Id(cid(2)))))
    );
    assert_eq!(
        page.on_event(answer(
            3,
            reply(json!({"event": "delete", "deleted": true}))
        )),
        Some(Effect::Send(Command::Saved))
    );
    page.on_event(answer(3, listed.clone()));
    // Export and import need a file; spaces are kept, # is refused.
    assert_eq!(page.act(Action::ExportSaved(None)), None);
    assert!(page.error.as_deref().unwrap().contains("file"));
    page.act(Action::SetFileText("/tmp/a#b.json".into()));
    assert_eq!(page.act(Action::ImportFile), None);
    page.act(Action::SetFileText("/tmp/my cheats.json".into()));
    match page.act(Action::ExportSaved(None)) {
        Some(Effect::Send(Command::Export { which: None, path })) => {
            assert_eq!(path.as_str(), "/tmp/my cheats.json")
        }
        other => panic!("{other:?}"),
    }
    page.on_event(answer(3, reply(json!({"event": "export", "exported": 2}))));
    match page.act(Action::ExportSaved(Some(cid(1)))) {
        Some(Effect::Send(Command::Export { which, .. })) => {
            assert_eq!(which, Some(Which::Id(cid(1))))
        }
        other => panic!("{other:?}"),
    }
    page.on_event(answer(3, reply(json!({"event": "export", "exported": 1}))));
    assert!(matches!(
        page.act(Action::ImportFile),
        Some(Effect::Send(Command::Import(_)))
    ));
    assert_eq!(
        page.on_event(answer(
            3,
            reply(json!({"event": "import", "added": ["Six lives"]}))
        )),
        Some(Effect::Send(Command::Saved))
    );
    // A refused import is a warning and does not list again.
    page.on_event(answer(3, reply(json!({"event": "saved", "cheats": []}))));
    page.act(Action::ImportFile);
    assert_eq!(
        page.on_event(answer(
            3,
            reply(json!({"event": "import",
            "refused": "the file is for another game"}))
        )),
        None
    );
    assert_eq!(page.workshop_line.as_ref().map(|l| l.1), Some(true));
}

#[test]
fn play_with_saved_cheats_applies_only_chosen_cheats_by_click_and_reverifies_one() {
    let mut page = spectrum_page();
    let start = page.act(Action::PlayWithCheats);
    assert!(
        matches!(
            start,
            Some(Effect::Start {
                mode: Mode::Find,
                ..
            })
        ),
        "{start:?}"
    );
    page.started_as(4);
    // Started: stays paused, lists the saved cheats; nothing else is sent.
    let follow = page.on_event(LaneEvent::Started {
        session: 4,
        reply: Reply {
            text: "started".into(),
            json: json!({"writing": {"available": true}}),
        },
        owned: Vec::new(),
    });
    assert_eq!(follow, Some(Effect::Send(Command::Saved)));
    assert_eq!(page.screen, Screen::Play);
    assert_eq!(page.game_state, GameState::Paused);
    assert!(page.workshop_open());
    let listed = |picked: bool| {
        reply(json!({"event": "saved", "cheats": [
            {"n": 1, "id": sid(1), "name": "Lives", "label": "Sets 0x85cc to 7", "stage": 3, "kind": "set-once",
             "offered": true, "playable": true, "picked": picked},
            {"n": 2, "id": sid(2), "name": "Hold", "label": "Holds 0x85cd at 6", "stage": 3, "kind": "freeze",
             "offered": true, "playable": true, "picked": false},
            {"n": 3, "id": sid(3), "name": "Old build", "label": "Sets 0x85ce to 9", "stage": 3,
             "kind": "set-once", "offered": false, "reverify": true},
            {"n": 4, "id": sid(4), "name": "Imported", "label": "Sets 0x85cf to 1", "stage": 1,
             "kind": "set-once", "imported": true, "offered": true}]}))
    };
    assert_eq!(page.on_event(answer(4, listed(false))), None);
    let rows = page.saved.clone().unwrap();
    assert!(rows[0].playable && rows[1].freeze && rows[2].reverify && !rows[3].playable);
    // Nothing chosen: Apply cheats now sends nothing.
    assert_eq!(page.act(Action::ApplyPicked), None);
    assert!(page.error.is_some());
    // A tick is a command; the reply shows the list again.
    assert_eq!(
        page.act(Action::PickSaved(cid(1), true)),
        Some(Effect::Send(Command::Pick {
            which: Which::Id(cid(1)),
            on: true
        }))
    );
    assert_eq!(
        page.on_event(answer(4, reply(json!({"event": "pick", "picked": true})))),
        Some(Effect::Send(Command::Saved))
    );
    page.on_event(answer(4, listed(true)));
    // Freeze consent is the person's click, confirmed by the finder.
    assert_eq!(
        page.act(Action::AllowFreezes),
        Some(Effect::Send(Command::AllowFreezes))
    );
    page.on_event(answer(
        4,
        reply(json!({"event": "allow-freezes", "freeze_consent": true})),
    ));
    assert!(page.freeze_consent);
    // Apply cheats now: paused, then the finder's record of changes.
    assert_eq!(
        page.act(Action::ApplyPicked),
        Some(Effect::Send(Command::ApplyPicked))
    );
    assert_eq!(
        page.on_event(answer(
            4,
            reply(json!({"event": "apply-picked", "written": true, "applied": ["Lives"]}))
        )),
        Some(Effect::Send(Command::Writes))
    );
    assert_eq!(page.last_set, None, "verified cheats ask no question");
    page.on_event(answer(4, reply(json!({"event": "writes", "changes": []}))));
    // Re-verify the old-build cheat: then the usual question.
    assert_eq!(
        page.act(Action::ReverifySaved(cid(3))),
        Some(Effect::Send(Command::Reverify(Which::Id(cid(3)))))
    );
    page.on_event(answer(
        4,
        reply(
            json!({"event": "reverify", "written": true, "address": "0x85ce",
                     "trying": true, "reverify": true}),
        ),
    ));
    assert_eq!(page.last_set.as_deref(), Some("0x85ce"));
    page.on_event(answer(4, reply(json!({"event": "writes", "changes": []}))));
    // Not offered for re-verify: nothing sent.
    assert_eq!(page.act(Action::ReverifySaved(cid(1))), None);
    // Running: Apply and Re-verify ask for a pause first.
    page.game_state = GameState::Running;
    assert_eq!(page.act(Action::ApplyPicked), None);
    assert_eq!(page.act(Action::ReverifySaved(cid(3))), None);
    // Pause and resume keep the Play screen.
    assert_eq!(
        page.act(Action::PauseGame),
        Some(Effect::Send(Command::Pause))
    );
    page.on_event(answer(4, ok("pause")));
    assert_eq!(page.screen, Screen::Play);
    assert_eq!(page.game_state, GameState::Paused);
}

#[test]
fn an_import_shows_the_list_again_even_when_some_rows_were_not_imported() {
    let mut page = result_with_one_place(json!({"available": true}));
    page.act(Action::SetFileText("/tmp/x.json".into()));
    assert!(matches!(
        page.act(Action::ImportFile),
        Some(Effect::Send(Command::Import(_)))
    ));
    let follow = page.on_event(answer(
        3,
        reply(json!({"event": "import", "added": ["A"], "skipped": ["B"],
                     "refused": [{"name": "C", "why": "other game"}]})),
    ));
    assert_eq!(
        follow,
        Some(Effect::Send(Command::Saved)),
        "F-w5-import-refresh"
    );
    assert!(
        !page.workshop_line.as_ref().unwrap().1,
        "not shown as a refusal"
    );
}

#[test]
fn a_game_boy_number_above_255_asks_for_the_byte_order_and_then_starts() {
    let new_page = || {
        let mut page = FinderPage::new(7, Availability::for_launch(&core("gambatte"), &[]));
        assert!(matches!(
            page.act(Action::Start),
            Some(Effect::Start { .. })
        ));
        page.started_as(3);
        set_up(&mut page, 3);
        page.act(Action::LookFor(LookingFor::Number));
        page
    };
    // One byte has no order: nothing is asked.
    let mut page = new_page();
    page.act(Action::SetNumber("255".into()));
    assert!(!page.needs_order());
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u8 exact 255")))
    );
    for (order, line) in [
        (NumberOrder::Little, "order little"),
        (NumberOrder::Big, "order big"),
    ] {
        let mut page = new_page();
        page.act(Action::SetNumber("256".into()));
        assert!(page.needs_order());
        // Never assumed: without a choice nothing is sent.
        assert_eq!(page.act(Action::FirstSnapshot), None);
        assert!(page.error.as_deref().unwrap().contains("how the number"));
        assert!(!page.waiting);
        page.act(Action::SetOrder(order));
        assert_eq!(
            page.act(Action::FirstSnapshot),
            Some(Effect::Send(cmd(line)))
        );
        // One request at a time: the start waits for the order's reply.
        assert_eq!(page.act(Action::FirstSnapshot), None);
        assert_eq!(
            page.on_event(answer(3, ok("order"))),
            Some(Effect::Send(cmd("start u16 exact 256")))
        );
        assert!(page.waiting);
        let follow = page.on_event(answer(
            3,
            scan(0, 9, &[("start u16 exact 256", 9)], json!([])),
        ));
        assert_eq!(follow, Some(Effect::Send(Command::Play)));
        page.on_event(answer(3, ok("play")));
        assert_eq!(page.screen, Screen::Playing);
    }
    // A refused order starts nothing.
    let mut page = new_page();
    page.act(Action::SetNumber("300".into()));
    page.act(Action::SetOrder(NumberOrder::Big));
    page.act(Action::FirstSnapshot);
    let follow = page.on_event(LaneEvent::Answer {
        session: 3,
        request: 1,
        result: Err("no".into()),
    });
    assert_eq!(follow, None);
    assert_eq!(page.screen, Screen::Setup);
    // The Spectrum's order is measured: nothing is asked.
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(1);
    set_up(&mut page, 1);
    page.act(Action::LookFor(LookingFor::Number));
    page.act(Action::SetNumber("65535".into()));
    assert!(!page.needs_order());
    assert_eq!(
        page.act(Action::FirstSnapshot),
        Some(Effect::Send(cmd("start u16 exact 65535")))
    );
}

#[test]
fn the_scratch_state_note_gives_the_limit_the_finder_enforces() {
    let most = archivefs_core::cheat_finder::state_op::MAX_EDITED_BYTES;
    assert!(STATE_NOTE.contains(&format!("at most {most} at once")));
}

#[test]
fn values_released_by_a_scratch_state_are_no_longer_shown_as_frozen() {
    for (command, answered) in [
        (
            Command::SaveState,
            json!({"event": "save-state", "saved": true, "released": 1}),
        ),
        (
            Command::SaveState,
            json!({"event": "save-state", "written": false, "released": 1,
                   "refused": "memory could not be read"}),
        ),
        (
            Command::RestoreState,
            json!({"event": "restore-state", "written": false, "released": 1,
                   "refused": "pause the game first"}),
        ),
    ] {
        let mut page = result_with_one_place(json!({"available": true}));
        page.on_workshop_reply(
            Command::Writes,
            &reply(json!({"event": "writes", "changes": [
                {"address": "0x85cc", "original": "6", "set": 7, "held": true}]})),
        );
        assert!(page.changed[0].held);
        let follow = page.on_workshop_reply(command, &reply(answered.clone()));
        assert_eq!(follow, Some(Effect::Send(Command::Writes)), "{answered}");
        page.on_workshop_reply(
            Command::Writes,
            &reply(json!({"event": "writes", "changes": [
                {"address": "0x85cc", "original": "6", "set": 7, "held": false}]})),
        );
        assert!(!page.changed[0].held, "{answered}");
    }
    // Nothing released: nothing to refresh, still shown as held.
    let mut page = result_with_one_place(json!({"available": true}));
    let follow = page.on_workshop_reply(
        Command::SaveState,
        &reply(json!({"event": "save-state", "written": false, "refused": "too many"})),
    );
    assert_eq!(follow, None);
}

fn sid(n: u8) -> String {
    format!("{n:032x}")
}

fn cid(n: u8) -> CheatId {
    CheatId::parse(&sid(n)).unwrap()
}

#[test]
fn a_question_about_a_saved_cheat_never_moves_to_another_one() {
    let mut page = result_with_one_place(json!({"available": true}));
    let list = |ids: &[u8]| {
        let rows: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                json!({"n": i + 1, "id": sid(*id), "name": format!("Cheat {id}"), "stage": 3,
                       "label": "Sets 0x85cc to 6", "offered": true, "reverify": true})
            })
            .collect();
        reply(json!({"event": "saved", "cheats": rows}))
    };
    page.on_workshop_reply(Command::Saved, &list(&[1, 2, 3]));
    page.act(Action::DeleteSaved(cid(2)));
    // Cheat 1 is gone in another window: row 2 is now cheat 3.
    page.on_workshop_reply(Command::Saved, &list(&[2, 3]));
    assert_eq!(page.deleting, Some(cid(2)), "still about cheat 2");
    assert_eq!(
        page.act(Action::ConfirmDelete),
        Some(Effect::Send(Command::Delete(Which::Id(cid(2)))))
    );
    page.waiting = false;
    // Its cheat gone: the question is over, and nothing can be confirmed.
    page.act(Action::DeleteSaved(cid(2)));
    page.on_workshop_reply(Command::Saved, &list(&[3]));
    assert_eq!(page.deleting, None);
    assert_eq!(page.act(Action::ConfirmDelete), None);
    page.act(Action::RenameSaved(cid(3)));
    page.on_workshop_reply(Command::Saved, &list(&[1]));
    assert_eq!(page.renaming, None);
    assert_eq!(page.act(Action::ConfirmRename), None);
    // Refused because it is gone: the list is shown again.
    for sent in [
        Command::Delete(Which::Id(cid(3))),
        Command::Apply(Which::Id(cid(3))),
        Command::Reverify(Which::Id(cid(3))),
        Command::Pick {
            which: Which::Id(cid(3)),
            on: true,
        },
    ] {
        let follow = page.on_workshop_reply(
            sent,
            &reply(json!({"event": "x", "written": false, "gone": true,
                          "refused": "that cheat is no longer saved"})),
        );
        assert_eq!(follow, Some(Effect::Send(Command::Saved)));
        page.waiting = false;
    }
}

/// W7 (owner 2026-11-28): Game Boy scratch states stay off, so the page
/// does not offer the section there; the Spectrum keeps it (not in play).
#[test]
fn scratch_states_are_offered_for_the_spectrum_only() {
    let mut spectrum = spectrum_page();
    assert!(spectrum.states_offered());
    spectrum.play = true;
    assert!(!spectrum.states_offered());
    let game_boy = FinderPage::new(8, Availability::for_launch(&core("gambatte"), &[]));
    assert!(
        matches!(&game_boy.availability, Availability::Search { profile, .. } if profile.id == "game-boy-gambatte"),
        "{:?}",
        game_boy.availability
    );
    assert!(!game_boy.states_offered());
}

/// W8 (owner 2026-11-28): the RetroArch cheat file is offered on the Game
/// Boy only; it explains why set-once cheats cannot go in; "Write it" is
/// possible only after a plan the finder says can be written, and a result
/// never enables it again.
#[test]
fn the_retroarch_file_is_planned_first_and_written_only_from_a_writable_plan() {
    assert!(!spectrum_page().cht_offered());
    assert!(CHT_NOTE.contains("every frame") && CHT_NOTE.contains("stay usable here"));
    assert!(CHT_NOTE.contains("never replaced") && CHT_NOTE.contains("turned off"));
    assert!(CHT_NOTE.contains("remembers a cheat you turned on"));
    let mut page = FinderPage::new(8, Availability::for_launch(&core("gambatte"), &[]));
    assert!(page.cht_offered());
    assert!(matches!(
        page.act(Action::PlayWithCheats),
        Some(Effect::Start { .. })
    ));
    page.started_as(3);
    page.on_event(LaneEvent::Started {
        session: 3,
        reply: Reply {
            text: "started".into(),
            json: json!({"writing": {"available": true}}),
        },
        owned: Vec::new(),
    });
    page.on_event(answer(3, reply(json!({"event": "saved", "cheats": []}))));
    assert!(page.workshop_open());
    // No plan yet: nothing is written.
    assert_eq!(page.act(Action::WriteCht), None);
    assert_eq!(
        page.act(Action::PrepareCht),
        Some(Effect::Send(Command::RetroArchCht(ChtStep::Plan)))
    );
    // A plan whose file is already there cannot be written.
    page.on_event(answer(
        3,
        reply(
            json!({"event": "retroarch_cht", "written": false, "file": "different",
            "included": [{"name": "Level time held"}], "text": "already there"}),
        ),
    ));
    assert!(!page.cht.as_ref().unwrap().can_write);
    assert_eq!(page.act(Action::WriteCht), None);
    page.act(Action::PrepareCht);
    page.on_event(answer(
        3,
        reply(
            json!({"event": "retroarch_cht", "written": false, "file": "absent",
            "included": [{"name": "Level time held"}],
            "left_out": [{"name": "More level time", "why": "it changes the value once"}],
            "text": "plan"}),
        ),
    ));
    assert!(page.cht.as_ref().unwrap().can_write);
    assert_eq!(
        page.act(Action::WriteCht),
        Some(Effect::Send(Command::RetroArchCht(ChtStep::Write)))
    );
    page.on_event(answer(
        3,
        reply(
            json!({"event": "retroarch_cht", "written": true, "file": "absent",
            "included": [{"name": "Level time held"}], "text": "Wrote 1 cheat"}),
        ),
    ));
    let view = page.cht.clone().unwrap();
    assert!(!view.can_write && !view.warn && view.text == "Wrote 1 cheat");
    assert_eq!(page.act(Action::WriteCht), None);
    // W8.1: a file already there can be updated, only after a confirmation
    // and with exactly the previewed fingerprints.
    let (file, result) = ("ab".repeat(32), "cd".repeat(32));
    let plan = |closed: bool| {
        answer(
            3,
            reply(
                json!({"event": "retroarch_cht", "written": false, "file": "update",
                "file_sha256": file, "result_sha256": result, "retroarch_closed": closed,
                "included": [{"name": "Level time held"}], "text": "would add 1"}),
            ),
        )
    };
    page.act(Action::PrepareCht);
    page.on_event(plan(false));
    let view = page.cht.clone().unwrap();
    assert!(view.warn && view.update.is_none());
    page.act(Action::PrepareCht);
    page.on_event(plan(true));
    assert!(!page.cht.as_ref().unwrap().can_write);
    assert_eq!(page.act(Action::UpdateCht), None);
    assert_eq!(page.act(Action::AskUpdateCht), None);
    assert!(page.cht.as_ref().unwrap().confirming);
    page.act(Action::CancelUpdateCht);
    assert_eq!(page.act(Action::UpdateCht), None);
    page.act(Action::AskUpdateCht);
    assert_eq!(
        page.act(Action::UpdateCht),
        Some(Effect::Send(Command::RetroArchCht(ChtStep::Update {
            file: [0xab; 32],
            result: [0xcd; 32],
        })))
    );
    page.on_event(answer(
        3,
        reply(
            json!({"event": "retroarch_cht", "written": true, "file": "update",
            "file_sha256": file, "result_sha256": result, "text": "Added 1 cheat"}),
        ),
    ));
    let view = page.cht.clone().unwrap();
    assert!(view.update.is_none() && !view.confirming && !view.warn);
    // A plan with nothing to write cannot be written either.
    page.act(Action::PrepareCht);
    page.on_event(answer(
        3,
        reply(
            json!({"event": "retroarch_cht", "written": false, "file": "absent",
            "included": [], "text": "nothing"}),
        ),
    ));
    assert!(!page.cht.as_ref().unwrap().can_write);
}

// ------------------------------------------------- standalone emulator (PS2)

fn ps2_page(readiness: archivefs_core::cheat_finder::pine::player::Readiness) -> FinderPage {
    let profile = profiles::by_id(profiles::PCSX2_PROFILE_ID).unwrap();
    let mut page = FinderPage::new(7, Availability::for_standalone(profile));
    let install = |label: &str, flatpak: bool, config: &str| {
        archivefs_core::cheat_finder::pine::player::PlayersInstall {
            label: label.into(),
            flatpak,
            config: PathBuf::from(config),
            cards: Ok(vec![(1, PathBuf::from(config).join("memcards/Mcd001.ps2"))]),
        }
    };
    page.standalone = Some(Standalone::new(
        PathBuf::from("/games/game.iso"),
        readiness,
        vec![
            install("PCSX2 (native or AppImage)", false, "/home/p/.config/PCSX2"),
            install(
                "PCSX2 (Flatpak)",
                true,
                "/home/p/.var/app/net.pcsx2.PCSX2/config/PCSX2",
            ),
        ],
    ));
    page
}

#[test]
fn a_ps2_session_starts_with_what_the_player_chose() {
    use archivefs_core::cheat_finder::pine::player::Readiness;
    use archivefs_core::cheat_finder::standalone::SaveChoice;
    let mut page = ps2_page(Readiness::Ready {
        build: "a".repeat(64),
    });
    assert!(matches!(page.availability, Availability::Search { .. }));
    // Two installations: none is used until the player chooses one, and
    // then exactly that one's settings folder is the session's.
    assert_eq!(page.standalone.as_ref().unwrap().start().config, None);
    assert_eq!(page.act(Action::ChooseInstall(9)), None);
    assert_eq!(page.standalone.as_ref().unwrap().install, None);
    assert_eq!(page.act(Action::ChooseInstall(1)), None);
    assert_eq!(
        page.standalone.as_ref().unwrap().start().config,
        Some(PathBuf::from(
            "/home/p/.var/app/net.pcsx2.PCSX2/config/PCSX2"
        ))
    );
    // The default: copies of the player's cards, progress not kept.
    let start = page.standalone.as_ref().unwrap().start();
    assert_eq!(start.player.saves, SaveChoice::PlayersCopies);
    assert!(!start.player.keep_progress && !start.check_version && !start.player.blind);

    assert_eq!(page.act(Action::SetKeepProgress(true)), None);
    let start = page.standalone.as_ref().unwrap().start();
    assert!(start.player.keep_progress);

    // A fresh game never keeps progress, whatever was ticked before.
    assert_eq!(page.act(Action::SetFresh(true)), None);
    let start = page.standalone.as_ref().unwrap().start();
    assert_eq!(start.player.saves, SaveChoice::Fresh);
    assert!(!start.player.keep_progress);

    assert_eq!(page.act(Action::SetFresh(false)), None);
    let profile = page.profile.unwrap();
    assert_eq!(
        page.act(Action::Start),
        Some(Effect::Start {
            profile,
            mode: Mode::Find
        })
    );
    assert!(
        page.standalone
            .as_ref()
            .unwrap()
            .start()
            .player
            .keep_progress
    );
}

#[test]
fn the_ps2_version_check_runs_fresh_keeps_nothing_and_closes_like_a_probe() {
    use archivefs_core::cheat_finder::pine::player::Readiness;
    use archivefs_core::cheat_finder::standalone::SaveChoice;
    let mut page = ps2_page(Readiness::CheckRequired {
        build: "b".repeat(64),
    });
    page.act(Action::SetKeepProgress(true));
    let profile = page.profile.unwrap();
    assert_eq!(
        page.act(Action::CheckVersion),
        Some(Effect::Start {
            profile,
            mode: Mode::Probe
        })
    );
    let start = page.standalone.as_ref().unwrap().start();
    assert!(start.check_version && !start.player.keep_progress);
    assert_eq!(start.player.saves, SaveChoice::Fresh);
    // The refusal for an unchecked build names the button, not a command.
    assert!(start.how_to_check.contains(CHECK_VERSION));
}

#[test]
fn the_look_at_pcsx2_runs_off_the_interface_thread_and_keeps_the_players_choices() {
    use archivefs_core::cheat_finder::pine::player::Readiness;
    let ready = ps2_page(Readiness::Ready {
        build: "b".repeat(64),
    });
    let found = ready.standalone.clone().unwrap();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (woke, woken) = std::sync::mpsc::channel::<()>();
    let caller = std::thread::current().id();
    let answer = (found.readiness.clone(), found.installs.clone(), true);
    let mut page = ps2_page(Readiness::NotInstalled("not looked yet".into()));
    let mut looking = Standalone::look(
        PathBuf::from("/games/game.iso"),
        Some(found.installs[1].config.clone()),
        move || {
            assert_ne!(std::thread::current().id(), caller);
            wait.recv().unwrap();
            answer
        },
        move || woke.send(()).unwrap(),
    );
    looking.keep_progress = true;
    page.standalone = Some(looking);
    // Still looking: nothing answers yet and nothing can be started.
    page.standalone.as_mut().unwrap().poll();
    assert!(page.standalone.as_ref().unwrap().looking.is_some());
    assert_eq!(page.act(Action::Start), None);
    assert_eq!(page.act(Action::CheckVersion), None);
    go.send(()).unwrap();
    woken.recv().unwrap();
    let standalone = page.standalone.as_mut().unwrap();
    standalone.poll();
    assert!(standalone.looking.is_none());
    assert_eq!(standalone.readiness, found.readiness);
    assert_eq!(standalone.install, Some(1), "the earlier choice stays");
    assert!(standalone.system_wide);
    assert!(standalone.keep_progress);
    assert!(page.act(Action::Start).is_some());
}

// ------------------------------------------------ standalone emulator (Xbox)

fn xbox_page(fresh_available: bool) -> FinderPage {
    use super::xemu::{XemuInstall, XemuStandalone};
    let profile = profiles::by_id(profiles::XEMU_PROFILE_ID).unwrap();
    let mut page = FinderPage::new(7, Availability::for_standalone(profile));
    let install = |label: &str, usable: bool, config: &str| XemuInstall {
        play: false,
        label: label.into(),
        config: PathBuf::from(config),
        flatpak: config.contains(".var/app"),
        usable,
        why_not: if usable {
            String::new()
        } else {
            "no settings".into()
        },
    };
    let mut xemu = XemuStandalone::new(
        PathBuf::from("/games/halo.iso"),
        vec![
            install(
                "xemu on this computer",
                true,
                "/home/p/.local/share/xemu/xemu/xemu.toml",
            ),
            install(
                "xemu (Flatpak)",
                true,
                "/home/p/.var/app/app.xemu.xemu/data/xemu/xemu/xemu.toml",
            ),
            install("xemu (portable folder)", false, "/opt/xemu/xemu.toml"),
        ],
    );
    xemu.fresh_available = fresh_available;
    page.xemu = Some(xemu);
    page
}

#[test]
fn an_xbox_game_can_search_on_xemu_with_its_limits_noted() {
    let page = xbox_page(true);
    // The profile says "partly usable": the page offers the search and says so.
    assert!(matches!(
        page.availability,
        Availability::Search {
            limits: Some(_),
            ..
        }
    ));
}

#[test]
fn an_xbox_session_starts_only_on_an_installation_the_player_chose() {
    let mut page = xbox_page(true);
    // Two usable installations: none is used until the player chooses one.
    assert_eq!(page.xemu.as_ref().unwrap().start(false).config, None);
    assert_eq!(page.act(Action::Start), None, "nothing starts unchosen");
    assert_eq!(page.act(Action::PlayWithCheats), None);
    // An installation that cannot be used is refused, an unknown one too.
    assert_eq!(page.act(Action::ChooseInstall(2)), None);
    assert_eq!(page.act(Action::ChooseInstall(9)), None);
    assert_eq!(page.xemu.as_ref().unwrap().install, None);
    // The chosen one's own settings file is the session's.
    assert_eq!(page.act(Action::ChooseInstall(1)), None);
    assert_eq!(
        page.xemu.as_ref().unwrap().start(false).config,
        Some(PathBuf::from(
            "/home/p/.var/app/app.xemu.xemu/data/xemu/xemu/xemu.toml"
        ))
    );
    assert!(matches!(
        page.act(Action::Start),
        Some(Effect::Start {
            mode: Mode::Find,
            ..
        })
    ));
}

#[test]
fn play_with_saved_cheats_starts_the_same_xbox_session() {
    let mut page = xbox_page(true);
    assert_eq!(page.act(Action::ChooseInstall(0)), None);
    assert!(matches!(
        page.act(Action::PlayWithCheats),
        Some(Effect::Start {
            mode: Mode::Find,
            ..
        })
    ));
    assert!(page.play, "the page plays with the saved cheats");
}

#[test]
fn a_fresh_xbox_game_needs_the_blank_hard_disk() {
    let mut page = xbox_page(false);
    assert_eq!(page.act(Action::ChooseInstall(0)), None);
    // Chosen, but EmuWiz has no blank disk: the start stays on the player's own.
    assert_eq!(page.act(Action::SetFresh(true)), None);
    assert!(!page.xemu.as_ref().unwrap().start(false).fresh);
    let mut page = xbox_page(true);
    assert_eq!(page.act(Action::ChooseInstall(0)), None);
    assert_eq!(page.act(Action::SetFresh(true)), None);
    assert!(page.xemu.as_ref().unwrap().start(false).fresh);
    assert_eq!(page.act(Action::SetFresh(false)), None);
    assert!(!page.xemu.as_ref().unwrap().start(false).fresh);
}

#[test]
fn the_look_at_xemu_runs_off_the_interface_thread_and_keeps_the_players_choices() {
    use super::xemu::XemuStandalone;
    let found = xbox_page(true).xemu.unwrap();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (woke, woken) = std::sync::mpsc::channel::<()>();
    let caller = std::thread::current().id();
    let answer = (found.installs.clone(), true);
    let mut page = xbox_page(false);
    let mut looking = XemuStandalone::look(
        PathBuf::from("/games/halo.iso"),
        Some(found.installs[1].config.clone()),
        move || {
            assert_ne!(std::thread::current().id(), caller);
            wait.recv().unwrap();
            Ok(answer)
        },
        move || woke.send(()).unwrap(),
    );
    looking.fresh = true;
    page.xemu = Some(looking);
    // Still looking: nothing answers yet and nothing can be started.
    page.xemu.as_mut().unwrap().poll();
    assert!(page.xemu.as_ref().unwrap().looking.is_some());
    assert_eq!(page.act(Action::Start), None);
    assert_eq!(page.act(Action::PlayWithCheats), None);
    go.send(()).unwrap();
    woken.recv().unwrap();
    let xemu = page.xemu.as_mut().unwrap();
    xemu.poll();
    assert!(xemu.looking.is_none());
    assert_eq!(xemu.install, Some(1), "the earlier choice stays");
    assert!(xemu.fresh, "a fresh game stays chosen");
    assert!(page.act(Action::Start).is_some());
}

#[test]
fn the_retroarch_game_focus_hint_is_not_shown_for_an_xbox_session() {
    // Scroll Lock / Game Focus belong to RetroArch: xemu has neither.
    let xbox = xbox_page(true);
    let retroarch = FinderPage::new(7, Availability::NoProfile);
    // What one frame draws: the hint is a line of text, so a page that shows
    // it draws more than one that does not.
    let drawn = |page: &FinderPage| {
        let ctx = eframe::egui::Context::default();
        let output = ctx.run(eframe::egui::RawInput::default(), |ctx| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                super::screens::focus_hint(ui, page);
            });
        });
        output.shapes.len()
    };
    let (with_hint, without_hint) = (drawn(&retroarch), drawn(&xbox));
    assert!(
        with_hint > without_hint,
        "a RetroArch session shows the hint, an xemu session does not ({with_hint} vs {without_hint})"
    );
}

#[test]
fn what_the_start_has_to_say_is_kept_for_the_session_page() {
    let mut page = spectrum_page();
    page.act(Action::Start);
    page.started_as(3);
    let mut reply = ok("started");
    reply.json = json!({"event": "started", "notes": ["A folder from an earlier PS3 session is still here: /x."]});
    page.on_event(LaneEvent::Started {
        session: 3,
        reply,
        owned: Vec::new(),
    });
    assert_eq!(
        page.start_notes,
        ["A folder from an earlier PS3 session is still here: /x."]
    );
    // A start without notes shows none.
    let mut second = spectrum_page();
    second.act(Action::Start);
    second.started_as(4);
    second.on_event(LaneEvent::Started {
        session: 4,
        reply: ok("started"),
        owned: Vec::new(),
    });
    assert!(second.start_notes.is_empty());
}
