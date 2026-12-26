//! One-click "set up what my library needs": preview the exact releases,
//! then install them all through the existing verified download path.
//! Everything slow runs on a worker; the journal is appended per step.

use std::sync::Mutex;
use std::sync::mpsc;

use archivefs_core::emulator_coverage::{
    BulkOutcome, BulkSetupItem, bulk_clear_unfinished, bulk_install, bulk_resolve, bulk_unfinished,
};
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

pub(super) struct BulkSetup(Mutex<Stage>, Mutex<Option<String>>);

/// The line for an emulator whose release lookup failed. A network failure
/// (the download library reports it as "io: ...") is said in plain words first;
/// the technical text follows after "Details:".
fn lookup_failure_line(name: &str, why: &str) -> String {
    if why.starts_with("io:") {
        format!(
            "{name}: could not be downloaded: no connection to its download page. Nothing was installed. Details: {why}"
        )
    } else {
        format!("{name}: cannot be set up automatically ({why})")
    }
}

fn journal_path() -> Option<std::path::PathBuf> {
    archivefs_core::app_dirs::data_dir()
        .ok()
        .map(|d| d.join("emulators").join("bulk-setup-journal.jsonl"))
}

impl Default for BulkSetup {
    fn default() -> Self {
        Self(Mutex::new(Stage::Idle), Mutex::new(None))
    }
}

impl BulkSetup {
    /// A one-line summary once after an install finished: the caller records
    /// it in Activity and re-reads what is installed so lists are not stale.
    pub(super) fn take_finished(&self) -> Option<String> {
        self.1.lock().ok().and_then(|mut g| g.take())
    }

    fn finished(&self, outcomes: &[BulkOutcome]) {
        let ok = outcomes.iter().filter(|o| o.result.is_ok()).count();
        let bad = outcomes.len() - ok;
        if let Ok(mut g) = self.1.lock() {
            *g = Some(format!(
                "Emulator setup: {ok} installed, {bad} not installed."
            ));
        }
    }

    /// Draws the bulk-setup controls under the coverage plan.
    pub(super) fn show(&self, ui: &mut egui::Ui, items: &[BulkSetupItem]) {
        let Ok(mut stage) = self.0.lock() else {
            return;
        };
        // Collect finished workers first.
        let next = match &*stage {
            Stage::Resolving(rx) => match rx.try_recv() {
                Ok(plans) => Some(Stage::Preview(plans)),
                Err(mpsc::TryRecvError::Disconnected) => Some(Stage::Done(vec![BulkOutcome {
                    emulator: "Looking up releases".into(),
                    result: Err("the lookup stopped unexpectedly; nothing was installed".into()),
                }])),
                Err(mpsc::TryRecvError::Empty) => None,
            },
            Stage::Installing(rx) => match rx.try_recv() {
                Ok(done) => {
                    self.finished(&done);
                    Some(Stage::Done(done))
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    let lost = vec![BulkOutcome {
                        emulator: "Installing".into(),
                        result: Err(
                            "the installer stopped unexpectedly; see the unfinished list".into(),
                        ),
                    }];
                    self.finished(&lost);
                    Some(Stage::Done(lost))
                }
                Err(mpsc::TryRecvError::Empty) => None,
            },
            _ => None,
        };
        if let Some(next) = next {
            *stage = next;
        }
        let ctx = ui.ctx().clone();
        match &*stage {
            Stage::Idle => {
                if let Some(journal) = journal_path() {
                    let unfinished = bulk_unfinished(&journal);
                    if !unfinished.is_empty() {
                        let names: Vec<&str> = unfinished.iter().map(|u| u.0.as_str()).collect();
                        ui.label(format!(
                            "An earlier setup did not finish for: {}. Setting up again completes it; the unfinished file is not used until then.",
                            names.join(", ")
                        ));
                        if ui.button("Clear this note").clicked() {
                            bulk_clear_unfinished(&journal);
                        }
                    }
                }
                let optional: Vec<&str> = items
                    .iter()
                    .filter(|i| !i.fills_a_gap)
                    .map(|i| i.emulator.as_str())
                    .collect();
                if !optional.is_empty() {
                    ui.small(format!(
                        "Optional: {}. Their systems already play through something else, so the one-click setup leaves them out; Choose one at a time installs one.",
                        optional.join(", ")
                    ));
                }
                let gap_items: Vec<BulkSetupItem> =
                    items.iter().filter(|i| i.fills_a_gap).cloned().collect();
                if !gap_items.is_empty()
                    && page_kit::primary_button(ui, "Set up what my library is missing").clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    let items = gap_items;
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
                            if p.expected_sha256.is_none() {
                                ui.label(format!(
                                    "{name}: {} from {} has no published checksum, so it is not part of the one-click setup. Use Choose one at a time to install it yourself.",
                                    p.release_tag, p.official_project
                                ));
                            } else {
                                ui.label(format!(
                                    "{name}: {} from {} (checked against the published SHA-256)",
                                    p.release_tag, p.official_project
                                ));
                                if !p.replaces_existing_managed {
                                    install.push(p.clone());
                                }
                            }
                        }
                        Err(why) => {
                            ui.label(lookup_failure_line(name, why));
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

#[cfg(test)]
mod tests {
    use super::lookup_failure_line;

    #[test]
    fn no_connection_is_said_in_plain_words_before_the_technical_text() {
        let line = lookup_failure_line("xemu", "io: unexpected end of file");
        assert!(
            line.starts_with(
                "xemu: could not be downloaded: no connection to its download page. Nothing was installed."
            ),
            "{line}"
        );
        assert!(
            line.ends_with("Details: io: unexpected end of file"),
            "{line}"
        );
    }

    #[test]
    fn another_failure_keeps_its_own_words() {
        assert_eq!(
            lookup_failure_line("xemu", "no verified download recipe"),
            "xemu: cannot be set up automatically (no verified download recipe)"
        );
    }
}
