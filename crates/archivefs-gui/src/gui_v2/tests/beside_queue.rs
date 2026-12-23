//! Commands that run beside the queue start when they are sent: a library
//! load in progress never holds them, every other earlier command (which may
//! change what they read) still does, never two of a kind run at once, and
//! the queue's worker never waits for one of them.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

type Gate = Arc<(Mutex<bool>, Condvar)>;
type Running = Arc<(AtomicUsize, AtomicUsize)>;

fn gate(open: bool) -> Gate {
    Arc::new((Mutex::new(open), Condvar::new()))
}

fn release(gate: &Gate) {
    let (open, signal) = &**gate;
    *open.lock().unwrap() = true;
    signal.notify_all();
}

fn running() -> Running {
    Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)))
}

fn wait_started(backend: &super::backend::Backend, id: u64) {
    loop {
        match backend.rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            super::backend::Event::Started(started) if started == id => return,
            _ => {}
        }
    }
}

/// The next finished id within `wait`, if any (other events are skipped).
fn next_finished(backend: &super::backend::Backend, wait: Duration) -> Option<u64> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match backend.rx.recv_timeout(left) {
            Ok(super::backend::Event::Finished { id, .. }) => return Some(id),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
}

#[test]
fn a_command_beside_the_queue_is_answered_while_the_library_still_loads() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let load = gate(false);
    backend
        .send(1, super::backend::Command::LoadBlock(Arc::clone(&load)))
        .unwrap();
    wait_started(&backend, 1);
    backend
        .send(
            2,
            super::backend::Command::BesideBlock(gate(true), running(), "check"),
        )
        .unwrap();
    assert_eq!(
        next_finished(&backend, Duration::from_secs(10)),
        Some(2),
        "answered before the load ends"
    );
    release(&load);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(1));
}

#[test]
fn a_command_beside_the_queue_sent_after_a_change_sees_the_change_first() {
    let backend = super::backend::Backend::start(egui::Context::default());
    // Stands for a change sent before it (a setting, a write, a rename).
    let change = gate(false);
    backend
        .send(1, super::backend::Command::Block(Arc::clone(&change)))
        .unwrap();
    wait_started(&backend, 1);
    backend
        .send(
            2,
            super::backend::Command::BesideBlock(gate(true), running(), "check"),
        )
        .unwrap();
    assert_eq!(
        next_finished(&backend, Duration::from_millis(400)),
        None,
        "it waits for the change"
    );
    release(&change);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(1));
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(2));
}

#[test]
fn pressing_twice_never_runs_two_of_a_kind_at_once() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hold = gate(false);
    let counts = running();
    for id in [1, 2] {
        backend
            .send(
                id,
                super::backend::Command::BesideBlock(
                    Arc::clone(&hold),
                    Arc::clone(&counts),
                    "check",
                ),
            )
            .unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(counts.0.load(Ordering::SeqCst), 1, "one runs, one waits");
    release(&hold);
    let mut finished = vec![
        next_finished(&backend, Duration::from_secs(10)),
        next_finished(&backend, Duration::from_secs(10)),
    ];
    finished.sort();
    assert_eq!(finished, vec![Some(1), Some(2)], "both answered");
    assert_eq!(counts.1.load(Ordering::SeqCst), 1, "never two at once");
}

fn beside(gate: &Gate, kind: &'static str) -> super::backend::Command {
    super::backend::Command::BesideBlock(Arc::clone(gate), running(), kind)
}

fn finished_set(backend: &super::backend::Backend, count: usize) -> Vec<u64> {
    let mut ids: Vec<u64> = (0..count)
        .map(|_| next_finished(backend, Duration::from_secs(10)).expect("answered"))
        .collect();
    ids.sort();
    ids
}

