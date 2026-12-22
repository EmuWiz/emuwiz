//! Runs a Snes9x save export off the interface thread.
//!
//! Reading EmuWiz's saves, copying, and replacing a file can wait on a slow
//! or missing drive, and can wait up to seconds for another EmuWiz thread
//! holding the same file. None of that may stand the window still. The work
//! runs on its own thread; the page shows "Exporting…" with Cancel, a second
//! press while one runs starts nothing, and the answer is written into the
//! app's own memory, so it is there when the person returns to the page.
//!
//! Protection is unchanged: the work is the same `export_saves_to` (backup
//! before replacing, Snes9x proved closed, each file placed whole or not at
//! all). Cancel stops between files.

use super::PendingExport;
use eframe::egui;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

/// Exports running at once, across all games. A further press waits for one
/// to finish instead of piling up workers on the same drives.
const MOST_AT_ONCE: usize = 2;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// What an export came to.
pub(super) enum Outcome {
    /// A line for the person: what was exported, or why not.
    Said(Result<String, String>),
    /// Something in the way: ask before going on.
    Ask(PendingExport),
}

/// A running export, kept in the app's memory while it works.
#[derive(Clone)]
pub(super) struct Running {
    cancel: Arc<AtomicBool>,
    pub(super) started: Instant,
}

impl Running {
    pub(super) fn ask_to_stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub(super) fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

pub(super) fn running_id(rom: &Path) -> egui::Id {
    egui::Id::new(("snes9x-export-running", rom))
}

pub(super) fn note_id(rom: &Path) -> egui::Id {
    egui::Id::new(("snes9x-save-note", rom))
}

pub(super) fn pending_id(rom: &Path) -> egui::Id {
    egui::Id::new(("snes9x-export-pending", rom))
}

pub(super) fn running(ctx: &egui::Context, rom: &Path) -> Option<Running> {
    ctx.data(|data| data.get_temp::<Running>(running_id(rom)))
}

/// Ends the job whatever happens, even if the work panics: the game is free
/// for another export, the worker slot is given back, and a stop nobody
/// answered for is reported rather than silent.
struct Finish {
    ctx: egui::Context,
    rom: std::path::PathBuf,
    answered: bool,
}

impl Drop for Finish {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        let (rom, answered) = (self.rom.clone(), self.answered);
        self.ctx.data_mut(|data| {
            data.remove::<Running>(running_id(&rom));
            if !answered {
                data.insert_temp::<Result<String, String>>(
                    note_id(&rom),
                    Err("The export stopped unexpectedly. Nothing was replaced without a backup; try again.".into()),
                );
            }
        });
        self.ctx.request_repaint();
    }
}

