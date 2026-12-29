//! A failed library load is its own state. It must never read as "still
//! loading" or as "0 games": the catalogue on disk is intact, this process just
//! could not open it.
use super::{App, Section, error_summary, pages::primary, quick_actions::QuickTarget};
use eframe::egui;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LibraryLoadFailureKind {
    /// The catalogue was written by an older schema than this build requires.
    UpgradeRequired {
        found: i64,
        required: i64,
    },
    /// The catalogue was written by a newer EmuWiz than this build.
    NewerThanThisBuild {
        found: i64,
        required: i64,
    },
    /// Another running EmuWiz holds the library file (established from the
    /// lock table), so it cannot be read until that one has finished.
    HeldByAnotherEmuWiz,
    /// The library stayed busy and who holds it is not known.
    Busy,
    /// The library file holds nothing: its creation was cut off, or its
    /// content was lost.
    EmptyFile,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LibraryLoadFailure {
    pub kind: LibraryLoadFailureKind,
    pub technical: String,
}

impl LibraryLoadFailure {
    /// `held`: whether another running EmuWiz was found holding the
    /// library file. It only counts when the error is the busy one.
    pub fn from_parts(error: &str, held: bool) -> Self {
        let busy = crate::library_busy::is_busy(error);
        let kind = match (
            number_after(error, "schema version "),
            number_after(error, "required current version "),
        ) {
            (Some(found), Some(required)) if found < required => {
                LibraryLoadFailureKind::UpgradeRequired { found, required }
            }
            (Some(found), Some(required)) if found > required => {
                LibraryLoadFailureKind::NewerThanThisBuild { found, required }
            }
            _ if busy && held => LibraryLoadFailureKind::HeldByAnotherEmuWiz,
            _ if busy => LibraryLoadFailureKind::Busy,
            _ if error_summary::is_empty_library(error) => LibraryLoadFailureKind::EmptyFile,
            _ => LibraryLoadFailureKind::Other,
        };
        Self {
            kind,
            technical: error.to_string(),
        }
    }

    fn heading(&self) -> &'static str {
        match self.kind {
            LibraryLoadFailureKind::UpgradeRequired { .. } => "Your library needs an upgrade",
            LibraryLoadFailureKind::NewerThanThisBuild { .. } => {
                "This library was made by a newer EmuWiz"
            }
            LibraryLoadFailureKind::HeldByAnotherEmuWiz => crate::library_busy::LOAD_HELD_HEADING,
            LibraryLoadFailureKind::Busy => crate::library_busy::LOAD_BUSY_HEADING,
            LibraryLoadFailureKind::EmptyFile | LibraryLoadFailureKind::Other => {
                "Your game library could not be loaded"
            }
        }
    }

    fn explanation(&self) -> String {
        // A search that could not save what it found did not fail to read
        // the game list: it has its own words.
        if archivefs_core::says_scan_was_not_saved(&self.technical) {
            return crate::library_busy::SEARCH_NOT_SAVED.to_string();
        }
        match self.kind {
            LibraryLoadFailureKind::HeldByAnotherEmuWiz => {
                return crate::library_busy::LOAD_HELD.to_string();
            }
            LibraryLoadFailureKind::Busy => return crate::library_busy::load_busy(),
            LibraryLoadFailureKind::EmptyFile => return error_summary::EMPTY_LIBRARY.to_string(),
            _ => {}
        }
        let text = match self.kind {
            LibraryLoadFailureKind::UpgradeRequired { .. } => {
                "EmuWiz can see the existing library, but this version cannot open it until its database format is upgraded. Nothing has been changed and no games have been removed."
            }
            LibraryLoadFailureKind::NewerThanThisBuild { .. } => {
                "EmuWiz can see the existing library, but it was saved by a newer version than this one. Nothing has been changed and no games have been removed."
            }
            LibraryLoadFailureKind::Other => {
                "EmuWiz could not read its saved game list. This does not mean you have no games. Your game files were not changed."
            }
            LibraryLoadFailureKind::HeldByAnotherEmuWiz
            | LibraryLoadFailureKind::Busy
            | LibraryLoadFailureKind::EmptyFile => "",
        };
        text.to_string()
    }
}

