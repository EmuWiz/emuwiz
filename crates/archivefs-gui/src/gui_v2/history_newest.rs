//! The newest changes, whatever their kind, at the top of History.
//!
//! Each kind of change has its own section further down, with its own records
//! and its own Undo. On a large library those are many screens long: a title
//! change made a minute ago stood below every rename ever made, and an Undo
//! nobody finds is no Undo. Nothing is read or undone here: every line is the
//! section's own line, or leads to it.

use eframe::egui;

use super::history_view::{HistoryEntry, format_time};
use super::{library_cleanup_ui, playlist_repair_card};
use crate::ui::page_kit;
use archivefs_core::library_titles::TitleReceipt;

/// How many changes stand at the top.
const SHOWN: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Newest {
    /// A change of library titles, by receipt id.
    Titles(String),
    CleanUp(library_cleanup_ui::RunAt),
    /// A repair of RetroArch playlists, by operation.
    Playlists(String),
    /// A row of the operations list, by transaction id.
    Listed(String),
}

/// `2026-10-07T14:03:22`, as the clean-up receipts write it, so that all kinds
/// can be put in one order.
fn sortable(unix: u64) -> String {
    i64::try_from(unix)
        .ok()
        .and_then(|secs| time::OffsetDateTime::from_unix_timestamp(secs).ok())
        .map_or_else(String::new, |moment| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                moment.year(),
                u8::from(moment.month()),
                moment.day(),
                moment.hour(),
                moment.minute(),
                moment.second()
            )
        })
}

/// The newest few of all kinds, newest first. A change with no recorded time
/// is not called new.
pub(super) fn newest(
    titles: &[TitleReceipt],
    clean_ups: Vec<(String, library_cleanup_ui::RunAt)>,
    playlist_repairs: Vec<(u64, String)>,
    listed: &[HistoryEntry],
) -> Vec<Newest> {
    let mut all: Vec<(String, Newest)> = titles
        .iter()
        .map(|receipt| {
            (
                sortable(receipt.created_at_unix),
                Newest::Titles(receipt.id.clone()),
            )
        })
        .chain(clean_ups.into_iter().map(|(at, run)| {
            let at = at.get(..19).unwrap_or(&at).to_owned();
            (at, Newest::CleanUp(run))
        }))
        .chain(
            playlist_repairs
                .into_iter()
                .filter(|(at, _)| *at > 0)
                .map(|(at, operation)| (sortable(at), Newest::Playlists(operation))),
        )
        .chain(listed.iter().filter_map(|entry| {
            let when = entry.when.filter(|when| *when > 0)?;
            Some((sortable(when), Newest::Listed(entry.transaction_id.clone())))
        }))
        .filter(|(at, _)| !at.is_empty())
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    all.into_iter().take(SHOWN).map(|(_, what)| what).collect()
}

impl super::App {
    /// Opens History with the newest changes in view.
    pub(super) fn open_newest_history(&mut self) {
        self.title_history.bring_up();
        self.history_view.kind = Default::default();
        self.go(super::routes::Route::Section(
            super::routes::Section::History,
        ));
    }

    pub(super) fn newest_changes(&mut self, ui: &mut egui::Ui) {
        self.title_history.has_entries();
        // Only once all of it is read: a list that fills up in parts puts one
        // change, with its Undo, where another was a moment ago.
        if !self.title_history.known()
            || (self.history_not_there_yet() && self.repair_history_failed.is_none())
        {
            ui.weak("Looking for the newest changes\u{2026}");
            return;
        }
        let newest = newest(
            self.title_history.receipts(),
            library_cleanup_ui::run_times(),
            playlist_repair_card::repair_times(ui.ctx()),
            &self.history_view.entries,
        );
        if newest.is_empty() {
            return;
        }
        if self.title_history.take_bring_up() {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        ui.push_id("newest-changes", |ui| {
            ui.label(egui::RichText::new("Newest changes").size(page_kit::H3));
            for what in newest {
                super::history_still::mark(ui, ("newest", &what));
                match what {
                    Newest::Titles(id) => self.title_history.show_one(ui, &id),
                    Newest::CleanUp(run) => library_cleanup_ui::show_run(ui, run),
                    Newest::Playlists(operation) => {
                        playlist_repair_card::show_one(ui, &operation);
                    }
                    Newest::Listed(id) => {
                        let Some(entry) = self
                            .history_view
                            .entries
                            .iter()
                            .find(|entry| entry.transaction_id == id)
                        else {
                            continue;
                        };
                        let words = format!(
                            "{}: {} ({})",
                            entry.when.map(format_time).unwrap_or_default(),
                            entry.summary,
                            entry.outcome.label()
                        );
                        let mut find = false;
                        ui.horizontal_top(|ui| {
                            find = ui
                                .button("Show")
                                .on_hover_text("Goes to this entry below, with its Undo.")
                                .clicked();
                            ui.add(egui::Label::new(words).wrap());
                        });
                        if find {
                            self.history_view.find = Some(id);
                        }
                    }
                }
            }
        });
        ui.separator();
    }
}
