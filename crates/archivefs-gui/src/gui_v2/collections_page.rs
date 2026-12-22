//! Game Collections: hand-picked sets of games, with their own sidebar entry,
//! separate from the advanced Library Views editor. Creating, renaming and
//! editing a collection stays in the Library, where the games are.
use super::{
    App,
    routes::{Route, Section, ToolPage},
};
use eframe::egui;

impl App {
    pub(super) fn game_collections_page(&mut self, ui: &mut egui::Ui) {
        if !self.simple.simple_navigation() {
            ui.heading("Game Collections");
        }
        ui.label("A collection is a hand-picked set of games, such as your favourites or a theme. Your game files stay where they are.");
        ui.weak(
            "Add a game from its own page with the Collections button, or the star for Favourites.",
        );
        ui.add_space(6.0);
        let summaries = self.collections.summaries();
        let mut open: Option<Option<i64>> = None;
        if ui.button("Browse all games").clicked() {
            open = Some(None);
        }
        ui.add_space(4.0);
        if summaries.is_empty() {
            ui.label(if self.loaded {
                "You have no collections yet. Make one from a game's page with the Collections button, or star a game for Favourites."
            } else {
                "Your collections appear here once the Library has loaded. Add a game folder first if you have not yet."
            });
        }
        for (id, name, favourites, count) in &summaries {
            ui.horizontal(|ui| {
                let label = if *favourites {
                    format!("Favourites ({count})")
                } else {
                    format!("{name} ({count})")
                };
                if ui.button(label).clicked() {
                    open = Some(Some(*id));
                }
            });
        }
        ui.add_space(8.0);
        if ui
            .button("Create or edit collections in the Library")
            .clicked()
        {
            self.browse_play.filters_open = true;
            open = Some(None);
        }
        ui.add_space(8.0);
        ui.weak("Looking for folders of links that show your library another way? That is Library Views, an advanced feature.");
        if ui.small_button("Open Library Views").clicked() {
            self.go(Route::Tool(ToolPage::LibraryViews));
        }
        if let Some(scope) = open {
            self.choose_scope(scope);
            self.go(Route::Section(Section::Games));
        }
    }
}