fn number_after(text: &str, marker: &str) -> Option<i64> {
    let rest = &text[text.find(marker)? + marker.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Routes whose content is derived from the library list.
pub(super) fn needs_library(route: &super::Route) -> bool {
    use super::Route;
    matches!(
        route,
        Route::BrowsePlay
            | Route::BrowsePlayGame(_)
            | Route::Section(
                Section::Games
                    | Section::Launch
                    | Section::Platforms
                    | Section::Museum
                    | Section::MultiDisc
            )
            | Route::Tool(
                super::routes::ToolPage::ArcadeShelf | super::routes::ToolPage::ArcadeGames
            )
    )
}

pub(super) const NOT_REFRESHED_ON_HOME: &str =
    "The game list could not be refreshed. This is the last one that loaded.";

/// The scan, named as on the pages that start it.
const SEARCH: &str = "Search for Games";

enum Choice {
    Retry,
    SearchForGames,
    OpenUpgradeTools,
}

impl App {
    pub(super) fn library_load_failed(&mut self, error: &str) {
        // Who holds a busy library is looked up only then: the kernel's lock
        // table and the library file's own facts, nothing on game storage.
        let held = crate::library_busy::is_busy(error)
            && archivefs_core::default_database_path()
                .is_ok_and(|library| crate::library_busy::held_by_another_emuwiz(&library));
        let failure = LibraryLoadFailure::from_parts(error, held);
        // An unfinished change left in the library is looked for on the
        // repair worker, never here; schema mismatches are not that.
        if !matches!(
            failure.kind,
            LibraryLoadFailureKind::UpgradeRequired { .. }
                | LibraryLoadFailureKind::NewerThanThisBuild { .. }
        ) {
            self.library_repair.library_unavailable();
        }
        self.library_failure = Some(failure);
        // Files may have moved since the library that still shows was loaded.
        self.forget_zip_loose_results();
    }

    /// No game list, and the reading has ended with an error: nothing may
    /// still say "Loading". A new try counts as loading again.
    pub(super) fn library_read_failed(&self) -> bool {
        !self.loaded && self.library_failure.is_some() && self.load_job.is_none()
    }

    pub(super) fn retry_library_load(&mut self) {
        // A person's try starts the count of automatic re-reads again.
        self.busy_rereads = 0;
        // `load` already refuses to queue a second job while one is running.
        self.load(false);
    }

    /// Home stays as it is when the list could not be read: one quiet line
    /// says so, with the way to try again.
    pub(super) fn show_library_failure_on_home(&mut self, ui: &mut egui::Ui) {
        // Before a repair its own card says what is wrong and what to do.
        let explained = self.library_repair.takes_over_failure()
            && !self.library_repair.holds_automatic_changes();
        let Some(failure) = self.library_failure.as_ref().filter(|_| !explained) else {
            return;
        };
        // Trying again does not fill an empty file; a scan does.
        let empty = failure.kind == LibraryLoadFailureKind::EmptyFile;
        let said = if empty {
            error_summary::EMPTY_LIBRARY
        } else if !self.loaded {
            failure.heading()
        } else if self.library.results_failed() {
            super::library::PART_LOADED
        } else {
            NOT_REFRESHED_ON_HOME
        };
        // Another library format does not go away by trying again; the
        // Library page says what does.
        let format = matches!(
            failure.kind,
            LibraryLoadFailureKind::UpgradeRequired { .. }
                | LibraryLoadFailureKind::NewerThanThisBuild { .. }
        );
        let enabled = format || self.load_job.is_none();
        let label = if format {
            "Show details"
        } else if empty {
            SEARCH
        } else {
            "Retry"
        };
        let mut pressed = false;
        ui.horizontal_wrapped(|ui| {
            ui.weak(said);
            pressed = ui.add_enabled(enabled, egui::Button::new(label)).clicked();
        });
        if pressed && format {
            self.go(super::Route::BrowsePlay);
        } else if pressed && empty {
            self.quick_target(QuickTarget::Rescan);
        } else if pressed {
            self.retry_library_load();
        }
    }

    /// Draws the failure panel in place of the page when no library has ever
    /// loaded (returns `true`: the caller must not draw the page), or a slim
    /// banner above the page when a last-known-good library is still shown.
    pub(super) fn show_library_failure(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(failure) = self.library_failure.clone() else {
            return false;
        };
        let retained = self.loaded;
        if self.library_repair.takes_over_failure() {
            self.show_library_repair(ui, true);
            // A finished repair does not explain a load that failed after it.
            if !self.library_repair.holds_automatic_changes() {
                return !retained;
            }
        }
        let mut choice = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            if retained && self.library.results_failed() {
                ui.strong(super::library::PART_LOADED);
                ui.label(super::library::PART_LOADED_DETAIL);
            } else if retained {
                ui.strong("The game list could not be refreshed");
                ui.label(
                    "Showing the last game list that loaded. Your game files were not changed.",
                );
                if matches!(
                    failure.kind,
                    LibraryLoadFailureKind::HeldByAnotherEmuWiz
                        | LibraryLoadFailureKind::Busy
                        | LibraryLoadFailureKind::EmptyFile
                ) {
                    ui.label(failure.explanation());
                }
            } else {
                ui.heading(failure.heading());
                ui.label(failure.explanation());
            }
            if let LibraryLoadFailureKind::UpgradeRequired { found, required }
            | LibraryLoadFailureKind::NewerThanThisBuild { found, required } = failure.kind
            {
                ui.label(format!(
                    "Library format: {found} · this version requires: {required}"
                ));
            }
            ui.horizontal_wrapped(|ui| {
                let can_retry = self.load_job.is_none();
                match failure.kind {
                    LibraryLoadFailureKind::UpgradeRequired { .. } => {
                        if primary(ui, "Open upgrade tools") {
                            choice = Some(Choice::OpenUpgradeTools);
                        }
                        if ui
                            .add_enabled(can_retry, egui::Button::new("Check again"))
                            .clicked()
                        {
                            choice = Some(Choice::Retry);
                        }
                    }
                    LibraryLoadFailureKind::EmptyFile => {
                        if ui.add_enabled_ui(can_retry, |ui| primary(ui, SEARCH)).inner {
                            choice = Some(Choice::SearchForGames);
                        }
                        // For a backup that was put back meanwhile.
                        if ui
                            .add_enabled(can_retry, egui::Button::new("Check again"))
                            .clicked()
                        {
                            choice = Some(Choice::Retry);
                        }
                    }
                    _ => {
                        if ui
                            .add_enabled(can_retry, egui::Button::new("Retry"))
                            .clicked()
                        {
                            choice = Some(Choice::Retry);
                        }
                    }
                }
            });
            egui::CollapsingHeader::new("Technical details")
                .id_salt("library_load_failure_details")
                .show(ui, |ui| {
                    ui.label(&failure.technical);
                });
        });
        match choice {
            Some(Choice::Retry) => self.retry_library_load(),
            Some(Choice::SearchForGames) => self.quick_target(QuickTarget::Rescan),
            // The existing specialist window holds the backup-first upgrade; this
            // only opens it and never migrates anything itself.
            Some(Choice::OpenUpgradeTools) => self.legacy(Section::Advanced),
            None => {}
        }
        !retained
    }
}

