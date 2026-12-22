//! Play history over the session journal. Every folder is a temporary one.

use super::super::ContinuityError;
use super::super::session::{
    ExitObservation, ProcessTable, SaveMark, SessionEnd, SessionGame, SessionJournal,
    SessionLaunch, SessionRecord, SessionState, preceding_session,
};
use super::super::status::PrecedingSession;
use super::*;
use std::cell::Cell;
use std::fs;
use std::path::Path;

thread_local! {
    /// Record names `examine` cannot read, on this test's thread only.
    static EXAMINE_FAILS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The seam: `examine` treats `name` as unreadable just now.
pub(super) fn examine_fails_for(name: &str) -> bool {
    EXAMINE_FAILS.with(|names| names.borrow().iter().any(|failing| failing == name))
}

/// One emulator process, alive or not.
struct Alive(Cell<bool>);

impl ProcessTable for Alive {
    fn start_ticks(&self, _: u32) -> Option<u64> {
        self.0.get().then_some(7)
    }
}

const DEVICE: &str = "device-a";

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

fn launch_of(emulator: &str, profile: &str) -> SessionLaunch {
    SessionLaunch {
        emulator: emulator.into(),
        profile: profile.into(),
        ..Default::default()
    }
}

/// One whole launch through the journal, as Blue records it: requested,
/// started, ended with `exit`, saves compared afterwards when `after` is
/// given. The journal settles it (and play history trims) on its own.
fn played(
    journal: &SessionJournal,
    launch: SessionLaunch,
    before: &[SaveMark],
    exit: ExitObservation,
    after: Option<&[SaveMark]>,
) -> SessionRecord {
    let table = Alive(Cell::new(true));
    let session = journal
        .request(game(1, "Synthetic"), launch, before.to_vec())
        .unwrap();
    journal
        .mark_started(&session.session_id, 100, &table)
        .unwrap();
    table.0.set(false);
    journal
        .mark_ended(&session.session_id, exit, after, &table)
        .unwrap()
}

/// A launch that is running now.
fn running(journal: &SessionJournal, launch: SessionLaunch, before: &[SaveMark]) -> SessionRecord {
    let table = Alive(Cell::new(true));
    let session = journal
        .request(game(1, "Running"), launch, before.to_vec())
        .unwrap();
    journal
        .mark_started(&session.session_id, 100, &table)
        .unwrap()
}

/// What save safety says about `current` for that emulator and profile.
fn status(root: &Path, emulator: &str, profile: &str, current: &[SaveMark]) -> PrecedingSession {
    let journal = SessionJournal::open(root, DEVICE).unwrap();
    preceding_session(&journal.all(), DEVICE, emulator, profile, current)
}

fn game(id: i64, title: &str) -> SessionGame {
    SessionGame {
        library_id: Some(id),
        title: title.into(),
        product_code: None,
        content_path: None,
    }
}

fn retroarch() -> SessionLaunch {
    SessionLaunch {
        emulator: "RetroArch".into(),
        profile: "native".into(),
        core: Some("snes9x".into()),
        ..Default::default()
    }
}

fn file_name(record: &SessionRecord) -> String {
    format!(
        "{:012}-{:09}-{}.json",
        record.requested_unix, record.requested_order, record.session_id
    )
}

/// Rewrites a record as the journal would after it settled.
fn settle(root: &Path, record: &SessionRecord, state: SessionState, end: Option<SessionEnd>) {
    let mut record = record.clone();
    record.state = state;
    record.started_unix = Some(record.requested_unix);
    record.ended_unix = Some(record.requested_unix + 90);
    record.end = end;
    fs::write(
        root.join("sessions").join(file_name(&record)),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let _ = fs::remove_file(root.join("sessions-open").join(file_name(&record)));
}

fn record_files(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("sessions"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().into_string().unwrap())
        .filter(|name| is_record_name(name))
        .collect();
    names.sort();
    names
}

fn finished(journal: &SessionJournal, root: &Path, id: i64) -> SessionRecord {
    let record = journal
        .request(game(id, "Game"), retroarch(), Vec::new())
        .unwrap();
    settle(root, &record, SessionState::Ended, Some(SessionEnd::Clean));
    record
}

#[test]
fn recording_is_on_by_default_and_each_launch_becomes_an_entry() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    assert!(history.is_enabled());
    // Nothing recorded yet, and reading creates nothing.
    assert!(history.recent(10).is_empty());
    assert!(!dir.path().join("sessions").exists());

    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let played = journal
        .request(game(7, "Manhunt"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &played,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    let failed = journal
        .request(game(8, "Okami"), retroarch(), Vec::new())
        .unwrap();
    journal
        .mark_never_started(&failed.session_id, "no core")
        .unwrap();

    let entries = history.recent(10);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title, "Okami");
    assert_eq!(entries[0].outcome, PlayOutcome::FailedToStart);
    assert_eq!(entries[1].library_id, Some(7));
    assert_eq!(entries[1].emulator, "RetroArch");
    assert_eq!(entries[1].core.as_deref(), Some("snes9x"));
    assert_eq!(entries[1].outcome, PlayOutcome::Exited);
    assert_eq!(entries[1].duration_seconds, Some(90));
}

#[test]
fn switched_off_launches_are_recorded_for_save_safety_and_not_kept_as_history() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    let before_off = finished(&journal, dir.path(), 1);

    history.set_enabled(false).unwrap();
    assert!(!history.is_enabled());
    // Idempotent: the list of what came before is not rewritten.
    history.set_enabled(false).unwrap();
    // Recording carries on: save safety reads these records.
    let v1 = [mark("save-1", "v1")];
    let mut last = None;
    for _ in 0..4 {
        // An emulator whose exit status is taken at its word.
        last = Some(played(
            &journal,
            launch_of("ProbeEmu", "native"),
            &v1,
            ExitObservation::Code(0),
            Some(&v1),
        ));
    }
    let last = last.unwrap();
    // Nothing is shown while off, and only the last session of the
    // emulator was kept from the launches made while off; what was
    // recorded before switching off stays until it is cleared.
    assert!(history.recent(10).is_empty());
    assert!(history.recently_played(10).is_empty());
    assert_eq!(
        record_files(dir.path()),
        vec![file_name(&before_off), file_name(&last)]
    );
    assert_eq!(history.summary().clearable, 1);
    assert_eq!(
        status(dir.path(), "ProbeEmu", "native", &v1),
        PrecedingSession::CleanExit {
            session_id: last.session_id.clone(),
            save_write_failed: None,
        }
    );

    // Switched on again: what was kept while off is not shown.
    history.set_enabled(true).unwrap();
    assert!(history.is_enabled());
    history.set_enabled(true).unwrap();
    let shown: Vec<_> = history
        .recent(10)
        .into_iter()
        .map(|e| e.session_id)
        .collect();
    assert_eq!(shown, vec![before_off.session_id.clone()]);
    let next = journal
        .request(game(2, "Other"), retroarch(), Vec::new())
        .unwrap();
    assert_eq!(history.recent(10)[0].session_id, next.session_id);
    assert_eq!(history.recent(10).len(), 2);
}

#[test]
fn switched_off_a_crash_and_a_clean_exit_are_detected_as_when_on() {
    let outcomes = [true, false].map(|on| {
        let dir = tempfile::tempdir().unwrap();
        PlayHistory::at(dir.path()).set_enabled(on).unwrap();
        let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
        let v1 = [mark("save-1", "v1")];
        let v2 = [mark("save-1", "v2")];
        // A clean session, then other emulators in between.
        let clean = played(
            &journal,
            launch_of("ProbeEmu", "native"),
            &v1,
            ExitObservation::Code(0),
            Some(&v2),
        );
        played(
            &journal,
            launch_of("OtherEmu", "native"),
            &[],
            ExitObservation::Code(0),
            Some(&[]),
        );
        let after_clean = status(dir.path(), "ProbeEmu", "native", &v2);
        assert_eq!(
            after_clean,
            PrecedingSession::CleanExit {
                session_id: clean.session_id.clone(),
                save_write_failed: None,
            },
            "history on: {on}"
        );
        // Then a crash half-way through a write.
        let crashed = played(
            &journal,
            launch_of("ProbeEmu", "native"),
            &v2,
            ExitObservation::Signal {
                signal: 11,
                core_dumped: true,
            },
            None,
        );
        for _ in 0..3 {
            played(
                &journal,
                launch_of("OtherEmu", "native"),
                &[],
                ExitObservation::Code(0),
                Some(&[]),
            );
        }
        let after_crash = status(dir.path(), "ProbeEmu", "native", &[mark("save-1", "torn")]);
        assert_eq!(
            after_crash,
            PrecedingSession::FatalSignal {
                session_id: crashed.session_id.clone(),
                signal: 11
            },
            "history on: {on}"
        );
        // A session still running when EmuWiz looks is kept and reported
        // as open, never as clean.
        running(&journal, launch_of("ProbeEmu", "native"), &v2);
        let while_running = status(dir.path(), "ProbeEmu", "native", &v2);
        assert!(matches!(while_running, PrecedingSession::Unknown { .. }));
        (record_files(dir.path()).len(), while_running)
    });
    // On, everything is kept (7 launches); off, only the save-safety records:
    // the running session and the last finished one of each emulator.
    assert_eq!(outcomes[0].0, 7);
    assert_eq!(outcomes[1].0, 3);
    assert_eq!(outcomes[0].1, outcomes[1].1);
}

#[test]
fn switched_off_many_launches_leave_only_the_save_safety_records() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    history.set_enabled(false).unwrap();
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    let mut last_retroarch = None;
    let mut last_pcsx2 = None;
    for round in 0..15 {
        let content = format!("v{round}");
        let saves = [mark("save-1", &content)];
        last_retroarch = Some(played(
            &journal,
            launch_of("RetroArch", "native"),
            &saves,
            ExitObservation::Code(0),
            Some(&saves),
        ));
        // The same emulator under another spelling is the same scope.
        last_pcsx2 = Some(played(
            &journal,
            launch_of(if round % 2 == 0 { "PCSX2" } else { "pcsx2" }, "Flatpak"),
            &saves,
            ExitObservation::Signal {
                signal: 9,
                core_dumped: false,
            },
            None,
        ));
        // A launch whose emulator never started is never kept.
        let failed = journal
            .request(game(3, "Failed"), launch_of("PCSX2", "flatpak"), Vec::new())
            .unwrap();
        journal
            .mark_never_started(&failed.session_id, "missing BIOS")
            .unwrap();
    }
    let open = running(&journal, launch_of("RetroArch", "native"), &[]);
    let mut expected = vec![
        file_name(&last_retroarch.unwrap()),
        file_name(&last_pcsx2.unwrap()),
        file_name(&open),
    ];
    expected.sort();
    assert_eq!(record_files(dir.path()), expected);
    assert!(history.recent(100).is_empty());
    assert_eq!(history.summary(), HistorySummary::default());
}

