//! `emuwiz-cli metadata`: the independent metadata and artwork engine.
//!
//! Reads the library database read-only. Writes only inside the engine's own
//! folder (`<data dir>/metadata-engine`): provider results, corrections,
//! downloaded artwork, settings. It never changes a game file, the library
//! database, a platform, a name or an identity result.
//!
//! Provider keys are never given on the command line: `key-file` records the
//! path of a file holding the key, and the key is read from it when needed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use archivefs_core::game_identity_view::GameIdentityView;
use archivefs_core::identity_source::cache::{IdentityCacheLocation, load_cache};
use archivefs_core::identity_source::hasheous::client::UreqTransport as HasheousUreq;
use archivefs_core::identity_source::model::IdentityProvider;
use archivefs_core::metadata_aggregation::{AggregationInput, AssetKind, MetadataField, Provider};
use archivefs_core::metadata_engine::assets::{AssetCache, AssetDownloader, DownloadQueue};
use archivefs_core::metadata_engine::engine::batches::{DEFAULT_BATCH_SIZE, LibraryRun};
use archivefs_core::metadata_engine::engine::{
    BulkItem, ProviderStep, ScrapeReport, ScrapeRequest, Scraper,
};
use archivefs_core::metadata_engine::evidence::{GameEvidence, GameKey, evidence_from_view};
use archivefs_core::metadata_engine::http::UreqEngineTransport;
use archivefs_core::metadata_engine::keys::{
    ProviderKey, load_provider_key_files, save_provider_key_files,
};
use archivefs_core::metadata_engine::limiter::{LimitedEngineTransport, Priority, RequestLimiter};
use archivefs_core::metadata_engine::policy::{
    SCRAPE_PROVIDERS, ScrapeMode, load_policy, save_policy,
};
use archivefs_core::metadata_engine::provider::ScrapeProvider;
use archivefs_core::metadata_engine::providers::hasheous::HasheousBridge;
use archivefs_core::metadata_engine::providers::igdb::Igdb;
use archivefs_core::metadata_engine::providers::libretro_thumbnails::LibretroThumbnails;
use archivefs_core::metadata_engine::providers::romm::RommCacheProvider;
use archivefs_core::metadata_engine::providers::steamgriddb::SteamGridDb;
use archivefs_core::metadata_engine::providers::thegamesdb::TheGamesDb;
use archivefs_core::metadata_engine::store::{
    GameRecord, MetadataStore, Reconciled, Suggestion, resolve_game, suggestions,
};
use archivefs_core::metadata_engine::{default_engine_root, now_unix};

type CliResult = Result<(), Box<dyn std::error::Error>>;

/// A sanity bound on one batch, not on a run: `--all` works through any
/// number of games batch by batch.
const MAX_BATCH_SIZE: usize = 100_000;

const USAGE: &str = "\
metadata status
metadata priority <provider>[,<provider>...]     highest priority first
metadata enable|disable <provider>
metadata mode missing-only|refresh
metadata key-file thegamesdb|steamgriddb|hasheous <path>|--clear
metadata scrape [--platform <id>] [--batch-size <n>] [--all] [--offset <n>] [--again]
                [--file <game>] [--fields-only] [--queue-artwork] [--search-by-file-name]
    Without --file: the next batch of <n> games (default 200; any size can be
    chosen) that have no stored result yet. The next run continues after the
    last batch; --all keeps going batch by batch until every game is done.
    A provider that asks EmuWiz to slow down stays paused across batches and
    runs. --again includes games already done; --offset skips games.
metadata downloads [--limit <n>]                  continue waiting artwork downloads
metadata show --file <game>
metadata set --file <game> <field> <value>        a correction that survives every refresh
metadata unset --file <game> <field>
metadata set-art --file <game> <kind> <picture>   the picture is read in place, never copied
metadata unset-art --file <game> <kind>
metadata confirm|dismiss --file <game> <provider> review a suggestion
Options: --root <engine folder>, --database <library database>

What a scrape sends, and to whom:
  hasheous             the game's MD5, SHA-1 and CRC only; your application key if
                       you set one (optional)
  libretro-thumbnails  the verified catalogue name and the system, as a picture address
  thegamesdb           a game id from Hasheous, or the verified catalogue name without
                       its tags plus the platform; your key
  steamgriddb          a game id from Hasheous, or the verified catalogue name without
                       its tags; your key
  romm                 nothing: it reads the RomM library already imported on this machine
A game that is not verified against a catalogue is looked up by its hashes only.
Its file name is sent to libretro-thumbnails, thegamesdb and steamgriddb only with
--search-by-file-name. File paths are never sent.

Hasheous works without an application key. To add one, sign in at hasheous.org,
create an app under Apps > New App and give it an API key, save the key in a file
only you can read (chmod 600), then run: metadata key-file hasheous <path>";

/// What each provider receives, for `status`.
fn sent_to(provider: Provider) -> &'static str {
    match provider {
        Provider::Hasheous => "sent: MD5, SHA-1 and CRC only; your application key if you set one",
        Provider::LibretroThumbnails => "sent: verified catalogue name + system (picture address)",
        Provider::TheGamesDb => {
            "sent: game id from Hasheous, or verified name without tags + platform; your key"
        }
        Provider::SteamGridDb => {
            "sent: game id from Hasheous, or verified name without tags; your key"
        }
        Provider::Romm => "sent: nothing",
        Provider::ScreenScraper => "sent: nothing from the command line",
        _ => "sent: nothing",
    }
}

