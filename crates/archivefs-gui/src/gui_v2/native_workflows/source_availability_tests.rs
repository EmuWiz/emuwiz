//! Play on a game whose storage lists the file but no longer delivers it:
//! the press returns at once, the answer comes within the probe's deadline,
//! nothing is launched and the stopped reader is gone.

use super::*;
use archivefs_core::save_library::storage::Storage;
use launch_readiness_summary::source_availability::{Answer, SourceCheck, tests::real_prober};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A pipe nobody writes to: listed at once, and opening it for reading
/// blocks in the kernel for ever, as an aged-out remote file's read does.
fn stalling(dir: &Path) -> PathBuf {
    let pipe = dir.join("aged-out.zip");
    let made = std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap();
    assert!(made.success());
    pipe
}

fn selected(path: &Path, deadline: Duration) -> NativeWorkflows {
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    workflows.selected_game = Some(7);
    workflows.selected = Some(path.to_path_buf());
    *workflows.source_check = SourceCheck::with_prober(real_prober(deadline)).into();
    workflows
}

#[test]
fn play_on_an_aged_out_file_answers_within_the_deadline_and_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(600));
    workflows.offer_play_for_test = Some(7);
    let context = egui::Context::default();

    // The press itself never waits for the storage.
    let pressed = Instant::now();
    let route = workflows.readiness_action_route(&context, ReadinessAction::Play, 7);
    assert!(pressed.elapsed() < Duration::from_millis(500));
    // It waits on the card it was pressed on: no Launch page, nothing started.
    assert_eq!(route, None);
    assert!(workflows.play_waits_for_source());
    assert!(workflows.pending_on_card);
    assert!(!workflows.launch_was_requested(7));

    // Each later frame asks again without blocking, until the answer is in.
    let outcome = loop {
        let frame = Instant::now();
        let outcome = workflows.try_play(7);
        assert!(frame.elapsed() < Duration::from_millis(500));
        if outcome != PlayOutcome::Waiting {
            break outcome;
        }
        assert!(pressed.elapsed() < Duration::from_secs(8), "no answer");
        std::thread::sleep(Duration::from_millis(10));
    };
    // The deadline and the grace: never the half minute of the read itself.
    assert!(pressed.elapsed() < Duration::from_secs(5));
    assert_eq!(outcome, PlayOutcome::Blocked);
    assert!(workflows.source_refused);
    assert!(!workflows.launch_was_requested(7));

    // The answer on the card: aged out, and the reader stopped and reaped.
    let answer = workflows.source_check.borrow_mut().poll(&path, None);
    let Answer::Known(result) = answer else {
        panic!("no answer kept");
    };
    assert_eq!(
        result.availability,
        archivefs_core::source_availability::Availability::AgedOut
    );
    assert!(result.reader_ended);
    assert_eq!(result.bytes_read, 0);
    let mut summary = launch_readiness_summary::not_started_summary();
    workflows.note_source_availability(&mut summary, &path, None);
    assert_eq!(summary.headline, "Not available right now");
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
}

#[test]
fn a_refused_play_stays_on_its_card_and_recheck_asks_the_storage_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(300));
    workflows.offer_play_for_test = Some(7);
    let context = egui::Context::default();
    assert_eq!(
        workflows.readiness_action_route(&context, ReadinessAction::Play, 7),
        None
    );
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.play_pending() == Some(7) && Instant::now() < until {
        workflows.continue_card_play(&context, 7);
        std::thread::sleep(Duration::from_millis(10));
    }
    // Refused for its storage: the Launch page is not opened for it.
    assert_eq!(workflows.play_pending(), None);
    assert_eq!(workflows.take_card_play_route(&context, 7), None);
    assert!(!workflows.launch_was_requested(7));

    // The file is there again (a real file now): the retry finds it.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"data").unwrap();
    workflows.source_check.borrow_mut().forget();
    let until = Instant::now() + Duration::from_secs(8);
    let answer = loop {
        match workflows
            .source_check
            .borrow_mut()
            .poll(&path, Some(&context))
        {
            Answer::Pending if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(10));
            }
            answer => break answer,
        }
    };
    assert!(matches!(answer, Answer::Known(result) if result.availability.playable()));
}