#[test]
fn clearing_keeps_the_save_safety_status_and_a_running_session() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    let v1 = [mark("save-1", "v1")];
    let v2 = [mark("save-1", "v2")];
    let card = [mark("card", "c1")];
    for _ in 0..3 {
        played(
            &journal,
            launch_of("ProbeEmu", "native"),
            &v1,
            ExitObservation::Code(0),
            Some(&v1),
        );
    }
    played(
        &journal,
        launch_of("ProbeEmu", "native"),
        &v1,
        ExitObservation::Code(0),
        Some(&v2),
    );
    played(
        &journal,
        launch_of("PCSX2", "flatpak"),
        &card,
        ExitObservation::Signal {
            signal: 11,
            core_dumped: false,
        },
        None,
    );
    let open = running(&journal, launch_of("Dolphin", "native"), &v1);
    let probe = status(dir.path(), "ProbeEmu", "native", &v2);
    let pcsx2 = status(dir.path(), "PCSX2", "flatpak", &card);
    assert!(matches!(probe, PrecedingSession::CleanExit { .. }));
    assert!(matches!(pcsx2, PrecedingSession::FatalSignal { .. }));
    assert_eq!(history.summary().clearable, 5);

    let outcome = history.clear().unwrap();
    assert_eq!(outcome.removed, 5);
    assert_eq!(outcome.kept_for_save_safety, 2);
    assert_eq!(outcome.kept_open, 1);
    assert_eq!(outcome.failed, 0);
    assert_eq!(record_files(dir.path()).len(), 3);
    // The status is exactly what it was.
    assert_eq!(status(dir.path(), "ProbeEmu", "native", &v2), probe);
    assert_eq!(status(dir.path(), "PCSX2", "flatpak", &card), pcsx2);
    // Play history shows only the game still running; nothing else counts.
    let shown: Vec<_> = history
        .recent(10)
        .into_iter()
        .map(|e| e.session_id)
        .collect();
    assert_eq!(shown, vec![open.session_id.clone()]);
    assert_eq!(history.summary().clearable, 0);
    assert_eq!(history.clear().unwrap().removed, 0);
    // The running session carries on and ends as it would have.
    assert_eq!(
        journal.get(&open.session_id).unwrap().state,
        SessionState::Started
    );
    let table = Alive(Cell::new(false));
    journal
        .mark_ended(
            &open.session_id,
            ExitObservation::Code(0),
            Some(&v1),
            &table,
        )
        .unwrap();
    assert_eq!(
        status(dir.path(), "Dolphin", "native", &v1),
        PrecedingSession::CleanExit {
            session_id: open.session_id.clone(),
            save_write_failed: None,
        }
    );
    // A later launch is history again.
    assert_eq!(history.recent(10).len(), 1);
    // Switching off and on again never brings cleared entries back.
    history.set_enabled(false).unwrap();
    history.set_enabled(true).unwrap();
    assert_eq!(history.recent(10).len(), 1);
}

