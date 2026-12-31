//! "What to include" for Standard Bulk Rename: games selected in the Library,
//! whole platforms, or folders inside the configured sources. Choosing a scope
//! never changes the configuration; it only says what the next preview covers.
use std::collections::BTreeSet;

use archivefs_core::dat::rom_organisation::OrganisationMode;
use eframe::egui;

use super::App;
use super::library::Library;
use super::routes::Route;
use crate::rom_organisation_page::scope::{OrganisationScope, ScopedGame};
use crate::ui::{components as widgets, theme};

/// Library games as scope entries.
pub(super) fn scoped_games<'a>(
    games: impl Iterator<Item = &'a super::library::Game>,
) -> Vec<ScopedGame> {
    games
        // An installed game is never in a rename or organise scope.
        .filter(|game| !game.is_installed_game())
        .map(|game| ScopedGame {
            archive_id: game.archive.id,
            path: game.archive.absolute_path.clone(),
            known_missing: game.archive.last_verified_missing_at.is_some(),
        })
        .collect()
}

/// Every Library game of these platforms.
pub(super) fn platform_scope(library: &Library, names: &BTreeSet<String>) -> OrganisationScope {
    let games = names
        .iter()
        .filter_map(|name| library.by_platform.get(name))
        .flatten()
        .filter_map(|index| library.games.get(*index));
    OrganisationScope::Platforms {
        names: names.clone(),
        games: scoped_games(games),
    }
}

/// Shown on the rename job card while Organise Library moves or undoes games.
pub(super) const ORGANISE_RUNNING_NOTICE: &str = "Organise Library is moving or undoing games. Wait for it to finish, then try again. Nothing was started.";

impl App {
    /// What else changes the library's files right now, in words, or None.
    /// Organise Library's moves and Undo never start beside any of these
    /// (the same files and catalogue), and they never start beside it.
    pub(super) fn other_change_reason(&self) -> Option<&'static str> {
        if self.load_job.is_some() {
            Some("a library scan")
        } else if let Some(why) = self.rename_rule.busy_reason() {
            Some(why)
        } else if self.canonical_organisation_job.is_some() {
            Some("a rename or an Undo in History")
        } else {
            None
        }
    }

    /// [`Self::other_change_reason`], or a clean-up, which the status bar
    /// names itself.
    pub(super) fn change_to_wait_for(&self) -> Option<&'static str> {
        self.other_change_reason()
            .or_else(|| super::library_cleanup_ui::changing().then_some("a library clean-up"))
    }

    /// The status bar's line while something is changing the library's files,
    /// or None when nothing is. It must never say "Ready" then.
    pub(super) fn library_work_line(&self) -> Option<String> {
        let organise = &self.folder_check.organise;
        let (done, total) = organise.progress.counts();
        if !organise.changing()
            && self.other_change_reason() == Some(PREPARING)
            && self.rename_rule.preview_held()
        {
            return Some(PREVIEW_WAITS.into());
        }
        library_work_words(
            organise.changing(),
            organise.settling,
            organise.undoing,
            (done, total),
            self.other_change_reason(),
        )
    }

    /// Every frame: tells Organise Library what else is running, and drops the
    /// rename page's "Organise is running" notice once that is over.
    pub(super) fn sync_organise_lockout(&mut self) {
        self.folder_check.organise.other_change = self.change_to_wait_for();
        self.rename_rule
            // Also while the window waits for an answer: a preview that went on
            // then would be in the way of the clean-up the answer starts.
            .hold_previews(super::library_cleanup_ui::is_open());
        if !self.folder_check.organise.changing()
            && self.organisation.busy_notice.as_deref() == Some(ORGANISE_RUNNING_NOTICE)
        {
            self.organisation.busy_notice = None;
        }
    }

    /// The one check every Blue entry point makes before changing the
    /// Organise & Export mode or scope: while a preview, apply or other
    /// organisation job runs, the page keeps the mode and scope that job
    /// started with, and the job card says why.
    pub(super) fn organisation_may_change(&mut self) -> bool {
        if self.folder_check.organise.changing() {
            self.organisation.busy_notice = Some(ORGANISE_RUNNING_NOTICE.into());
            return false;
        }
        if self.canonical_organisation_job.is_none() {
            self.organisation.busy_notice = None;
            return true;
        }
        self.organisation.busy_notice =
            Some(crate::rom_organisation_page::ORGANISATION_BUSY_NOTICE.into());
        false
    }

    /// The landing page's "Rename verified games".
    pub(super) fn open_rename_verified_games(&mut self) {
        if self.organisation_may_change() {
            self.canonical_organisation
                .set_mode(OrganisationMode::RenameInPlace);
        }
        self.organisation.view = super::organisation::OrganisationView::VerifiedGames;
        self.go(Route::RenameGames);
    }

    /// Opens Rename Games with this scope.
    pub(super) fn open_bulk_rename(&mut self, scope: OrganisationScope) {
        self.open_rename_games(scope);
    }

    /// The "What to include" card above the rename preview.
    pub(super) fn rename_scope_card(&mut self, ui: &mut egui::Ui, busy: bool) {
        let library = self.library.clone();
        let sources = self.canonical_organisation.source_roots().to_vec();
        let mut chosen = None;
        widgets::card(ui, |ui| {
            // The active scope, first and unmistakable (Stage B, owner
            // 2026-11-26).
            widgets::status_badge(
                ui,
                crate::rom_organisation_page::scope::OrganisationScope::banner(
                    self.canonical_organisation.scope(),
                ),
                if self.canonical_organisation.scope().is_some() {
                    widgets::StatusTone::Info
                } else {
                    widgets::StatusTone::Pending
                },
            );
            ui.strong("What to include");
            ui.label(
                egui::RichText::new(
                    "To rename particular games, select them in the Library and choose Rename selected.",
                )
                .color(theme::muted(ui)),
            );
            let picker = &mut self.canonical_organisation.scope_picker;
            ui.collapsing("Platforms", |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("rename-scope-platforms")
                    .max_height(220.0)
                    .min_scrolled_height(220.0)
                    .show(ui, |ui| {
                        for name in library.platforms.keys() {
                            let mut on = picker.platforms.contains(name);
                            let text = format!("{name} ({})", library.all_of(name));
                            if ui.checkbox(&mut on, text).changed() {
                                if on {
                                    picker.platforms.insert(name.clone());
                                } else {
                                    picker.platforms.remove(name);
                                }
                            }
                        }
                    });
                if ui
                    .add_enabled(
                        !busy && !picker.platforms.is_empty(),
                        egui::Button::new("Use these platforms"),
                    )
                    .clicked()
                {
                    chosen = Some(platform_scope(&library, &picker.platforms));
                }
            });
            ui.collapsing("Folders", |ui| {
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut picker.folder_draft);
                    if ui.button("Add folder").clicked() {
                        picker.add_folder(&sources);
                    }
                });
                if let Some(error) = &picker.folder_error {
                    ui.label(
                        egui::RichText::new(error).color(widgets::StatusTone::Blocked.color(ui)),
                    );
                }
                let mut remove = None;
                for (index, folder) in picker.folders.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(folder.display().to_string());
                        if ui.small_button("Remove").clicked() {
                            remove = Some(index);
                        }
                    });
                }
                if let Some(index) = remove {
                    picker.folders.remove(index);
                }
                ui.label(
                    egui::RichText::new(
                        "A folder is read completely, but never inside a mounted archive or another disk.",
                    )
                    .color(theme::muted(ui)),
                );
                if ui
                    .add_enabled(
                        !busy && !picker.folders.is_empty(),
                        egui::Button::new("Use these folders"),
                    )
                    .clicked()
                {
                    chosen = Some(OrganisationScope::Folders(picker.folders.clone()));
                }
            });
        });
        if let Some(scope) = chosen
            && self.organisation_may_change()
        {
            self.canonical_organisation.set_scope(Some(scope));
            self.rename_rule.for_new_scope();
        }
    }
}