#[test]
fn a_game_on_local_storage_is_never_held_back_by_the_storage_check() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"data").unwrap();
    // The production classifier, on a real file in a temporary folder.
    assert_eq!(
        archivefs_core::save_library::storage::Mounts::live()
            .place(&path)
            .storage,
        Storage::Local,
        "precondition: the temporary folder is on this computer's own disks"
    );
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&asked);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            seen.fetch_add(1, Ordering::SeqCst);
            panic!("a local file is never probed")
        });
    let mut workflows = NativeWorkflows::new(egui::Context::default());
    workflows.selected_game = Some(7);
    workflows.selected = Some(path.clone());
    *workflows.source_check = SourceCheck::with_live_classifier(prober).into();
    assert_eq!(workflows.source_gate(Instant::now()), None);
    assert!(!workflows.waiting_for_source);
    assert_eq!(workflows.launch_page_source(&path), LaunchPageSource::Open);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

fn launch_frame(
    context: &egui::Context,
    workflows: &mut NativeWorkflows,
    path: &Path,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            events,
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| {
                workflows.show_launch(ui, 1, path, None, &mut Activity::default());
            });
        },
    )
}

fn text_at(output: &egui::FullOutput, wanted: &str) -> Option<egui::Pos2> {
    fn visit(shape: &egui::epaint::Shape, wanted: &str) -> Option<egui::Pos2> {
        match shape {
            egui::epaint::Shape::Text(text) if text.galley.text().contains(wanted) => {
                Some(text.pos + text.galley.size() / 2.0)
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().find_map(|s| visit(s, wanted)),
            _ => None,
        }
    }
    output.shapes.iter().find_map(|s| visit(&s.shape, wanted))
}

#[test]
fn the_launch_page_refuses_to_launch_from_storage_that_is_not_delivering() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    // A stand-in for the storage: not delivering until the test says so.
    let delivering = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let now = Arc::clone(&delivering);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            std::thread::sleep(Duration::from_millis(30));
            archivefs_core::source_availability::ProbeResult {
                availability: if now.load(Ordering::SeqCst) {
                    archivefs_core::source_availability::Availability::Available
                } else {
                    archivefs_core::source_availability::Availability::AgedOut
                },
                storage: Storage::Remote,
                elapsed: Duration::from_millis(30),
                bytes_read: 0,
                reader_ended: true,
                detail: "synthetic answer".into(),
            }
        });
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    *workflows.source_check = SourceCheck::with_prober(prober).into();

    // Asked when the page is drawn: the launch panel waits for the answer.
    let output = launch_frame(&context, &mut workflows, &path, Vec::new());
    assert_eq!(workflows.launch_panel_enabled, Some(false));
    assert!(text_at(&output, "Checking that this game's storage").is_some());

    let until = Instant::now() + Duration::from_secs(8);
    let output = loop {
        let output = launch_frame(&context, &mut workflows, &path, Vec::new());
        if text_at(&output, "Not available right now").is_some() {
            break output;
        }
        assert!(Instant::now() < until, "no refusal shown");
        std::thread::sleep(Duration::from_millis(10));
    };
    // Refused: every launch button on the page is off and nothing started.
    assert_eq!(workflows.launch_panel_enabled, Some(false));
    assert!(matches!(
        workflows.launch_page_source(&path),
        LaunchPageSource::Refused(_)
    ));
    assert!(!workflows.launch_active());
    // The refusal is kept: drawing the page again asks nothing more.
    for _ in 0..5 {
        launch_frame(&context, &mut workflows, &path, Vec::new());
    }
    assert_eq!(workflows.launch_panel_enabled, Some(false));

    // The storage delivers again: asking again from the page opens it.
    delivering.store(true, Ordering::SeqCst);
    let again = text_at(&output, "Check the storage again").expect("a way to ask again");
    for pressed in [true, false] {
        launch_frame(
            &context,
            &mut workflows,
            &path,
            vec![
                egui::Event::PointerMoved(again),
                egui::Event::PointerButton {
                    pos: again,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.launch_panel_enabled != Some(true) {
        assert!(Instant::now() < until, "the panel never opened");
        std::thread::sleep(Duration::from_millis(10));
        launch_frame(&context, &mut workflows, &path, Vec::new());
    }
}

#[test]
fn play_on_an_expired_answer_runs_a_new_bounded_check_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"data").unwrap();
    // The real probe and reader, with a short deadline.
    let mut workflows = selected(&path, Duration::from_millis(600));
    let finished = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .expect("a clock this far along");
    let stale = archivefs_core::source_availability::ProbeResult {
        availability: archivefs_core::source_availability::Availability::Available,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(5),
        bytes_read: 0,
        reader_ended: true,
        detail: "an answer from a minute ago".into(),
    };
    workflows
        .source_check
        .borrow_mut()
        .inject_finished(&path, stale, finished);
    // Pressed now: the old answer is not enough, a new check runs first.
    let pressed = Instant::now();
    assert_eq!(workflows.source_gate(pressed), Some(PlayOutcome::Waiting));
    assert!(workflows.waiting_for_source);
    let gate = loop {
        let gate = workflows.source_gate(pressed);
        if gate != Some(PlayOutcome::Waiting) {
            break gate;
        }
        assert!(pressed.elapsed() < Duration::from_secs(5), "unbounded");
        std::thread::sleep(Duration::from_millis(10));
    };
    // The new answer lets Play go on, and it is the new one.
    assert_eq!(gate, None);
    let Answer::Known(answer) = workflows.source_check.borrow_mut().poll(&path, None) else {
        panic!("no answer kept");
    };
    assert_ne!(answer.detail, "an answer from a minute ago");
    assert!(answer.reader_ended);
}

fn answer(availability: archivefs_core::source_availability::Availability) -> ProbeResultForTest {
    archivefs_core::source_availability::ProbeResult {
        availability,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(5),
        bytes_read: 0,
        reader_ended: true,
        detail: "seen".into(),
    }
}

type ProbeResultForTest = archivefs_core::source_availability::ProbeResult;

fn project(
    workflows: &mut NativeWorkflows,
    context: &egui::Context,
    path: &Path,
) -> launch_readiness_summary::GameReadinessSummary {
    workflows
        .readiness_projection(
            context,
            7,
            path,
            None,
            false,
            true,
            &mut Activity::default(),
        )
        .0
}

fn evidence_untouched(workflows: &NativeWorkflows) -> bool {
    matches!(
        workflows.app.selected_evidence_ui.selected_evidence,
        selected_evidence_page::SelectedEvidenceState::Idle
    )
}

/// Regression for the freeze with a game on stalled storage selected: the
/// card used to build its whole launch input (stat, hash and header reads of
/// the game file, on the interface thread) and start every checker before
/// the storage had said anything. Fails on the code before this change: the
/// input is built and the evidence worker started on the first frame.
#[test]
fn nothing_of_a_game_is_read_or_checked_until_its_storage_has_answered() {
    use archivefs_core::source_availability::Availability;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.sfc");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            // The storage takes its time, as a mount that has stopped does.
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(20));
            answer(Availability::Available)
        });
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    *workflows.source_check = SourceCheck::with_prober(prober).into();

    // Frame after frame while the storage says nothing: the card says what
    // it is waiting for, and each frame returns at once.
    for _ in 0..20 {
        let frame = Instant::now();
        let summary = project(&mut workflows, &context, &path);
        assert!(frame.elapsed() < Duration::from_millis(200));
        assert_eq!(summary.headline, "Checking the game's storage");
        assert_eq!(
            summary.status,
            launch_readiness_summary::ReadinessPresentationState::Checking
        );
        assert_eq!(summary.primary_action, None);
    }
    assert_eq!(workflows.launch_input_builds(), 0, "an input was built");
    assert!(evidence_untouched(&workflows), "a checker was started");
    assert!(workflows.readiness_summary(7, &path).is_some());
    assert_eq!(workflows.launch_input_builds(), 0);

    // The storage answers: now the game is looked at.
    release.send(()).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while evidence_untouched(&workflows) {
        assert!(Instant::now() < until, "never checked after the answer");
        project(&mut workflows, &context, &path);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(workflows.launch_input_builds() > 0);
}

