//! "Get artwork for this game": the metadata engine run for one game, asking
//! the providers in the set order for what is still missing. Every request
//! goes through the shared limiter. Nothing runs until the button is pressed,
//! and the person's own choices are never replaced.

use super::library::Game;
use super::media_sources::MediaIndex;
use archivefs_core::PersistedArchive;
use archivefs_core::game_identity_view::GameIdentityView;
use archivefs_core::identity_source::screenscraper::ScreenScraperCredentials;
use archivefs_core::metadata_aggregation::{AssetKind, Provider};
use archivefs_core::metadata_engine::{
    engine::{KnownFacts, ScrapeReport, ScrapeRequest},
    evidence::{GameEvidence, evidence_from_view},
    limiter::Priority,
    now_unix,
    providers::igdb,
    runner::{RunSettings, engine_root, with_engine},
    store::GameRecord,
};
use eframe::egui;
use std::collections::HashSet;
use std::sync::mpsc;

fn evidence_of(archive: &PersistedArchive) -> Result<GameEvidence, String> {
    let path = archivefs_core::default_database_path().map_err(|error| error.to_string())?;
    let database =
        archivefs_core::Database::open_read_only(&path).map_err(|error| error.to_string())?;
    let sources: HashSet<String> = database
        .library_dat_identities_for_item(archive.id)
        .map(|rows| rows.into_iter().map(|row| row.source.source_id).collect())
        .unwrap_or_default();
    let configured = archivefs_core::dat::sources::default_dat_sources_config_path()
        .map(|path| {
            archivefs_core::dat::configured_catalogues::load_configured_catalogues_among(
                &path,
                Some(&sources),
            )
        })
        .unwrap_or_default();
    // A view that cannot be built means "nothing verified", never a guess.
    let view =
        GameIdentityView::load_with_lookup(&database, archive, &configured).unwrap_or_default();
    Ok(evidence_from_view(archive, &view))
}

/// What is already here (local files, earlier answers): it is not asked for.
fn held(index: Option<&MediaIndex>, game: &Game) -> KnownFacts {
    let Some(index) = index else {
        return KnownFacts::default();
    };
    let resolved = index.resolved_for(game);
    KnownFacts {
        fields: resolved.fields.keys().copied().collect(),
        assets: resolved.artwork.keys().copied().collect(),
    }
}

fn kind_name(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::CoverFront => "Cover",
        AssetKind::Screenshot => "Screenshot",
        AssetKind::HeroBackground => "Background",
        AssetKind::Logo => "Logo",
        AssetKind::Icon => "Icon",
        _ => "Other picture",
    }
}

/// Who supplied each kind of picture, and the credit each of them asks for.
fn suppliers(record: &GameRecord, order: &[Provider]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut named = Vec::new();
    for kind in [
        AssetKind::CoverFront,
        AssetKind::Screenshot,
        AssetKind::HeroBackground,
        AssetKind::Logo,
        AssetKind::Icon,
    ] {
        if record.manual_assets.contains_key(&kind) {
            lines.push(format!("{}: your own choice", kind_name(kind)));
            continue;
        }
        let from = order.iter().copied().find(|provider| {
            record.providers.get(provider).is_some_and(|answer| {
                answer.state.is_used() && answer.assets.iter().any(|asset| asset.kind == kind)
            })
        });
        if let Some(from) = from {
            lines.push(format!("{}: {}", kind_name(kind), from.label()));
            named.push(from);
        }
    }
    if named.contains(&Provider::SteamGridDb) {
        lines.push(archivefs_core::metadata_engine::providers::steamgriddb::CREDIT.to_string());
    }
    if record
        .providers
        .get(&Provider::Igdb)
        .is_some_and(|answer| answer.state.is_used())
    {
        lines.push(igdb::CREDIT.to_string());
    }
    lines
}

/// What one run needs from the window.
struct Asked {
    archive: PersistedArchive,
    by_file_name: bool,
    known: KnownFacts,
    screenscraper: Option<ScreenScraperCredentials>,
}

