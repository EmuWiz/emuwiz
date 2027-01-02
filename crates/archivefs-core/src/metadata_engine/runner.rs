//! The one place the engine's providers are put together for a run.
//!
//! The command line and the window both ask the engine the same way: the
//! saved policy decides which providers are asked and in what order (only
//! those the owner agreed to, see `ProviderPolicy::askable_order`), every
//! request goes through the process-wide limiter, and one run at a time
//! works in the engine folder. This module builds exactly that and hands the
//! ready [`Scraper`] to the caller, so neither caller builds its own.
//!
//! A provider that asks a web address (TheGamesDB, SteamGridDB, IGDB) gets
//! a transport limited as that provider; the artwork downloader gets one
//! limited by the provider each picture's host belongs to. Nothing here
//! reads a key's value: a key is loaded by [`ProviderKey`] and only used by
//! the provider that holds it.

use std::path::Path;

use super::assets::{AssetCache, AssetDownloader, DownloadQueue};
use super::engine::Scraper;
use super::http::{EngineTransport, UreqEngineTransport};
use super::keys::{ProviderKey, load_provider_key_files};
use super::limiter::{
    LimitedEngineTransport, LimitedHasheousTransport, Priority, RequestLimiter,
    RoutedEngineTransport, limited_screenscraper_transport,
};
use super::policy::{ProviderPolicy, load_policy};
use super::provider::ScrapeProvider;
use super::provider_registry::load_credential;
use super::providers::hasheous::HasheousBridge;
use super::providers::igdb::Igdb;
use super::providers::libretro_thumbnails::LibretroThumbnails;
use super::providers::romm::RommCacheProvider;
use super::providers::screenscraper::ScreenScraperProvider;
use super::providers::steamgriddb::SteamGridDb;
use super::providers::thegamesdb::TheGamesDb;
use super::store::MetadataStore;
use super::{EngineLock, default_engine_root};
use crate::identity_source::cache::{IdentityCacheLocation, load_cache};
use crate::identity_source::hasheous::client::{HasheousTransport, UreqTransport as HasheousUreq};
use crate::identity_source::model::IdentityProvider;
use crate::identity_source::screenscraper::{
    ScreenScraperClient, ScreenScraperConfig, ScreenScraperCredentials,
};
use crate::metadata_aggregation::Provider;

/// How one run is set up.
#[derive(Clone, Copy)]
pub struct RunSettings<'a> {
    /// The engine folder (store, artwork cache, policy, limiter state).
    pub engine_root: &'a Path,
    /// `Foreground` when a person is waiting for this game, `Background` for
    /// a batch, which gives way when the person is present.
    pub priority: Priority,
    /// Queue pictures for later instead of downloading them now.
    pub queue_artwork: bool,
    /// The person's ScreenScraper sign-in, when the window has it. Without it
    /// ScreenScraper is not asked.
    pub screenscraper: Option<&'a ScreenScraperCredentials>,
}

/// The user's Hasheous application key, when one is set and usable.
/// Without one Hasheous is asked without a key, as it allows; a key file
/// that cannot be used is reported once (by path and reason, never its
/// contents) and Hasheous is asked without it.
pub fn optional_hasheous_key(
    path: Option<&Path>,
    note: &mut dyn FnMut(&str),
) -> Option<ProviderKey> {
    let path = path?;
    match ProviderKey::load("Hasheous", Some(path)) {
        Ok(key) => Some(key),
        Err(why) => {
            note(&format!(
                "Hasheous application key not used: {why}. Hasheous is asked without it."
            ));
            None
        }
    }
}

/// The engine folder the window and the command line share.
pub fn engine_root() -> Result<std::path::PathBuf, String> {
    default_engine_root()
}