/// Storage that does not deliver: Not available with Recheck, and still
/// nothing of the game read. A Recheck asks again and recovers.
#[test]
fn storage_that_does_not_answer_says_not_available_with_recheck_and_recovers() {
    use archivefs_core::source_availability::Availability;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.sfc");
    std::fs::write(&path, b"synthetic game").unwrap();
    let delivering = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let now = Arc::clone(&delivering);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            answer(if now.load(Ordering::SeqCst) {
                Availability::Available
            } else {
                Availability::AgedOut
            })
        });
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    *workflows.source_check = SourceCheck::with_prober(prober).into();
    let settled = |workflows: &mut NativeWorkflows| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let summary = project(workflows, &context, &path);
            if summary.headline != "Checking the game's storage" {
                return summary;
            }
            assert!(Instant::now() < until, "no answer");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let summary = settled(&mut workflows);
    assert_eq!(summary.headline, "Not available right now");
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
    assert_eq!(workflows.launch_input_builds(), 0);
    assert!(evidence_untouched(&workflows));

    // Recheck while it still does not deliver: the same answer, nothing read.
    workflows.recheck_readiness_in_place(&context);
    assert_eq!(settled(&mut workflows).headline, "Not available right now");
    assert!(evidence_untouched(&workflows));

    // The storage answers again: one Recheck, no restart.
    delivering.store(true, Ordering::SeqCst);
    workflows.recheck_readiness_in_place(&context);
    // The answer can arrive in the middle of a frame, after that frame asked
    // whether the storage is open. That frame still starts nothing and says
    // "Checking whether this game is ready", which `settled` takes for an
    // answer; the next frame reads the game. So the frames go on until it is.
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let summary = project(&mut workflows, &context, &path);
        assert!(!refused(&summary.headline), "{}", summary.headline);
        if !evidence_untouched(&workflows) {
            break;
        }
        assert!(Instant::now() < until, "the game was not read again");
        std::thread::sleep(Duration::from_millis(5));
    }
}