fn fetch(asked: Asked) -> Result<(ScrapeReport, Vec<String>), String> {
    let Asked {
        archive,
        by_file_name,
        known,
        screenscraper,
    } = asked;
    let root = engine_root()?;
    let mut evidence = evidence_of(&archive)?;
    evidence.send_unverified_name = by_file_name;
    // The engine's one runner: consent, limits, keys and the one-run lock.
    let mut notes = Vec::new();
    let (report, mut lines) = with_engine(
        RunSettings {
            engine_root: &root,
            priority: Priority::Foreground,
            queue_artwork: false,
            screenscraper: screenscraper.as_ref(),
        },
        &mut |note| notes.push(note.to_string()),
        |scraper, store, policy| {
            let report = scraper.scrape_game(
                &evidence,
                &known,
                &ScrapeRequest::default(),
                now_unix(),
                None,
            )?;
            let supplied = suppliers(&store.load(&report.key)?, &policy.enabled_order());
            Ok::<_, String>((report, supplied))
        },
    )??;
    lines.append(&mut notes);
    Ok((report, lines))
}

/// What the person is told afterwards.
fn summary(downloaded: usize, queued: usize, suggestions: usize, missing: usize) -> String {
    let mut said = match downloaded {
        0 => "No new picture was found.".to_string(),
        1 => "1 new picture was saved.".to_string(),
        many => format!("{many} new pictures were saved."),
    };
    if queued > 0 {
        said.push_str(&format!(" {queued} more will be fetched later."));
    }
    if suggestions > 0 {
        said.push_str(
            " Some matches were not certain and were not used: use Search below to pick one.",
        );
    }
    if missing > 0 {
        said.push_str(" Some kinds of picture are still missing.");
    }
    said
}

#[derive(Default)]
pub(super) struct State {
    by_file_name: bool,
    note: Option<(i64, String)>,
    working: Option<(i64, mpsc::Receiver<Result<String, String>>)>,
}

impl State {
    /// Takes a finished run in. `true` when the stored pictures may differ.
    fn receive(&mut self) -> bool {
        let Some((game, working)) = &self.working else {
            return false;
        };
        let said = match working.try_recv() {
            Ok(Ok(said)) | Ok(Err(said)) => said,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => "That stopped. Try again.".to_string(),
        };
        self.note = Some((*game, said));
        self.working = None;
        true
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        index: Option<&MediaIndex>,
        screenscraper: Option<ScreenScraperCredentials>,
    ) -> bool {
        let changed = self.receive();
        let id = game.archive.id;
        ui.horizontal_wrapped(|ui| {
            let idle = self.working.is_none();
            if ui
                .add_enabled(idle, egui::Button::new("Get artwork for this game"))
                .on_hover_text(
                    "Asks your artwork providers about this one game. Its checksums go to \
                     Hasheous, and its verified catalogue name to the others.",
                )
                .clicked()
            {
                let asked = Asked {
                    archive: game.archive.clone(),
                    by_file_name: self.by_file_name,
                    known: held(index, game),
                    screenscraper,
                };
                let (send, receive) = mpsc::channel();
                let context = ui.ctx().clone();
                std::thread::spawn(move || {
                    let said = fetch(asked).map(|(report, supplied)| {
                        let mut said = summary(
                            report.downloaded,
                            report.queued,
                            report.suggestions,
                            report.missing_assets.len(),
                        );
                        for line in supplied {
                            said.push('\n');
                            said.push_str(&line);
                        }
                        said
                    });
                    let _ = send.send(said);
                    context.request_repaint();
                });
                self.note = None;
                self.working = Some((id, receive));
            }
            ui.checkbox(&mut self.by_file_name, "Also search by the file's name");
            if !idle {
                ui.spinner();
                ui.label("Getting artwork…");
            }
        });
        if let Some((noted, note)) = &self.note
            && *noted == id
        {
            ui.add(egui::Label::new(note).wrap());
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_person_is_told_what_happened_in_plain_words() {
        assert_eq!(summary(0, 0, 0, 0), "No new picture was found.");
        let said = summary(2, 1, 1, 1);
        assert!(said.starts_with("2 new pictures were saved. 1 more will be fetched later."));
        assert!(said.contains("to pick one"));
    }

    #[test]
    fn an_answer_is_shown_only_for_the_game_it_was_asked_about() {
        let mut state = State::default();
        let (send, receive) = mpsc::channel();
        state.working = Some((1, receive));
        send.send(Err("no data folder".to_string())).unwrap();
        assert!(state.receive());
        assert_eq!(state.note, Some((1, "no data folder".to_string())));
        assert!(!state.receive());
    }
}
