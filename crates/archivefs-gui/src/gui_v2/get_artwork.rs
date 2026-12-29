//! "Get artwork for this game": the metadata engine run for one game, asking
//! the providers in the set order for what is still missing. Every request
//! goes through the shared limiter. Nothing runs until the button is pressed,
//! and the person's own choices are never replaced.

use super::library::Game;
use super::media_sources::MediaIndex;
use archivefs_core::PersistedArchive;
use archivefs_core::game_identity_view::GameIdentityView;
use archivefs_core::identity_source::cache::{IdentityCacheLocation, load_cache};
use archivefs_core::identity_source::hasheous::client::UreqTransport as HasheousTransport;
use archivefs_core::identity_source::model::IdentityProvider;
use archivefs_core::identity_source::screenscraper::{
    ScreenScraperClient, ScreenScraperConfig, ScreenScraperCredentials,
};
use archivefs_core::metadata_aggregation::{AssetKind, Provider};
use archivefs_core::metadata_engine::{
    EngineLock,
    assets::{AssetCache, AssetDownloader, DownloadQueue},
    default_engine_root,
    engine::{KnownFacts, ScrapeReport, ScrapeRequest, Scraper},
    evidence::{GameEvidence, evidence_from_view},
    http::UreqEngineTransport,
    keys::{ProviderKey, load_provider_key_files},
    limiter::{
        LimitedEngineTransport, Priority, RequestLimiter, RoutedEngineTransport,
        limited_screenscraper_transport,
    },
    now_unix,
    policy::load_policy,
    provider::ScrapeProvider,
    providers::{
        hasheous::HasheousBridge,
        igdb::{self, Igdb},
        libretro_thumbnails::LibretroThumbnails,
        romm::RommCacheProvider,
        screenscraper::ScreenScraperProvider,
        steamgriddb::SteamGridDb,
        thegamesdb::TheGamesDb,
    },
    store::{GameRecord, MetadataStore},
};
use eframe::egui;
use std::collections::HashSet;
use std::path::Path;
use std::sync::mpsc;

type Limited = LimitedEngineTransport<UreqEngineTransport>;

fn limited(engine: &Path, provider: Provider) -> Limited {
    LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        RequestLimiter::shared(engine),
        provider,
        Priority::Foreground,
    )
}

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
        AssetKind::Hero => "Background",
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
        AssetKind::Hero,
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
    let root = default_engine_root()?;
    let mut evidence = evidence_of(&archive)?;
    evidence.send_unverified_name = by_file_name;
    // One scrape or download run at a time, in any EmuWiz process.
    let _job = EngineLock::try_job(&root)?;
    let policy = load_policy(&root)?;
    let store = MetadataStore::new(&root);
    let keys = load_provider_key_files(&root)?;
    let assets = AssetCache::new(&root);
    let hasheous_transport = HasheousTransport::default();
    let hasheous_key = keys
        .hasheous_key_file
        .as_deref()
        .and_then(|path| ProviderKey::load("Hasheous", Some(path)).ok());
    let hasheous = HasheousBridge::new(&hasheous_transport).with_client_key(hasheous_key);
    let thumbnails = LibretroThumbnails;
    let tgdb_transport = limited(&root, Provider::TheGamesDb);
    let thegamesdb = TheGamesDb::new(
        &tgdb_transport,
        ProviderKey::load("TheGamesDB", keys.thegamesdb_key_file.as_deref()),
        &root,
    );
    let sgdb_transport = limited(&root, Provider::SteamGridDb);
    let config = archivefs_core::app_dirs::config_dir().ok();
    let steamgriddb = SteamGridDb::new(
        &sgdb_transport,
        super::steamgriddb_panel::read_key(config.as_deref(), keys.steamgriddb_key_file.as_deref()),
    );
    let screenscraper_client = screenscraper.map(|credentials| {
        ScreenScraperClient::new(
            ScreenScraperConfig {
                enabled: true,
                ..ScreenScraperConfig::default()
            },
            Some(credentials),
            limited_screenscraper_transport(Priority::Foreground),
        )
    });
    let screenscraper = screenscraper_client
        .as_ref()
        .map(ScreenScraperProvider::new);
    igdb::register_limits(&RequestLimiter::shared(&root));
    let igdb_transport = limited(&root, Provider::Igdb);
    let igdb = Igdb::new(
        &igdb_transport,
        match config.as_deref() {
            Some(config) => ProviderKey::load_private_in(config, Provider::Igdb),
            None => Err("EmuWiz has no settings folder".to_string()),
        },
    );
    let romm_cache = archivefs_core::identity_source::settings::default_identity_root()
        .ok()
        .and_then(|root| {
            load_cache(
                &IdentityCacheLocation::new(&root, IdentityProvider::Romm),
                None,
            )
            .ok()
        });
    let romm = RommCacheProvider::new(romm_cache.as_ref());
    let mut providers: Vec<&dyn ScrapeProvider> = vec![
        &hasheous,
        &thumbnails,
        &thegamesdb,
        &steamgriddb,
        &igdb,
        &romm,
    ];
    if let Some(screenscraper) = &screenscraper {
        providers.push(screenscraper);
    }
    // Each file is counted against the provider whose picture host it names.
    let by_host = RoutedEngineTransport::new(
        UreqEngineTransport::new(),
        RequestLimiter::shared(&root),
        Priority::Foreground,
    );
    let downloader = AssetDownloader::new(&assets, &by_host);
    let queue = DownloadQueue::new(&root);
    let report = Scraper::new(&store, &assets, &policy, providers)
        .with_downloads(Some(&downloader), Some(&queue))
        .with_saved_pauses(&root)?
        .scrape_game(
            &evidence,
            &known,
            &ScrapeRequest::default(),
            now_unix(),
            None,
        )?;
    let supplied = suppliers(&store.load(&report.key)?, &policy.enabled_order());
    Ok((report, supplied))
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
            " Some matches were not certain and were not used: use Choose artwork to pick.",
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
        assert!(said.contains("Choose artwork"));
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
