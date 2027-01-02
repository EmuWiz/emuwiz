//! Picture repairs, told once and kept in History: one entry for each, with
//! what was done, what was left and why, and its Undo; and one notice when it
//! finishes, which stays put away.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir;
use archivefs_core::dat::rom_organisation::picture_repair::{self, RepairSummary};
use eframe::egui;

#[derive(Default)]
pub(super) struct RepairNotes {
    repairs: Vec<RepairSummary>,
    reading: Option<Receiver<Vec<RepairSummary>>>,
    read_at: Option<Instant>,
    confirm: Option<String>,
    undoing: Option<Receiver<Result<String, String>>>,
    /// What the last Undo did.
    said: Option<String>,
    /// Notices put away in this session, with how many repairs each covered:
    /// a read of the records that began before is never the last word.
    put_away: std::collections::BTreeMap<String, usize>,
    /// Those written down for the next start.
    written: std::collections::BTreeSet<(String, usize)>,
    /// Why one could not be written down yet; tried again with every read.
    unsaved: Option<String>,
}

fn name(one: &RepairSummary) -> &str {
    one.system.as_deref().unwrap_or("System not known")
}

/// The whole of one repair, in one paragraph.
fn words(one: &RepairSummary) -> String {
    let n = crate::gui_v2::browse_play::thousands;
    let mut words = format!(
        "{} picture repair{}: {} moved, {} copied, {} originals kept in recovery storage.",
        name(one),
        if one.finished {
            ""
        } else {
            " (did not finish)"
        },
        n(one.moved),
        n(one.copied),
        n(one.recovered),
    );
    if !one.left.is_empty() {
        let left: Vec<String> = one
            .left
            .iter()
            .map(|(why, files)| format!("{why} ({})", n(*files)))
            .collect();
        words = format!("{words} Left as they are: {}.", left.join("; "));
    }
    if one.conflicts > 0 {
        words = format!(
            "{words} A different picture was in the way of {}; both were kept.",
            n(one.conflicts)
        );
    }
    words
}

