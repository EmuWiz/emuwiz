//! "Add the libretro lists": the optional, opt-in libretro-database source.
//!
//! Nothing is fetched until the person ticks systems, reads the preview
//! (systems, sizes, licence and attribution) and confirms. The lists are kept
//! apart from official Redump data: they carry their own "via libretro"
//! provenance and are never part of Set up recommended or Update All. All
//! network and disk work runs on one worker thread, never on the GUI thread.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

use archivefs_core::dat::custom_sources::{CustomDatLifecycle, CustomDatSourceRegistry};
use archivefs_core::dat::libretro_source::{self as libretro, LibretroSystem};
use archivefs_core::identity_source::managed_snapshot::HttpsManagedSourceTransport;
use archivefs_core::identity_source::net_policy::SystemResolver;
use eframe::egui;

/// One plain-English line per list for the result.
pub(super) struct Outcome {
    pub(super) lines: Vec<String>,
    pub(super) activated: Vec<PathBuf>,
}

#[derive(Default)]
pub(super) struct Controller {
    chosen: Vec<bool>,
    confirmed: bool,
    message: Vec<String>,
    job: Option<Receiver<Outcome>>,
}

pub(super) fn add_lists(
    registry_path: &Path,
    root: &Path,
    chosen: &[LibretroSystem],
    resolver: &impl archivefs_core::identity_source::net_policy::HostResolver,
    transport: &dyn archivefs_core::identity_source::managed_snapshot::ManagedSourceTransport,
) -> Outcome {
    let mut lines = Vec::new();
    let mut activated = Vec::new();
    let mut registry = match CustomDatSourceRegistry::load(registry_path) {
        Ok(registry) => registry,
        Err(error) => {
            return Outcome {
                lines: vec![format!("Could not read the saved sources: {error}")],
                activated,
            };
        }
    };
    let before = registry.clone();
    let mut sources = Vec::new();
    for system in chosen {
        match libretro::source_for(system) {
            Ok(source) => {
                if registry.get(&source.id).is_none() {
                    let _ = registry.add(source.clone());
                }
                sources.push((system, source));
            }
            Err(error) => lines.push(format!("{}: {error}", system.label())),
        }
    }
    if let Err(error) = registry.save_if_current(registry_path, &before) {
        return Outcome {
            lines: vec![format!("Could not save the list registration: {error}")],
            activated,
        };
    }
    for (system, source) in sources {
        let result = libretro::download_with(&source, root, resolver, transport).and_then(|c| {
            CustomDatLifecycle::new(&source, root)?.activate(&c)?;
            Ok(c.validation.entry_count)
        });
        match result {
            Ok(entries) => {
                match CustomDatLifecycle::new(&source, root).and_then(|l| l.active_dat_path()) {
                    Ok(Some(path)) => activated.push(path),
                    _ => lines.push(format!(
                        "{}: saved but not found afterwards.",
                        system.label()
                    )),
                }
                lines.push(format!(
                    "{}: {entries} entries, {}.",
                    system.label(),
                    system.folder.provenance()
                ));
            }
            Err(error) => lines.push(format!("{}: not added ({error}).", system.label())),
        }
    }
    Outcome { lines, activated }
}

impl Controller {
    /// Returns the DAT files to add to the local catalogue list, once.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        registry: PathBuf,
        root: PathBuf,
    ) -> Vec<PathBuf> {
        let mut import = Vec::new();
        if let Some(rx) = &self.job {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.job = None;
                    self.message = outcome.lines;
                    import = outcome.activated;
                    self.confirmed = false;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => {
                    self.job = None;
                    self.message = vec!["The download ended without a result.".into()];
                }
            }
        }
        let systems = libretro::systems();
        self.chosen.resize(systems.len(), false);
        let mut start = false;
        ui.collapsing("Add the libretro lists (optional)", |ui| {
            ui.label("Catalogue lists for Redump systems and the Sharp X68000 (disk images the installed lists do not cover), from the libretro community's own snapshot. They are kept separate from the official lists and shown as \"via libretro\". Nothing is downloaded until you confirm below.");
            ui.horizontal(|ui| {
                if ui.button("Tick all").clicked() {
                    self.chosen.iter_mut().for_each(|c| *c = true);
                    self.confirmed = false;
                }
                if ui.button("Tick none").clicked() {
                    self.chosen.iter_mut().for_each(|c| *c = false);
                    self.confirmed = false;
                }
            });
            for (system, tick) in systems.iter().zip(self.chosen.iter_mut()) {
                if ui
                    .checkbox(tick, format!(
                        "{} ({} list, about {})",
                        system.label(),
                        system.folder.provider(),
                        size_text(system.approx_bytes)
                    ))
                    .changed()
                {
                    self.confirmed = false;
                }
            }
            let chosen: Vec<LibretroSystem> = systems
                .iter()
                .zip(&self.chosen)
                .filter(|(_, tick)| **tick)
                .map(|(system, _)| *system)
                .collect();
            let preview = libretro::preview(&chosen);
            ui.separator();
            ui.strong(format!(
                "Preview: {} list(s), about {}",
                preview.systems.len(),
                size_text(preview.approx_total_bytes)
            ));
            ui.label(&preview.licence_text);
            ui.horizontal_wrapped(|ui| {
                ui.hyperlink_to(libretro::ATTRIBUTION, libretro::ATTRIBUTION_URL);
                ui.hyperlink_to("licence", libretro::LICENCE_URL);
            });
            ui.add_enabled_ui(self.job.is_none() && !chosen.is_empty(), |ui| {
                ui.checkbox(&mut self.confirmed, "I have read the preview and want to download these lists");
                if ui
                    .add_enabled(self.confirmed, egui::Button::new("Add the libretro lists"))
                    .clicked()
                {
                    start = true;
                }
            });
            if self.job.is_some() {
                ui.spinner();
                ui.label("Downloading the lists...");
            }
            for line in &self.message {
                ui.label(line);
            }
        });
        if start {
            let chosen: Vec<LibretroSystem> = systems
                .iter()
                .zip(&self.chosen)
                .filter(|(_, tick)| **tick)
                .map(|(system, _)| *system)
                .collect();
            let (tx, rx) = mpsc::sync_channel(1);
            self.job = Some(rx);
            self.message.clear();
            std::thread::spawn(move || {
                let transport = HttpsManagedSourceTransport::default();
                let _ = tx.send(add_lists(
                    &registry,
                    &root,
                    &chosen,
                    &SystemResolver,
                    &transport,
                ));
            });
        }
        if self.job.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        import
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{} KB", bytes.div_ceil(1000))
    }
}

#[cfg(test)]
mod tests;
