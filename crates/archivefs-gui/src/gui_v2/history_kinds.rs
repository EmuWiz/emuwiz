//! Which kind of change History shows. Each kind has its own records, its own
//! section and its own Undo; on a large library the one that is wanted stood
//! many screens below the others. Choosing a kind leaves the others out, and
//! "Everything" brings them back. Nothing is read or changed here.

use eframe::egui;

use super::history_still::mark;
use super::history_view::Family;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Kind {
    #[default]
    Everything,
    Files,
    Titles,
    Catalogues,
    Pictures,
    Repairs,
}

impl Kind {
    const ALL: [Self; 6] = [
        Self::Everything,
        Self::Files,
        Self::Titles,
        Self::Catalogues,
        Self::Pictures,
        Self::Repairs,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Everything => "Everything",
            Self::Files => "Renamed and moved files",
            Self::Titles => "Titles in the library",
            Self::Catalogues => "Catalogues",
            Self::Pictures => "Pictures",
            Self::Repairs => "Repairs",
        }
    }

    /// The operations of this kind in the operations list, when it has any.
    pub(super) fn family(self) -> Option<Family> {
        match self {
            Self::Files => Some(Family::VerificationRename),
            Self::Repairs => Some(Family::Repair),
            _ => None,
        }
    }
}

impl super::App {
    /// The choice, at the top of the page.
    pub(super) fn history_kind_choice(&mut self, ui: &mut egui::Ui) {
        // An entry that was asked for is shown whatever its kind.
        if self.history_view.find.is_some() {
            self.history_view.kind = Kind::Everything;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Show:");
            for kind in Kind::ALL {
                if ui
                    .selectable_label(self.history_view.kind == kind, kind.label())
                    .clicked()
                    && self.history_view.kind != kind
                {
                    self.history_view.kind = kind;
                    self.history_view.family = kind.family();
                }
            }
        });
        ui.separator();
    }

    /// The sections of a kind that is kept outside the operations list. True
    /// when that is all there is of it.
    pub(super) fn history_of_kind(&mut self, ui: &mut egui::Ui) -> bool {
        match self.history_view.kind {
            Kind::Everything | Kind::Files => false,
            Kind::Titles => {
                mark(ui, "titles");
                self.title_changes_section(ui);
                if self.title_history.known() && !self.title_history.has_entries() {
                    ui.weak("No title was changed yet.");
                }
                true
            }
            Kind::Catalogues => {
                ui.weak("Catalogues taken off the list are recorded here. Downloads and updates of catalogues are not: the DAT Catalogues page shows the state of each one.");
                mark(ui, "catalogues");
                super::history_removed_catalogues::show(ui, self);
                true
            }
            Kind::Pictures => {
                ui.weak("Repairs of pictures are recorded here. Downloaded pictures, and those you chose yourself, are not.");
                mark(ui, "picture repairs");
                self.repair_notes.show_history(ui);
                true
            }
            Kind::Repairs => {
                mark(ui, "link repairs");
                self.link_repair_history.poll(ui.ctx());
                self.link_repair_history.ensure_fresh(ui.ctx(), false);
                self.link_repair_history.show(ui);
                mark(ui, "playlists");
                super::playlist_repair_card::history_section(ui);
                false
            }
        }
    }

    pub(super) fn title_changes_section(&mut self, ui: &mut egui::Ui) {
        if self.title_history.show(ui, None) {
            self.game_rename.reload_pending = true;
            // Rename Games no longer says that they are changed.
            if self.rename_rule.titles.said.take() == self.rename_rule.message {
                self.rename_rule.message = None;
            }
        }
    }
}