impl RepairNotes {
    /// Reads the records again, on a worker. Not under test: the folder is the
    /// person's real data folder.
    fn refresh(&mut self) {
        if let Some(receiver) = &self.reading {
            match receiver.try_recv() {
                Ok(repairs) => {
                    self.take(repairs);
                    self.reading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.reading = None,
            }
        }
        if cfg!(test)
            || self
                .read_at
                .is_some_and(|at| at.elapsed() < Duration::from_secs(10))
        {
            return;
        }
        let Ok(journal) = default_rename_transaction_dir() else {
            return;
        };
        self.read_at = Some(Instant::now());
        self.write_down(&journal);
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let _ = sender.send(picture_repair::summaries(&journal));
        });
        self.reading = Some(receiver);
    }

    /// What was read, with every notice put away here still put away. A
    /// further repair of the same rename has a notice of its own.
    fn take(&mut self, repairs: Vec<RepairSummary>) {
        self.repairs = repairs;
        for one in &mut self.repairs {
            one.seen |= self.put_away.get(&one.operation) == Some(&one.rounds);
        }
    }

    /// Writes down which notices were put away, for the next start. What
    /// cannot be written stays put away now and is tried again.
    fn write_down(&mut self, journal: &std::path::Path) {
        let failed = self
            .repairs
            .iter()
            .filter(|one| self.put_away.get(&one.operation) == Some(&one.rounds))
            .filter(|one| !self.written.contains(&(one.operation.clone(), one.rounds)))
            .map(|one| (one, picture_repair::mark_seen(journal, one)))
            .collect::<Vec<_>>();
        self.unsaved = None;
        for (one, result) in failed {
            match result {
                Ok(()) => {
                    self.written.insert((one.operation.clone(), one.rounds));
                }
                Err(why) => self.unsaved = Some(why),
            }
        }
    }

    pub(super) fn has_entries(&self) -> bool {
        !self.repairs.is_empty()
    }

    /// The History section.
    pub(super) fn show_history(&mut self, ui: &mut egui::Ui) {
        self.refresh();
        if let Some(receiver) = &self.undoing {
            if let Ok(result) = receiver.try_recv() {
                self.said = Some(result.unwrap_or_else(|why| why));
                self.undoing = None;
                self.read_at = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
        }
        if self.repairs.is_empty() && self.said.is_none() {
            return;
        }
        ui.add_space(8.0);
        ui.heading("Picture repairs");
        if let Some(said) = &self.said {
            ui.label(said);
        }
        if let Some(why) = &self.unsaved {
            ui.label(format!("{why}. It may be shown again at the next start."));
        }
        let mut undo = None;
        for one in &self.repairs {
            ui.horizontal_top(|ui| {
                if self.confirm.as_ref() == Some(&one.operation) {
                    if ui.button("Yes, put the pictures back").clicked() {
                        undo = Some(one.operation.clone());
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm = None;
                    }
                } else if ui
                    .add_enabled(self.undoing.is_none(), egui::Button::new("Undo repair"))
                    .clicked()
                {
                    self.confirm = Some(one.operation.clone());
                }
                let when = one
                    .when
                    .map(crate::gui_v2::history_view::format_time)
                    .unwrap_or_default();
                ui.add(egui::Label::new(format!("{when}: {}", words(one))).wrap());
            });
        }
        if let Some(operation) = undo
            && let Ok(journal) = default_rename_transaction_dir()
        {
            self.confirm = None;
            self.said = Some("Putting the pictures back\u{2026}".into());
            let (sender, receiver) = channel();
            std::thread::spawn(move || {
                let _ = sender.send(picture_repair::take_back(&journal, &operation).map(
                    |report| {
                        if report.failed.is_empty() {
                            format!("Undone: {} changes put back.", report.made)
                        } else {
                            format!(
                                "{} changes put back, {} could not be. Close RetroArch and ES-DE and try again.",
                                report.made,
                                report.failed.len()
                            )
                        }
                    },
                ));
            });
            self.undoing = Some(receiver);
        }
    }

    /// Puts the notice away on every page at once; its History entry and its
    /// Undo stay.
    fn put_away(&mut self, at: usize) {
        let one = &mut self.repairs[at];
        one.seen = true;
        self.put_away.insert(one.operation.clone(), one.rounds);
    }

    /// The one notice of a finished repair, until it is put away. True when
    /// History was asked for.
    pub(super) fn show_notice(&mut self, ui: &mut egui::Ui) -> bool {
        self.refresh();
        let Some(at) = self
            .repairs
            .iter()
            .position(|one| one.finished && !one.seen)
        else {
            return false;
        };
        let (mut open, mut dismiss) = (false, false);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Done");
                open = ui.button("Open History").clicked();
                dismiss = ui.button("Dismiss").clicked();
            });
            ui.label(format!(
                "The {} picture repair has finished. What it did, and its Undo, are in History.",
                name(&self.repairs[at])
            ));
        });
        if open || dismiss {
            self.put_away(at);
            if !cfg!(test)
                && let Ok(journal) = default_rename_transaction_dir()
            {
                self.write_down(&journal);
            }
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_put_away_stays_away_through_a_late_read_and_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let journal = folder.path().join("rename-transactions");
        let record = |rounds: usize| RepairSummary {
            operation: "swap-1".into(),
            finished: true,
            rounds,
            ..RepairSummary::default()
        };
        let mut notes = RepairNotes::default();
        notes.take(vec![record(1)]);
        notes.put_away(0);
        // A read that began before the press says it was not seen.
        notes.take(vec![record(1)]);
        assert!(notes.repairs[0].seen);
        assert!(notes.has_entries(), "History keeps the entry");

        // The folder is not there: still put away, said, and tried again.
        notes.write_down(&journal);
        assert!(notes.unsaved.is_some() && notes.written.is_empty());
        let mut at = journal.clone().into_os_string();
        at.push("-retroarch-playlists");
        std::fs::create_dir(&at).unwrap();
        notes.write_down(&journal);
        assert!(notes.unsaved.is_none(), "{:?}", notes.unsaved);
        // What the next start reads.
        let seen = std::path::Path::new(&at).join("swap-1.picture-repair-seen");
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "1");

        // Another repair of the same rename is told once, too.
        notes.take(vec![record(2)]);
        assert!(!notes.repairs[0].seen);
    }

    #[test]
    fn a_history_entry_holds_the_whole_summary() {
        let one = RepairSummary {
            system: Some("ZX Spectrum".into()),
            finished: true,
            moved: 959,
            copied: 53,
            recovered: 355,
            left: vec![("a different picture has the name".into(), 9)],
            conflicts: 345,
            ..RepairSummary::default()
        };
        assert_eq!(
            words(&one),
            "ZX Spectrum picture repair: 959 moved, 53 copied, 355 originals kept in recovery storage. Left as they are: a different picture has the name (9). A different picture was in the way of 345; both were kept."
        );
    }
}