/// Builds the engine for one run and calls `run` with it. Only one run works
/// in the engine folder at a time, in any EmuWiz process; a second one is
/// told so. `note` receives plain-words notices (a key that could not be
/// used, a key a provider refused); never a key's value.
pub fn with_engine<R>(
    settings: RunSettings<'_>,
    note: &mut dyn FnMut(&str),
    run: impl FnOnce(&Scraper<'_>, &MetadataStore, &ProviderPolicy) -> R,
) -> Result<R, String> {
    build_and_run(
        settings,
        note,
        &UreqEngineTransport::new,
        HasheousUreq::default(),
        true,
        run,
    )
}

/// The same run over transports the caller supplies, so a test can press a
/// button and see an answer without any request leaving the machine. Compiled
/// only with the `test-support` feature; the shipped program has no such way
/// in. ScreenScraper is not available here (it has its own transport): a run
/// that supplies its sign-in is refused.
#[cfg(feature = "test-support")]
pub fn with_engine_over<R, T: EngineTransport, H: HasheousTransport>(
    settings: RunSettings<'_>,
    note: &mut dyn FnMut(&str),
    make_transport: &dyn Fn() -> T,
    hasheous_transport: H,
    run: impl FnOnce(&Scraper<'_>, &MetadataStore, &ProviderPolicy) -> R,
) -> Result<R, String> {
    if settings.screenscraper.is_some() {
        return Err("ScreenScraper cannot be used with supplied transports".to_string());
    }
    build_and_run(
        settings,
        note,
        make_transport,
        hasheous_transport,
        false,
        run,
    )
}

fn build_and_run<R, T: EngineTransport, H: HasheousTransport>(
    settings: RunSettings<'_>,
    note: &mut dyn FnMut(&str),
    make_transport: &dyn Fn() -> T,
    hasheous_base: H,
    screenscraper_allowed: bool,
    run: impl FnOnce(&Scraper<'_>, &MetadataStore, &ProviderPolicy) -> R,
) -> Result<R, String> {
    let root = settings.engine_root;
    let _job = EngineLock::try_job(root)?;
    let policy = load_policy(root)?;
    let store = MetadataStore::new(root);
    let key_files = load_provider_key_files(root)?;
    let assets = AssetCache::new(root);
    let automatic = super::catch_up::CatchUpSettings::load(root);
    let limiter = RequestLimiter::shared(root)
        .for_one_run()
        .with_background_limits(automatic.daily_limits.clone())
        .with_background_total(automatic.daily_total);
    super::providers::igdb::register_limits(&limiter);
    let limited = |provider: Provider| {
        LimitedEngineTransport::new(
            make_transport(),
            limiter.clone(),
            provider,
            settings.priority,
        )
    };

    let hasheous_transport =
        LimitedHasheousTransport::new(hasheous_base, limiter.clone(), settings.priority);
    let hasheous_key = match load_credential(root, Provider::Hasheous) {
        Ok(key) => Some(key),
        Err(_) => optional_hasheous_key(key_files.hasheous_key_file.as_deref(), note),
    };
    let hasheous = HasheousBridge::new(&hasheous_transport).with_client_key(hasheous_key);
    let thumbnails = LibretroThumbnails;
    let thegamesdb_transport = limited(Provider::TheGamesDb);
    let thegamesdb = TheGamesDb::new(
        &thegamesdb_transport,
        load_credential(root, Provider::TheGamesDb),
        root,
    )
    .automatic(settings.priority == Priority::Background);
    // IGDB is POST-only; its credentials come from the private secrets folder.
    let igdb_transport = limited(Provider::Igdb);
    let igdb = Igdb::new(&igdb_transport, load_credential(root, Provider::Igdb));
    let steamgriddb_transport = limited(Provider::SteamGridDb);
    let steamgriddb = SteamGridDb::new(
        &steamgriddb_transport,
        load_credential(root, Provider::SteamGridDb),
    );
    let screenscraper_client = settings
        .screenscraper
        .filter(|_| screenscraper_allowed)
        .map(|credentials| {
            ScreenScraperClient::new(
                ScreenScraperConfig {
                    enabled: true,
                    ..ScreenScraperConfig::default()
                },
                Some(credentials.clone()),
                limited_screenscraper_transport(settings.priority),
            )
        });
    let screenscraper = screenscraper_client
        .as_ref()
        .map(ScreenScraperProvider::new);
    let romm_cache = crate::identity_source::settings::default_identity_root()
        .ok()
        .and_then(|identity_root| {
            load_cache(
                &IdentityCacheLocation::new(&identity_root, IdentityProvider::Romm),
                None,
            )
            .ok()
        });
    let romm = RommCacheProvider::new(romm_cache.as_ref());
    let mut providers: Vec<&dyn ScrapeProvider> = vec![
        &hasheous,
        &thumbnails,
        &thegamesdb,
        &igdb,
        &steamgriddb,
        &romm,
    ];
    if let Some(screenscraper) = &screenscraper {
        providers.push(screenscraper);
    }
    let download_transport =
        RoutedEngineTransport::new(make_transport(), limiter.clone(), settings.priority);
    let downloader = AssetDownloader::new(&assets, &download_transport);
    let queue = DownloadQueue::new(root);
    // A provider's rate-limit pause holds across batches and runs.
    let scraper = Scraper::new(&store, &assets, &policy, providers)
        .with_downloads(
            (!settings.queue_artwork).then_some(&downloader),
            Some(&queue),
        )
        .with_saved_pauses(root)?;
    // The one gate for everything nobody pressed a button for.
    if settings.priority == Priority::Background {
        let mut may_ask = automatic.may_ask(root, &policy);
        may_ask.push(Provider::Romm);
        scraper.ask_only(may_ask);
    }
    let result = run(&scraper, &store, &policy);
    if hasheous.key_refused() {
        note(
            "Hasheous refused the application key, so it was asked without it. \
             Put a working key in the key file, or remove it with \
             `metadata key-file hasheous --clear`.",
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With nothing agreed and no keys, a run asks the network for nothing:
    /// every online provider is either waiting for agreement or not
    /// configured, and the run still completes.
    #[test]
    fn a_run_in_an_empty_engine_folder_builds_and_asks_nobody_over_the_network() {
        let root = tempfile::tempdir().unwrap();
        let mut notes = Vec::new();
        let built = with_engine(
            RunSettings {
                engine_root: root.path(),
                priority: Priority::Foreground,
                queue_artwork: true,
                screenscraper: None,
            },
            &mut |note| notes.push(note.to_string()),
            |_scraper, _store, policy| policy.askable_order(),
        )
        .unwrap();
        assert!(
            !built.contains(&Provider::Hasheous),
            "a provider that is sent checksums waits for the owner's agreement: {built:?}"
        );
        assert!(notes.is_empty(), "{notes:?}");
    }

    /// Two runs at once in one folder are refused, so the window and the
    /// command line cannot work in it together.
    #[test]
    fn a_second_run_in_the_same_folder_is_refused_while_one_is_working() {
        let root = tempfile::tempdir().unwrap();
        let settings = RunSettings {
            engine_root: root.path(),
            priority: Priority::Foreground,
            queue_artwork: true,
            screenscraper: None,
        };
        let inner = with_engine(settings, &mut |_| {}, |_, _, _| {
            with_engine(settings, &mut |_| {}, |_, _, _| ()).is_err()
        })
        .unwrap();
        assert!(inner, "the second run must be refused");
    }

    /// The supplied-transport route builds the same engine and sends nothing
    /// while nobody has agreed; a supplied route never takes ScreenScraper's sign-in.
    #[cfg(feature = "test-support")]
    #[test]
    fn a_run_over_supplied_transports_asks_nobody_while_nobody_has_agreed() {
        struct Never;
        impl EngineTransport for Never {
            fn get(
                &self,
                _request: &crate::metadata_engine::http::HttpRequest<'_>,
            ) -> Result<crate::metadata_engine::http::HttpReply, String> {
                panic!("nothing was agreed, so nothing may be asked");
            }
        }
        let root = tempfile::tempdir().unwrap();
        let settings = RunSettings {
            engine_root: root.path(),
            priority: Priority::Foreground,
            queue_artwork: true,
            screenscraper: None,
        };
        let asked = with_engine_over(
            settings,
            &mut |_| {},
            &|| Never,
            HasheousUreq::default(),
            |_, _, policy| policy.askable_order(),
        )
        .unwrap();
        assert!(!asked.contains(&Provider::Hasheous));
    }

    #[test]
    fn every_background_run_goes_through_the_one_gate() {
        let root = tempfile::tempdir().unwrap();
        let only = |priority| {
            with_engine_over(
                RunSettings {
                    engine_root: root.path(),
                    priority,
                    queue_artwork: true,
                    screenscraper: None,
                },
                &mut |_| {},
                &UreqEngineTransport::new,
                HasheousUreq::default(),
                |scraper, _, _| scraper.asks_only(),
            )
            .unwrap()
        };
        assert_eq!(only(Priority::Foreground), None, "a person decides alone");
        let asked = only(Priority::Background).unwrap();
        assert!(asked.contains(&Provider::LibretroThumbnails));
        assert!(!asked.contains(&Provider::SteamGridDb));
        assert!(!asked.contains(&Provider::TheGamesDb));
    }
}
