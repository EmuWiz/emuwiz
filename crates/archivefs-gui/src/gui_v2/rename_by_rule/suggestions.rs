//! Names suggested for a game that no catalogue verified: a likely catalogue
//! title from its file name, region, disc number and the like. They are only
//! ever offered. A suggestion is never evidence, never stored as identity and
//! never marked verified; accepting one is the person choosing that name, so it
//! is applied as a name the person chose (through the normal Apply, with its
//! journal and Undo), and no bulk "exact names" action takes it.
//!
//! The engine that finds them lives elsewhere and hands over a map of
//! [`NameSuggestion`]s by game path. This file holds that map, what the person
//! rejected, and how a row shows them.
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use eframe::egui;

use crate::ui::page_kit;
use crate::ui::theme::blue;

/// How sure the engine is. There is deliberately no "verified" here.
// The engine that fills these in arrives separately; until then only the tests
// build them.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SuggestionClass {
    Possible,
    Likely,
}

impl SuggestionClass {
    pub(super) fn word(self) -> &'static str {
        match self {
            Self::Likely => "Likely",
            Self::Possible => "Possible",
        }
    }
}

/// One suggested name for one game.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NameSuggestion {
    /// The catalogue title, without the file extension.
    pub name: String,
    /// The catalogue it came from, by its id and in words.
    pub source_id: String,
    pub source_label: String,
    /// Why, in plain English.
    pub reasons: Vec<String>,
    pub class: SuggestionClass,
    /// The system the evidence points to when it is not the game's own.
    pub system: Option<String>,
}

/// What the rows asked for this frame.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SuggestionAsk {
    Accept(PathBuf, String),
    Reject(PathBuf, String),
    /// Open the row's own list of names to pick another.
    ChooseAnother(PathBuf),
}

/// The engine's suggestions, and the ones the person turned down.
#[derive(Default)]
pub(super) struct Suggestions {
    by_game: HashMap<PathBuf, Vec<NameSuggestion>>,
    /// (game, suggested name): never offered again for that game.
    rejected: BTreeSet<(PathBuf, String)>,
}

impl Suggestions {
    /// Replaces what the engine found. Best first inside each game.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn set(&mut self, found: HashMap<PathBuf, Vec<NameSuggestion>>) {
        self.by_game = found;
        for list in self.by_game.values_mut() {
            list.sort_by_key(|suggestion| std::cmp::Reverse(suggestion.class));
        }
    }

    pub(super) fn reject(&mut self, game: &Path, name: &str) {
        self.rejected.insert((game.to_owned(), name.to_owned()));
    }

    /// The suggestions of this game still on offer, best first.
    pub(super) fn on_offer(&self, game: &Path) -> impl Iterator<Item = &NameSuggestion> {
        self.by_game
            .get(game)
            .into_iter()
            .flatten()
            .filter(move |one| !self.rejected.contains(&(game.to_owned(), one.name.clone())))
    }

    pub(super) fn top(&self, game: &Path) -> Option<&NameSuggestion> {
        self.on_offer(game).next()
    }

    pub(super) fn any(&self, game: &Path) -> bool {
        self.top(game).is_some()
    }
}

/// The block under a game that needs review: the best suggestion with its
/// catalogue and reasons, and what can be done with it. Returns what was
/// pressed.
pub(super) fn show(
    ui: &mut egui::Ui,
    game: &Path,
    suggestions: &Suggestions,
    title_only: bool,
) -> Option<SuggestionAsk> {
    let one = suggestions.top(game)?;
    let mut ask = None;
    ui.add_space(2.0);
    ui.label(
        egui::RichText::new(format!(
            "Suggested, not verified ({}): \"{}\"",
            one.class.word().to_lowercase(),
            one.name
        ))
        .size(page_kit::SMALL)
        .strong()
        .color(blue::WARN),
    );
    ui.label(
        egui::RichText::new(format!(
            "From {}. {}",
            one.source_label,
            one.reasons.join("; ")
        ))
        .size(page_kit::SMALL),
    );
    if let Some(system) = &one.system {
        ui.label(
            egui::RichText::new(format!("The evidence points to {system}.")).size(page_kit::SMALL),
        );
    }
    if title_only {
        ui.label(
            egui::RichText::new("The file keeps its name; only the library title changes.")
                .size(page_kit::SMALL),
        );
    }
    ui.horizontal_wrapped(|ui| {
        let accept = if title_only {
            "Use as the title"
        } else {
            "Use this name"
        };
        if ui.button(accept).clicked() {
            ask = Some(SuggestionAsk::Accept(game.to_owned(), one.name.clone()));
        }
        if ui.button("Not this one").clicked() {
            ask = Some(SuggestionAsk::Reject(game.to_owned(), one.name.clone()));
        }
        if ui.button("Choose another").clicked() {
            ask = Some(SuggestionAsk::ChooseAnother(game.to_owned()));
        }
    });
    ask
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggestion(name: &str, class: SuggestionClass) -> NameSuggestion {
        NameSuggestion {
            name: name.into(),
            source_id: "redump-xbox".into(),
            source_label: "Redump Xbox".into(),
            reasons: vec!["same title apart from region".into()],
            class,
            system: None,
        }
    }

    fn found(game: &str, list: Vec<NameSuggestion>) -> HashMap<PathBuf, Vec<NameSuggestion>> {
        HashMap::from([(PathBuf::from(game), list)])
    }

    #[test]
    fn the_likeliest_suggestion_is_first() {
        let mut all = Suggestions::default();
        all.set(found(
            "/g/a.iso",
            vec![
                suggestion("Fable (Europe)", SuggestionClass::Possible),
                suggestion("Fable (USA)", SuggestionClass::Likely),
            ],
        ));
        assert_eq!(
            all.top(Path::new("/g/a.iso")).map(|one| one.name.as_str()),
            Some("Fable (USA)")
        );
        assert!(all.top(Path::new("/g/other.iso")).is_none());
    }

    #[test]
    fn a_rejected_suggestion_is_not_offered_again_for_that_game_only() {
        let mut all = Suggestions::default();
        let mut both = found(
            "/g/a.iso",
            vec![suggestion("Fable (USA)", SuggestionClass::Likely)],
        );
        both.extend(found(
            "/g/b.iso",
            vec![suggestion("Fable (USA)", SuggestionClass::Likely)],
        ));
        all.set(both);
        all.reject(Path::new("/g/a.iso"), "Fable (USA)");
        assert!(!all.any(Path::new("/g/a.iso")));
        assert!(all.any(Path::new("/g/b.iso")));
        // The engine finding it again does not bring it back.
        all.set(found(
            "/g/a.iso",
            vec![
                suggestion("Fable (USA)", SuggestionClass::Likely),
                suggestion("Fable (Europe)", SuggestionClass::Possible),
            ],
        ));
        assert_eq!(
            all.top(Path::new("/g/a.iso")).map(|one| one.name.as_str()),
            Some("Fable (Europe)")
        );
    }

    #[test]
    fn a_class_never_says_verified() {
        for class in [SuggestionClass::Likely, SuggestionClass::Possible] {
            assert!(!class.word().to_lowercase().contains("verified"));
        }
    }
}
