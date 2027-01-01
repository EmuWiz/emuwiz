//! What is in EmuWiz's quarantine, on the Duplicates page: every file moved
//! aside, where it came from, the copy that was kept, and putting back the
//! ones a person chooses. Read from the receipts; drawing reads no file.
use super::backend::DuplicateRepairRecord;
use super::duplicate_undo::needs_restore;
use super::duplicates_bulk::PutBack;
use super::equivalent_duplicates::bytes;
use super::job_card::count;
use super::{App, pages::primary};
use crate::ui::theme;
use archivefs_core::repair::{QUARANTINE_DIRECTORY_NAME, kept_copy_of};
use eframe::egui::{self, RichText};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Aside {
    pub receipt: String,
    pub from: PathBuf,
    /// Where it lies now: what a choice is remembered by.
    pub now: PathBuf,
    pub kept: Option<PathBuf>,
    pub size: u64,
    pub moved: Option<u64>,
}

#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) open: bool,
    query: String,
    chosen: BTreeSet<PathBuf>,
}

/// Every file the receipts say is in quarantine now, newest first.
pub(super) fn aside(history: &[DuplicateRepairRecord]) -> Vec<Aside> {
    let mut all: Vec<Aside> = history
        .iter()
        .flat_map(|record| {
            record
                .transaction
                .entries
                .iter()
                .map(move |entry| (record, entry))
        })
        .filter(|(_, entry)| {
            needs_restore(entry)
                && entry
                    .destination_path
                    .components()
                    .any(|part| part.as_os_str() == QUARANTINE_DIRECTORY_NAME)
        })
        .map(|(record, entry)| Aside {
            receipt: record.transaction.transaction_id.clone(),
            from: entry.source_path.clone(),
            now: entry.destination_path.clone(),
            kept: kept_copy_of(entry),
            size: entry.identity.size_bytes,
            moved: entry.applied_at_unix,
        })
        .collect();
    all.sort_by(|a, b| b.moved.cmp(&a.moved).then_with(|| a.from.cmp(&b.from)));
    all
}

/// What to put back from each receipt: `None` where it is all it still has.
pub(super) fn by_receipt(all: &[Aside], chosen: &BTreeSet<PathBuf>) -> Vec<PutBack> {
    let mut receipts: BTreeMap<&str, (usize, BTreeSet<PathBuf>)> = BTreeMap::new();
    for one in all {
        let (files, wanted) = receipts.entry(&one.receipt).or_default();
        *files += 1;
        if chosen.contains(&one.now) {
            wanted.insert(one.now.clone());
        }
    }
    receipts
        .into_iter()
        .filter(|(_, (_, wanted))| !wanted.is_empty())
        .map(|(receipt, (files, wanted))| {
            (receipt.to_owned(), (wanted.len() < files).then_some(wanted))
        })
        .collect()
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl App {
    /// The choice between the duplicates and the quarantine. `true` while the
    /// quarantine is shown in their place.
    pub(super) fn quarantine_view(&mut self, ui: &mut egui::Ui) -> bool {
        let (_, files) = super::duplicates_page::quarantined(&self.repair_history);
        let state = &mut self.duplicate_review.quarantine;
        if files == 0 && !state.open {
            return false;
        }
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut state.open, false, "Duplicates");
            ui.selectable_value(
                &mut state.open,
                true,
                format!("In quarantine ({})", count(files as u64)),
            );
        });
        if !state.open {
            return false;
        }
        let all = aside(&self.repair_history);
        self.duplicate_repair_status(ui);
        let busy = self.undo_job.is_some() || self.repair_job.is_some() || self.load_job.is_some();
        if let Some(wanted) = show(ui, &mut self.duplicate_review.quarantine, &all, busy) {
            self.duplicate_review.quarantine.chosen.clear();
            self.put_back(wanted);
        }
        true
    }
}

/// Draws the list; the files to put back when that was pressed.
fn show(ui: &mut egui::Ui, state: &mut State, all: &[Aside], busy: bool) -> Option<Vec<PutBack>> {
    if all.is_empty() {
        ui.label("Nothing is in quarantine.");
        return None;
    }
    let size: u64 = all.iter().map(|one| one.size).sum();
    ui.label(format!(
        "{} files, {}. They were moved aside, not deleted, and still take up that space. Put back what you want to have again; each file is checked first and returns to exactly where it was.",
        count(all.len() as u64),
        bytes(size)
    ));
    ui.add(
        egui::TextEdit::singleline(&mut state.query)
            .hint_text("Find a file or folder")
            .desired_width(280.0),
    );
    let query = state.query.trim().to_lowercase();
    let shown: Vec<&Aside> = all
        .iter()
        .filter(|one| {
            query.is_empty() || one.from.to_string_lossy().to_lowercase().contains(&query)
        })
        .collect();
    // A choice whose file is back, or gone from the receipts, is no choice.
    let here: BTreeSet<&Path> = all.iter().map(|one| one.now.as_path()).collect();
    state.chosen.retain(|now| here.contains(now.as_path()));
    let mut wanted = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(!busy, egui::Button::new("Select all in this list"))
            .clicked()
        {
            state.chosen.extend(shown.iter().map(|one| one.now.clone()));
        }
        if state.chosen.is_empty() {
            ui.label("Tick the files to put back.");
            return;
        }
        if ui.button("Clear the selection").clicked() {
            state.chosen.clear();
            return;
        }
        let files = state.chosen.len();
        let label = format!(
            "Put back {} file{}",
            count(files as u64),
            if files == 1 { "" } else { "s" }
        );
        if ui.add_enabled_ui(!busy, |ui| primary(ui, &label)).inner {
            wanted = Some(by_receipt(all, &state.chosen));
        }
    });
    if shown.is_empty() {
        ui.label("No file in quarantine has that in its name or folder.");
    }
    let height = ui.spacing().interact_size.y;
    egui::ScrollArea::vertical()
        .id_salt("quarantine-files")
        .max_height(520.0)
        .auto_shrink([false, true])
        .show_rows(ui, height, shown.len(), |ui, rows| {
            for one in &shown[rows] {
                ui.push_id(&one.now, |ui| {
                    ui.horizontal(|ui| {
                        let mut on = state.chosen.contains(&one.now);
                        let text = format!("{} · {}", name(&one.from), bytes(one.size));
                        let ticked = ui.add_enabled(!busy, egui::Checkbox::new(&mut on, text));
                        if ticked.changed() {
                            if on {
                                state.chosen.insert(one.now.clone());
                            } else {
                                state.chosen.remove(&one.now);
                            }
                        }
                        let moved = one
                            .moved
                            .map(super::history_view::format_time)
                            .unwrap_or_else(|| "an unrecorded time".into());
                        ticked.on_hover_text(format!(
                            "From {}\nNow {}\nMoved {moved}",
                            one.from.display(),
                            one.now.display()
                        ));
                        let kept = match &one.kept {
                            Some(kept) => format!("Kept: {}", name(kept)),
                            None => "See History for the copy that was kept".into(),
                        };
                        let kept = ui.add(
                            egui::Label::new(RichText::new(kept).color(theme::muted(ui)))
                                .truncate(),
                        );
                        if let Some(path) = &one.kept {
                            kept.on_hover_text(path.display().to_string());
                        }
                    });
                });
            }
        });
    wanted
}