/// Review B's six steps: a check parked behind one of its kind, an ordinary
/// command behind that, a third check sent after it. With a waiting
/// dispatcher these waited for each other for ever.
#[test]
fn checks_of_one_kind_and_an_ordinary_command_never_wait_for_each_other() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let load = gate(false);
    backend
        .send(1, super::backend::Command::LoadBlock(Arc::clone(&load)))
        .unwrap();
    wait_started(&backend, 1);
    let first = gate(false);
    backend.send(2, beside(&first, "untied")).unwrap();
    wait_started(&backend, 2);
    backend.send(3, beside(&gate(true), "untied")).unwrap();
    backend
        .send(4, super::backend::Command::Block(gate(true)))
        .unwrap();
    release(&first);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(2));
    backend.send(5, beside(&gate(true), "untied")).unwrap();
    release(&load);
    assert_eq!(finished_set(&backend, 4), vec![1, 3, 4, 5]);
}

#[test]
fn a_hanging_check_and_a_second_of_its_kind_never_hold_up_the_queue() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hang = gate(false);
    backend.send(1, beside(&hang, "xbox")).unwrap();
    wait_started(&backend, 1);
    backend.send(2, beside(&gate(true), "xbox")).unwrap();
    backend
        .send(3, super::backend::Command::Block(gate(true)))
        .unwrap();
    assert_eq!(
        next_finished(&backend, Duration::from_secs(10)),
        Some(3),
        "the queue goes on"
    );
    release(&hang);
    assert_eq!(finished_set(&backend, 2), vec![1, 2]);
}

#[test]
fn four_hanging_checks_hold_neither_the_queue_nor_more_than_four_places() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hang = gate(false);
    let counts = running();
    for (id, kind) in [(1, "a"), (2, "b"), (3, "c"), (4, "d"), (5, "e")] {
        backend
            .send(
                id,
                super::backend::Command::BesideBlock(Arc::clone(&hang), Arc::clone(&counts), kind),
            )
            .unwrap();
    }
    let mut started = std::collections::HashSet::new();
    while started.len() < 4 {
        if let super::backend::Event::Started(id) =
            backend.rx.recv_timeout(Duration::from_secs(20)).unwrap()
        {
            started.insert(id);
        }
    }
    backend
        .send(6, super::backend::Command::Block(gate(true)))
        .unwrap();
    assert_eq!(
        next_finished(&backend, Duration::from_secs(10)),
        Some(6),
        "the queue goes on"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while counts.0.load(Ordering::SeqCst) < 4 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(counts.0.load(Ordering::SeqCst), 4, "the fifth waits");
    release(&hang);
    assert_eq!(finished_set(&backend, 5), vec![1, 2, 3, 4, 5]);
    assert_eq!(counts.1.load(Ordering::SeqCst), 4, "never more than four");
}

/// The save history runs beside the queue, so a restore or Undo can end
/// while it is read. Its answer then may predate the change: it is never
/// shown, and the history is read again.
#[test]
fn a_save_history_read_before_a_save_change_ended_is_read_again_not_shown() {
    use super::backend::{Backend, Event, Payload};
    use super::save_snapshots::SnapshotReport;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let generation = app.saves_states.generation;
    app.saves_states.snapshots.loaded_for = Some((7, generation));
    app.saves_states.snapshots.history_job = Some(4);
    // A restore ended meanwhile: it asks for the history again.
    app.saves_states.snapshots.loaded_for = None;
    answers
        .send(Event::Finished {
            id: 4,
            outcome: Ok(Payload::SaveSnapshotHistory {
                report: SnapshotReport::default(),
                generation,
            }),
        })
        .unwrap();
    app.poll(&context);
    let panel = &app.saves_states.snapshots;
    assert!(panel.report.is_none(), "the older answer is not shown");
    assert_eq!(panel.loaded_for, None, "it is read again");
    assert_eq!(panel.history_job, None);
    // Without a change meanwhile the answer is shown as before.
    app.saves_states.snapshots.loaded_for = Some((7, generation));
    app.saves_states.snapshots.history_job = Some(5);
    answers
        .send(Event::Finished {
            id: 5,
            outcome: Ok(Payload::SaveSnapshotHistory {
                report: SnapshotReport::default(),
                generation,
            }),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.saves_states.snapshots.report.is_some());
}

#[test]
fn a_parked_check_sent_after_a_change_waits_for_the_change() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let first = gate(false);
    backend.send(1, beside(&first, "copy")).unwrap();
    wait_started(&backend, 1);
    let change = gate(false);
    backend
        .send(2, super::backend::Command::Block(Arc::clone(&change)))
        .unwrap();
    wait_started(&backend, 2);
    // Parked behind the first of its kind, after the change was sent.
    backend.send(3, beside(&gate(true), "copy")).unwrap();
    release(&first);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(1));
    assert_eq!(
        next_finished(&backend, Duration::from_millis(400)),
        None,
        "it waits for the change"
    );
    release(&change);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(2));
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(3));
}

