//! The scheduled emulator-maintenance pass is reached from the normal window
//! on a page that has nothing to do with emulators, before any native page
//! was ever opened.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

static RAN: AtomicBool = AtomicBool::new(false);

fn job(_now: u64) -> Option<std::sync::Arc<archivefs_core::emulator_maintenance::ScheduledReport>> {
    RAN.store(true, Ordering::SeqCst);
    None
}

#[test]
fn the_schedule_runs_from_the_normal_window_on_an_unrelated_page() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    assert!(
        app.native_workflows.is_none(),
        "no native page has been opened"
    );
    app.emulator_scheduler = crate::emulator_scheduler::EmulatorScheduler::for_test(job);
    RAN.store(false, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !RAN.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        frame(&context, &mut app, [1440.0, 900.0]);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        RAN.load(Ordering::SeqCst),
        "a frame on the opening page never reached the scheduler"
    );
}