thread_local! {
    static MOUNT_STOPPED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Storage that stalls AFTER it answered the check: the card says so on the
/// next frame (the shared watch remembers the mount as not answering), no
/// further input is built, and Play is refused without a new reader.
#[test]
fn storage_that_stops_after_a_good_answer_closes_the_card_and_starts_no_reader() {
    use archivefs_core::source_availability::Availability;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.sfc");
    std::fs::write(&path, b"synthetic game").unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&asked);
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            seen.fetch_add(1, Ordering::SeqCst);
            answer(Availability::Available)
        });
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    MOUNT_STOPPED.set(false);
    *workflows.source_check = SourceCheck::with_prober(prober)
        .with_mount_answer(|_| {
            MOUNT_STOPPED
                .get()
                .then(|| "A background read of this storage has not finished.".to_string())
        })
        .into();
    let until = Instant::now() + Duration::from_secs(10);
    while project(&mut workflows, &context, &path).headline == "Checking the game's storage" {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    // The input is built by a worker after the check settles; give it time.
    let until = Instant::now() + Duration::from_secs(10);
    while workflows.launch_input_builds() == 0 {
        assert!(Instant::now() < until, "no launch input was ever built");
        project(&mut workflows, &context, &path);
        std::thread::sleep(Duration::from_millis(5));
    }
    let built = workflows.launch_input_builds();
    assert!(built > 0);

    // A reader elsewhere finds the mount no longer answers.
    MOUNT_STOPPED.set(true);
    let summary = project(&mut workflows, &context, &path);
    assert_eq!(summary.headline, "Check timed out, retrying");
    assert_eq!(
        summary.primary_action,
        Some(ReadinessAction::RecheckReadiness)
    );
    assert!(
        summary
            .details
            .iter()
            .any(|detail| detail.contains("has not finished"))
    );
    for _ in 0..10 {
        project(&mut workflows, &context, &path);
    }
    assert_eq!(workflows.launch_input_builds(), built, "still building");
    // Play and the Launch page are refused at once, with no new reader.
    assert_eq!(
        workflows.source_gate(Instant::now() + Duration::from_secs(60)),
        Some(PlayOutcome::Blocked)
    );
    assert!(matches!(
        workflows.launch_page_source(&path),
        LaunchPageSource::Refused(_)
    ));
    assert_eq!(asked.load(Ordering::SeqCst), 1, "a reader was started");

    // It answers again; Recheck asks, and the card is back.
    MOUNT_STOPPED.set(false);
    workflows.recheck_readiness_in_place(&context);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let summary = project(&mut workflows, &context, &path);
        if summary.headline != "Checking the game's storage" {
            assert!(!refused(&summary.headline), "{}", summary.headline);
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// A probe that counts its calls and answers as `delivering` says.
fn switchable() -> (
    launch_readiness_summary::source_availability::Prober,
    Arc<AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let count = Arc::new(AtomicUsize::new(0));
    let delivering = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (seen, now) = (Arc::clone(&count), Arc::clone(&delivering));
    let prober: launch_readiness_summary::source_availability::Prober =
        Arc::new(move |_: &Path| {
            seen.fetch_add(1, Ordering::SeqCst);
            archivefs_core::source_availability::ProbeResult {
                availability: if now.load(Ordering::SeqCst) {
                    archivefs_core::source_availability::Availability::Available
                } else {
                    archivefs_core::source_availability::Availability::AgedOut
                },
                storage: Storage::Remote,
                elapsed: Duration::from_millis(1),
                bytes_read: 0,
                reader_ended: true,
                detail: "synthetic answer".into(),
            }
        });
    (prober, count, delivering)
}

/// A Launch page whose game has answered once, and whose answer is now
/// older than Play would take.
fn launch_page_with_an_expired_answer(
    path: &Path,
) -> (
    egui::Context,
    NativeWorkflows,
    Arc<AtomicUsize>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let (prober, count, delivering) = switchable();
    let context = egui::Context::default();
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.launch_test_button = true;
    *workflows.source_check = SourceCheck::with_prober(prober).into();
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.launch_panel_enabled != Some(true) {
        assert!(Instant::now() < until, "the first answer never came");
        launch_frame(&context, &mut workflows, path, Vec::new());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let expired = archivefs_core::source_availability::ProbeResult {
        availability: archivefs_core::source_availability::Availability::Available,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(1),
        bytes_read: 0,
        reader_ended: true,
        detail: "an answer from 30 s ago".into(),
    };
    let finished = Instant::now()
        .checked_sub(Duration::from_secs(30))
        .expect("a clock this far along");
    workflows
        .source_check
        .borrow_mut()
        .inject_finished(path, expired, finished);
    (context, workflows, count, delivering)
}

fn press_at(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}

#[test]
fn an_open_launch_page_starts_no_probe_as_its_answer_ages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, count, _) = launch_page_with_an_expired_answer(&path);
    // Left open, drawn again and again with an answer 30 s old: nothing is
    // asked, and the launch buttons stay on.
    for _ in 0..50 {
        launch_frame(&context, &mut workflows, &path, Vec::new());
        assert_eq!(workflows.launch_panel_enabled, Some(true));
    }
    std::thread::sleep(Duration::from_millis(50));
    launch_frame(&context, &mut workflows, &path, Vec::new());
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "the page asked again by itself"
    );
}