#[test]
fn a_check_waiting_for_an_earlier_command_never_begins_once_the_window_closes() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let change = gate(false);
    backend
        .send(1, super::backend::Command::Block(Arc::clone(&change)))
        .unwrap();
    wait_started(&backend, 1);
    let counts = running();
    backend
        .send(
            2,
            super::backend::Command::BesideBlock(gate(true), Arc::clone(&counts), "copy"),
        )
        .unwrap();
    // Closing begins, with the window's answers still received; only then
    // does the earlier command end.
    backend.close_beside();
    release(&change);
    let deadline = std::time::Instant::now() + Duration::from_millis(800);
    let mut first_done = false;
    while let Ok(event) = backend
        .rx
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
    {
        match event {
            super::backend::Event::Started(2) => panic!("it began after closing"),
            super::backend::Event::Finished { id: 2, .. } => panic!("it ran after closing"),
            super::backend::Event::Finished { id: 1, .. } => first_done = true,
            _ => {}
        }
    }
    assert!(first_done, "the earlier command still ends");
    assert_eq!(counts.1.load(Ordering::SeqCst), 0, "it never ran");
}

fn untied(game: i64) -> super::backend::Command {
    super::backend::Command::UntiedSaveCheck {
        saves: Vec::new(),
        key: (game, 0),
    }
}

/// The finished answer of `id` (other events skipped): its untied-check key.
fn untied_answer(backend: &super::backend::Backend, id: u64) -> Option<(i64, u64)> {
    loop {
        match backend.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            super::backend::Event::Finished {
                id: done,
                outcome: Ok(super::backend::Payload::UntiedSaveCheck { key, .. }),
            } if done == id => return Some(key),
            super::backend::Event::Finished { id: done, .. } if done == id => return None,
            _ => {}
        }
    }
}

/// Each game opened asks for its untied-save check. The check of the game
/// on screen never waits for one of a game left behind that hangs on a slow
/// drive: that one gives up its place in line.
#[test]
fn the_check_of_the_game_on_screen_never_waits_for_a_hanging_one_left_behind() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hang = gate(false);
    // Stands for the check of a game left behind, hanging on its drive.
    backend.send(1, beside(&hang, "UntiedSaveCheck")).unwrap();
    wait_started(&backend, 1);
    backend.send(2, untied(2)).unwrap();
    assert_eq!(untied_answer(&backend, 2), Some((2, 0)), "answered at once");
    release(&hang);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(1));
}

/// With drives that keep hanging, at most two checks of this kind run (one
/// left behind and the newest), and a newer one replaces one still parked;
/// the replaced one is answered as not wanted and keeps no result.
#[test]
fn hanging_untied_checks_never_pile_up_and_a_newer_one_replaces_one_parked() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hang = gate(false);
    let counts = running();
    for id in [1, 2] {
        backend
            .send(
                id,
                super::backend::Command::BesideBlock(
                    Arc::clone(&hang),
                    Arc::clone(&counts),
                    "UntiedSaveCheck",
                ),
            )
            .unwrap();
        wait_started(&backend, id);
    }
    backend.send(3, untied(3)).unwrap();
    backend.send(4, untied(4)).unwrap();
    match backend.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        super::backend::Event::Finished {
            id: 3,
            outcome: Ok(super::backend::Payload::NotWanted),
        } => {}
        _ => panic!("the replaced check is answered as not wanted"),
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while counts.0.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(counts.0.load(Ordering::SeqCst), 2, "the newest waits");
    release(&hang);
    assert_eq!(untied_answer(&backend, 4), Some((4, 0)));
    assert_eq!(counts.1.load(Ordering::SeqCst), 2, "never more than two");
}

