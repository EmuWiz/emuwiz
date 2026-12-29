//! Firmware page: the Amiga system ROMs a scan found among the games.
//!
//! Read off the window's thread, each time the page is opened. Only shown:
//! nothing is copied, and emulator settings are not touched here.

use archivefs_core::amiga_system_rom::SystemRom;
use eframe::egui;
use std::sync::mpsc::{self, Receiver, TryRecvError};

type Found = Result<Vec<SystemRom>, String>;

#[derive(Default)]
pub(super) struct AmigaRoms {
    found: Option<Found>,
    reading: Option<Receiver<Found>>,
    /// The egui pass this was last drawn in: after a gap it is read afresh.
    last_pass: Option<u64>,
    /// "Make usable" runs on a worker; its one-line answer lands here.
    making: Option<Receiver<String>>,
    made: Option<String>,
}

/// Writes every Kickstart that emulators can take into EmuWiz's own folder.
fn make_usable(roms: Vec<SystemRom>) -> String {
    let Some(folder) = archivefs_core::amiga_system_rom::managed_folder() else {
        return "EmuWiz's own folder could not be found, so nothing was made.".into();
    };
    let (mut done, mut failed) = (0, 0);
    for rom in roms.iter().filter(|rom| rom.crc32.is_some()) {
        match rom.write_into(&folder) {
            Ok(_) => done += 1,
            Err(_) => failed += 1,
        }
    }
    if failed == 0 {
        format!(
            "{done} Kickstart files are ready for Amiga emulators in EmuWiz's own folder. Your ZIPs were not changed."
        )
    } else {
        format!(
            "{done} Kickstart files are ready; {failed} could not be made (the ZIP changed or is unreadable)."
        )
    }
}

fn read() -> Found {
    let path = archivefs_core::default_database_path().map_err(|error| error.to_string())?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    archivefs_core::Database::open_read_only(&path)
        .and_then(|database| database.amiga_system_roms())
        .map_err(|error| error.to_string())
}

impl AmigaRoms {
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        let pass = ui.ctx().cumulative_pass_nr();
        // Tests set what was found; they never read the person's library.
        if self.last_pass.is_none_or(|last| pass > last + 1) && !cfg!(test) {
            let (sender, receiver) = mpsc::channel();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = sender.send(read());
                ctx.request_repaint();
            });
            self.reading = Some(receiver);
        }
        self.last_pass = Some(pass);
        match self.reading.as_ref().map(Receiver::try_recv) {
            Some(Ok(found)) => {
                self.found = Some(found);
                self.reading = None;
            }
            Some(Err(TryRecvError::Disconnected)) => self.reading = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        let roms = match &self.found {
            Some(Ok(roms)) if !roms.is_empty() => roms,
            Some(Err(error)) => {
                ui.label(format!(
                    "The Amiga system ROMs in your game folders could not be listed: {error}"
                ));
                return;
            }
            Some(Ok(_)) | None => return,
        };
        egui::CollapsingHeader::new(format!(
            "Amiga system ROMs found in your game folders ({})",
            roms.len()
        ))
        .id_salt("amiga-system-roms")
        .show(ui, |ui| {
            ui.label("These are Kickstart and start-up ROMs, not games. EmuWiz knows them by their contents and leaves them where they are.");
            if let Some(receiver) = &self.making
                && let Ok(line) = receiver.try_recv()
            {
                self.made = Some(line);
                self.making = None;
            }
            if self.making.is_some() {
                ui.label("Making Kickstart files…");
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
            } else if ui.button("Make these usable for Amiga emulators").clicked() {
                let (sender, receiver) = mpsc::channel();
                let roms = roms.clone();
                std::thread::spawn(move || {
                    let _ = sender.send(make_usable(roms));
                });
                self.making = Some(receiver);
            }
            if let Some(line) = &self.made {
                ui.label(line.as_str());
            }
            for rom in roms {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(rom.name).strong());
                    if rom.crc32.is_none() {
                        ui.weak("(not used by emulators)");
                    }
                    ui.weak(rom.path.display().to_string());
                });
            }
        });
        ui.separator();
    }
}