/// Regression (#760 review b1, b3): a press was held for a storage check
/// made at the press, so a press and release inside one frame launched on
/// the expired answer unchecked, and a quick click whose release came
/// before the answer did nothing. The page holds nothing back now: the
/// click launches once, and the page asks the storage nothing (the
/// launch's own worker does).
#[test]
fn a_press_and_release_in_one_frame_launches_once_and_the_page_asks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, count, _) = launch_page_with_an_expired_answer(&path);
    let output = launch_frame(&context, &mut workflows, &path, Vec::new());
    let button = text_at(&output, TEST_LAUNCH).expect("the stand-in launch button");
    let mut click = press_at(button, true);
    click.extend(press_at(button, false));
    launch_frame(&context, &mut workflows, &path, click);
    for _ in 0..5 {
        launch_frame(&context, &mut workflows, &path, Vec::new());
    }
    assert_eq!(workflows.test_launches, 1, "one click, one launch");
    assert_eq!(workflows.launch_panel_enabled, Some(true));
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "the page asked the storage"
    );
}

/// Regression (#760 review b3): Enter (a controller's A) on an answer
/// older than Play would take disabled the panel for a check, the focused
/// button lost focus and the activation did nothing.
#[test]
fn enter_on_an_aged_answer_launches_once_and_keeps_focus() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, count, _) = launch_page_with_an_expired_answer(&path);
    launch_frame(&context, &mut workflows, &path, Vec::new());
    let button = workflows
        .test_launch_id
        .expect("the stand-in launch button");
    context.memory_mut(|memory| memory.request_focus(button));
    launch_frame(&context, &mut workflows, &path, Vec::new());
    assert!(context.memory(|memory| memory.has_focus(button)));
    let enter = |pressed| {
        vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]
    };
    launch_frame(&context, &mut workflows, &path, enter(true));
    launch_frame(&context, &mut workflows, &path, enter(false));
    for _ in 0..5 {
        launch_frame(&context, &mut workflows, &path, Vec::new());
    }
    assert_eq!(workflows.test_launches, 1, "one activation, one launch");
    assert_eq!(workflows.launch_panel_enabled, Some(true));
    assert!(
        context.memory(|memory| memory.has_focus(button)),
        "the button lost focus"
    );
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "the page asked the storage"
    );
}