#[test]
fn an_unreadable_hidden_list_shows_nothing_rather_than_cleared_entries() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    finished(&journal, dir.path(), 1);
    fs::create_dir(dir.path().join(HIDDEN_LIST)).unwrap();
    let history = PlayHistory::at(dir.path());
    assert!(history.recent(10).is_empty());
    assert_eq!(history.summary(), HistorySummary::default());
    // Clearing cannot record what it hides, so it removes nothing.
    assert!(history.clear().is_err());
    assert_eq!(record_files(dir.path()).len(), 1);
}

#[test]
fn an_unreadable_switch_counts_as_off_and_a_foreign_one_is_not_removed() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    // A folder where the switch file would be: still "off", and switching
    // on refuses rather than remove something EmuWiz did not make.
    fs::create_dir(dir.path().join(RECORDING_OFF_MARKER)).unwrap();
    assert!(!history.is_enabled());
    assert!(matches!(
        history.set_enabled(true),
        Err(ContinuityError::Refused(_))
    ));
    assert!(dir.path().join(RECORDING_OFF_MARKER).is_dir());
}

#[test]
fn clearing_removes_finished_records_only() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    // Every record is made in order; the newest is the last one.
    let mut made: Vec<SessionRecord> = (0..3)
        .map(|id| finished(&journal, dir.path(), id))
        .collect();
    let last = made.pop().unwrap();
    let running = journal
        .request(game(9, "Running"), retroarch(), Vec::new())
        .unwrap();
    history.set_enabled(false).unwrap();

    // Things that are not records, inside and beside the folder.
    let sessions = dir.path().join("sessions");
    fs::write(sessions.join("notes.txt"), b"keep").unwrap();
    let target = outside.path().join("precious.json");
    fs::write(&target, br#"{"state":"ended"}"#).unwrap();
    let linked = "000000000001-000000001-0123456789abcdef.json";
    std::os::unix::fs::symlink(&target, sessions.join(linked)).unwrap();
    fs::create_dir(sessions.join("000000000002-000000001-0123456789abcdef.json")).unwrap();
    fs::write(dir.path().join("installation.json"), b"{}").unwrap();

    let summary = history.summary();
    assert_eq!(summary.clearable, 3);
    assert_eq!(summary.open, 1);

    let outcome = history.clear().unwrap();
    assert_eq!(outcome.removed, 3);
    assert_eq!(outcome.kept_open, 1);
    // The last finished session of the emulator stays, not shown.
    assert_eq!(outcome.kept_for_save_safety, 1);
    assert_eq!(outcome.failed, 0);
    assert_eq!(
        record_files(dir.path()),
        vec![
            "000000000001-000000001-0123456789abcdef.json".to_string(),
            "000000000002-000000001-0123456789abcdef.json".to_string(),
            file_name(&last),
            file_name(&running),
        ]
    );
    assert!(sessions.join(linked).is_symlink());
    assert_eq!(fs::read(&target).unwrap(), br#"{"state":"ended"}"#);
    assert_eq!(fs::read(sessions.join("notes.txt")).unwrap(), b"keep");
    assert!(dir.path().join("installation.json").exists());
    // The switch is not history.
    assert!(!history.is_enabled());
    // The running game's session carries on.
    assert_eq!(
        journal.get(&running.session_id).unwrap().state,
        SessionState::Requested
    );
    // No staging file is left behind.
    assert!(fs::read_dir(&sessions).unwrap().flatten().all(|entry| {
        !entry
            .file_name()
            .to_string_lossy()
            .starts_with(STAGED_PREFIX)
    }));
    assert_eq!(history.clear().unwrap().removed, 0);
}

#[test]
fn clearing_nothing_recorded_is_not_an_error_and_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path().join("save-continuity"));
    assert_eq!(history.clear().unwrap(), ClearOutcome::default());
    assert_eq!(history.summary(), HistorySummary::default());
    assert!(!dir.path().join("save-continuity").exists());
}

