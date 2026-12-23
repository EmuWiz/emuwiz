//! Commands that run beside the queue start when they are sent: a library
//! load in progress never holds them, every other earlier command (which may
//! change what they read) still does, and never two of a kind run at once.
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
            super::backend::Command::BesideBlock(gate(true), running()),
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
            super::backend::Command::BesideBlock(gate(true), running()),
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
                super::backend::Command::BesideBlock(Arc::clone(&hold), Arc::clone(&counts)),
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