#[test]
fn a_replaced_untied_check_keeps_no_result_and_closes_its_activity() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let id = app.activity.queue(
        "Checking saves EmuWiz has not tied to this game",
        Route::Section(Section::Saves),
        false,
    );
    let before = app.activity.active();
    app.saves_states.snapshots.untied.for_key = Some((3, 0));
    app.saves_states.snapshots.untied.job = Some(id + 1);
    answers
        .send(Event::Finished {
            id,
            outcome: Ok(Payload::NotWanted),
        })
        .unwrap();
    app.poll(&context);
    let untied = &app.saves_states.snapshots.untied;
    assert!(untied.checked.is_empty(), "nothing kept for it");
    assert_eq!(untied.job, Some(id + 1), "the newer check is awaited");
    assert_eq!(untied.for_key, Some((3, 0)));
    assert_eq!(
        app.activity.active(),
        before - 1,
        "its Activity entry is closed"
    );
}

/// Review B's steps: A runs, B (newer) hangs, C parks behind B, A ends
/// normally. C must not wait for B: B gives up its kind and C starts.
#[test]
fn a_check_parked_behind_a_hanging_one_starts_when_the_one_left_behind_ends() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let (first, hanging) = (gate(false), gate(false));
    backend.send(1, beside(&first, "UntiedSaveCheck")).unwrap();
    wait_started(&backend, 1);
    backend
        .send(2, beside(&hanging, "UntiedSaveCheck"))
        .unwrap();
    wait_started(&backend, 2);
    backend.send(3, untied(3)).unwrap();
    release(&first);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(1));
    assert_eq!(
        untied_answer(&backend, 3),
        Some((3, 0)),
        "answered while B still hangs"
    );
    release(&hanging);
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(2));
}

/// Game A's check hangs, game B is opened, then A again: A's old answer
/// arriving late never replaces the newer check's.
#[test]
fn an_older_untied_answer_for_the_same_game_never_replaces_the_newer_one() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let untied = &mut app.saves_states.snapshots.untied;
    untied.for_key = Some((1, 0));
    untied.job = Some(3);
    let mut old = std::collections::BTreeMap::new();
    old.insert(std::path::PathBuf::from("/fixture/old.srm"), None);
    answers
        .send(Event::Finished {
            id: 1,
            outcome: Ok(Payload::UntiedSaveCheck {
                checked: old,
                key: (1, 0),
            }),
        })
        .unwrap();
    app.poll(&context);
    let untied = &app.saves_states.snapshots.untied;
    assert!(untied.checked.is_empty(), "the older answer is not kept");
    assert_eq!(untied.job, Some(3), "the newer one is awaited");
    answers
        .send(Event::Finished {
            id: 3,
            outcome: Ok(Payload::UntiedSaveCheck {
                checked: std::collections::BTreeMap::new(),
                key: (1, 0),
            }),
        })
        .unwrap();
    app.poll(&context);
    assert_eq!(app.saves_states.snapshots.untied.job, None);
}

/// Review C, B2: a newer check of one kind never replaces a parked check of
/// another kind (an untied check once threw out a parked history read).
#[test]
fn a_newer_check_replaces_only_a_parked_one_of_its_own_kind() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hang = gate(false);
    let mut id = 0;
    let mut send = |command| {
        id += 1;
        backend.send(id, command).unwrap();
        id
    };
    for kind in ["UntiedSaveCheck", "SaveSnapshotHistory"] {
        // One left behind, one running: both hang. The third parks.
        let first = send(beside(&hang, kind));
        wait_started(&backend, first);
        let second = send(beside(&hang, kind));
        wait_started(&backend, second);
        send(beside(&gate(true), kind));
    }
    // ids: 3 = parked untied check, 6 = parked history read.
    let newer = send(untied(9));
    match backend.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        super::backend::Event::Finished {
            id: 3,
            outcome: Ok(super::backend::Payload::NotWanted),
        } => {}
        _ => panic!("only the parked untied check is replaced"),
    }
    release(&hang);
    let mut done = std::collections::BTreeMap::new();
    while done.len() < 6 {
        if let super::backend::Event::Finished { id, outcome } =
            backend.rx.recv_timeout(Duration::from_secs(10)).unwrap()
        {
            let not_wanted = matches!(outcome, Ok(super::backend::Payload::NotWanted));
            done.insert(id, not_wanted);
        }
    }
    assert_eq!(done.get(&6), Some(&false), "the history read still ran");
    assert!(done.contains_key(&newer));
}