#[test]
fn the_bound_removes_the_oldest_finished_records_and_never_an_open_one() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    // The oldest is still open (EmuWiz closed during the game).
    let oldest_open = journal
        .request(game(0, "Open"), retroarch(), Vec::new())
        .unwrap();
    let mut finished_records = Vec::new();
    for id in 1..=5 {
        finished_records.push(finished(&journal, dir.path(), id));
    }
    let history = PlayHistory::at(dir.path()).with_limits(PlayHistoryLimits {
        max_records: 3,
        max_bytes: u64::MAX,
    });
    assert_eq!(history.trim().unwrap(), 3);
    let left = record_files(dir.path());
    assert_eq!(
        left,
        vec![
            file_name(&oldest_open),
            file_name(&finished_records[3]),
            file_name(&finished_records[4]),
        ]
    );
    // Within limits now: nothing more goes.
    assert_eq!(history.trim().unwrap(), 0);

    // A byte limit is honoured the same way, short of the last finished
    // session of the emulator, which save safety decides from.
    let tight = PlayHistory::at(dir.path()).with_limits(PlayHistoryLimits {
        max_records: usize::MAX,
        max_bytes: 1,
    });
    assert_eq!(tight.trim().unwrap(), 1);
    assert_eq!(
        record_files(dir.path()),
        vec![file_name(&oldest_open), file_name(&finished_records[4])]
    );
}