/// A storage answer that it is not delivering keeps the launch buttons off.
#[test]
fn a_known_refusal_keeps_the_launch_buttons_off() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("game.bin");
    std::fs::write(&path, b"synthetic game").unwrap();
    let (context, mut workflows, _, _) = launch_page_with_an_expired_answer(&path);
    let refused = archivefs_core::source_availability::ProbeResult {
        availability: archivefs_core::source_availability::Availability::AgedOut,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(1),
        bytes_read: 0,
        reader_ended: true,
        detail: "synthetic refusal".into(),
    };
    workflows
        .source_check
        .borrow_mut()
        .inject_finished(&path, refused, Instant::now());
    let output = launch_frame(&context, &mut workflows, &path, Vec::new());
    let button = text_at(&output, TEST_LAUNCH).expect("the stand-in launch button");
    let mut click = press_at(button, true);
    click.extend(press_at(button, false));
    let output = launch_frame(&context, &mut workflows, &path, click);
    assert_eq!(workflows.test_launches, 0);
    assert_eq!(workflows.launch_panel_enabled, Some(false));
    assert!(text_at(&output, "Not available right now").is_some());
}

#[test]
fn what_the_card_showed_at_the_press_is_kept_for_every_attempt_and_ends_with_the_press() {
    use archivefs_core::launch::Pcsx2ExpectedFirmware as Expected;
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(600));
    workflows.offer_play_for_test = Some(7);
    let context = egui::Context::default();
    let _ = workflows.readiness_action_route(&context, ReadinessAction::Play, 7);
    // The press took the card's state once (here the fixture has drawn none).
    workflows.play_shown_firmware = Some((7, Expected::Verified));
    // Every later attempt reads the same kept state, however the card changes.
    let outcome = loop {
        let outcome = workflows.try_play(7);
        if outcome == PlayOutcome::Waiting {
            assert_eq!(workflows.play_shown_firmware, Some((7, Expected::Verified)));
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        break outcome;
    };
    // The press ended (refused here): the kept state ends with it.
    assert_eq!(outcome, PlayOutcome::Blocked);
    assert_eq!(workflows.play_shown_firmware, None);
}

/// "Play from ZIP" on an Xbox game goes through the same storage check as any
/// Play: a ZIP its storage lists but does not deliver starts nothing, and the
/// card it was pressed on says so.
#[test]
fn play_from_zip_on_an_aged_out_xbox_zip_asks_the_storage_first_and_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(600));
    workflows.app.catalogued_platform_hint = Some((path.clone(), "Xbox".to_string()));
    let context = egui::Context::default();
    let route = workflows.readiness_action_route(&context, ReadinessAction::PlayFromZip, 7);
    assert_eq!(route, None);
    // Waiting on the storage, not unpacking: nothing is active.
    assert!(workflows.play_waits_for_source());
    assert!(!workflows.app.launch_standalone.is_active());
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.play_pending() == Some(7) && Instant::now() < until {
        workflows.continue_card_play(&context, 7);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(workflows.play_pending(), None);
    assert!(!workflows.app.launch_standalone.is_active());
    assert!(!workflows.launch_was_requested(7));
}