/// The words for [`App::library_work_line`], pure so they can be tested.
pub(super) const CHECKING: &str = "checking game names";
/// Said while a preview waits for the clean-up window.
pub(super) const PREVIEW_WAITS: &str = "The rename preview waits until Clean Up Library is closed";
pub(super) const PREPARING: &str = "preparing a rename preview";

pub(super) fn library_work_words(
    organise_changing: bool,
    settling: bool,
    undoing: bool,
    (done, total): (usize, usize),
    other: Option<&'static str>,
) -> Option<String> {
    if organise_changing {
        let what = if settling {
            "Finishing folder moves"
        } else if undoing {
            "Putting moves back"
        } else {
            "Moving games"
        };
        return Some(if total > 0 && !settling {
            format!("{what} · {done} of {total}")
        } else {
            what.to_string()
        });
    }
    other.map(|why| {
        // A name check or a preview changes none of the person's files.
        let doing = if why == CHECKING || why == PREPARING {
            "working on this library"
        } else {
            "changing your library"
        };
        format!("EmuWiz is {doing} ({why})")
    })
}

#[cfg(test)]
mod library_work_line_tests {
    use super::library_work_words;

    #[test]
    fn the_status_line_names_the_work_while_moves_or_an_undo_run() {
        assert_eq!(
            library_work_words(true, false, true, (3, 47), None).as_deref(),
            Some("Putting moves back · 3 of 47")
        );
        assert_eq!(
            library_work_words(true, false, false, (0, 0), None).as_deref(),
            Some("Moving games")
        );
        assert_eq!(
            library_work_words(true, true, false, (1, 2), None).as_deref(),
            Some("Finishing folder moves")
        );
    }

    #[test]
    fn a_name_check_is_not_called_a_rename() {
        assert_eq!(
            library_work_words(false, false, false, (0, 0), Some("checking game names")).as_deref(),
            Some("EmuWiz is working on this library (checking game names)")
        );
    }

    #[test]
    fn a_preview_is_not_called_a_change_either() {
        assert_eq!(
            library_work_words(false, false, false, (0, 0), Some(super::PREPARING)).as_deref(),
            Some("EmuWiz is working on this library (preparing a rename preview)")
        );
    }

    #[test]
    fn another_change_is_named_and_an_idle_library_has_no_line() {
        assert_eq!(
            library_work_words(false, false, false, (0, 0), Some("a rename")).as_deref(),
            Some("EmuWiz is changing your library (a rename)")
        );
        assert_eq!(library_work_words(false, false, false, (0, 0), None), None);
    }
}