#[test]
fn a_finished_session_brings_the_store_back_within_the_default_limit() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let max = PlayHistoryLimits::default().max_records;
    // Old finished records written straight to disk, at the limit.
    let template = journal
        .request(game(1, "Old"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &template,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    for index in 1..max {
        let mut old = template.clone();
        old.requested_unix = index as i64;
        old.session_id = format!("{index:016x}");
        settle(
            dir.path(),
            &old,
            SessionState::Ended,
            Some(SessionEnd::Clean),
        );
    }
    assert_eq!(record_files(dir.path()).len(), max);
    let newest = journal
        .request(game(2, "New"), retroarch(), Vec::new())
        .unwrap();
    // Over the limit while it is open; trimmed once it is over.
    assert_eq!(record_files(dir.path()).len(), max + 1);
    journal
        .mark_never_started(&newest.session_id, "test")
        .unwrap();
    let left = record_files(dir.path());
    assert_eq!(left.len(), max);
    assert!(left.contains(&file_name(&newest)));
    // The oldest went.
    assert!(!left.iter().any(|name| name.starts_with("000000000001-")));
}

#[test]
fn damaged_and_partial_files_never_break_reading_recording_or_clearing() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    finished(&journal, dir.path(), 1);
    let sessions = dir.path().join("sessions");
    let damaged = "000000000003-000000000-00000000000000aa.json";
    fs::write(sessions.join(damaged), b"{\"state\":\"ended\", trunc").unwrap();
    // A work file an interrupted write left (the journal's own naming).
    let part = ".000000000004-000000000-00000000000000bb.json.1-0.part";
    fs::write(sessions.join(part), b"{").unwrap();

    let history = PlayHistory::at(dir.path());
    assert_eq!(history.recent(10).len(), 1);
    let summary = history.summary();
    assert_eq!(summary.unreadable, 1);
    assert_eq!(summary.clearable, 2);
    // Recording carries on.
    journal
        .request(game(2, "Next"), retroarch(), Vec::new())
        .unwrap();
    assert_eq!(history.recent(10).len(), 2);

    let outcome = history.clear().unwrap();
    assert_eq!(outcome.removed, 2);
    assert!(!sessions.join(damaged).exists());
    // Not a record name: left alone.
    assert!(sessions.join(part).exists());
}

#[test]
fn an_open_record_from_a_newer_build_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let newer = "000000000005-000000000-00000000000000cc.json";
    fs::write(
        sessions.join(newer),
        br#"{"format_version":2,"state":"started","something_new":true}"#,
    )
    .unwrap();
    let outcome = PlayHistory::at(dir.path()).clear().unwrap();
    assert_eq!(outcome.kept_open, 1);
    assert!(sessions.join(newer).exists());
}

#[test]
fn a_record_in_a_state_this_build_does_not_know_is_kept_as_open() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let newer = "000000000006-000000000-00000000000000dd.json";
    fs::write(
        sessions.join(newer),
        br#"{"format_version":2,"state":"suspended"}"#,
    )
    .unwrap();
    let history = PlayHistory::at(dir.path());
    let outcome = history.clear().unwrap();
    assert_eq!(outcome.kept_open, 1);
    assert!(sessions.join(newer).exists());
    // Nothing may be kept by the limits, and it still stays.
    let nothing = history.with_limits(PlayHistoryLimits {
        max_records: 0,
        max_bytes: 0,
    });
    assert_eq!(nothing.trim().unwrap(), 0);
    assert!(sessions.join(newer).exists());
}

