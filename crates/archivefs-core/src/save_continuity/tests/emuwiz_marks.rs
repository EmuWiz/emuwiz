//! A close the person forced through EmuWiz, and a save write the emulator's
//! own output proved failed: kept on the session, shown for what they are,
//! and never read as "saved". Without marks everything reads as before.

use super::super::session::*;
use super::super::status::*;
use std::cell::Cell;

struct Alive(Cell<bool>);

impl ProcessTable for Alive {
    fn start_ticks(&self, _: u32) -> Option<u64> {
        self.0.get().then_some(7)
    }
}

const DEVICE: &str = "dev";

fn mark(id: &str, content: &str) -> SaveMark {
    SaveMark {
        save_id: id.to_string(),
        label: id.to_string(),
        content_sha256: content.to_string(),
        last_changed_unix: None,
        before_launch: None,
        folder: None,
        path: None,
    }
}

struct World {
    _dir: tempfile::TempDir,
    journal: SessionJournal,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
        Self { _dir: dir, journal }
    }

    /// One whole RetroArch session over one save, ended with `exit`, with
    /// `marks` noted just before the end (as Blue does), saves compared.
    fn session(&self, exit: ExitObservation, marks: Option<EmuWizMarks>) -> SessionRecord {
        self.session_of("RetroArch", exit, marks)
    }

    fn session_of(
        &self,
        emulator: &str,
        exit: ExitObservation,
        marks: Option<EmuWizMarks>,
    ) -> SessionRecord {
        let table = Alive(Cell::new(true));
        let launch = SessionLaunch {
            emulator: emulator.to_string(),
            profile: "native".to_string(),
            ..Default::default()
        };
        let game = SessionGame {
            title: "Synthetic".into(),
            ..Default::default()
        };
        let before = [mark("srm-1", "v1")];
        let session = self.journal.request(game, launch, before.to_vec()).unwrap();
        self.journal
            .mark_started(&session.session_id, 100, &table)
            .unwrap();
        if let Some(marks) = marks {
            self.journal
                .record_emuwiz_marks(&session.session_id, &marks)
                .unwrap();
        }
        table.0.set(false);
        self.journal
            .mark_ended(&session.session_id, exit, Some(&before), &table)
            .unwrap()
    }

    fn preceding(&self) -> PrecedingSession {
        self.preceding_of("RetroArch")
    }

    fn preceding_of(&self, emulator: &str) -> PrecedingSession {
        preceding_session(
            &self.journal.all(),
            DEVICE,
            emulator,
            "native",
            &[mark("srm-1", "v1")],
        )
    }
}

fn forced() -> Option<EmuWizMarks> {
    Some(EmuWizMarks {
        forced_close: true,
        save_write_failed: None,
    })
}

#[test]
fn a_close_forced_through_emuwiz_is_shown_as_forced_never_as_saved() {
    let world = World::new();
    // RetroArch ends with status 1 on the second request (issue #528).
    let session = world.session(ExitObservation::Code(1), forced());
    assert!(session.forced_by_emuwiz());
    assert!(session.needs_attention());
    assert_eq!(
        session.status_line(),
        "You closed this by force. The last in-game save may not have been written"
    );

    let preceding = world.preceding();
    assert_eq!(
        preceding,
        PrecedingSession::ForcedStop {
            session_id: session.session_id,
            signal: 15,
            by_emuwiz: true,
            save_write_failed: None,
        }
    );
    assert_eq!(preceding.advisory(), Advisory::Warning);
    assert!(!preceding.clean());
    let warning = preceding.warning().unwrap();
    assert_eq!(warning, FORCED_BY_EMUWIZ);
    assert!(warning.contains("may not have been written"));
    // Saves written earlier are still good: nothing says all was lost.
    assert!(warning.contains("earlier in that session are not affected"));
    let lower = warning.to_lowercase();
    assert!(!lower.contains("all progress") && !lower.contains("everything"));
}

#[test]
fn a_failed_write_the_output_proved_is_named_after_a_forced_close() {
    let world = World::new();
    let session = world.session(
        ExitObservation::Code(1),
        Some(EmuWizMarks {
            forced_close: true,
            save_write_failed: Some("Save state could not be written".into()),
        }),
    );
    assert_eq!(
        session.status_line(),
        "You closed this by force. A save could not be written: Save state could not be written"
    );
    let warning = world.preceding().warning().unwrap();
    assert!(warning.contains("You closed the emulator by force"));
    assert!(warning.contains("(Save state could not be written)"));
    assert!(warning.contains("earlier are not affected"));
}

