//! What is in EmuWiz's quarantine, on the Duplicates page: every file moved
//! aside, where it came from, the copy that was kept, and putting back the
//! ones a person chooses. Read from the receipts; drawing reads no file.
use super::activity::Settled;
use super::backend::{Command, DuplicateRepairRecord, Event};
use super::duplicate_undo::needs_restore;
use super::duplicates_bulk::PutBack;
use super::equivalent_duplicates::bytes;
use super::job_card::count;
use super::{App, Route, Section, pages::primary};
use crate::ui::{
    components::{ActionStyle, action_button},
    theme,
};
use archivefs_core::repair::quarantine_removal::{
    remove_from_quarantine, removed_for_good, settle_cut_off,
};
use archivefs_core::repair::{QUARANTINE_DIRECTORY_NAME, kept_copy_of};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui::{self, RichText};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;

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
    removing: Option<Removing>,
    pub(super) earlier: super::quarantine_earlier::State,
}

/// A deletion that was cut off (the power went, EmuWiz was ended) is brought
/// to a close from what is on the disk, and said.
pub(super) fn settle_cut_off_deletions(records: &mut [DuplicateRepairRecord]) -> Option<String> {
    let (mut gone, mut still) = (0, 0);
    for record in records {
        match settle_cut_off(&mut record.transaction, &record.journal_dir) {
            Ok(Some((deleted, kept))) => {
                gone += deleted;
                still += kept;
            }
            Ok(None) => {}
            Err(why) => log::warn!("a cut-off deletion stays open: {why}"),
        }
    }
    cut_off_words(gone, still)
}

fn cut_off_words(gone: usize, still: usize) -> Option<String> {
    let files = |n: usize| match n {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    };
    let what = match (gone, still) {
        (0, 0) => return None,
        (0, still) => format!(
            "{} had not been deleted and can still be put back.",
            files(still)
        ),
        (gone, 0) => format!("{} had already been deleted.", files(gone)),
        (gone, still) => format!(
            "{} had already been deleted; {} had not and can still be put back.",
            files(gone),
            files(still)
        ),
    };
    Some(format!(
        "Deleting from quarantine was cut off last time. Of the files it was on, {what} The other files in quarantine were not touched."
    ))
}

/// The question before files are removed for good.
#[derive(Debug)]
struct Removing {
    files: Vec<Aside>,
    understood: bool,
}

/// What a removal did, with the receipts as they are now.
pub(super) struct Removed {
    records: Vec<DuplicateRepairRecord>,
    removed: usize,
    freed: u64,
    refused: Vec<(PathBuf, String)>,
    stopped: bool,
    failed: Option<String>,
}

/// Space given back, and files removed for good, by every receipt.
pub(super) fn removed_so_far(history: &[DuplicateRepairRecord]) -> (u64, usize) {
    history
        .iter()
        .flat_map(|record| &record.transaction.entries)
        .filter_map(removed_for_good)
        .fold((0, 0), |(freed, files), one| (freed + one, files + 1))
}

/// Deletes the files named for each receipt (worker thread).
pub(super) fn remove(
    id: u64,
    wanted: Vec<(DuplicateRepairRecord, BTreeSet<PathBuf>)>,
    sources: &[PathBuf],
    cancel: &AtomicBool,
    answers: &Sender<Event>,
) -> Removed {
    let trusted = TrustedRoots::from_paths(sources.to_vec());
    let mut all = Removed {
        records: Vec::new(),
        removed: 0,
        freed: 0,
        refused: Vec::new(),
        stopped: false,
        failed: None,
    };
    let total: usize = wanted.iter().map(|(_, only)| only.len()).sum();
    let mut done = 0;
    for (mut record, only) in wanted {
        if all.stopped || all.failed.is_some() {
            break;
        }
        let _ = answers.send(Event::Progress {
            id,
            progress: super::activity::JobProgress::new("Removing files for good", "files")
                .with_total(total as u64)
                .at(done as u64),
        });
        let root = record.trusted_root.clone();
        match remove_from_quarantine(
            &mut record.transaction,
            &record.journal_dir,
            &root,
            &only,
            &trusted,
            cancel,
        ) {
            Ok(one) => {
                all.removed += one.removed.len();
                all.freed += one.freed;
                all.refused.extend(one.refused);
                all.stopped = one.stopped;
            }
            Err(why) => all.failed = Some(why),
        }
        done += only.len();
        all.records.push(record);
    }
    all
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
        self.confirm_removal(ui.ctx());
        self.earlier_quarantined(ui, busy);
        if let Some(wanted) = show(ui, &mut self.duplicate_review.quarantine, &all, busy) {
            self.duplicate_review.quarantine.chosen.clear();
            self.put_back(wanted);
        }
        true
    }

    fn confirm_removal(&mut self, context: &egui::Context) {
        let Some(asked) = self.duplicate_review.quarantine.removing.as_mut() else {
            return;
        };
        let Some(answer) = confirm(context, asked) else {
            return;
        };
        let asked = self.duplicate_review.quarantine.removing.take();
        let busy = self.repair_job.is_some() || self.undo_job.is_some() || self.load_job.is_some();
        if let (true, false, Some(asked)) = (answer, busy, asked) {
            self.duplicate_review.quarantine.chosen.clear();
            self.start_removal(&asked.files);
        }
    }

    fn start_removal(&mut self, files: &[Aside]) {
        let mut receipts: BTreeMap<&str, BTreeSet<PathBuf>> = BTreeMap::new();
        for one in files {
            receipts
                .entry(&one.receipt)
                .or_default()
                .insert(one.now.clone());
        }
        let wanted = receipts
            .into_iter()
            .filter_map(|(receipt, only)| {
                let record = self
                    .repair_history
                    .iter()
                    .find(|record| record.transaction.transaction_id == receipt)?;
                Some((record.clone(), only))
            })
            .collect();
        let id = self.activity.queue(
            "Removing files from quarantine for good",
            Route::Section(Section::Duplicates),
            true,
        );
        let cancel = self
            .activity
            .jobs
            .get(&id)
            .and_then(|job| job.cancel.clone())
            .unwrap_or_default();
        self.repair_job = Some(id);
        self.repair_result = None;
        self.duplicate_review.bulk.forget_refused();
        self.send(id, Command::RemoveQuarantined { wanted, cancel });
    }

    pub(super) fn quarantined_removed(&mut self, id: u64, result: Removed) {
        self.repair_job = None;
        for record in result.records {
            if let Some(known) = self
                .repair_history
                .iter_mut()
                .find(|known| known.transaction.transaction_id == record.transaction.transaction_id)
            {
                *known = record;
            }
        }
        self.history_view.built_for = None;
        let mut message = match result.removed {
            0 => "Nothing was removed.".to_string(),
            files => format!(
                "{} file(s) removed for good. {} of disk space is free again.",
                count(files as u64),
                bytes(result.freed)
            ),
        };
        if !result.refused.is_empty() {
            message.push_str(&format!(
                " {} file(s) did not pass the check and are still in quarantine.",
                count(result.refused.len() as u64)
            ));
        }
        if let Some(why) = &result.failed {
            message.push_str(&format!(" Then it stopped: {why}"));
        } else if result.stopped {
            message.push_str(" You stopped it; the rest is still in quarantine.");
        }
        self.duplicate_review.bulk.set_refused(result.refused);
        self.repair_result = Some(message.clone());
        let settled = match result.failed {
            Some(_) => Settled::Failed(message.clone()),
            None if result.stopped => Settled::Stopped,
            None => Settled::Done,
        };
        self.activity.settle(id, message, settled);
    }
}