#[test]
fn a_hidden_list_that_is_a_link_makes_clearing_refuse_and_stays_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    finished(&journal, dir.path(), 1);
    let elsewhere = dir.path().join("elsewhere.txt");
    fs::write(&elsewhere, b"not a list\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.path().join(HIDDEN_LIST)).unwrap();
    let history = PlayHistory::at(dir.path());
    assert!(history.clear().is_err());
    assert_eq!(record_files(dir.path()).len(), 1);
    assert!(
        fs::symlink_metadata(dir.path().join(HIDDEN_LIST))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&elsewhere).unwrap(), b"not a list\n");
}

#[test]
fn switched_off_with_an_unreadable_list_of_earlier_records_nothing_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    finished(&journal, dir.path(), 1);
    finished(&journal, dir.path(), 2);
    let history = PlayHistory::at(dir.path());
    history.set_enabled(false).unwrap();
    // The switch's list of earlier records becomes unreadable (a link).
    let marker = dir.path().join(RECORDING_OFF_MARKER);
    fs::remove_file(&marker).unwrap();
    let elsewhere = dir.path().join("elsewhere.txt");
    fs::write(&elsewhere, b"").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &marker).unwrap();
    assert!(!history.is_enabled());
    finished(&journal, dir.path(), 3);
    assert_eq!(history.trim().unwrap(), 0);
    assert_eq!(record_files(dir.path()).len(), 3);
}

#[test]
fn finished_sessions_of_another_builds_format_are_never_removed() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let older = "000000000007-000000000-00000000000000e1.json";
    let newer = "000000000008-000000000-00000000000000e2.json";
    for name in [older, newer] {
        fs::write(
            sessions.join(name),
            br#"{"format_version":2,"state":"ended","device_id":"device-a","launch":{"emulator":"RetroArch","profile":"native"}}"#,
        )
        .unwrap();
    }
    let nothing = PlayHistory::at(dir.path()).with_limits(PlayHistoryLimits {
        max_records: 0,
        max_bytes: 0,
    });
    assert_eq!(nothing.trim().unwrap(), 0);
    assert!(sessions.join(older).exists() && sessions.join(newer).exists());
}

#[test]
fn a_staged_copy_left_by_an_interrupted_clear_is_not_listed() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let done = finished(&journal, dir.path(), 3);
    let sessions = dir.path().join("sessions");
    let staged = format!("{STAGED_PREFIX}1-0-{}", file_name(&done));
    fs::rename(sessions.join(file_name(&done)), sessions.join(&staged)).unwrap();
    assert!(PlayHistory::at(dir.path()).recent(10).is_empty());
}

#[test]
fn a_stale_staged_copy_is_never_read_as_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    let requested = journal
        .request(game(1, "Game"), retroarch(), Vec::new())
        .unwrap();
    let sessions = dir.path().join("sessions");
    let name = file_name(&requested);
    let old = fs::read(sessions.join(&name)).unwrap();
    journal
        .mark_never_started(&requested.session_id, "test")
        .unwrap();
    // A clear that stopped part-way left an older copy under a staging
    // name, which sorts before every record and ends like one. The
    // session is no longer listed as open, so its folder is searched.
    fs::write(sessions.join(format!("{STAGED_PREFIX}1-0-{name}")), old).unwrap();
    assert_eq!(
        journal.get(&requested.session_id).unwrap().state,
        SessionState::NeverStarted
    );
    // With the record itself gone, the staged copy is still not taken.
    let done = finished(&journal, dir.path(), 2);
    let done_name = file_name(&done);
    fs::rename(
        sessions.join(&done_name),
        sessions.join(format!("{STAGED_PREFIX}1-1-{done_name}")),
    )
    .unwrap();
    assert!(matches!(
        journal.get(&done.session_id),
        Err(ContinuityError::NotFound(_))
    ));
}

