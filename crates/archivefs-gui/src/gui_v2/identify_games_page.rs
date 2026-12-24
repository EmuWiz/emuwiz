//! Identify Games: one card per system, with its artwork, how many games it
//! holds, how many are identified, how many need a decision, and the actions
//! (Identify, Review). Reads the same identity tally every other page uses;
//! nothing new is decided here and no game file is touched.

use crate::dat_sources_page::simple::ArcadeSetupState;
use eframe::egui;

use super::App;
use super::identity_review_page::{CheckSummary, summarize_platform};
use super::routes::{Route, Section, ToolPage};
use crate::ui::page_kit::{self, Chip};

/// What this page is for, under its heading.
pub(super) const PURPOSE: &str = "Check your games against trusted catalogues, system by system.";

/// The one big action on a system's card.
pub(super) const IDENTIFY: &str = "Identify these games";

/// The per-system tally, kept until the library is read again.
#[derive(Default)]
pub(super) struct State {
    cards: Option<(usize, Vec<Card>)>,
}

#[derive(Clone)]
struct Card {
    platform: String,
    games: usize,
    summary: CheckSummary,
}

impl Card {
    /// Games that need a person: a choice to make, or no match found.
    fn to_review(&self) -> usize {
        self.summary.need_choice + self.summary.no_match
    }
}

/// The plain-words result for one system, in a sentence a player can read
/// without knowing what a catalogue is.
pub(super) fn plain_result(identified: usize, to_review: usize, not_checked: usize) -> String {
    let games = |n: usize| format!("{n} game{}", if n == 1 { "" } else { "s" });
    match (identified, to_review, not_checked) {
        (0, 0, 0) => "No games here yet.".into(),
        (_, 0, 0) => format!("All {} identified.", games(identified)),
        (0, 0, n) => format!(
            "Not identified yet: {} waiting. Press Identify these games.",
            games(n)
        ),
        (i, r, n) => {
            let mut parts = vec![format!("{} identified", games(i))];
            if r > 0 {
                parts.push(format!("{} need your decision", games(r)));
            }
            if n > 0 {
                parts.push(format!("{} not checked yet", games(n)));
            }
            format!("{}.", parts.join(", "))
        }
    }
}

/// What a card's buttons asked for.
enum Pressed {
    Identify(String),
    Review(String),
    SetUpArcade(String),
}

impl App {
    /// Opens a page from the sidebar. Its own entry, clicked while Identify
    /// Games shows one system or one list, goes back to the top of that page.
    /// Coming from another page keeps what was open there.
    pub(super) fn go_from_sidebar(&mut self, route: Route, context: &egui::Context) {
        if route == Route::Section(Section::Check) && self.router.current == route {
            self.check_platform = None;
            self.verification = None;
            super::page_memory::go_to_top(context);
        }
        self.go(route);
    }

    fn identify_cards(&mut self) -> Vec<Card> {
        let key = std::sync::Arc::as_ptr(&self.library) as usize;
        if let Some((cached, cards)) = &self.identify_games.cards
            && *cached == key
        {
            return cards.clone();
        }
        let cards: Vec<Card> = self
            .library
            .platforms
            .iter()
            .map(|(platform, games)| Card {
                platform: platform.clone(),
                games: *games,
                summary: summarize_platform(&self.library, platform),
            })
            .collect();
        self.identify_games.cards = Some((key, cards.clone()));
        cards
    }

