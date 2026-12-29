//! Clean Up Library's "Review duplicate files" and "Potential storage
//! savings" card: present game files that are copies of each other, read on
//! a worker through [`archivefs_core::library_cleanup::duplicates`]. Review
//! only: nothing here deletes, moves or merges a file or a record.
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::library_cleanup::duplicates::{DuplicateFiles, DuplicateGroup};
use eframe::egui;

enum Look {
    NotStarted,
    Reading(Receiver<Result<DuplicateFiles, String>>),
    Found(DuplicateFiles),
    Failed(String),
}

static LOOK: Mutex<Look> = Mutex::new(Look::NotStarted);

/// Reads the duplicates again next time the card is drawn (after a clean-up
/// or a scan changed the library).
#[allow(dead_code)] // for the clean-up page to call after a clean-up; not wired yet
pub(super) fn forget() {
    *LOOK.lock().unwrap_or_else(|e| e.into_inner()) = Look::NotStarted;
}

fn start() -> Look {
    let (sender, receiver) = channel();
    super::backend::spawn_worker(move || {
        let found = archivefs_core::default_database_path()
            .map_err(|error| error.to_string())
            .and_then(|path| {
                archivefs_core::Database::open_read_only(path).map_err(|error| error.to_string())
            })
            .and_then(|db| {
                archivefs_core::library_cleanup::duplicates::find_duplicate_files(&db)
                    .map_err(|error| error.to_string())
            });
        let _ = sender.send(found);
    });
    Look::Reading(receiver)
}

/// "1.2 GB" style sizes.
/// One system's savings in words: proven and unproven apart, zero left out.
pub(super) fn system_line(
    line: &archivefs_core::library_cleanup::duplicates::SystemSavings,
) -> String {
    let name = archivefs_core::platform::display_name_for(&line.system);
    let mut parts = Vec::new();
    if line.proven_files > 0 {
        parts.push(format!(
            "{} in {} proven extra {}",
            size_words(line.proven_bytes),
            line.proven_files,
            if line.proven_files == 1 {
                "copy"
            } else {
                "copies"
            }
        ));
    }
    if line.unproven_files > 0 {
        parts.push(format!(
            "{} in {} not proven",
            size_words(line.unproven_bytes),
            line.unproven_files
        ));
    }
    format!("{name}: {}", parts.join("; "))
}

pub(super) fn size_words(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The savings sentence: proven and unproven apart, always as potential.
pub(super) fn savings_sentence(found: &DuplicateFiles) -> String {
    let proven = found.proven_extra_files();
    let unproven = found.unproven_extra_files();
    format!(
        "Potential storage savings: {} in {proven} proven extra cop{} (the same checked game data), \
         and {} in {unproven} unproven one{} (same file name and size only, not checked). \
         Nothing is deleted from here.",
        size_words(found.proven_extra_bytes()),
        if proven == 1 { "y" } else { "ies" },
        size_words(found.unproven_extra_bytes()),
        if unproven == 1 { "" } else { "s" },
    )
}

fn group_lines(ui: &mut egui::Ui, groups: &[DuplicateGroup], id: &str) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(220.0)
        .min_scrolled_height(80.0)
        .show(ui, |ui| {
            for group in groups.iter().take(500) {
                for (path, size) in &group.files {
                    ui.label(format!("{}  ({})", path.display(), size_words(*size)));
                }
                ui.separator();
            }
            if groups.len() > 500 {
                ui.label(format!("…and {} more groups.", groups.len() - 500));
            }
        });
}

/// Shows `found` on the card, for tests of the window it is in.
#[cfg(test)]
pub(super) fn show_for_test(found: DuplicateFiles) {
    *LOOK.lock().unwrap_or_else(|e| e.into_inner()) = Look::Found(found);
}

/// The card. Starts its read the first time it is drawn.
pub(super) fn card(ui: &mut egui::Ui) {
    let mut look = LOOK.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*look, Look::NotStarted) {
        *look = start();
    }
    if let Look::Reading(receiver) = &*look {
        match receiver.try_recv() {
            Ok(Ok(found)) => *look = Look::Found(found),
            Ok(Err(why)) => *look = Look::Failed(why),
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(300));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                *look = Look::Failed("the look stopped unexpectedly".into())
            }
        }
    }
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.strong("Review duplicate files");
        match &*look {
            Look::NotStarted | Look::Reading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Looking for copies of the same game…");
                });
            }
            Look::Failed(why) => {
                ui.label(format!("Could not look for duplicate files: {why}"));
            }
            Look::Found(found) => {
                if found.proven.is_empty() && found.unproven.is_empty() {
                    ui.label("No game file is a copy of another.");
                    return;
                }
                ui.label(savings_sentence(found));
                let systems = found.by_system();
                egui::CollapsingHeader::new(format!("By system ({})", systems.len()))
                    .id_salt("cleanup-duplicates-by-system")
                    .show(ui, |ui| {
                        for line in &systems {
                            ui.label(system_line(line));
                        }
                    });
                ui.label(
                    egui::RichText::new(
                        "These are files you have now, each in one group only. \
                         Each copy is a separate file and keeps its own library record. Removing a \
                         file from your storage is a separate step you take yourself.",
                    )
                    .small(),
                );
                if !found.proven.is_empty() {
                    egui::CollapsingHeader::new(format!(
                        "Proven copies: {} groups",
                        found.proven.len()
                    ))
                    .id_salt("dup-proven")
                    .show(ui, |ui| group_lines(ui, &found.proven, "dup-proven-list"));
                }
                if !found.unproven.is_empty() {
                    egui::CollapsingHeader::new(format!(
                        "Possible copies, not checked: {} groups",
                        found.unproven.len()
                    ))
                    .id_salt("dup-unproven")
                    .show(ui, |ui| {
                        group_lines(ui, &found.unproven, "dup-unproven-list")
                    });
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_savings_are_potential_and_proven_apart_from_unproven() {
        let found = DuplicateFiles {
            proven: vec![DuplicateGroup {
                files: vec![
                    (PathBuf::from("/a/x.zip"), 3_000_000),
                    (PathBuf::from("/b/x.7z"), 1_500_000),
                ],
                system: None,
            }],
            unproven: Vec::new(),
        };
        let text = savings_sentence(&found);
        assert!(
            text.starts_with("Potential storage savings: 1.5 MB in 1 proven extra copy"),
            "{text}"
        );
        assert!(text.contains("0 bytes in 0 unproven ones"), "{text}");
        assert!(text.ends_with("Nothing is deleted from here."), "{text}");
    }
}