/// A one-time xemu choice stands when its ZIP start is refused (here: the storage
/// does not deliver the ZIP), and the claim a ZIP start makes is only that of an
/// Xbox xemu choice.
#[test]
fn a_refused_xbox_zip_start_leaves_the_one_time_choice_and_only_xemu_makes_a_claim() {
    use archivefs_core::launch::launch_choice::LaunchOnceChoice;
    let once = LaunchOnceChoice {
        platform_id: "Xbox".into(),
        game_key: "made-up-game".into(),
        option_id: "standalone/xemu/made-up-program".into(),
    };
    let claim = zip_once_claim(Some(&once), "Xbox").expect("an xemu choice claims");
    assert_eq!(claim.game_key, "made-up-game");
    assert_eq!(claim.option_id, "standalone/xemu/made-up-program");
    assert!(zip_once_claim(Some(&once), "Xbox360").is_none());
    // The PlayStation ZIP starts claim their own emulator's one-time choice.
    let ps2 = LaunchOnceChoice {
        platform_id: "PS2".into(),
        option_id: "standalone/pcsx2/made-up".into(),
        ..once.clone()
    };
    assert!(zip_once_claim(Some(&ps2), "PS2").is_some());
    assert!(zip_once_claim(Some(&ps2), "PSX").is_none());
    let ps1_other = LaunchOnceChoice {
        platform_id: "PSX".into(),
        option_id: "retroarch/made-up".into(),
        ..once.clone()
    };
    assert!(zip_once_claim(Some(&ps1_other), "PSX").is_none());
    assert!(zip_once_claim(None, "Xbox").is_none());
    let other = LaunchOnceChoice {
        option_id: "retroarch/made-up".into(),
        ..once.clone()
    };
    assert!(zip_once_claim(Some(&other), "Xbox").is_none());

    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(300));
    workflows.app.catalogued_platform_hint = Some((path.clone(), "Xbox".to_string()));
    workflows.app.emulator_readiness.launch_choices.once = Some(once.clone());
    let context = egui::Context::default();
    workflows.readiness_action_route(&context, ReadinessAction::PlayFromZip, 7);
    let until = Instant::now() + Duration::from_secs(8);
    while workflows.play_pending() == Some(7) && Instant::now() < until {
        workflows.continue_card_play(&context, 7);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(workflows.play_pending(), None);
    assert!(!workflows.app.launch_standalone.is_active());
    assert_eq!(
        workflows.app.emulator_readiness.launch_choices.once,
        Some(once),
        "a refused start leaves the one-time choice"
    );
}