struct Context {
    root: PathBuf,
    database: Option<PathBuf>,
}

pub fn run(args: Vec<String>) -> CliResult {
    let mut args = args;
    let root = match take_value(&mut args, "--root")? {
        Some(root) => PathBuf::from(root),
        None => default_engine_root()?,
    };
    let database = match take_value(&mut args, "--database")? {
        Some(path) => Some(PathBuf::from(path)),
        None => archivefs_core::default_database_path().ok(),
    };
    let context = Context { root, database };
    if args.is_empty() {
        return Err(format!("metadata requires a command\n{USAGE}").into());
    }
    let command = args.remove(0);
    match command.as_str() {
        "status" => status(&context, args),
        "priority" => priority(&context, args),
        "enable" | "disable" => toggle(&context, &command, args),
        "mode" => mode(&context, args),
        "key-file" => key_file(&context, args),
        "scrape" => scrape(&context, args),
        "downloads" => downloads(&context, args),
        "show" => show(&context, args),
        "set" | "unset" | "set-art" | "unset-art" | "confirm" | "dismiss" => {
            edit(&context, &command, args)
        }
        other => Err(format!("unknown metadata command {other:?}\n{USAGE}").into()),
    }
}

fn status(context: &Context, args: Vec<String>) -> CliResult {
    reject_extra(&args, "status")?;
    let policy = load_policy(&context.root)?;
    let keys = load_provider_key_files(&context.root)?;
    println!("Metadata engine folder: {}", context.root.display());
    println!(
        "Mode: {}",
        match policy.mode {
            ScrapeMode::MissingOnly => "missing-only (ask a provider only for what is missing)",
            ScrapeMode::Refresh => "refresh (ask every enabled provider again)",
        }
    );
    println!("Providers, highest priority first:");
    for (index, provider) in policy.order.iter().enumerate() {
        let setup = match provider {
            Provider::TheGamesDb => key_state(keys.thegamesdb_key_file.as_deref()),
            Provider::SteamGridDb => key_state(keys.steamgriddb_key_file.as_deref()),
            Provider::Hasheous => match keys.hasheous_key_file.as_deref() {
                None => {
                    "no account needed (optional application key: metadata key-file hasheous <path>)"
                }
                Some(path) if path.is_file() => "application key file set",
                Some(_) => "application key file set, but the file is missing; asked without a key",
            },
            Provider::ScreenScraper => {
                "account is set in EmuWiz Settings; not used from the command line"
            }
            Provider::Romm => "reads the imported RomM library; no network",
            _ => "no account needed",
        };
        println!(
            "  {}. {:<20} {:<9} {setup}",
            index + 1,
            provider.slug(),
            if policy.disabled.contains(provider) {
                "disabled"
            } else {
                "enabled"
            }
        );
        println!("     {}", sent_to(*provider));
    }
    println!(
        "A game that is not verified against a catalogue is looked up by its hashes only; \
         its file name is sent only with `metadata scrape --search-by-file-name`. \
         File paths are never sent."
    );
    let queue = DownloadQueue::new(&context.root).load()?;
    println!(
        "Artwork downloads: {} waiting, {} that cannot be downloaded",
        queue.pending.len(),
        queue.failed.len()
    );
    Ok(())
}

/// Says whether a key file is set, never anything about its contents.
fn key_state(path: Option<&Path>) -> &'static str {
    match path {
        None => "needs your own API key: metadata key-file <provider> <path>",
        Some(path) if path.is_file() => "key file set",
        Some(_) => "key file set, but the file is missing",
    }
}

