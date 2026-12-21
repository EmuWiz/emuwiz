//! One-click "set up what my library needs": preview the exact releases,
//! then install them all through the existing verified download path.
//! Everything slow runs on a worker; the journal is appended per step.

use std::sync::Mutex;
use std::sync::mpsc;

use archivefs_core::emulator_coverage::{BulkOutcome, BulkSetupItem, bulk_install, bulk_resolve};
use archivefs_core::emulator_download::{EmulatorDownloadPlan, HttpsEmulatorDownloadTransport};
use eframe::egui;

use crate::ui::page_kit;

enum Stage {
    Idle,
    Resolving(mpsc::Receiver<Vec<(String, Result<EmulatorDownloadPlan, String>)>>),
    Preview(Vec<(String, Result<EmulatorDownloadPlan, String>)>),
    Installing(mpsc::Receiver<Vec<BulkOutcome>>),
    Done(Vec<BulkOutcome>),
}

pub(super) struct BulkSetup(Mutex<Stage>);

impl Default for BulkSetup {
    fn default() -> Self {
        Self(Mutex::new(Stage::Idle))
    }
}

impl BulkSetup {
    /// Draws the bulk-setup controls under the coverage plan.
    pub(super) fn show(&self, ui: &mut egui::Ui, items: &[BulkSetupItem]) {
        let Ok(mut stage) = self.0.lock() else {
            return;
        };
        // Collect finished workers first.
        let next = match &*stage {
            Stage::Resolving(rx) => rx.try_recv().ok().map(Stage::Preview),
            Stage::Installing(rx) => rx.try_recv().ok().map(Stage::Done),
            _ => None,
        };
        if let Some(next) = next {
            *stage = next;
        }
        let ctx = ui.ctx().clone();
        match &*stage {
            Stage::Idle => {
                if page_kit::primary_button(ui, "Set up everything my library needs").clicked() {
                    let (tx, rx) = mpsc::channel();
                    let items = items.to_vec();
                    let repaint = ctx.clone();
                    std::thread::spawn(move || {
                        let out = archivefs_core::app_dirs::data_dir()
                            .map(|root| {
                                bulk_resolve(&root, &items, &HttpsEmulatorDownloadTransport::new())
                            })
                            .unwrap_or_default();
                        let _ = tx.send(out);
                        repaint.request_repaint();
                    });
                    *stage = Stage::Resolving(rx);
                }
            }
            Stage::Resolving(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking up the official releases…");
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(300));
            }
            Stage::Preview(plans) => {
                let mut install: Vec<EmulatorDownloadPlan> = Vec::new();
                for (name, plan) in plans {
                    match plan {
                        Ok(p) => {
                            let digest = if p.expected_sha256.is_some() {
                                "checked against the published SHA-256"
                            } else {
                                "no published checksum; file validated"
                            };
                            ui.label(format!(
                                "{name}: {} from {} ({digest})",
                                p.release_tag, p.official_project
                            ));
                            if !p.replaces_existing_managed {
                                install.push(p.clone());
                            }
                        }
                        Err(why) => {
                            ui.label(format!("{name}: cannot be set up automatically ({why})"));
                        }
                    }
                }
                let mut cancel = false;
                let mut go = false;
                ui.horizontal(|ui| {
                    if !install.is_empty()
                        && page_kit::primary_button(
                            ui,
                            &format!("Install {} emulator(s)", install.len()),
                        )
                        .clicked()
                    {
                        go = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
                if go {
                    let (tx, rx) = mpsc::channel();
                    let repaint = ctx.clone();
                    std::thread::spawn(move || {
                        let outcomes = archivefs_core::app_dirs::data_dir()
                            .map(|root| {
                                let journal =
                                    root.join("emulators").join("bulk-setup-journal.jsonl");
                                bulk_install(
                                    &root,
                                    &install,
                                    &HttpsEmulatorDownloadTransport::new(),
                                    &journal,
                                )
                            })
                            .unwrap_or_default();
                        let _ = tx.send(outcomes);
                        repaint.request_repaint();
                    });
                    *stage = Stage::Installing(rx);
                } else if cancel {
                    *stage = Stage::Idle;
                }
            }
            Stage::Installing(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Downloading and checking each emulator…");
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(300));
            }
            Stage::Done(outcomes) => {
                for o in outcomes {
                    match &o.result {
                        Ok(m) => ui.label(format!("{}: {m}", o.emulator)),
                        Err(e) => ui.label(format!("{}: not installed ({e})", o.emulator)),
                    };
                }
                if ui.button("Done").clicked() {
                    *stage = Stage::Idle;
                }
            }
        }
    }
}
