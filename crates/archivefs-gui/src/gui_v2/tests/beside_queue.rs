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