fn scrape_provider(slug: &str) -> Result<Provider, String> {
    Provider::from_slug(slug)
        .filter(|provider| SCRAPE_PROVIDERS.contains(provider))
        .ok_or_else(|| {
            format!(
                "{slug:?} is not a metadata provider. Providers: {}",
                SCRAPE_PROVIDERS
                    .iter()
                    .map(|provider| provider.slug())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

fn priority(context: &Context, mut args: Vec<String>) -> CliResult {
    if args.len() != 1 {
        return Err("metadata priority takes one comma-separated list of providers".into());
    }
    let list = args.remove(0);
    let slugs: Vec<&str> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut policy = load_policy(&context.root)?;
    policy.set_order_from_slugs(&slugs)?;
    save_policy(&context.root, &policy)?;
    println!(
        "Provider priority: {}",
        policy
            .order
            .iter()
            .map(|provider| provider.slug())
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

fn toggle(context: &Context, command: &str, mut args: Vec<String>) -> CliResult {
    if args.len() != 1 {
        return Err(format!("metadata {command} takes one provider").into());
    }
    let provider = scrape_provider(&args.remove(0))?;
    let mut policy = load_policy(&context.root)?;
    if command == "disable" {
        policy.disabled.insert(provider);
    } else {
        policy.disabled.remove(&provider);
    }
    save_policy(&context.root, &policy)?;
    println!("{} is now {command}d.", provider.label());
    Ok(())
}

fn mode(context: &Context, mut args: Vec<String>) -> CliResult {
    if args.len() != 1 {
        return Err("metadata mode takes missing-only or refresh".into());
    }
    let mut policy = load_policy(&context.root)?;
    policy.mode = match args.remove(0).as_str() {
        "missing-only" => ScrapeMode::MissingOnly,
        "refresh" => ScrapeMode::Refresh,
        other => return Err(format!("unknown mode {other:?}: use missing-only or refresh").into()),
    };
    save_policy(&context.root, &policy)?;
    println!("Mode saved.");
    Ok(())
}

fn key_file(context: &Context, mut args: Vec<String>) -> CliResult {
    let clear = take_flag(&mut args, "--clear");
    if args.is_empty() || (clear && args.len() != 1) || (!clear && args.len() != 2) {
        return Err(
            "metadata key-file takes a provider and a path, or a provider and --clear".into(),
        );
    }
    let provider = scrape_provider(&args.remove(0))?;
    let mut files = load_provider_key_files(&context.root)?;
    let path = if clear {
        None
    } else {
        let path = PathBuf::from(args.remove(0));
        if !path.is_absolute() {
            return Err("give the key file as a full path".into());
        }
        // Checks the file is usable now; the key itself is not kept or shown.
        ProviderKey::load(provider.label(), Some(&path))?;
        Some(path)
    };
    match provider {
        Provider::TheGamesDb => files.thegamesdb_key_file = path,
        Provider::SteamGridDb => files.steamgriddb_key_file = path,
        Provider::Hasheous => files.hasheous_key_file = path,
        other => return Err(format!("{} does not use a key file", other.label()).into()),
    }
    save_provider_key_files(&context.root, &files)?;
    println!(
        "{} key file {}.",
        provider.label(),
        if clear {
            "cleared"
        } else {
            "saved (the key stays in that file)"
        }
    );
    Ok(())
}

/// The evidence for one game file: from the library database when the file
/// is catalogued there, otherwise from its path and name alone.
fn evidence_for_file(
    context: &Context,
    file: &Path,
) -> Result<GameEvidence, Box<dyn std::error::Error>> {
    if let Some(database_path) = context.database.as_deref().filter(|path| path.is_file()) {
        let database = archivefs_core::Database::open_read_only(database_path)?;
        if let Some(archive) = database
            .load_archives()?
            .into_iter()
            .find(|archive| archive.absolute_path == file)
        {
            return Ok(evidence_of(&database, &archive));
        }
    }
    let mut evidence = GameEvidence::new(GameKey::from_path(file));
    evidence.title_hint = file
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned());
    evidence.local_path = Some(file.to_path_buf());
    Ok(evidence)
}

fn evidence_of(
    database: &archivefs_core::Database,
    archive: &archivefs_core::PersistedArchive,
) -> GameEvidence {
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
        GameIdentityView::load_with_lookup(database, archive, &configured).unwrap_or_default();
    evidence_from_view(archive, &view)
}

fn describe_step(step: &ProviderStep) -> String {
    match step {
        ProviderStep::Used {
            new_lookup,
            downloaded,
            queued,
        } => format!(
            "used{}; {downloaded} picture(s) downloaded, {queued} queued",
            if *new_lookup {
                " (asked now)"
            } else {
                " (already stored)"
            }
        ),
        ProviderStep::Suggested { reason } => format!("kept as a suggestion to review: {reason}"),
        ProviderStep::NotFound => "does not know this game".to_string(),
        ProviderStep::NothingToAdd => "not asked: offers nothing that is still missing".to_string(),
        ProviderStep::AlreadyAsked => "not asked again: its earlier answer is stored".to_string(),
        ProviderStep::NotFoundRecently => {
            "not asked again: answered not found recently".to_string()
        }
        ProviderStep::Paused => "paused after a rate limit".to_string(),
        ProviderStep::NoClient => "not available from the command line".to_string(),
        ProviderStep::NotApplicable { detail }
        | ProviderStep::NotConfigured { detail }
        | ProviderStep::RateLimited { detail }
        | ProviderStep::Unavailable { detail } => detail.clone(),
    }
}

fn print_report(name: &str, report: &ScrapeReport) {
    println!("{name}");
    for (provider, step) in &report.steps {
        println!("  {:<20} {}", provider.label(), describe_step(step));
    }
    if !report.missing_fields.is_empty() || !report.missing_assets.is_empty() {
        let mut missing: Vec<&str> = report.missing_fields.iter().map(|f| f.label()).collect();
        missing.extend(report.missing_assets.iter().map(|kind| kind.label()));
        println!("  still missing: {}", missing.join(", "));
    }
}

/// What `metadata scrape` was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct ScrapeOptions {
    platform: Option<String>,
    batch_size: usize,
    offset: usize,
    all_batches: bool,
    again: bool,
    file: Option<PathBuf>,
    fields_only: bool,
    queue_artwork: bool,
    search_by_file_name: bool,
}

impl ScrapeOptions {
    fn parse(mut args: Vec<String>) -> Result<Self, String> {
        let platform = take_value(&mut args, "--platform")?;
        // `--limit` is the older name of `--batch-size`.
        let size = match take_value(&mut args, "--batch-size")? {
            Some(value) => Some(value),
            None => take_value(&mut args, "--limit")?,
        };
        let batch_size = match size {
            Some(value) => value
                .parse::<usize>()
                .map_err(|_| "--batch-size takes a whole number")?
                .clamp(1, MAX_BATCH_SIZE),
            None => DEFAULT_BATCH_SIZE,
        };
        let offset = match take_value(&mut args, "--offset")? {
            Some(value) => value
                .parse::<usize>()
                .map_err(|_| "--offset takes a whole number")?,
            None => 0,
        };
        let options = Self {
            platform,
            batch_size,
            offset,
            all_batches: take_flag(&mut args, "--all"),
            again: take_flag(&mut args, "--again"),
            file: take_value(&mut args, "--file")?.map(PathBuf::from),
            fields_only: take_flag(&mut args, "--fields-only"),
            queue_artwork: take_flag(&mut args, "--queue-artwork"),
            search_by_file_name: take_flag(&mut args, "--search-by-file-name"),
        };
        reject_extra(&args, "scrape")?;
        Ok(options)
    }
}

/// The user's Hasheous application key, when one is set and usable.
/// Without one Hasheous is asked without a key, as it allows; a key file
/// that cannot be used is reported once (by path and reason, never its
/// contents) and Hasheous is asked without it.
fn optional_hasheous_key(path: Option<&Path>) -> Option<ProviderKey> {
    let path = path?;
    match ProviderKey::load("Hasheous", Some(path)) {
        Ok(key) => Some(key),
        Err(why) => {
            eprintln!("Hasheous application key not used: {why}. Hasheous is asked without it.");
            None
        }
    }
}

fn scrape(context: &Context, args: Vec<String>) -> CliResult {
    let options = ScrapeOptions::parse(args)?;

    // One scrape or download run at a time, in any EmuWiz process.
    let _job = archivefs_core::metadata_engine::EngineLock::try_job(&context.root)?;
    let policy = load_policy(&context.root)?;
    let store = MetadataStore::new(&context.root);
    let key_files = load_provider_key_files(&context.root)?;
    let assets = AssetCache::new(&context.root);
    let transport = UreqEngineTransport::new();
    let hasheous_transport = HasheousUreq::default();
    let hasheous = HasheousBridge::new(&hasheous_transport).with_client_key(optional_hasheous_key(
        key_files.hasheous_key_file.as_deref(),
    ));
    let thumbnails = LibretroThumbnails;
    let thegamesdb = TheGamesDb::new(
        &transport,
        ProviderKey::load("TheGamesDB", key_files.thegamesdb_key_file.as_deref()),
        &context.root,
    );
    // IGDB is POST-only and always asks through the shared limiter; its
    // credentials come from the private secrets folder.
    let igdb_limiter = RequestLimiter::shared(&context.root);
    archivefs_core::metadata_engine::providers::igdb::register_limits(&igdb_limiter);
    let igdb_transport = LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        igdb_limiter,
        Provider::Igdb,
        Priority::Foreground,
    );
    let igdb = Igdb::new(&igdb_transport, ProviderKey::load_private(Provider::Igdb));
    let steamgriddb = SteamGridDb::new(
        &transport,
        ProviderKey::load("SteamGridDB", key_files.steamgriddb_key_file.as_deref()),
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
    let providers: Vec<&dyn ScrapeProvider> = vec![
        &hasheous,
        &thumbnails,
        &thegamesdb,
        &igdb,
        &steamgriddb,
        &romm,
    ];
    let downloader = AssetDownloader::new(&assets, &transport);
    let queue = DownloadQueue::new(&context.root);
    // A provider's rate-limit pause holds across batches and runs.
    let scraper = Scraper::new(&store, &assets, &policy, providers)
        .with_downloads(
            (!options.queue_artwork).then_some(&downloader),
            Some(&queue),
        )
        .with_saved_pauses(&context.root)?;
    let mut request = ScrapeRequest::default();
    if options.fields_only {
        request.want_assets.clear();
    }
    let result = scrape_with(context, &options, &scraper, &store, &request);
    if hasheous.key_refused() {
        eprintln!(
            "Hasheous refused the application key, so it was asked without it. \
             Put a working key in the key file, or remove it with \
             `metadata key-file hasheous --clear`."
        );
    }
    result
}

fn scrape_with(
    context: &Context,
    options: &ScrapeOptions,
    scraper: &Scraper<'_>,
    store: &MetadataStore,
    request: &ScrapeRequest,
) -> CliResult {
    // Pictures RetroArch already keeps for a verified game are used where
    // they are and never downloaded a second time.
    let local_thumbnails =
        archivefs_core::metadata_engine::local_thumbnails::LocalThumbnails::discover();
    if let Some(file) = &options.file {
        let mut evidence = evidence_for_file(context, file)?;
        // A file name leaves this machine only when asked for.
        evidence.send_unverified_name = options.search_by_file_name;
        let known = local_thumbnails.known_for(&evidence);
        let report = scraper.scrape_game(&evidence, &known, request, now_unix(), None)?;
        print_report(&file.display().to_string(), &report);
        return Ok(());
    }
    let database_path = context
        .database
        .as_deref()
        .ok_or("metadata scrape needs the library database")?;
    let database = archivefs_core::Database::open_read_only(database_path)?;
    let games: Vec<archivefs_core::PersistedArchive> = database
        .load_archives()?
        .into_iter()
        .filter(|archive| {
            options
                .platform
                .as_deref()
                .is_none_or(|wanted| archive.platform.as_deref() == Some(wanted))
        })
        .collect();
    // A refresh is meant to ask again, so it does not skip done games.
    let again = options.again || scraper.policy.mode == ScrapeMode::Refresh;
    let selection = format!(
        "platform={:?};file-names={}",
        options.platform, options.search_by_file_name
    );
    let name = |archive: &archivefs_core::PersistedArchive| {
        archive.absolute_path.to_string_lossy().into_owned()
    };
    let done = |archive: &archivefs_core::PersistedArchive| {
        matches!(
            store.find(None, &archive.absolute_path),
            Ok(Some(record)) if record.has_provider_answers()
        )
    };
    let mut item = |archive: &archivefs_core::PersistedArchive| {
        let mut evidence = evidence_of(&database, archive);
        evidence.send_unverified_name = options.search_by_file_name;
        let known = local_thumbnails.known_for(&evidence);
        BulkItem { evidence, known }
    };
    let report = scraper.run_library(
        LibraryRun {
            games: &games,
            name: &name,
            done: &done,
            item: &mut item,
            selection: &selection,
            batch_size: options.batch_size,
            offset: options.offset,
            again,
            all_batches: options.all_batches,
        },
        request,
        &context.root,
        &now_unix,
        None,
        &mut |batch, state| {
            if state.next_index % 25 == 0 || state.next_index == state.total {
                eprintln!(
                    "  batch {batch}: {} of {} games",
                    state.next_index, state.total
                );
            }
        },
    )?;
    if report.games == 0 && !report.stopped {
        println!("No games to scrape.");
        return Ok(());
    }
    println!(
        "{} games in {} batch(es) of up to {}: {} provider lookups, {} pictures downloaded, {} queued, {} suggestions to review, {} errors.",
        report.games,
        report.batches,
        options.batch_size,
        report.lookups,
        report.downloaded,
        report.queued,
        report.suggestions,
        report.errors
    );
    if report.stopped {
        println!("Stopped inside a batch. Run the same command again to continue it.");
    } else if report.pass_complete {
        println!("Every selected game has now been worked through.");
    } else {
        println!(
            "More games are waiting. Run the same command again for the next batch, \
             or add --all to keep going batch by batch."
        );
    }
    for provider in scraper.policy.enabled_order() {
        if let Some(until) = scraper.paused_until(provider, now_unix()) {
            println!(
                "{} asked EmuWiz to slow down; it is not asked again for {} more minute(s), in this or any later run.",
                provider.label(),
                until.saturating_sub(now_unix()).div_ceil(60)
            );
        }
    }
    Ok(())
}

fn downloads(context: &Context, mut args: Vec<String>) -> CliResult {
    let limit = match take_value(&mut args, "--limit")? {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| "--limit takes a whole number")?,
        None => 500,
    };
    reject_extra(&args, "downloads")?;
    let _job = archivefs_core::metadata_engine::EngineLock::try_job(&context.root)?;
    let assets = AssetCache::new(&context.root);
    let transport = UreqEngineTransport::new();
    let downloader = AssetDownloader::new(&assets, &transport);
    let report = DownloadQueue::new(&context.root).run(&downloader, now_unix(), limit, None)?;
    println!(
        "{} downloaded, {} cannot be downloaded, {} still waiting.",
        report.completed, report.failed, report.deferred
    );
    Ok(())
}

fn show(context: &Context, mut args: Vec<String>) -> CliResult {
    let file = take_value(&mut args, "--file")?
        .map(PathBuf::from)
        .ok_or("metadata show requires --file <game>")?;
    reject_extra(&args, "show")?;
    let evidence = evidence_for_file(context, &file)?;
    let store = MetadataStore::new(&context.root);
    let assets = AssetCache::new(&context.root);
    let policy = load_policy(&context.root)?;
    let reconciled = reconcile_for(&store, &evidence)?;
    let record = store.load(&evidence.key)?;
    println!("{}", file.display());
    if reconciled.merged {
        println!(
            "  What was stored for this file before it was identified is now part of its record."
        );
    }
    match &evidence.verified {
        Some(verified) => println!("  Verified name: {} ({})", verified.name, verified.source),
        None => println!("  Not verified against a catalogue."),
    }
    let resolved = resolve_game(&record, &assets, AggregationInput::default(), &policy);
    for (field, value) in &resolved.fields {
        // A provider title is shown for comparison only when the game has a
        // verified name; the user's own correction is always shown.
        if *field == MetadataField::Title
            && evidence.verified.is_some()
            && value.provenance.provider != Provider::Manual
        {
            continue;
        }
        println!(
            "  {:<13} {}   [{}: {}]",
            field.label(),
            value.value.replace('\n', " "),
            value.provenance.provider.label(),
            value.provenance.detail
        );
    }
    for (kind, artwork) in &resolved.artwork {
        println!(
            "  {:<13} {}   [{}]",
            kind.label(),
            artwork.path.display(),
            artwork.provenance.provider.label()
        );
    }
    print_conflicts(&record);
    for suggestion in suggestions(&record, evidence.verified.as_ref()) {
        match suggestion {
            Suggestion::UnconfirmedMatch {
                provider,
                title,
                reason,
                ..
            } => println!(
                "  To review: {} suggests {:?} ({reason}). metadata confirm|dismiss --file <game> {}",
                provider.label(),
                title.unwrap_or_default(),
                provider.slug()
            ),
            Suggestion::TitleDiffers {
                provider,
                provider_title,
                verified_name,
            } => println!(
                "  Note: {} calls this game {provider_title:?}; the verified name {verified_name:?} is kept.",
                provider.label()
            ),
        }
    }
    Ok(())
}

/// Merges what a game had stored under its path into its hash record, for
/// a game that has been identified since.
fn reconcile_for(store: &MetadataStore, evidence: &GameEvidence) -> Result<Reconciled, String> {
    match evidence.local_path.as_deref() {
        Some(path) => store.reconcile(path, &evidence.key),
        None => Ok(Reconciled::default()),
    }
}

/// Choices the user made twice, differently: both are kept until the user
/// picks one.
fn print_conflicts(record: &GameRecord) {
    for (field, others) in &record.manual_field_conflicts {
        let in_use = record
            .manual_fields
            .get(field)
            .map(|manual| manual.value.as_str())
            .unwrap_or_default();
        let others: Vec<String> = others
            .iter()
            .map(|other| format!("{:?}", other.value))
            .collect();
        println!(
            "  Conflict: two corrections of {}: {in_use:?} (in use) and {}. Keep one with metadata set --file <game> {} <value>.",
            field.label(),
            others.join(", "),
            field.slug()
        );
    }
    for (kind, others) in &record.manual_asset_conflicts {
        let in_use = record
            .manual_assets
            .get(kind)
            .map(|manual| manual.path.display().to_string())
            .unwrap_or_default();
        let others: Vec<String> = others
            .iter()
            .map(|other| other.path.display().to_string())
            .collect();
        println!(
            "  Conflict: two {} choices: {in_use} (in use) and {}. Keep one with metadata set-art --file <game> {} <picture>.",
            kind.label(),
            others.join(", "),
            kind.slug()
        );
    }
    for provider in record.review_conflicts.keys() {
        println!(
            "  Conflict: {} was reviewed twice with different answers. Decide again with metadata confirm|dismiss --file <game> {}.",
            provider.label(),
            provider.slug()
        );
    }
}

fn edit(context: &Context, command: &str, mut args: Vec<String>) -> CliResult {
    let file = take_value(&mut args, "--file")?
        .map(PathBuf::from)
        .ok_or_else(|| format!("metadata {command} requires --file <game>"))?;
    let evidence = evidence_for_file(context, &file)?;
    let store = MetadataStore::new(&context.root);
    reconcile_for(&store, &evidence)?;
    let now = now_unix();
    let wrong = |expected: &str| format!("metadata {command} --file <game> {expected}");
    let field = |name: &str| {
        MetadataField::from_slug(name).ok_or_else(|| {
            format!(
                "{name:?} is not a field. Fields: {}",
                MetadataField::ALL.map(|field| field.slug()).join(", ")
            )
        })
    };
    let kind = |name: &str| {
        AssetKind::from_slug(name).ok_or_else(|| {
            format!(
                "{name:?} is not a kind of artwork. Kinds: {}",
                AssetKind::ALL.map(|kind| kind.slug()).join(", ")
            )
        })
    };
    let message = match (command, args.as_slice()) {
        ("set", [name, value]) => {
            let field = field(name)?;
            if value.trim().is_empty() {
                return Err("the value is empty; use metadata unset to remove a correction".into());
            }
            store.update(&evidence.key, |record| {
                record.set_manual_field(field, value, now);
                Ok(())
            })?;
            format!(
                "{} corrected. It is kept through every refresh.",
                field.label()
            )
        }
        ("unset", [name]) => {
            let field = field(name)?;
            let removed =
                store.update(&evidence.key, |record| Ok(record.clear_manual_field(field)))?;
            if removed {
                format!("{} correction removed.", field.label())
            } else {
                format!("There was no {} correction.", field.label())
            }
        }
        ("set-art", [name, picture]) => {
            let kind = kind(name)?;
            let picture = PathBuf::from(picture);
            if !picture.is_absolute() || !picture.is_file() {
                return Err("give the picture as the full path of an existing file".into());
            }
            store.update(&evidence.key, |record| {
                record.set_manual_asset(kind, &picture, now);
                Ok(())
            })?;
            format!(
                "{} set to your file. The file is used where it is.",
                kind.label()
            )
        }
        ("unset-art", [name]) => {
            let kind = kind(name)?;
            let removed =
                store.update(&evidence.key, |record| Ok(record.clear_manual_asset(kind)))?;
            if removed {
                format!(
                    "Your {} choice was removed. Your file was not touched.",
                    kind.label()
                )
            } else {
                format!("There was no {} choice.", kind.label())
            }
        }
        ("confirm", [name]) => {
            let provider = scrape_provider(name)?;
            store.update(&evidence.key, |record| record.confirm(provider, now))?;
            format!("{} result confirmed and now used.", provider.label())
        }
        ("dismiss", [name]) => {
            let provider = scrape_provider(name)?;
            store.update(&evidence.key, |record| record.dismiss(provider, now))?;
            format!(
                "{} result dismissed. It will not be offered again.",
                provider.label()
            )
        }
        ("set", _) => return Err(wrong("<field> <value>").into()),
        ("set-art", _) => return Err(wrong("<kind> <picture>").into()),
        ("unset", _) => return Err(wrong("<field>").into()),
        ("unset-art", _) => return Err(wrong("<kind>").into()),
        _ => return Err(wrong("<provider>").into()),
    };
    println!("{message}");
    Ok(())
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    if let Some(index) = args.iter().position(|argument| argument == flag) {
        args.remove(index);
        true
    } else {
        false
    }
}

fn take_value(args: &mut Vec<String>, flag: &str) -> Result<Option<String>, String> {
    let Some(index) = args.iter().position(|argument| argument == flag) else {
        return Ok(None);
    };
    if index + 1 >= args.len() {
        return Err(format!("{flag} requires a value"));
    }
    args.remove(index);
    Ok(Some(args.remove(index)))
}

fn reject_extra(args: &[String], command: &str) -> Result<(), String> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("metadata {command} does not accept {args:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_in(root: &Path, args: &[&str]) -> CliResult {
        let mut all = vec![
            "--root".to_string(),
            root.display().to_string(),
            // A database path that does not exist: these tests never open one.
            "--database".to_string(),
            root.join("no-library.sqlite3").display().to_string(),
        ];
        all.extend(args.iter().map(|argument| argument.to_string()));
        run(all)
    }

    #[test]
    fn priority_mode_and_toggles_are_saved_and_unknown_names_refused() {
        let root = tempfile::tempdir().unwrap();
        run_in(root.path(), &["priority", "thegamesdb, romm"]).unwrap();
        run_in(root.path(), &["disable", "steamgriddb"]).unwrap();
        run_in(root.path(), &["mode", "refresh"]).unwrap();
        let policy = load_policy(root.path()).unwrap();
        assert_eq!(&policy.order[..2], &[Provider::TheGamesDb, Provider::Romm]);
        assert!(policy.disabled.contains(&Provider::SteamGridDb));
        assert_eq!(policy.mode, ScrapeMode::Refresh);
        run_in(root.path(), &["enable", "steamgriddb"]).unwrap();
        assert!(load_policy(root.path()).unwrap().disabled.is_empty());
        assert!(run_in(root.path(), &["priority", "mobygames"]).is_err());
        assert!(run_in(root.path(), &["mode", "everything"]).is_err());
        assert!(run_in(root.path(), &["enable", "local"]).is_err());
        run_in(root.path(), &["status"]).unwrap();
    }

    #[test]
    fn a_key_file_is_recorded_by_path_only_and_an_unsafe_file_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let key = root.path().join("tgdb-key");
        std::fs::write(&key, "plain-test-word\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
            let key_text = key.display().to_string();
            assert!(run_in(root.path(), &["key-file", "thegamesdb", &key_text]).is_err());
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let key_text = key.display().to_string();
        run_in(root.path(), &["key-file", "thegamesdb", &key_text]).unwrap();
        let saved = std::fs::read_to_string(root.path().join("providers.json")).unwrap();
        assert!(saved.contains("tgdb-key"));
        assert!(!saved.contains("plain-test-word"));
        assert!(run_in(root.path(), &["key-file", "romm", &key_text]).is_err());
        assert!(run_in(root.path(), &["key-file", "thegamesdb", "relative/key"]).is_err());
        run_in(root.path(), &["key-file", "thegamesdb", "--clear"]).unwrap();
        assert!(
            load_provider_key_files(root.path())
                .unwrap()
                .thegamesdb_key_file
                .is_none()
        );
    }

    #[test]
    fn corrections_and_chosen_artwork_are_stored_for_the_game_and_can_be_removed() {
        let root = tempfile::tempdir().unwrap();
        let game = root.path().join("Some Game (USA).sfc");
        let game_text = game.display().to_string();
        let picture = root.path().join("cover.png");
        std::fs::write(&picture, b"picture").unwrap();
        let picture_text = picture.display().to_string();
        run_in(
            root.path(),
            &["set", "--file", &game_text, "developer", "My Studio"],
        )
        .unwrap();
        run_in(
            root.path(),
            &["set-art", "--file", &game_text, "cover", &picture_text],
        )
        .unwrap();
        let store = MetadataStore::new(root.path());
        let key = GameKey::from_path(&game);
        let record = store.load(&key).unwrap();
        assert_eq!(
            record.manual_fields[&MetadataField::Developer].value,
            "My Studio"
        );
        assert_eq!(record.manual_assets[&AssetKind::CoverFront].path, picture);
        run_in(root.path(), &["show", "--file", &game_text]).unwrap();

        assert!(run_in(root.path(), &["set", "--file", &game_text, "colour", "x"]).is_err());
        assert!(
            run_in(
                root.path(),
                &["set", "--file", &game_text, "developer", " "]
            )
            .is_err()
        );
        assert!(
            run_in(
                root.path(),
                &["set-art", "--file", &game_text, "cover", "nope.png"]
            )
            .is_err()
        );
        assert!(
            run_in(
                root.path(),
                &["confirm", "--file", &game_text, "thegamesdb"]
            )
            .is_err()
        );
        assert!(run_in(root.path(), &["set", "developer", "x"]).is_err());

        run_in(root.path(), &["unset", "--file", &game_text, "developer"]).unwrap();
        run_in(root.path(), &["unset-art", "--file", &game_text, "cover"]).unwrap();
        assert!(store.load(&key).unwrap().is_empty());
        assert_eq!(
            std::fs::read(&picture).unwrap(),
            b"picture",
            "the user's file is untouched"
        );
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|argument| argument.to_string()).collect()
    }

    #[test]
    fn a_batch_is_200_games_by_default_and_any_size_can_be_chosen() {
        assert_eq!(DEFAULT_BATCH_SIZE, 200);
        let default = ScrapeOptions::parse(Vec::new()).unwrap();
        assert_eq!(default.batch_size, 200);
        assert!(!default.all_batches);
        let larger = ScrapeOptions::parse(strings(&["--batch-size", "5000", "--all"])).unwrap();
        assert_eq!(larger.batch_size, 5000, "200 is a default, not a maximum");
        assert!(larger.all_batches);
        let older_name = ScrapeOptions::parse(strings(&["--limit", "450"])).unwrap();
        assert_eq!(older_name.batch_size, 450);
        assert_eq!(
            ScrapeOptions::parse(strings(&["--batch-size", "0"]))
                .unwrap()
                .batch_size,
            1
        );
        assert!(ScrapeOptions::parse(strings(&["--batch-size", "many"])).is_err());
        assert!(ScrapeOptions::parse(strings(&["--everything"])).is_err());
    }

    #[test]
    fn a_hasheous_key_file_is_optional_and_recorded_by_path_only() {
        let root = tempfile::tempdir().unwrap();
        assert!(optional_hasheous_key(None).is_none());
        let key = root.path().join("hasheous-key");
        // Not shaped like any real key.
        std::fs::write(&key, "hasheous-test-word\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
            // An unusable file is reported and Hasheous is asked without it.
            assert!(optional_hasheous_key(Some(&key)).is_none());
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(optional_hasheous_key(Some(&key)).is_some());
        let key_text = key.display().to_string();
        run_in(root.path(), &["key-file", "hasheous", &key_text]).unwrap();
        let saved = std::fs::read_to_string(root.path().join("providers.json")).unwrap();
        assert!(saved.contains("hasheous-key"));
        assert!(!saved.contains("hasheous-test-word"));
        run_in(root.path(), &["status"]).unwrap();
        run_in(root.path(), &["key-file", "hasheous", "--clear"]).unwrap();
        assert!(
            load_provider_key_files(root.path())
                .unwrap()
                .hasheous_key_file
                .is_none()
        );
    }

    #[test]
    fn a_scrape_does_not_send_a_file_name_unless_asked_and_says_what_is_sent() {
        let root = tempfile::tempdir().unwrap();
        let context = Context {
            root: root.path().to_path_buf(),
            database: None,
        };
        let evidence =
            evidence_for_file(&context, Path::new("/games/My Private Dump.sfc")).unwrap();
        assert_eq!(evidence.title_hint.as_deref(), Some("My Private Dump"));
        assert!(!evidence.send_unverified_name);
        assert_eq!(evidence.search_title(), None);
        assert!(USAGE.contains("only with\n--search-by-file-name"));
        for provider in SCRAPE_PROVIDERS {
            assert!(sent_to(provider).starts_with("sent: "));
        }
        assert!(sent_to(Provider::Hasheous).contains("only"));
    }

    #[test]
    fn a_second_scrape_or_download_run_is_refused_while_one_is_working() {
        let root = tempfile::tempdir().unwrap();
        let running = archivefs_core::metadata_engine::EngineLock::try_job(root.path()).unwrap();
        let refused = run_in(root.path(), &["downloads"]).unwrap_err().to_string();
        assert!(refused.contains("already working"), "{refused}");
        assert!(run_in(root.path(), &["scrape", "--file", "/games/a.sfc"]).is_err());
        // Corrections do not wait for a long run.
        run_in(
            root.path(),
            &["set", "--file", "/games/a.sfc", "genre", "Mine"],
        )
        .unwrap();
        drop(running);
        run_in(root.path(), &["downloads"]).unwrap();
    }

    #[test]
    fn a_command_is_required_and_unknown_ones_are_refused() {
        let root = tempfile::tempdir().unwrap();
        assert!(run_in(root.path(), &[]).is_err());
        assert!(run_in(root.path(), &["install"]).is_err());
        assert!(run_in(root.path(), &["status", "extra"]).is_err());
    }
}