/// Starts `work` for `rom` on its own thread and returns at once. Does
/// nothing if this game already has an export running. `work` is given a
/// function that says whether the person pressed Cancel.
pub(super) fn start(
    ctx: &egui::Context,
    rom: &Path,
    work: impl FnOnce(&dyn Fn() -> bool) -> Outcome + Send + 'static,
) {
    if running(ctx, rom).is_some() {
        return;
    }
    if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MOST_AT_ONCE {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        ctx.data_mut(|data| {
            data.insert_temp::<Result<String, String>>(
                note_id(rom),
                Err("Other exports are still running. Try again when they finish.".into()),
            );
        });
        return;
    }
    let cancel = Arc::new(AtomicBool::new(false));
    ctx.data_mut(|data| {
        data.insert_temp(
            running_id(rom),
            Running {
                cancel: cancel.clone(),
                started: Instant::now(),
            },
        );
        data.remove::<Result<String, String>>(note_id(rom));
        data.remove::<PendingExport>(pending_id(rom));
    });
    let (ctx, rom) = (ctx.clone(), rom.to_path_buf());
    std::thread::spawn(move || {
        let mut finish = Finish {
            ctx: ctx.clone(),
            rom: rom.clone(),
            answered: false,
        };
        let outcome = work(&|| cancel.load(Ordering::Relaxed));
        ctx.data_mut(|data| match outcome {
            Outcome::Said(result) => data.insert_temp(note_id(&rom), result),
            Outcome::Ask(pending) => data.insert_temp(pending_id(&rom), pending),
        });
        finish.answered = true;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn note(ctx: &egui::Context, rom: &Path) -> Option<Result<String, String>> {
        ctx.data(|d| d.get_temp(note_id(rom)))
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out: {what}");
    }

    #[test]
    fn a_slow_export_holds_up_no_frame_and_a_second_press_starts_nothing() {
        let ctx = egui::Context::default();
        let rom = Path::new("/games/slow-export.sfc");
        let (release, gate) = mpsc::channel::<()>();
        let (entered, hasentered) = mpsc::channel::<()>();
        let begun = Instant::now();
        start(&ctx, rom, move |_| {
            entered.send(()).unwrap();
            gate.recv().unwrap();
            Outcome::Said(Ok("Exported".into()))
        });
        hasentered.recv_timeout(Duration::from_secs(5)).unwrap();
        // The press returned while the export is still blocked, and frames run.
        assert!(
            begun.elapsed() < Duration::from_secs(2),
            "start returned at once"
        );
        assert!(running(&ctx, rom).is_some());
        let frame = Instant::now();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.label(if running(ui.ctx(), rom).is_some() {
                    "Exporting"
                } else {
                    "idle"
                });
            });
        });
        assert!(frame.elapsed() < Duration::from_millis(500));
        // A second press while it runs is ignored.
        let (second_tx, second_rx) = mpsc::channel::<()>();
        start(&ctx, rom, move |_| {
            second_tx.send(()).unwrap();
            Outcome::Said(Ok("second".into()))
        });
        assert!(second_rx.recv_timeout(Duration::from_millis(200)).is_err());
        release.send(()).unwrap();
        wait_until("the export finishes", || running(&ctx, rom).is_none());
        // The result is waiting for whoever comes back to the page.
        assert_eq!(note(&ctx, rom), Some(Ok("Exported".into())));
    }

    #[test]
    fn cancel_reaches_the_work_and_a_panic_is_reported_not_silent() {
        let ctx = egui::Context::default();
        let rom = Path::new("/games/cancelled-export.sfc");
        let (release, gate) = mpsc::channel::<()>();
        start(&ctx, rom, move |cancelled| {
            gate.recv().unwrap();
            Outcome::Said(Err(format!("saw cancel: {}", cancelled())))
        });
        running(&ctx, rom).expect("running").ask_to_stop();
        release.send(()).unwrap();
        wait_until("finished", || running(&ctx, rom).is_none());
        assert_eq!(note(&ctx, rom), Some(Err("saw cancel: true".into())));

        let rom = Path::new("/games/panicking-export.sfc");
        start(&ctx, rom, |_| panic!("the drive vanished"));
        wait_until("a panic frees the game", || running(&ctx, rom).is_none());
        let line = note(&ctx, rom).expect("a line").unwrap_err();
        assert!(line.contains("stopped unexpectedly"), "{line}");
    }

    #[test]
    fn a_save_choice_is_working_then_done_once_and_play_must_wait_for_it() {
        use super::super::{Answered, take_answer};
        let ctx = egui::Context::default();
        let rom = Path::new("/games/choice.sfc");
        assert!(matches!(take_answer(&ctx, rom), Answered::Idle));
        let (release, gate) = mpsc::channel::<()>();
        start(&ctx, rom, move |_| {
            gate.recv().unwrap();
            Outcome::Said(Ok("copied in".into()))
        });
        // While it runs nothing may start: the answer is "working", not done.
        assert!(matches!(take_answer(&ctx, rom), Answered::Working));
        release.send(()).unwrap();
        wait_until("done", || running(&ctx, rom).is_none());
        assert!(matches!(take_answer(&ctx, rom), Answered::Done(Ok(_))));
        assert!(
            matches!(take_answer(&ctx, rom), Answered::Idle),
            "handed over once"
        );
    }
}