#[test]
fn a_force_request_followed_by_a_normal_close_is_not_called_forced() {
    let world = World::new();
    // The request reached it, but it closed with status 0: it may have
    // been closing anyway. Only what is known is said.
    let session = world.session(ExitObservation::Code(0), forced());
    assert!(!session.forced_by_emuwiz());
    assert!(!session.status_line().contains("force"));
    assert!(!matches!(
        world.preceding(),
        PrecedingSession::ForcedStop { .. }
    ));
}

#[test]
fn an_unreadable_exit_status_does_not_prove_a_forced_close() {
    let world = World::new();
    let session = world.session(ExitObservation::Unavailable, forced());
    assert!(!session.forced_by_emuwiz());
}

#[test]
fn without_marks_an_ordinary_exit_reads_exactly_as_before() {
    let plain = World::new();
    let unmarked = plain.session(ExitObservation::Code(1), None);
    let empty = World::new();
    let marked_empty = empty.session(ExitObservation::Code(1), Some(EmuWizMarks::default()));
    // Empty marks write nothing: the record stays "not known".
    assert_eq!(marked_empty.emuwiz_marks, None);
    assert_eq!(unmarked.status_line(), marked_empty.status_line());
    assert!(!unmarked.forced_by_emuwiz());
    let (a, b) = (plain.preceding(), empty.preceding());
    assert!(!matches!(a, PrecedingSession::ForcedStop { .. }), "{a:?}");
    assert_eq!(a.sentence(), b.sentence());
    assert_eq!(a.advisory(), b.advisory());
}

#[test]
fn a_failed_write_without_a_forced_close_is_added_to_an_uncertain_end() {
    let world = World::new();
    let session = world.session(
        ExitObservation::Code(1),
        Some(EmuWizMarks {
            forced_close: false,
            save_write_failed: Some("Save state could not be written".into()),
        }),
    );
    assert!(!session.forced_by_emuwiz());
    assert!(session.needs_attention());
    assert!(
        session
            .status_line()
            .ends_with(". A save could not be written: Save state could not be written"),
        "{}",
        session.status_line()
    );
    match world.preceding() {
        PrecedingSession::ExitNotSeen { detail, .. } => assert!(
            detail.ends_with(
                "the emulator also reported that a save could not be written (Save state could not be written)"
            ),
            "{detail}"
        ),
        other => panic!("RetroArch's status 1 is not interpreted: {other:?}"),
    }
}

#[test]
fn marks_are_refused_for_a_launch_that_never_started_an_emulator() {
    let world = World::new();
    let session = world
        .journal
        .request(SessionGame::default(), SessionLaunch::default(), Vec::new())
        .unwrap();
    assert!(
        world
            .journal
            .record_emuwiz_marks(&session.session_id, &forced().unwrap())
            .is_err()
    );
    assert_eq!(
        world.journal.get(&session.session_id).unwrap().emuwiz_marks,
        None
    );
}

#[test]
fn records_from_before_the_marks_still_load_as_not_known() {
    let world = World::new();
    let session = world.session(ExitObservation::Code(1), None);
    let json = serde_json::to_value(&session).unwrap();
    assert!(
        json.get("emuwiz_marks").is_none(),
        "nothing written without marks"
    );
    let old: SessionRecord = serde_json::from_value(json).unwrap();
    assert_eq!(old.emuwiz_marks, None);
    assert!(!old.forced_by_emuwiz());
    assert_eq!(old.save_write_failed(), None);
}

/// `PrecedingSession::ForcedStop` as the installed version knows it.
#[derive(serde::Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case", tag = "outcome")]
enum InstalledPreceding {
    ForcedStop { session_id: String, signal: i32 },
}

/// The fields of a session record the installed version needs, read the way
/// it reads them (unknown fields ignored).
#[derive(serde::Deserialize)]
struct InstalledRecord {
    format_version: u32,
    session_id: String,
}

#[test]
fn the_installed_version_still_reads_records_and_snapshots_with_the_marks() {
    let world = World::new();
    let session = world.session(ExitObservation::Code(1), forced());
    let json = serde_json::to_string(&session).unwrap();
    assert!(json.contains("\"emuwiz_marks\""));
    let installed: InstalledRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(installed.format_version, SESSION_FORMAT_VERSION);
    assert_eq!(installed.session_id, session.session_id);

    let preceding = serde_json::to_string(&world.preceding()).unwrap();
    assert!(preceding.contains("\"by_emuwiz\":true"));
    assert_eq!(
        serde_json::from_str::<InstalledPreceding>(&preceding).unwrap(),
        InstalledPreceding::ForcedStop {
            session_id: session.session_id,
            signal: 15,
        }
    );
    // And a snapshot written before this change reads back unchanged.
    let older = r#"{"outcome":"forced_stop","session_id":"s","signal":9}"#;
    assert_eq!(
        serde_json::from_str::<PrecedingSession>(older).unwrap(),
        PrecedingSession::ForcedStop {
            session_id: "s".into(),
            signal: 9,
            by_emuwiz: false,
            save_write_failed: None,
        }
    );
}