#[cfg(test)]
mod busy_tests {
    use super::*;

    const BUSY: &str = "database error: failed to read schema version: database is locked";

    #[test]
    fn a_busy_library_names_the_other_emuwiz_only_when_one_was_found_holding_it() {
        let held = LibraryLoadFailure::from_parts(BUSY, true);
        assert_eq!(held.kind, LibraryLoadFailureKind::HeldByAnotherEmuWiz);
        assert_eq!(
            held.heading(),
            "Another EmuWiz is still updating your library"
        );
        let said = held.explanation();
        assert!(said.contains("press Retry"));
        assert!(said.contains("Your game files were not changed."));
        // Nothing this screen cannot know is claimed: no "nothing is lost".
        assert!(!said.contains("Nothing is lost"));
        // The drive is named as a possible reason, never as the reason,
        // and the player is told what frees it.
        assert!(said.contains("it waits for any drive that is not responding"));
        assert!(said.contains("reconnecting it lets the scan finish"));

        let unknown = LibraryLoadFailure::from_parts(BUSY, false);
        assert_eq!(unknown.kind, LibraryLoadFailureKind::Busy);
        assert_eq!(unknown.heading(), "Your game library is busy");
        assert!(!unknown.explanation().contains("still running"));
        assert!(
            unknown
                .explanation()
                .contains("close any other EmuWiz window")
        );
        assert_eq!(unknown.technical, BUSY);

        // Any other failure keeps its own words, whoever holds a lock.
        let other = LibraryLoadFailure::from_parts("disk I/O error", true);
        assert_eq!(other.kind, LibraryLoadFailureKind::Other);
        assert_eq!(other.heading(), "Your game library could not be loaded");
    }

    #[test]
    fn a_search_that_could_not_save_is_not_said_to_have_failed_to_read_the_game_list() {
        let not_saved = LibraryLoadFailure::from_parts(
            "database error: failed to commit catalogue refresh: your library is busy right now \
             because another task is saving to it. Nothing was changed and nothing is damaged. \
             Wait a moment and try again. (database is locked)",
            false,
        );
        assert_eq!(not_saved.kind, LibraryLoadFailureKind::Busy);
        assert_eq!(
            not_saved.explanation(),
            "The search could not save what it found because the library stayed busy. \
             Nothing was changed. Search again."
        );
        // A game list that could not be read keeps its own sentence.
        let not_read = LibraryLoadFailure::from_parts(BUSY, false);
        assert!(
            not_read
                .explanation()
                .contains("could not read its saved game list")
        );
    }
}
