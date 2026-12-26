//! Other emulator versions on History & Undo: every install of a second
//! version beside the person's own, its Cancel, its Undo and what EmuWiz did
//! with one that was interrupted, newest first, one line each.
//!
//! Presentation only. The record is the engine's permanent record of these
//! events (`beside::read_beside_events`); nothing new is stored here. Undo
//! itself stays on the Emulators page; each row opens that page at its
//! emulator. Ordinary emulator updates are not part of this list.

use eframe::egui;
use std::sync::mpsc::{Receiver, TryRecvError};

pub(super) const HEADING: &str = "Emulator versions";
const LOOKING: &str = "Looking up the other versions you installed…";
pub(super) const NONE_YET: &str = "No other emulator version has been installed yet.";
pub(super) const UNDO_STAYS: &str = "Other versions installed beside yours are undone on the Emulators page. Emulator updates and their Undo are on the Emulators page.";
const OPEN_EMULATORS: &str = "Open Emulators";
const SHOWN: usize = 50;

/// One line of the record, ready to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) at_unix: u64,
    pub(super) emulator_id: String,
    pub(super) sentence: String,
}

/// "2026-12-25 10:31 · PPSSPP: <what happened>".
pub(super) fn row_text(row: &Row) -> String {
    let when =
        archivefs_core::format_unix_timestamp_utc(i64::try_from(row.at_unix).unwrap_or(i64::MAX));
    // "2026-12-25T10:31:07Z" -> "2026-12-25 10:31 UTC"
    let when = when.get(..16).map_or(when.clone(), |short| {
        format!("{} UTC", short.replace('T', " "))
    });
    format!(
        "{when} · {}: {}",
        super::emulator_centre::display_name(&row.emulator_id),
        row.sentence
    )
}

#[derive(Default)]
pub(super) struct State {
    rows: Vec<Row>,
    loaded: bool,
    loading: Option<Receiver<Result<Vec<Row>, String>>>,
    error: Option<String>,
    /// The pass this section was last drawn in: a gap means History was left
    /// and opened again.
    drawn_in: Option<u64>,
}

impl State {
    /// Whether the section has just been opened: the record is read again each
    /// time, so an install made since the last look is never missing.
    fn just_opened(&mut self, pass: u64) -> bool {
        let before = self.drawn_in.replace(pass);
        before.is_none_or(|before| pass > before.saturating_add(1))
    }

    #[cfg(test)]
    pub(super) fn rows_for_tests(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.loaded = true;
    }

    /// Starts the read when History is opened, and says whether the record is
    /// known yet and holds anything: `(known, has_entries)`.
    pub(super) fn known_entries(&mut self, context: &egui::Context) -> (bool, bool) {
        self.poll();
        if !self.loaded {
            self.loaded = true;
            self.start_load(context);
        }
        (self.loading.is_none(), !self.rows.is_empty())
    }

    fn start_load(&mut self, context: &egui::Context) {
        // Tests never open the person's own data folder.
        if cfg!(test) || self.loading.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_rows());
            context.request_repaint();
        });
        self.loading = Some(rx);
    }

    fn poll(&mut self) {
        let Some(rx) = &self.loading else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(rows)) => {
                self.rows = rows;
                self.error = None;
                self.loading = None;
            }
            Ok(Err(error)) => {
                self.error = Some(error);
                self.loading = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.loading = None,
        }
    }
}

/// The engine's record, newest first.
fn read_rows() -> Result<Vec<Row>, String> {
    let root = archivefs_core::app_dirs::data_dir().map_err(|error| error.to_string())?;
    let events =
        archivefs_core::managed_emulator_install::beside::history::read_beside_events(&root)
            .map_err(|error| error.to_string())?;
    Ok(events
        .into_iter()
        .take(SHOWN)
        .map(|event| Row {
            at_unix: event.at_unix,
            emulator_id: event.emulator_id,
            sentence: event.sentence,
        })
        .collect())
}

/// The section; returns the route when a row's button was pressed.
pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App) -> Option<super::routes::Route> {
    let mut state = std::mem::take(&mut app.review.history_emulator_versions);
    state.poll();
    let mut reload = state.just_opened(ui.ctx().cumulative_pass_nr()) || !state.loaded;
    let mut go = None;

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(HEADING);
        if ui.button("Refresh emulator versions").clicked() {
            reload = true;
        }
    });
    ui.label(UNDO_STAYS);
    if ui.button(OPEN_EMULATORS).clicked() {
        go = Some(super::routes::Route::Section(
            super::routes::Section::EmulatorsFamily,
        ));
    }
    if reload {
        state.loaded = true;
        state.start_load(ui.ctx());
    }
    if let Some(error) = &state.error {
        ui.label(format!(
            "The record of other emulator versions cannot be read ({error})."
        ));
    }
    if state.rows.is_empty() && state.error.is_none() {
        ui.label(if state.loading.is_some() {
            LOOKING
        } else {
            NONE_YET
        });
    }
    for row in &state.rows {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(row_text(row));
            if ui
                .button(format!(
                    "Open {} on the Emulators page",
                    super::emulator_centre::display_name(&row.emulator_id)
                ))
                .clicked()
            {
                go = Some(super::setup_target::route(ui.ctx(), &row.emulator_id));
            }
        });
    }
    app.review.history_emulator_versions = state;
    go
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_says_when_which_emulator_and_what_happened() {
        let row = Row {
            at_unix: 1_798_194_660_u64,
            emulator_id: "ppsspp".into(),
            sentence: "Version 1.18 was installed beside yours.".into(),
        };
        let text = row_text(&row);
        assert!(text.starts_with("2026-12-25 "), "{text}");
        assert!(text.contains(" UTC · "), "{text}");
        assert!(
            text.ends_with("Version 1.18 was installed beside yours."),
            "{text}"
        );
    }

    #[test]
    fn the_record_is_read_again_each_time_history_is_opened() {
        let mut state = State::default();
        assert!(state.just_opened(10), "the first look");
        assert!(!state.just_opened(11), "still open");
        assert!(!state.just_opened(12), "still open");
        assert!(state.just_opened(40), "left and opened again");
        assert!(!state.just_opened(41));
    }

    #[test]
    fn the_empty_text_speaks_only_of_versions_installed_beside() {
        assert!(NONE_YET.contains("other emulator version"));
        assert!(!NONE_YET.to_lowercase().contains("update"));
        assert!(!HEADING.to_lowercase().contains("update"));
    }
}