/// `Some(true)` deletes, `Some(false)` closes. Cancel has the focus, and the
/// person says they understood before the button works.
fn confirm(context: &egui::Context, asked: &mut Removing) -> Option<bool> {
    let mut answer = None;
    let opened = egui::Id::new("v2_quarantine_removal_opened");
    let modal = egui::Modal::new(egui::Id::new("v2_quarantine_removal"))
        .backdrop_color(egui::Color32::from_rgba_unmultiplied(5, 10, 22, 188))
        .show(context, |ui| {
            ui.set_max_width(760.0);
            let files = count(asked.files.len() as u64);
            ui.label(theme::section_title(format!(
                "Delete {files} file(s) for good?"
            )));
            ui.colored_label(
                theme::warning(ui),
                "This cannot be undone. EmuWiz keeps no other copy of these files than the one named as kept.",
            );
            let height = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::both()
                .max_height(220.0)
                .auto_shrink([false, true])
                .show_rows(ui, height, asked.files.len() * 2, |ui, rows| {
                    for row in rows {
                        let one = &asked.files[row / 2];
                        let (word, colour, path) = if row % 2 == 0 {
                            ("DELETE", theme::warning(ui), Some(&one.from))
                        } else {
                            ("KEPT", theme::blue::OK, one.kept.as_ref())
                        };
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(word).strong().color(colour));
                            let path = path.map_or("not recorded".into(), |path| {
                                path.display().to_string()
                            });
                            ui.add(egui::Label::new(path).extend());
                        });
                    }
                });
            ui.label("Each file is compared with its kept copy shortly before it is deleted. If that copy is missing or different, the file stays in quarantine. Do not move, change or delete the kept copies until this has finished.");
            ui.label("The other files in quarantine can still be put back. Before going back to an older EmuWiz, put back what you want to keep. If an older one refuses, nothing is lost: put the files back here with this version.");
            ui.checkbox(
                &mut asked.understood,
                "I understand that these files are deleted for good",
            );
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if !ui
                    .ctx()
                    .data(|data| data.get_temp::<bool>(opened).unwrap_or(false))
                {
                    cancel.request_focus();
                    ui.ctx().data_mut(|data| data.insert_temp(opened, true));
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                let label = format!("Delete {files} file(s) for good");
                if action_button(ui, label, ActionStyle::Destructive, asked.understood).clicked() {
                    answer = Some(true);
                }
            });
        });
    if answer.is_none() && modal.should_close() {
        answer = Some(false);
    }
    if answer.is_some() {
        context.data_mut(|data| data.remove::<bool>(opened));
    }
    answer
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
        if ui
            .add_enabled(!busy, egui::Button::new("Delete for good…"))
            .on_hover_text("Shows every file first and asks again")
            .clicked()
        {
            state.removing = Some(Removing {
                files: all
                    .iter()
                    .filter(|one| state.chosen.contains(&one.now))
                    .cloned()
                    .collect(),
                understood: false,
            });
        }
    });
    if shown.is_empty() {
        ui.label("No file in quarantine has that in its name or folder.");
    }
    let height = ui.spacing().interact_size.y;
    egui::ScrollArea::vertical()
        .id_salt("quarantine-files")
        .max_height(520.0)
        .min_scrolled_height(200.0)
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

#[cfg(test)]
mod tests {
    use super::cut_off_words;

    #[test]
    fn a_cut_off_deletion_says_what_is_gone_and_what_is_not() {
        assert_eq!(cut_off_words(0, 0), None);
        let both = cut_off_words(1, 2).unwrap();
        assert!(both.contains("1 file had already been deleted; 2 files had not"));
        assert!(
            cut_off_words(0, 1)
                .unwrap()
                .contains("can still be put back")
        );
    }
}