/// Review C, R2: checks that gave up their kind (no longer wanted, hanging)
/// never take the places a way out needs, such as a copy of a save.
#[test]
fn hanging_checks_left_behind_never_keep_a_save_copy_from_starting() {
    let backend = super::backend::Backend::start(egui::Context::default());
    let hang = gate(false);
    let mut id = 0;
    for kind in ["UntiedSaveCheck", "SaveSnapshotHistory"] {
        for _ in 0..2 {
            id += 1;
            backend.send(id, beside(&hang, kind)).unwrap();
            wait_started(&backend, id);
        }
    }
    // Four hang; two of them were left behind. A copy still starts.
    backend
        .send(10, beside(&gate(true), "SaveLocalCopy"))
        .unwrap();
    assert_eq!(next_finished(&backend, Duration::from_secs(10)), Some(10));
    release(&hang);
}

/// Review C, B2 on the window: a history read answered as not wanted lets
/// its game be read again instead of waiting for ever.
#[test]
fn a_history_read_not_wanted_is_read_again_when_its_game_is_opened() {
    use super::backend::{Backend, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let generation = app.saves_states.generation;
    let panel = &mut app.saves_states.snapshots;
    panel.history_job = Some(4);
    panel.history_game = Some(5);
    panel.loaded_for = Some((5, generation));
    answers
        .send(Event::Finished {
            id: 4,
            outcome: Ok(Payload::NotWanted),
        })
        .unwrap();
    app.poll(&context);
    let panel = &app.saves_states.snapshots;
    assert_eq!(panel.history_job, None);
    assert_eq!(panel.history_game, None);
    assert_eq!(panel.loaded_for, None, "read again when opened");
}

/// Review C, R1: an Undo of an older restore is refused while a later
/// restore of the same save stands (its Undo not finished).
#[test]
fn undo_of_an_older_restore_is_refused_while_a_later_restore_stands() {
    use archivefs_core::save_snapshots::{
        SaveArtifactType, SaveQuiescenceRequirement, SaveRestoreReceipt, SaveTargetBinding,
    };
    let dir = tempfile::tempdir().unwrap();
    let save = dir.path().join("game.srm");
    let receipt = |id: &str, at: u64| {
        let receipt = SaveRestoreReceipt {
            transaction_id: id.into(),
            snapshot_id: "s".into(),
            snapshot_sha256: "0".repeat(64),
            target_binding: SaveTargetBinding {
                target_path: save.clone(),
                artifact_type: SaveArtifactType::Sram,
                emulator: Some("retroarch".into()),
                profile: None,
                game_identity: None,
                snapshot_id: "s".into(),
            },
            pre_restore_target_sha256: None,
            backup_snapshot_id: None,
            backup_snapshot_path: None,
            post_restore_expected_sha256: "1".repeat(64),
            post_restore_actual_sha256: "1".repeat(64),
            quiescence: SaveQuiescenceRequirement::ConfirmedClosed,
            applied_unix_seconds: at,
            target_was_missing: true,
            rollback_eligible: true,
            receipt_path: dir.path().join(format!("{id}.json")),
            post_restore_identity: None,
        };
        std::fs::write(&receipt.receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        receipt
    };
    let older = receipt("older", 100);
    let later = receipt("later", 200);
    let refuse = super::single_file_restore::refuse_if_not_newest;
    assert_eq!(
        refuse(&older),
        Err(super::single_file_restore::UNDO_NOT_NEWEST.to_string())
    );
    assert_eq!(refuse(&later), Ok(()), "the newest is undone as before");
    // The later one's Undo started but did not finish: still refused.
    std::fs::write(dir.path().join("later.undone"), b"").unwrap();
    std::fs::write(dir.path().join("later.undo-not-finished"), b"").unwrap();
    assert!(refuse(&older).is_err());
    // It finished: the older one may be undone now.
    std::fs::remove_file(dir.path().join("later.undo-not-finished")).unwrap();
    assert_eq!(refuse(&older), Ok(()));
}