/// RetroArch's core is the saved choice for GameCube, and the game is in a ZIP
/// or a 7z: Play names the choice and starts nothing, "Play once with Dolphin"
/// starts Dolphin (a stand-in script here), and the saved choice stays.
#[test]
fn a_gamecube_archive_plays_once_with_dolphin_and_keeps_the_saved_choice() {
    use archivefs_core::launch::launch_choice::LaunchPreference;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    // A made-up disc: the header Dolphin discs carry, then bytes that do not
    // compress (a 7z reader refuses a suspiciously small archive).
    let mut state = 0x9E37_79B9_u32;
    let mut disc: Vec<u8> = (0..64 * 1024)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    disc[..0x440].fill(0);
    disc[..6].copy_from_slice(b"GALE01");
    disc[0x1c..0x20].copy_from_slice(&[0xc2, 0x33, 0x9f, 0x3d]);
    for archive in ["Made Up.zip", "Made Up.7z"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(archive);
        let file = std::fs::File::create(&path).unwrap();
        if archive.ends_with(".zip") {
            let mut writer = zip::ZipWriter::new(file);
            writer
                .start_file("Made Up.iso", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&disc).unwrap();
            writer.finish().unwrap();
        } else {
            let mut writer = sevenz_rust2::ArchiveWriter::new(file).unwrap();
            let mut entry = sevenz_rust2::ArchiveEntry::new_file("Made Up.iso");
            entry.size = disc.len() as u64;
            writer
                .push_archive_entry(entry, Some(std::io::Cursor::new(disc.as_slice())))
                .unwrap();
            writer.finish().unwrap();
        }
        let original = std::fs::read(&path).unwrap();
        let user = dir.path().join("User");
        std::fs::create_dir_all(user.join("Config")).unwrap();
        for ini in ["Dolphin.ini", "Config/Dolphin.ini"] {
            std::fs::write(user.join(ini), b"[Core]\n").unwrap();
        }
        let started = dir.path().join("started");
        let program = dir.path().join("bin/dolphin-emu");
        std::fs::create_dir(program.parent().unwrap()).unwrap();
        std::fs::write(
            &program,
            format!("#!/bin/sh\necho \"$@\" > '{}'\n", started.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let roots = archivefs_core::patch_manager::DolphinLocalDiscoveryRoots {
            home: dir.path().join("home"),
            xdg_config_home: dir.path().join("config"),
            xdg_data_home: dir.path().join("data"),
            explicit_configuration_roots: vec![user],
            portable_configuration_roots: Vec::new(),
            explicit_executables: vec![program],
            known_version_outputs: std::collections::BTreeMap::new(),
            appimage_directory: None,
            dolphin_emu_userpath_override: None,
            path_override: Some(Vec::new()),
            follow_choice: false,
        };
        let discovery = archivefs_core::patch_manager::discover_dolphin_local_profiles(&roots);

        let mut workflows = selected(&path, Duration::from_secs(10));
        workflows.app.catalogued_platform_hint = Some((path.clone(), "GameCube".to_string()));
        workflows.app.emulator_readiness.dolphin_local_profiles =
            crate::DolphinLocalProfilesState::Ready(
                crate::emulator_setup::state::DolphinLocalProfilesReady { discovery, roots },
            );
        let saved = vec![LaunchPreference::system(
            "GameCube",
            "retroarch/native/user/dolphin_libretro",
        )];
        workflows.app.emulator_readiness.launch_choices.preferences = Ok(saved.clone());
        let context = egui::Context::default();
        let until_answered = |workflows: &mut NativeWorkflows| {
            let until = Instant::now() + Duration::from_secs(20);
            while workflows.play_pending() == Some(7) && Instant::now() < until {
                workflows.continue_card_play(&context, 7);
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        workflows.readiness_action_route(&context, ReadinessAction::PlayFromZip, 7);
        until_answered(&mut workflows);
        let (_, why) = workflows.disc_play_refused.clone().expect("refused");
        assert!(why.contains("RetroArch core dolphin_libretro"), "{why}");
        assert!(!workflows.app.launch_standalone.is_active());
        assert!(workflows.disc_play_once.is_some(), "{archive}");

        workflows.play_archive_once(&context, 7);
        until_answered(&mut workflows);
        assert_eq!(workflows.disc_play_refused, None, "{archive}");
        let until = Instant::now() + Duration::from_secs(30);
        while !started.exists() && Instant::now() < until {
            workflows.app.launch_standalone.poll();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(started.exists(), "{archive}: Dolphin was not started");
        let choices = &workflows.app.emulator_readiness.launch_choices;
        assert_eq!(choices.preferences, Ok(saved), "{archive}");
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
}

/// Pressing Play on a PlayStation ZIP never uses up a waiting one-time choice
/// for another emulator (here xemu): no claim, no use.
#[test]
fn a_playstation_zip_press_leaves_a_waiting_one_time_xemu_choice() {
    use archivefs_core::launch::launch_choice::LaunchOnceChoice;
    let once = LaunchOnceChoice {
        platform_id: "Xbox".into(),
        game_key: "made-up-game".into(),
        option_id: "standalone/xemu/made-up-program".into(),
    };
    let dir = tempfile::tempdir().unwrap();
    let path = stalling(dir.path());
    let mut workflows = selected(&path, Duration::from_millis(300));
    workflows.app.catalogued_platform_hint = Some((path.clone(), "PSX".to_string()));
    workflows.app.emulator_readiness.launch_choices.once = Some(once.clone());
    let context = egui::Context::default();
    workflows.readiness_action_route(&context, ReadinessAction::PlayFromZip, 7);
    assert_eq!(
        workflows.app.emulator_readiness.launch_choices.once,
        Some(once)
    );
}

/// Whether `headline` is one of the card's refusals of Play (any storage
/// answer that is not a usable file), so a recovered card is told apart
/// from every one of them, not only from one wording.
fn refused(headline: &str) -> bool {
    use archivefs_core::source_availability::Availability;
    [
        Availability::AgedOut,
        Availability::NotChecked,
        Availability::Unavailable,
        Availability::TimedOut,
        Availability::Offline,
        Availability::Denied,
        Availability::Missing,
    ]
    .into_iter()
    .any(|availability| {
        launch_readiness_summary::source_availability::refusal(availability).0 == headline
    })
}