#[test]
fn a_removal_interrupted_after_staging_is_settled_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let open = journal
        .request(game(1, "Open"), retroarch(), Vec::new())
        .unwrap();
    let done = finished(&journal, dir.path(), 2);
    let sessions = dir.path().join("sessions");
    let staged_open = format!("{STAGED_PREFIX}1-0-{}", file_name(&open));
    let staged_done = format!("{STAGED_PREFIX}1-1-{}", file_name(&done));
    fs::rename(sessions.join(file_name(&open)), sessions.join(&staged_open)).unwrap();
    fs::rename(sessions.join(file_name(&done)), sessions.join(&staged_done)).unwrap();

    PlayHistory::at(dir.path()).trim().unwrap();
    // The open session is back under its own name; the finished one is gone.
    assert_eq!(record_files(dir.path()), vec![file_name(&open)]);
    assert!(!sessions.join(&staged_open).exists());
    assert!(!sessions.join(&staged_done).exists());
}

#[test]
fn two_launches_recording_at_once_while_the_store_is_trimmed_lose_nothing_open() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let workers: Vec<_> = (0..2)
        .map(|worker| {
            let root = root.clone();
            std::thread::spawn(move || {
                let journal = SessionJournal::open(&root, "device-a").unwrap();
                (0..20)
                    .map(|index| {
                        journal
                            .request(game(worker * 100 + index, "Game"), retroarch(), Vec::new())
                            .unwrap()
                            .session_id
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let trimmer = {
        let root = root.clone();
        std::thread::spawn(move || {
            let history = PlayHistory::at(&root).with_limits(PlayHistoryLimits {
                max_records: 1,
                max_bytes: 1,
            });
            for _ in 0..50 {
                let _ = history.trim();
                let _ = history.clear();
            }
        })
    };
    let ids: Vec<String> = workers
        .into_iter()
        .flat_map(|worker| worker.join().unwrap())
        .collect();
    trimmer.join().unwrap();
    // Every launch is still open, so every record is still there.
    let journal = SessionJournal::open(&root, "device-a").unwrap();
    assert_eq!(ids.len(), 40);
    for id in &ids {
        assert_eq!(journal.get(id).unwrap().state, SessionState::Requested);
    }
    assert_eq!(record_files(&root).len(), 40);
}

#[test]
fn recently_played_is_one_entry_per_game_that_started() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), "device-a").unwrap();
    let first = journal
        .request(game(1, "Alpha"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &first,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    let other = journal
        .request(game(2, "Beta"), retroarch(), Vec::new())
        .unwrap();
    settle(dir.path(), &other, SessionState::EndNotSeen, None);
    let again = journal
        .request(game(1, "Alpha"), retroarch(), Vec::new())
        .unwrap();
    settle(
        dir.path(),
        &again,
        SessionState::Ended,
        Some(SessionEnd::Clean),
    );
    let failed = journal
        .request(game(3, "Gamma"), retroarch(), Vec::new())
        .unwrap();
    journal
        .mark_never_started(&failed.session_id, "no core")
        .unwrap();

    let recent = PlayHistory::at(dir.path()).recently_played(10);
    let ids: Vec<_> = recent.iter().map(|entry| entry.library_id).collect();
    assert_eq!(ids, vec![Some(1), Some(2)]);
    assert_eq!(recent[0].session_id, again.session_id);
    assert_eq!(recent[1].outcome, PlayOutcome::EndNotSeen);
}

#[test]
fn record_names_are_recognised_exactly() {
    assert!(is_record_name(
        "000000000001-000000002-0123456789abcdef.json"
    ));
    for name in [
        "000000000001-000000002-0123456789abcdef.json.part",
        ".000000000001-000000002-0123456789abcdef.json",
        "00000000001-000000002-0123456789abcdef.json",
        "000000000001-000000002-0123456789abcdeg.json",
        "000000000001-000000002-0123456789abcdef-x.json",
        "installation.json",
        "../000000000001-000000002-0123456789abcdef.json",
    ] {
        assert!(!is_record_name(name), "{name}");
    }
    assert_eq!(
        staged_original(".clearing-12-3-000000000001-000000002-0123456789abcdef.json"),
        Some("000000000001-000000002-0123456789abcdef.json")
    );
    assert_eq!(staged_original(".clearing-12-3-notes.json"), None);
}

#[test]
fn a_newest_record_that_could_not_be_read_is_never_trimmed_in_favour_of_an_older_one() {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    // Three finished sessions of one emulator, oldest first.
    let oldest = finished(&journal, dir.path(), 1);
    let older = finished(&journal, dir.path(), 2);
    let newest = finished(&journal, dir.path(), 3);
    // Reading the newest fails while the store is examined, but would
    // succeed on the re-read just before a removal.
    EXAMINE_FAILS.with(|names| names.borrow_mut().push(file_name(&newest)));
    let history = PlayHistory::at(dir.path()).with_limits(PlayHistoryLimits {
        max_records: 0,
        max_bytes: 0,
    });
    let removed = history.trim().unwrap();
    EXAMINE_FAILS.with(|names| names.borrow_mut().clear());
    // The newest stays (it may be what save safety decides from), and so
    // does the newest that could be read; only an older one goes.
    assert_eq!(removed, 1);
    assert_eq!(
        record_files(dir.path()),
        vec![file_name(&older), file_name(&newest)]
    );
    assert!(!record_files(dir.path()).contains(&file_name(&oldest)));
}

/// Whether the Save Continuity views may show `record`'s game now.
fn game_shown(history: &PlayHistory, journal: &SessionJournal, record: &SessionRecord) -> bool {
    let all = journal.all();
    let shown = history.title_visibility().games_shown(&all);
    all.iter()
        .zip(shown)
        .find(|(each, _)| each.session_id == record.session_id)
        .unwrap()
        .1
}

#[test]
fn hidden_sessions_show_their_safety_outcome_but_not_their_game() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    let v1 = [mark("save-1", "v1")];
    let clean = played(
        &journal,
        launch_of("ProbeEmu", "native"),
        &v1,
        ExitObservation::Code(0),
        Some(&v1),
    );
    let crashed = played(
        &journal,
        launch_of("PCSX2", "flatpak"),
        &v1,
        ExitObservation::Signal {
            signal: 11,
            core_dumped: false,
        },
        None,
    );
    let get = |record: &SessionRecord| journal.get(&record.session_id).unwrap();
    let shown = |record: &SessionRecord| game_shown(&history, &journal, record);
    // On: every game shows.
    assert!(shown(&clean));
    assert!(shown(&crashed));
    assert_eq!(safety_outcome(&get(&clean)), "Shut down cleanly");
    assert_eq!(safety_outcome(&get(&crashed)), "Ended unexpectedly");

    // Off: a kept finished session shows its outcome, not its game; the
    // latest crash of its emulator and a session still running show theirs.
    history.set_enabled(false).unwrap();
    let open = running(&journal, launch_of("Dolphin", "native"), &v1);
    assert!(!shown(&clean));
    assert!(shown(&crashed));
    assert!(shown(&open));
    assert_eq!(safety_outcome(&get(&open)), "Session in progress");

    // On again, then cleared: the same.
    history.set_enabled(true).unwrap();
    assert!(shown(&clean));
    history.clear().unwrap();
    assert!(!shown(&clean));
    assert_eq!(safety_outcome(&get(&clean)), "Shut down cleanly");
    assert!(shown(&crashed));
    assert!(shown(&open));

    // A hidden list that cannot be read hides every game but those.
    fs::remove_file(dir.path().join(HIDDEN_LIST)).unwrap();
    fs::create_dir(dir.path().join(HIDDEN_LIST)).unwrap();
    assert!(!shown(&clean));
    assert!(shown(&crashed));
    assert!(shown(&open));
}

#[test]
fn only_the_unresolved_latest_crash_of_an_emulator_shows_its_game() {
    let dir = tempfile::tempdir().unwrap();
    let history = PlayHistory::at(dir.path());
    let journal = SessionJournal::open(dir.path(), DEVICE).unwrap();
    let v1 = [mark("save-1", "v1")];
    let crash = || ExitObservation::Signal {
        signal: 11,
        core_dumped: false,
    };
    // Recorded with play history on, then switched off: all of these are
    // kept as earlier history and none is shown as play history.
    let superseded = played(
        &journal,
        launch_of("ProbeEmu", "native"),
        &v1,
        crash(),
        None,
    );
    let later_clean = played(
        &journal,
        launch_of("ProbeEmu", "native"),
        &v1,
        ExitObservation::Code(0),
        Some(&v1),
    );
    let latest_crash = played(&journal, launch_of("PCSX2", "flatpak"), &v1, crash(), None);
    let failed = journal
        .request(game(4, "Failed"), launch_of("PCSX2", "flatpak"), Vec::new())
        .unwrap();
    let failed = journal
        .mark_never_started(&failed.session_id, "missing BIOS")
        .unwrap();
    history.set_enabled(false).unwrap();
    let shown = |record: &SessionRecord| game_shown(&history, &journal, record);
    // A launch that never started and a crash a later clean session
    // superseded need no attention any more: no game.
    assert!(failed.needs_attention() && !shown(&failed));
    assert!(!shown(&superseded));
    assert!(!shown(&later_clean));
    // The latest crash of its emulator is what its status is decided from
    // (a never-started launch after it does not count): its game shows.
    assert!(shown(&latest_crash));
}
