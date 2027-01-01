//! Recently Played: a gaming history of the launches EmuWiz recorded.
//!
//! One card per launch, newest first: the game's cover, its name, the
//! emulator, when it was played and for how long, and a Replay button.
//! Launches where no emulator ever started, or where it gave up with an error
//! at once, are kept apart ("Did not start"),
//! so they are never mistaken for games that were really played.
//!
//! Everything comes from the existing session journal through
//! [`super::save_continuity_page`]; nothing is guessed from an emulator's own
//! history. A game whose name play history may not show (history switched off
//! or cleared) appears as "A game", with no cover and no Replay. Replay opens
//! the game's Launch page, which checks its setup before starting it; this
//! page starts nothing itself.

use eframe::egui::{self, RichText};

use super::game_detail_blue::{IT_WORKED, WHY_CONFIRM, confirmed_label};
use super::media_sources::Kind;
use super::nav_groups::{NavIcon, paint_icon};
use super::routes::{Route, Section, ToolPage};
use super::save_continuity_page::{ShownSession, may_be_confirmed, ran_for};
use crate::ui::components::{self as widgets};
use crate::ui::page_kit::{self, Chip};
use archivefs_core::save_continuity::ran_with::Standing;
use archivefs_core::save_continuity::session::{ObservedStatus, SessionRecord, SessionState};

const COVER: egui::Vec2 = egui::vec2(96.0, 128.0);

/// Which launches are listed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Played,
    DidNotStart,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Played => "Played",
            Self::DidNotStart => "Did not start",
        }
    }

    pub(super) fn shows(self, session: &ShownSession) -> bool {
        match self {
            Self::All => true,
            Self::Played => !did_not_start(session),
            Self::DidNotStart => did_not_start(session),
        }
    }
}

/// An emulator that ends with an error this soon never got to the game. A
/// crash after that is a play, too.
const GAVE_UP_SECONDS: i64 = 5;

/// No emulator process was ever started for this launch, or it gave up with
/// an error at once.
pub(super) fn did_not_start(record: &SessionRecord) -> bool {
    match record.state {
        SessionState::NeverStarted => true,
        SessionState::Ended => {
            record
                .observed_status
                .is_some_and(|status| status != ObservedStatus::ExitCode { code: 0 })
                && !record.forced_by_emuwiz()
                && record
                    .duration_seconds()
                    .is_some_and(|seconds| seconds < GAVE_UP_SECONDS)
        }
        _ => false,
    }
}

/// When a launch began, as far as it was seen.
pub(super) fn played_at(record: &SessionRecord) -> i64 {
    record.started_unix.unwrap_or(record.requested_unix)
}

/// The name shown for a launch: the Library's title for the game, else the
/// recorded one, and only "A game" where play history may not show it.
pub(super) fn display_name(session: &ShownSession, library_title: Option<&str>) -> String {
    if !session.game_shown {
        return "A game".to_string();
    }
    library_title
        .map(str::to_string)
        .unwrap_or_else(|| session.record.game.title.clone())
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// "8 Dec 2026, 13:22" from broken-down local time parts.
pub(super) fn clock_words(year: i32, month0: usize, day: u32, hour: u32, minute: u32) -> String {
    let month = MONTHS.get(month0).copied().unwrap_or("?");
    format!("{day} {month} {year}, {hour:02}:{minute:02}")
}

/// When, in the person's own timezone (the system's, with its daylight saving
/// rules). Falls back to UTC, labelled, only if the system cannot say.
pub(super) fn when_local(unix: i64) -> String {
    let clock = unix as libc::time_t;
    // SAFETY: `localtime_r` writes only into the `tm` it is given.
    let local = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&clock, &mut tm).is_null()).then_some(tm)
    };
    match local {
        Some(tm) => clock_words(
            tm.tm_year + 1900,
            tm.tm_mon as usize,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
        ),
        None => super::save_continuity_page::when(unix),
    }
}

fn played_words(session: &ShownSession) -> String {
    let mut words = when_local(played_at(&session.record));
    if did_not_start(session) {
        return words;
    }
    if let Some(ran) = ran_for(&session.record) {
        words.push_str(&format!(" · played for {ran}"));
    } else if session.record.state == SessionState::Started {
        words.push_str(" · playing now");
    }
    words
}