    /// The system cards, shown where the plain list of systems used to be.
    pub(super) fn identify_system_cards(&mut self, ui: &mut egui::Ui) {
        let cards = self.identify_cards();
        if cards.is_empty() {
            ui.label("Add a game folder first, then come back to identify your games.");
            return;
        }
        // Arcade readiness is read from the saved DAT registry, the same way
        // the platform Check page decides whether it can verify arcade sets.
        let has_arcade = cards
            .iter()
            .any(|card| card.platform.eq_ignore_ascii_case("Arcade"));
        let arcade_state = has_arcade.then(|| {
            let workflows = self.native_workflows.get_or_insert_with(|| {
                Box::new(super::native_workflows::NativeWorkflows::new(
                    ui.ctx().clone(),
                ))
            });
            let _ = workflows.app.ensure_dat_sources_page_loaded();
            workflows.app.arcade_setup_state()
        });
        let mut pressed = None;
        let count = |n: usize| super::job_card::count(n as u64);
        let imagery = &mut self.imagery;
        page_kit::card_grid(ui, "identify-systems", 340.0, cards.len(), |ui, index| {
            let card = &cards[index];
            ui.horizontal(|ui| {
                let side = 72.0;
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
                imagery.paint_platform_asset(
                    ui,
                    rect,
                    &crate::ui::platform_artwork::platform_asset_id(&card.platform, false),
                    crate::ui::platform_artwork::platform_fallback_asset_id(&card.platform, false),
                    egui::Color32::WHITE,
                );
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new(archivefs_core::platform::display_name_for(
                            &card.platform,
                        ))
                        .size(page_kit::H3)
                        .strong(),
                    );
                    ui.label(format!(
                        "{} {}",
                        count(card.games),
                        if card.games == 1 { "game" } else { "games" }
                    ));
                });
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let identified = card.summary.verified + card.summary.matched;
                if identified > 0 {
                    page_kit::status_chip(
                        ui,
                        &format!("{} identified", count(identified)),
                        Chip::Good,
                    );
                }
                if card.to_review() > 0 {
                    page_kit::status_chip(
                        ui,
                        &format!("{} to review", count(card.to_review())),
                        Chip::Attention,
                    );
                }
                if card.summary.not_checked > 0 {
                    page_kit::status_chip(
                        ui,
                        &format!("{} not checked", count(card.summary.not_checked)),
                        Chip::Neutral,
                    );
                }
                let arcade_needs = arcade_state
                    .filter(|_| card.platform.eq_ignore_ascii_case("Arcade"))
                    .and_then(arcade_chip);
                if let Some(chip) = arcade_needs {
                    page_kit::status_chip(ui, chip, Chip::Attention);
                    if page_kit::secondary_button(ui, "Set up arcade verification")
                        .on_hover_text(
                            "Checks your MAME catalogue, gives it the Arcade system and saves \
                             it. Your game files are never changed.",
                        )
                        .clicked()
                    {
                        pressed = Some(Pressed::SetUpArcade(card.platform.clone()));
                    }
                } else if card.summary.no_data > 0 {
                    page_kit::status_chip(ui, "Needs catalogue data", Chip::Neutral);
                }
            });
            ui.add_space(6.0);
            let secondary = card.to_review() > 0;
            let actions: &[&str] = if secondary {
                &[IDENTIFY, "Review the ones that need me"]
            } else {
                &[IDENTIFY]
            };
            ui.horizontal_wrapped(|ui| {
                for (i, label) in actions.iter().enumerate() {
                    let response = if i == 0 {
                        page_kit::primary_button(ui, label)
                    } else {
                        page_kit::secondary_button(ui, label)
                    };
                    if response.clicked() {
                        pressed = Some(if i == 0 {
                            Pressed::Identify(card.platform.clone())
                        } else {
                            Pressed::Review(card.platform.clone())
                        });
                    }
                }
            });
        });
        match pressed {
            // Both open the system's own page: its tally and its list of games
            // that need a decision.
            Some(Pressed::Identify(platform) | Pressed::Review(platform)) => {
                self.check_platform(platform);
            }
            Some(Pressed::SetUpArcade(platform)) => {
                // The same guided page the readiness card opens, with the
                // workflows started if this is the first time they are needed.
                let context = ui.ctx().clone();
                let workflows = self.native_workflows.get_or_insert_with(|| {
                    Box::new(super::native_workflows::NativeWorkflows::new(context))
                });
                workflows.app.sources_ui.arcade_setup_requested = true;
                self.go(super::Route::PlatformCheck(platform));
            }
            None => {}
        }
    }

    /// Mr Wizzy at the top of the page: what to do next, with the button.
    pub(super) fn identify_wizzy(&mut self, ui: &mut egui::Ui) {
        let cards = self.identify_cards();
        let Some(advice) = advice(&cards) else {
            return;
        };
        let label = advice.platform.as_ref().map(|_| advice.button.as_str());
        let clicked = super::wizzy_line::wizzy_line(ui, &advice.words, label);
        if clicked && let Some(platform) = advice.platform {
            self.check_platform(platform);
        }
        ui.add_space(8.0);
    }

    /// The read-only promise, kept one click away rather than above the cards.
    pub(super) fn identify_read_only_note(&mut self, ui: &mut egui::Ui) {
        page_kit::advanced_section(ui, "identify-read-only", |ui| {
            ui.label(
                "Identifying only reads: your original game files are never renamed, moved or \
                 deleted here, and identifying is optional; you do not need it to play. \
                 Identified means an exact content fingerprint matched trusted catalogue data.",
            );
        });
    }

    /// The optional second stage: games no catalogue can name, looked up on
    /// Hasheous. Suggestions only; never counted as identified here.
    pub(super) fn identify_online_entry(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        page_kit::card_frame(ui, |ui| {
            ui.strong("Games your catalogues can\u{2019}t name?");
            ui.label(
                "Optionally ask Hasheous, an online service, what they are. Results are \
                 suggestions, shown separately from catalogue identification.",
            );
            if page_kit::secondary_button(ui, "Identify unknown games online").clicked() {
                self.go(Route::Tool(ToolPage::UnknownGames));
            }
        });
    }

    /// The page's heading, matching its sidebar entry.
    pub(super) fn identify_games_header(&mut self, ui: &mut egui::Ui) {
        page_kit::page_header(ui, "Identify Games", PURPOSE, None);
    }
}