fn failed_write() -> Option<EmuWizMarks> {
    Some(EmuWizMarks {
        forced_close: false,
        save_write_failed: Some("Save state could not be written".into()),
    })
}

#[test]
fn a_failed_write_after_a_normal_close_is_a_warning_not_a_clean_exit() {
    let world = World::new();
    // An emulator whose status 0 is believed (the test list), closed
    // normally, saves compared: a clean exit, except for the failed write.
    let session = world.session_of("ProbeEmu", ExitObservation::Code(0), failed_write());
    let preceding = world.preceding_of("ProbeEmu");
    assert_eq!(
        preceding,
        PrecedingSession::CleanExit {
            session_id: session.session_id,
            save_write_failed: Some("Save state could not be written".into()),
        }
    );
    assert_eq!(preceding.advisory(), Advisory::Warning);
    assert!(!preceding.clean(), "never a clean recovery point");
    let warning = preceding.warning().unwrap();
    assert!(
        warning.contains(
            "reported that a save could not be written (Save state could not be written)"
        ),
        "{warning}"
    );
    assert!(warning.contains("This copy may not include your most recent progress"));
    assert_eq!(describe_preceding(Some(&preceding)), warning);

    // The same session without the mark is the ordinary clean exit.
    let plain = World::new();
    plain.session_of("ProbeEmu", ExitObservation::Code(0), None);
    let clean = plain.preceding_of("ProbeEmu");
    assert!(clean.clean());
    assert_eq!(clean.advisory(), Advisory::None);
    assert_eq!(clean.warning(), None);
}

#[test]
fn a_failed_write_after_an_error_exit_is_named_in_the_warning() {
    let world = World::new();
    world.session_of("ProbeEmu", ExitObservation::Code(3), failed_write());
    let preceding = world.preceding_of("ProbeEmu");
    assert!(matches!(
        &preceding,
        PrecedingSession::ErrorExit {
            code: 3,
            save_write_failed: Some(_),
            ..
        }
    ));
    let warning = preceding.warning().unwrap();
    assert!(warning.contains("ended with status 3"));
    assert!(warning.contains("a save could not be written (Save state could not be written)"));
}

#[test]
fn older_snapshots_of_a_clean_or_error_exit_read_back_unchanged() {
    let clean = r#"{"outcome":"clean_exit","session_id":"s"}"#;
    assert_eq!(
        serde_json::from_str::<PrecedingSession>(clean).unwrap(),
        PrecedingSession::CleanExit {
            session_id: "s".into(),
            save_write_failed: None,
        }
    );
    let error = r#"{"outcome":"error_exit","session_id":"s","code":1}"#;
    assert_eq!(
        serde_json::from_str::<PrecedingSession>(error).unwrap(),
        PrecedingSession::ErrorExit {
            session_id: "s".into(),
            code: 1,
            save_write_failed: None,
        }
    );
    // And without a failure nothing new is written for older readers.
    let written = serde_json::to_string(&PrecedingSession::CleanExit {
        session_id: "s".into(),
        save_write_failed: None,
    })
    .unwrap();
    assert_eq!(written, clean);
}

/// The person's word that a game worked is kept on the session and can be
/// taken back; it changes nothing about how the session ended.
#[test]
fn confirming_that_a_game_worked_changes_nothing_else_in_the_record() {
    let world = World::new();
    let session = world.session(ExitObservation::Code(1), None);
    assert_eq!(session.confirmed_working_unix, None, "never by itself");
    let before = world.preceding();
    let told = world
        .journal
        .confirm_working(&session.session_id, true)
        .unwrap();
    assert!(told.confirmed_working_unix.is_some());
    assert_eq!(world.journal.get(&session.session_id).unwrap(), told);
    assert_eq!(world.preceding(), before, "save safety reads it as before");
    let back = world
        .journal
        .confirm_working(&session.session_id, false)
        .unwrap();
    assert_eq!(back, session, "nothing else was touched");
}

#[test]
fn a_session_that_is_not_over_cannot_be_confirmed() {
    let world = World::new();
    let launch = SessionLaunch {
        emulator: "RetroArch".to_string(),
        profile: "native".to_string(),
        ..Default::default()
    };
    let asked = world
        .journal
        .request(SessionGame::default(), launch, Vec::new())
        .unwrap();
    assert!(
        world
            .journal
            .confirm_working(&asked.session_id, true)
            .is_err()
    );
    world
        .journal
        .mark_never_started(&asked.session_id, "test")
        .unwrap();
    assert!(
        world
            .journal
            .confirm_working(&asked.session_id, true)
            .is_err()
    );
}
