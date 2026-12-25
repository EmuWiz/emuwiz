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
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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

/// What a job is for; its words and its Cancel follow this.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// Copying the game's saves out: can be stopped between files.
    Export,
    /// Carrying out "use yours" / "keep mine": finished or refused, never half.
    Choice,
}

/// A running job, kept in the app's memory while it works.
#[derive(Clone)]
pub(super) struct Running {
    cancel: Arc<AtomicBool>,
    pub(super) started: Instant,
    pub(super) id: u64,
    pub(super) kind: Kind,
}

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

/// The job whose result is waiting in [`note_id`] (or [`pending_id`]).
#[derive(Clone, Copy)]
struct Finished(u64);

fn finished_id(rom: &Path) -> egui::Id {
    egui::Id::new(("snes9x-export-finished", rom))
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
    id: u64,
    answered: bool,
}

impl Drop for Finish {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        let (rom, answered, id) = (self.rom.clone(), self.answered, self.id);
        self.ctx.data_mut(|data| {
            data.insert_temp(finished_id(&rom), Finished(id));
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

/// Starts `work` for `rom` on its own thread and returns its number at once,
/// or `None` if nothing was started (this game already has a job running, or
/// too many run: the reason is left as the game's result line). `work` is
/// given a function that says whether the person pressed Cancel.
pub(super) fn start(
    ctx: &egui::Context,
    rom: &Path,
    kind: Kind,
    work: impl FnOnce(&dyn Fn() -> bool) -> Outcome + Send + 'static,
) -> Option<u64> {
    if running(ctx, rom).is_some() {
        return None;
    }
    if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MOST_AT_ONCE {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        ctx.data_mut(|data| {
            data.insert_temp::<Result<String, String>>(
                note_id(rom),
                Err("Other saves are still being worked on. Try again when they finish.".into()),
            );
        });
        return None;
    }
    let id = NEXT_JOB.fetch_add(1, Ordering::SeqCst);
    let cancel = Arc::new(AtomicBool::new(false));
    ctx.data_mut(|data| {
        data.insert_temp(
            running_id(rom),
            Running {
                cancel: cancel.clone(),
                started: Instant::now(),
                id,
                kind,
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
            id,
            answered: false,
        };
        let outcome = work(&|| cancel.load(Ordering::Relaxed));
        ctx.data_mut(|data| match outcome {
            Outcome::Said(result) => data.insert_temp(note_id(&rom), result),
            Outcome::Ask(pending) => data.insert_temp(pending_id(&rom), pending),
        });
        finish.answered = true;
    });
    Some(id)
}

/// Where job `id` for `rom` stands: still running, finished with its line
/// (handed over once), or lost (not running and not finished, which a caller
/// treats as a failure).
pub(super) enum Standing {
    Working,
    Done(Result<String, String>),
    Lost,
}

pub(super) fn standing(ctx: &egui::Context, rom: &Path, id: u64) -> Standing {
    if running(ctx, rom).is_some_and(|job| job.id == id) {
        return Standing::Working;
    }
    ctx.data_mut(|data| match data.get_temp::<Finished>(finished_id(rom)) {
        Some(Finished(done)) if done == id => {
            let line = data.get_temp::<Result<String, String>>(note_id(rom));
            data.remove::<Result<String, String>>(note_id(rom));
            match line {
                Some(line) => Standing::Done(line),
                None => Standing::Lost,
            }
        }
        _ => Standing::Lost,
    })
}

/// Tests that start jobs — here and in any module that reaches [`start`] —
/// take this lock for the whole test: start() counts jobs across the whole
/// process (ACTIVE against MOST_AT_ONCE), and tests run in parallel threads,
/// so without it they could make each other fail.
#[cfg(test)]
pub(crate) static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds [`ONE_AT_A_TIME`] for the whole test. A poisoned lock means an
/// earlier test panicked, not that this one failed, so the poison is cleared
/// with into_inner(); drop the guard when the test ends.
#[cfg(test)]
pub(crate) fn hold_one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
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
        let _one = hold_one_at_a_time();
        let ctx = egui::Context::default();
        let rom = Path::new("/games/slow-export.sfc");
        let (release, gate) = mpsc::channel::<()>();
        let (entered, hasentered) = mpsc::channel::<()>();
        let begun = Instant::now();
        start(&ctx, rom, Kind::Export, move |_| {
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
        start(&ctx, rom, Kind::Export, move |_| {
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
        let _one = hold_one_at_a_time();
        let ctx = egui::Context::default();
        let rom = Path::new("/games/cancelled-export.sfc");
        let (release, gate) = mpsc::channel::<()>();
        start(&ctx, rom, Kind::Export, move |cancelled| {
            gate.recv().unwrap();
            Outcome::Said(Err(format!("saw cancel: {}", cancelled())))
        });
        running(&ctx, rom).expect("running").ask_to_stop();
        release.send(()).unwrap();
        wait_until("finished", || running(&ctx, rom).is_none());
        assert_eq!(note(&ctx, rom), Some(Err("saw cancel: true".into())));

        let rom = Path::new("/games/panicking-export.sfc");
        start(&ctx, rom, Kind::Export, |_| panic!("the drive vanished"));
        wait_until("a panic frees the game", || running(&ctx, rom).is_none());
        let line = note(&ctx, rom).expect("a line").unwrap_err();
        assert!(line.contains("stopped unexpectedly"), "{line}");
    }

    #[test]
    fn a_choice_waits_for_its_own_job_and_never_takes_an_exports_result() {
        let _one = hold_one_at_a_time();
        let ctx = egui::Context::default();
        let rom = Path::new("/games/choice.sfc");
        // An export is running: a choice is not started, and says so.
        let (release, gate) = mpsc::channel::<()>();
        let export = start(&ctx, rom, Kind::Export, move |_| {
            gate.recv().unwrap();
            // Ends with the "Replace?" question, not a line.
            Outcome::Ask(PendingExport {
                folders: super::super::same_folder(Path::new("/x")),
                stopped: super::super::ExportStopped::Exists("/x/y".into()),
                allow_game_folder: false,
            })
        })
        .expect("started");
        assert_eq!(
            start(&ctx, rom, Kind::Choice, |_| Outcome::Said(Ok(
                "copied in".into()
            ))),
            None,
            "a choice is never started while an export runs"
        );
        assert!(matches!(standing(&ctx, rom, export), Standing::Working));
        release.send(()).unwrap();
        wait_until("the export ends", || running(&ctx, rom).is_none());
        // The export ended with a question: waiting for a choice's line that
        // never comes is a failure (Lost), not a spinner for ever.
        let not_started = export + 1000;
        assert!(matches!(standing(&ctx, rom, not_started), Standing::Lost));

        // A choice of its own: working, then its own line once.
        let (release, gate) = mpsc::channel::<()>();
        let choice = start(&ctx, rom, Kind::Choice, move |_| {
            gate.recv().unwrap();
            Outcome::Said(Ok("copied in".into()))
        })
        .expect("started");
        assert!(matches!(standing(&ctx, rom, choice), Standing::Working));
        release.send(()).unwrap();
        wait_until("done", || running(&ctx, rom).is_none());
        assert!(matches!(standing(&ctx, rom, choice), Standing::Done(Ok(_))));
        assert!(
            matches!(standing(&ctx, rom, choice), Standing::Lost),
            "handed over once"
        );
    }

    #[test]
    fn the_work_never_runs_on_the_window_thread_where_the_running_check_refuses() {
        use archivefs_core::memory_card_inventory::restore_guard::{
            emulator_running_now, mark_window_thread,
        };
        let _one = hold_one_at_a_time();
        let ctx = egui::Context::default();
        let rom = Path::new("/games/window-thread.sfc");
        // This test thread stands in for the window thread, as the real one is marked.
        mark_window_thread();
        let (tx, rx) = mpsc::channel();
        start(&ctx, rom, Kind::Choice, move |_| {
            // What the save choice and the export do before they write.
            let asked = emulator_running_now("Snes9x", None, &|_| false);
            tx.send(asked.message.unwrap_or_default()).unwrap();
            Outcome::Said(Ok(String::new()))
        })
        .expect("started");
        let said = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the check ran");
        assert!(
            !said.contains("asked at the wrong moment"),
            "the check ran on the window thread: {said}"
        );
        wait_until("done", || running(&ctx, rom).is_none());
    }
}