impl super::App {
    /// The page. Reads the recorded sessions on a worker thread.
    pub(super) fn recently_played_page(&mut self, ui: &mut egui::Ui) {
        self.tools.save_continuity.poll(ui.ctx());
        let library = self.library.clone();
        let mut filter = self.tools.played_filter;
        let mut open = None;
        let mut refresh = false;
        let mut said = None;
        let loaded = self.tools.save_continuity.loaded.take();
        if let Some(loaded) = &loaded {
            let played = loaded.sessions.iter().filter(|s| !did_not_start(s)).count();
            let failed = loaded.sessions.len() - played;
            ui.horizontal_wrapped(|ui| {
                for (option, count) in [
                    (Filter::All, loaded.sessions.len()),
                    (Filter::Played, played),
                    (Filter::DidNotStart, failed),
                ] {
                    let label = format!("{} ({count})", option.label());
                    let chosen = filter == option;
                    let button = egui::Button::new(RichText::new(label).size(page_kit::BODY))
                        .selected(chosen)
                        .min_size(egui::vec2(120.0, page_kit::TARGET));
                    if ui.add(button).clicked() {
                        filter = option;
                    }
                }
                ui.add_space(12.0);
                refresh = page_kit::secondary_button(ui, "Refresh").clicked();
                if page_kit::secondary_button(ui, "Save history")
                    .on_hover_text("Play sessions with their save snapshots")
                    .clicked()
                {
                    open = Some(Route::Tool(ToolPage::SaveContinuity));
                }
            });
            ui.add_space(10.0);
            let shown: Vec<&ShownSession> =
                loaded.sessions.iter().filter(|s| filter.shows(s)).collect();
            if shown.is_empty() {
                widgets::empty_state(
                    ui,
                    "Nothing here yet",
                    "Games you start from EmuWiz appear here, with how long you played.",
                    None,
                );
            }
            for session in shown {
                let id = session.record.game.library_id;
                let game = id.and_then(|id| library.game(id));
                let name = display_name(session, game.map(|g| g.title.as_str()));
                let shown_game = session.game_shown.then_some(game).flatten();
                ui.push_id(&session.record.session_id, |ui| {
                    page_kit::card_frame(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            match shown_game {
                                Some(game) => self.picture(ui, game, Kind::Cover, COVER),
                                None => {
                                    let (rect, _) =
                                        ui.allocate_exact_size(COVER, egui::Sense::hover());
                                    ui.painter().rect_filled(
                                        rect,
                                        10.0,
                                        crate::ui::theme::blue::RAISED_SURFACE,
                                    );
                                    paint_icon(
                                        ui.painter(),
                                        NavIcon::Controller,
                                        egui::Rect::from_center_size(
                                            rect.center(),
                                            egui::vec2(44.0, 44.0),
                                        ),
                                        crate::ui::theme::blue::SECONDARY_TEXT,
                                    );
                                }
                            }
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&name).size(page_kit::H3).strong());
                                let emulator = if session.record.launch.emulator.is_empty() {
                                    "Emulator not recorded"
                                } else {
                                    session.record.launch.emulator.as_str()
                                };
                                ui.label(RichText::new(emulator).size(page_kit::BODY));
                                ui.label(RichText::new(played_words(session)).size(page_kit::BODY));
                                if did_not_start(session) {
                                    page_kit::status_chip(ui, "Did not start", Chip::Attention);
                                } else if session.record.forced_by_emuwiz() {
                                    page_kit::status_chip(ui, "Closed by force", Chip::Attention);
                                    ui.label(
                                        RichText::new(
                                            "The last in-game save may not have been written.",
                                        )
                                        .size(page_kit::BODY),
                                    );
                                } else if session.record.save_write_failed().is_some() {
                                    page_kit::status_chip(
                                        ui,
                                        "A save was not written",
                                        Chip::Attention,
                                    );
                                } else if let Some(end) = session.record.end.as_ref()
                                    && end.abnormal()
                                {
                                    page_kit::status_chip(
                                        ui,
                                        "Ended unexpectedly",
                                        Chip::Attention,
                                    );
                                }
                                // Only for a game whose name may be shown.
                                if session.game_shown && may_be_confirmed(session) {
                                    ui.horizontal_wrapped(|ui| {
                                        let id = &session.record.session_id;
                                        if let Some(standing) = session.confirmed {
                                            let (words, _) = confirmed_label(standing);
                                            let chip = match standing {
                                                Standing::Same => Chip::Good,
                                                _ => Chip::Neutral,
                                            };
                                            page_kit::status_chip(ui, words, chip);
                                            if ui.small_button("Take back").clicked() {
                                                said = Some((id.clone(), false));
                                            }
                                        } else if ui
                                            .small_button(IT_WORKED)
                                            .on_hover_text(WHY_CONFIRM)
                                            .clicked()
                                        {
                                            said = Some((id.clone(), true));
                                        }
                                        if loaded.not_kept.as_ref() == Some(id) {
                                            ui.label("EmuWiz could not save that. Try again.");
                                        }
                                    });
                                }
                                ui.add_space(6.0);
                                let id = shown_game.map(|g| g.archive.id);
                                let replay = ui
                                    .add_enabled_ui(id.is_some(), |ui| {
                                        page_kit::primary_button(
                                            ui,
                                            if did_not_start(session) {
                                                "Try again"
                                            } else {
                                                "Replay"
                                            },
                                        )
                                    })
                                    .inner
                                    .on_disabled_hover_text(
                                        "This game is not in your Library, or its name is hidden.",
                                    );
                                if replay.clicked()
                                    && let Some(game) = id
                                {
                                    open = Some(Route::Task {
                                        section: Section::Launch,
                                        game,
                                    });
                                }
                            });
                        });
                    });
                });
                ui.add_space(8.0);
            }
        } else if self.tools.save_continuity.is_inert() {
            widgets::empty_state(
                ui,
                "Nothing to show",
                "The play-history folder is not available in this profile.",
                None,
            );
        } else {
            ui.label("Reading what was played…");
        }
        self.tools.save_continuity.loaded = loaded;
        self.tools.played_filter = filter;
        if let Some((session, worked)) = said {
            self.tools
                .save_continuity
                .confirm(ui.ctx(), &session, worked);
        } else if refresh {
            self.tools.save_continuity.reload(ui.ctx());
        }
        if let Some(route) = open {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::save_continuity_page::load;
    use super::*;
    use archivefs_core::save_continuity::session::{
        SaveMark, SessionGame, SessionJournal, SessionLaunch,
    };

    fn two_launches(root: &std::path::Path) {
        let journal = SessionJournal::open(root, "dev").unwrap();
        let ask = |title: &str| {
            journal
                .request(
                    SessionGame {
                        title: title.into(),
                        ..Default::default()
                    },
                    SessionLaunch {
                        emulator: "RetroArch".into(),
                        profile: "native".into(),
                        ..Default::default()
                    },
                    Vec::<SaveMark>::new(),
                )
                .unwrap()
        };
        let broken = ask("Broken Game");
        journal
            .mark_never_started(&broken.session_id, "test")
            .unwrap();
        ask("Fine Game");
    }

    #[test]
    fn a_launch_that_never_started_is_kept_apart_from_games_played() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        two_launches(&root);
        let loaded = load(&root);
        let failed: Vec<_> = loaded
            .sessions
            .iter()
            .filter(|s| did_not_start(s))
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].record.game.title, "Broken Game");
        let played: Vec<_> = loaded
            .sessions
            .iter()
            .filter(|s| Filter::Played.shows(s))
            .collect();
        assert_eq!(played.len(), 1);
        assert_eq!(played[0].record.game.title, "Fine Game");
        assert_eq!(
            loaded
                .sessions
                .iter()
                .filter(|s| Filter::All.shows(s))
                .count(),
            2
        );
        assert_eq!(
            loaded
                .sessions
                .iter()
                .filter(|s| Filter::DidNotStart.shows(s))
                .count(),
            1
        );
    }

    #[test]
    fn dates_read_as_day_month_year_and_a_24_hour_clock() {
        assert_eq!(clock_words(2026, 11, 8, 13, 5), "8 Dec 2026, 13:05");
        assert_eq!(clock_words(2026, 0, 31, 0, 0), "31 Jan 2026, 00:00");
        assert!(!when_local(1_765_200_000).contains("UTC"));
    }

    #[test]
    fn a_hidden_game_is_never_named() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        two_launches(&root);
        let mut loaded = load(&root);
        let session = &mut loaded.sessions[0];
        session.game_shown = false;
        assert_eq!(display_name(session, Some("Secret Title")), "A game");
        session.game_shown = true;
        assert_eq!(
            display_name(session, Some("Library Title")),
            "Library Title"
        );
        assert_eq!(display_name(session, None), session.record.game.title);
    }
}