/// What the Arcade card says about its MAME catalogue; `None` when nothing is
/// needed.
fn arcade_chip(state: ArcadeSetupState) -> Option<&'static str> {
    match state {
        ArcadeSetupState::Ready => None,
        ArcadeSetupState::Running => Some("Checking the MAME catalogue"),
        ArcadeSetupState::NeedsSystem => Some("MAME catalogue needs the Arcade system"),
        ArcadeSetupState::NeedsCheck => Some("MAME catalogue needs checking"),
        ArcadeSetupState::NoCatalogue => Some("Needs a MAME catalogue"),
    }
}

/// What Mr Wizzy suggests next, and the system its button opens.
struct Advice {
    words: String,
    button: String,
    platform: Option<String>,
}

/// One next step across every system: decisions first, then unchecked games.
/// Never just "games need attention": it names the system and the action.
fn advice(cards: &[Card]) -> Option<Advice> {
    fn name(card: &Card) -> &str {
        archivefs_core::platform::display_name_for(&card.platform)
    }
    let games = |n: usize| format!("{n} game{}", if n == 1 { "" } else { "s" });
    let total_review: usize = cards.iter().map(Card::to_review).sum();
    if let Some(card) = cards.iter().max_by_key(|card| card.to_review())
        && total_review > 0
    {
        return Some(Advice {
            words: format!(
                "{} {} your decision. Start with {}: I will show each one and what I found, \
                 and you pick the right match.",
                games(total_review),
                if total_review == 1 { "needs" } else { "need" },
                name(card)
            ),
            button: format!("Review {}", name(card)),
            platform: Some(card.platform.clone()),
        });
    }
    let total_unchecked: usize = cards.iter().map(|card| card.summary.not_checked).sum();
    if let Some(card) = cards.iter().max_by_key(|card| card.summary.not_checked)
        && total_unchecked > 0
    {
        return Some(Advice {
            words: format!(
                "{} {} not been checked against a catalogue yet. Start with {}; it only \
                 reads your files.",
                games(total_unchecked),
                if total_unchecked == 1 { "has" } else { "have" },
                name(card)
            ),
            button: format!("Identify {}", name(card)),
            platform: Some(card.platform.clone()),
        });
    }
    (!cards.is_empty()).then(|| Advice {
        words: "Everything I can check is identified. Nothing needs you here.".into(),
        button: String::new(),
        platform: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(platform: &str, need_choice: usize, not_checked: usize) -> Card {
        Card {
            platform: platform.into(),
            games: 10,
            summary: CheckSummary {
                need_choice,
                not_checked,
                ..Default::default()
            },
        }
    }

    #[test]
    fn wizzy_names_the_system_and_the_action() {
        let cards = [card("PSX", 0, 4), card("Dreamcast", 3, 0)];
        let advice = advice(&cards).unwrap();
        assert!(advice.words.starts_with("3 games need your decision"));
        assert!(advice.words.contains("Dreamcast"), "{}", advice.words);
        assert_eq!(advice.platform.as_deref(), Some("Dreamcast"));
        assert!(advice.button.starts_with("Review"));
    }

    #[test]
    fn unchecked_games_come_after_decisions_and_nothing_left_has_no_button() {
        let advice_unchecked = advice(&[card("PSX", 0, 1)]).unwrap();
        assert!(advice_unchecked.words.starts_with("1 game has"));
        assert!(advice_unchecked.button.starts_with("Identify"));
        let done = advice(&[card("PSX", 0, 0)]).unwrap();
        assert!(done.platform.is_none());
        assert!(advice(&[]).is_none());
    }

    #[test]
    fn results_read_as_plain_sentences() {
        assert_eq!(plain_result(0, 0, 0), "No games here yet.");
        assert_eq!(plain_result(1, 0, 0), "All 1 game identified.");
        assert_eq!(
            plain_result(40, 3, 5),
            "40 games identified, 3 games need your decision, 5 games not checked yet."
        );
        assert!(plain_result(0, 0, 7).contains("Identify these games"));
    }

    #[test]
    fn the_card_has_one_primary_action_named_for_what_it_does() {
        assert_eq!(IDENTIFY, "Identify these games");
    }
}
