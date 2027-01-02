//! The provider registry: one row model for every provider, so a provider
//! another agent adds appears on Sources & Providers with no page code of
//! its own.
//!
//! To add a provider: give it a [`Provider`] variant, add one
//! [`ProviderDescriptor`] to [`REGISTRY`] (what it is, what credentials it
//! needs, what it sends, what it offers), and implement its
//! [`crate::metadata_engine::provider::ScrapeProvider`]. The page draws
//! [`provider_views`]; the buttons call the functions below
//! ([`save_credentials`], [`forget_credentials`], [`set_enabled`],
//! [`set_consent`], [`move_priority`]) and the descriptor's
//! `test_connection`.
//!
//! Nothing here reads or returns a credential: a view says only whether a
//! key is set.

use std::path::Path;

use super::assets::AssetCache;
use super::http::UreqEngineTransport;
use super::keys::{ProviderKey, private_key_path, remove_private_key, store_private_key};
use super::limiter::{LimitedEngineTransport, Priority, QuotaView, RequestLimiter};
use super::policy::{ProviderPolicy, load_policy, save_policy};
use super::provider::ScrapeOutcome;
use super::provider_status::{ProviderStatus, key_is_set, provider_status};
use super::providers::{igdb::Igdb, steamgriddb::SteamGridDb};
use super::store::GameRecord;
use crate::metadata_aggregation::{AssetKind, MetadataField, Provider};

/// What the person types to connect a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// Nothing: the provider needs no account.
    None,
    /// One API key.
    ApiKey,
    /// A client id and a client secret (IGDB, through Twitch).
    ClientIdAndSecret,
    /// Held by another part of the app (ScreenScraper's account, the RomM
    /// server); the page opens that part's own entry.
    ElsewhereInApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialField {
    pub id: &'static str,
    pub label: &'static str,
    /// Typed as dots and never shown again.
    pub secret: bool,
    pub optional: bool,
}

/// What leaves the computer when the provider is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sends {
    /// Nothing about the library (a local reader, the person's own server).
    Nothing,
    /// Checksums of game files.
    Hashes,
    /// Game titles or file names.
    Titles,
    HashesAndTitles,
}

impl Sends {
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Nothing => "Nothing about your library is sent.",
            Self::Hashes => "Checksums of your game files are sent.",
            Self::Titles => "Game titles are sent.",
            Self::HashesAndTitles => "Checksums of your game files and game titles are sent.",
        }
    }
}

/// Whether asking can cost the person money.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cost {
    /// A request cannot cost the person anything: the provider says it is free
    /// for personal use (IGDB, Hasheous), there is no account to charge
    /// (libretro), it is the person's own server, or EmuWiz holds only a key,
    /// no means of payment, and the provider refuses requests past the key's
    /// allowance (ScreenScraper, SteamGridDB, TheGamesDB; looked up January
    /// 2027). Allowance somebody paid for is kept for their own requests, see
    /// `TheGamesDb::automatic`.
    Free,
    /// Sold as a paid plan, or not known: work nobody asked for waits for the
    /// person's yes.
    NeedsYes,
}

/// A provider that is not listed counts as one that may charge.
pub fn is_free(provider: Provider) -> bool {
    descriptor(provider).is_some_and(|descriptor| descriptor.cost == Cost::Free)
}

/// Whether the provider can be asked as it is set up: it needs no key, or the
/// key is there. Only the key's existence is looked at.
pub fn has_needed_key(engine_root: &Path, provider: Provider) -> bool {
    descriptor(provider).is_some_and(|descriptor| match descriptor.credential {
        CredentialKind::None => true,
        // Set up in another part of the app, which hands it over itself.
        CredentialKind::ElsewhereInApp => false,
        CredentialKind::ApiKey | CredentialKind::ClientIdAndSecret => {
            descriptor.fields.iter().all(|field| field.optional)
                || key_is_set(engine_root, provider)
        }
    })
}

fn describes_games(provider: Provider) -> bool {
    descriptor(provider)
        .is_some_and(|descriptor| descriptor.metadata.contains(&MetadataField::Description))
}

/// A search for pictures alone leaves a game without its description: a run
/// that wants details is not done with it while one of `may_ask` could give
/// them and nobody was asked.
pub fn details_not_asked(record: &GameRecord, may_ask: &[Provider]) -> bool {
    may_ask.iter().any(|provider| describes_games(*provider))
        && !record
            .providers
            .keys()
            .chain(record.not_found.keys())
            .any(|provider| {
                describes_games(*provider)
                    && !record.was_not_asked(
                        *provider,
                        std::iter::once(MetadataField::Description),
                        std::iter::empty(),
                    )
            })
}

/// A button's work: ask the provider something small with the saved key.
/// `Ok` says what worked in plain words; `Err` is a plain-English reason that
/// never contains the key. Providers that cannot test leave it `None`.
pub type ConnectionTest =
    fn(engine_root: &Path, limiter: &RequestLimiter) -> Result<String, String>;

pub struct ProviderDescriptor {
    pub provider: Provider,
    pub purpose: &'static str,
    pub credential: CredentialKind,
    /// Empty for `None` and `ElsewhereInApp`.
    pub fields: &'static [CredentialField],
    /// Public page where the person gets a key; empty when none is needed.
    pub get_key_url: &'static str,
    pub sends: Sends,
    pub cost: Cost,
    pub assets: &'static [AssetKind],
    pub metadata: &'static [MetadataField],
    pub test_connection: Option<ConnectionTest>,
}

const API_KEY: &[CredentialField] = &[CredentialField {
    id: "key",
    label: "API key",
    secret: true,
    optional: false,
}];

const OPTIONAL_API_KEY: &[CredentialField] = &[CredentialField {
    id: "key",
    label: "Application key (optional)",
    secret: true,
    optional: true,
}];

const CLIENT_ID_AND_SECRET: &[CredentialField] = &[
    CredentialField {
        id: "client_id",
        label: "Client ID",
        secret: false,
        optional: false,
    },
    CredentialField {
        id: "client_secret",
        label: "Client Secret",
        secret: true,
        optional: false,
    },
];

const COVERS: &[AssetKind] = &[AssetKind::CoverFront];
const ALL_PICTURES: &[AssetKind] = &[
    AssetKind::CoverFront,
    AssetKind::Screenshot,
    AssetKind::Logo,
    AssetKind::HeroBackground,
];
const DESCRIPTIVE: &[MetadataField] = &[
    MetadataField::Description,
    MetadataField::ReleaseDate,
    MetadataField::Developer,
    MetadataField::Publisher,
    MetadataField::Genre,
];

fn limited(
    limiter: &RequestLimiter,
    provider: Provider,
) -> LimitedEngineTransport<UreqEngineTransport> {
    LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        limiter.clone(),
        provider,
        Priority::Foreground,
    )
}

fn said(outcome: ScrapeOutcome) -> String {
    match outcome {
        ScrapeOutcome::NotConfigured { detail }
        | ScrapeOutcome::RateLimited { detail, .. }
        | ScrapeOutcome::Unavailable { detail } => detail,
        _ => "The provider could not be checked.".to_string(),
    }
}

fn test_steamgriddb(engine_root: &Path, limiter: &RequestLimiter) -> Result<String, String> {
    let transport = limited(limiter, Provider::SteamGridDb);
    SteamGridDb::new(
        &transport,
        load_credential(engine_root, Provider::SteamGridDb),
    )
    .check_key()
    .map(|()| "SteamGridDB accepted the key.".to_string())
    .map_err(said)
}

fn test_igdb(engine_root: &Path, limiter: &RequestLimiter) -> Result<String, String> {
    let transport = limited(limiter, Provider::Igdb);
    Igdb::new(&transport, load_credential(engine_root, Provider::Igdb))
        .check_key(super::now_unix())
        .map(|()| "IGDB accepted the Client ID and Secret.".to_string())
        .map_err(said)
}

/// Every provider the Sources & Providers page lists, in no particular order
/// (the page orders them by the user's priority). Add one entry here to add a
/// provider to the page.
pub const REGISTRY: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        provider: Provider::Hasheous,
        purpose: "Identifies games by checksum and links them to other providers' records.",
        credential: CredentialKind::ApiKey,
        fields: OPTIONAL_API_KEY,
        get_key_url: "",
        sends: Sends::Hashes,
        cost: Cost::Free,
        assets: &[],
        metadata: &[MetadataField::Publisher],
        test_connection: None,
    },
    ProviderDescriptor {
        provider: Provider::Romm,
        purpose: "Reuses the artwork and details your own RomM server already holds.",
        credential: CredentialKind::ElsewhereInApp,
        fields: &[],
        get_key_url: "",
        sends: Sends::Nothing,
        cost: Cost::Free,
        assets: ALL_PICTURES,
        metadata: DESCRIPTIVE,
        test_connection: None,
    },
    ProviderDescriptor {
        provider: Provider::LibretroThumbnails,
        purpose: "Free box art, titles and screenshots from the libretro thumbnail sets.",
        credential: CredentialKind::None,
        fields: &[],
        get_key_url: "",
        sends: Sends::Titles,
        cost: Cost::Free,
        assets: &[
            AssetKind::CoverFront,
            AssetKind::TitleScreen,
            AssetKind::Screenshot,
        ],
        metadata: &[],
        test_connection: None,
    },
    ProviderDescriptor {
        provider: Provider::ScreenScraper,
        purpose: "Descriptions, release details and metadata from ScreenScraper.",
        credential: CredentialKind::ElsewhereInApp,
        fields: &[],
        get_key_url: "https://screenscraper.fr/",
        sends: Sends::HashesAndTitles,
        cost: Cost::Free,
        assets: &[],
        metadata: DESCRIPTIVE,
        test_connection: None,
    },
    ProviderDescriptor {
        provider: Provider::SteamGridDb,
        purpose: "High-quality covers, heroes, logos and icons, including non-Steam games.",
        credential: CredentialKind::ApiKey,
        fields: API_KEY,
        get_key_url: "https://www.steamgriddb.com/profile/preferences/api",
        sends: Sends::Titles,
        cost: Cost::Free,
        assets: &[
            AssetKind::CoverFront,
            AssetKind::HeroBackground,
            AssetKind::Logo,
            AssetKind::Icon,
        ],
        metadata: &[],
        test_connection: Some(test_steamgriddb),
    },
    ProviderDescriptor {
        provider: Provider::Igdb,
        purpose: "Covers, screenshots and descriptions from IGDB.",
        credential: CredentialKind::ClientIdAndSecret,
        fields: CLIENT_ID_AND_SECRET,
        get_key_url: "https://api-docs.igdb.com/#account-creation",
        sends: Sends::Titles,
        cost: Cost::Free,
        assets: &[AssetKind::CoverFront, AssetKind::Screenshot],
        metadata: DESCRIPTIVE,
        test_connection: Some(test_igdb),
    },
    ProviderDescriptor {
        provider: Provider::TheGamesDb,
        purpose: "Covers and descriptions from TheGamesDB.",
        credential: CredentialKind::ApiKey,
        fields: API_KEY,
        get_key_url: "https://thegamesdb.net/",
        sends: Sends::Titles,
        cost: Cost::Free,
        assets: ALL_PICTURES,
        metadata: DESCRIPTIVE,
        test_connection: None,
    },
    ProviderDescriptor {
        provider: Provider::MobyGames,
        purpose: "Covers, screenshots and descriptions from MobyGames.",
        credential: CredentialKind::ApiKey,
        fields: API_KEY,
        get_key_url: "https://www.mobygames.com/info/api/",
        sends: Sends::Titles,
        cost: Cost::NeedsYes,
        assets: COVERS,
        metadata: DESCRIPTIVE,
        test_connection: None,
    },
    ProviderDescriptor {
        provider: Provider::OpenRetro,
        purpose: "Artwork and details for classic home computers.",
        credential: CredentialKind::None,
        fields: &[],
        get_key_url: "",
        sends: Sends::Titles,
        cost: Cost::NeedsYes,
        assets: COVERS,
        metadata: &[],
        test_connection: None,
    },
];

pub fn descriptor(provider: Provider) -> Option<&'static ProviderDescriptor> {
    REGISTRY
        .iter()
        .find(|descriptor| descriptor.provider == provider)
}

/// Whether the person has to say yes before this provider is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentState {
    NotNeeded,
    Needed,
    Given,
}

/// One row of Sources & Providers.
pub struct ProviderView {
    pub descriptor: &'static ProviderDescriptor,
    pub enabled: bool,
    pub consent: ConsentState,
    /// 1 is asked first; `None` when the provider is not in the scrape order.
    pub priority: Option<usize>,
    pub credential_set: bool,
    pub status: ProviderStatus,
    pub quota: QuotaView,
    /// Games with a stored picture of each kind from this provider.
    pub coverage: Vec<(AssetKind, u32)>,
}

impl ProviderView {
    /// Whether the person can press Test connection.
    pub fn can_test(&self) -> bool {
        self.descriptor.test_connection.is_some()
            && (self.credential_set || self.descriptor.credential == CredentialKind::None)
    }
}

/// One view per registered provider, in the person's priority order, then
/// the rest. `elsewhere_configured` says whether credentials held by another
/// part of the app are set (ScreenScraper's account, RomM's server).
pub fn provider_views(
    engine_root: &Path,
    limiter: &RequestLimiter,
    policy: &ProviderPolicy,
    cache: &AssetCache,
    elsewhere_configured: &dyn Fn(Provider) -> bool,
) -> Vec<ProviderView> {
    let order = policy.clone().normalised().order;
    let coverage = cache.coverage();
    let mut views: Vec<ProviderView> = REGISTRY
        .iter()
        .map(|descriptor| {
            let provider = descriptor.provider;
            let credential_set = match descriptor.credential {
                CredentialKind::None => true,
                CredentialKind::ElsewhereInApp => elsewhere_configured(provider),
                CredentialKind::ApiKey | CredentialKind::ClientIdAndSecret => {
                    key_is_set(engine_root, provider)
                }
            };
            let configured = credential_set;
            let consent = if descriptor.sends == Sends::Nothing {
                ConsentState::NotNeeded
            } else if policy.has_consent(provider) {
                ConsentState::Given
            } else {
                ConsentState::Needed
            };
            ProviderView {
                descriptor,
                enabled: !policy.disabled.contains(&provider),
                consent,
                priority: order
                    .iter()
                    .position(|candidate| *candidate == provider)
                    .map(|index| index + 1),
                credential_set,
                status: provider_status(limiter, provider, configured),
                quota: limiter.quota_view(provider),
                coverage: descriptor
                    .assets
                    .iter()
                    .map(|kind| {
                        (
                            *kind,
                            coverage.get(&(provider, *kind)).copied().unwrap_or(0),
                        )
                    })
                    .collect(),
            }
        })
        .collect();
    views.sort_by_key(|view| view.priority.unwrap_or(usize::MAX));
    views
}

fn change_policy(
    engine_root: &Path,
    change: impl FnOnce(&mut ProviderPolicy) -> Result<(), String>,
) -> Result<(), String> {
    let mut policy = load_policy(engine_root)?;
    change(&mut policy)?;
    save_policy(engine_root, &policy)
}

pub fn set_enabled(engine_root: &Path, provider: Provider, enabled: bool) -> Result<(), String> {
    change_policy(engine_root, |policy| {
        if enabled {
            policy.disabled.remove(&provider);
        } else {
            policy.disabled.insert(provider);
        }
        Ok(())
    })
}

pub fn set_consent(engine_root: &Path, provider: Provider, allowed: bool) -> Result<(), String> {
    change_policy(engine_root, |policy| {
        policy.set_consent(provider, allowed);
        Ok(())
    })
}

/// Moves a provider one place up (`earlier`) or down in the priority order.
pub fn move_priority(engine_root: &Path, provider: Provider, earlier: bool) -> Result<(), String> {
    change_policy(engine_root, |policy| {
        let mut order = policy.clone().normalised().order;
        let Some(index) = order.iter().position(|candidate| *candidate == provider) else {
            return Err(format!("{} is not in the provider order", provider.label()));
        };
        let target = if earlier {
            index.checked_sub(1)
        } else {
            (index + 1 < order.len()).then_some(index + 1)
        };
        if let Some(target) = target {
            order.swap(index, target);
        }
        policy.order = order;
        Ok(())
    })
}

/// Saves what the person typed for a provider in the private folder. `values`
/// are the descriptor's fields in order. Refuses a provider whose
/// credentials live elsewhere in the app. The values are never returned or
/// logged.
pub fn save_credentials(provider: Provider, values: &[&str]) -> Result<(), String> {
    let descriptor =
        descriptor(provider).ok_or_else(|| "this provider is not registered".to_string())?;
    match descriptor.credential {
        CredentialKind::ApiKey | CredentialKind::ClientIdAndSecret => {}
        CredentialKind::None => return Err("this provider needs no credentials".to_string()),
        CredentialKind::ElsewhereInApp => {
            return Err("this provider's credentials are entered in its own section".to_string());
        }
    }
    let required = descriptor
        .fields
        .iter()
        .filter(|field| !field.optional)
        .count();
    let given: Vec<&str> = values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    if given.len() < required || given.len() > descriptor.fields.len() {
        return Err("fill in every required box before saving".to_string());
    }
    // Two-part credentials (IGDB's Client ID and Secret) are kept as one
    // `id:secret` value, the form the provider's own reader expects.
    store_private_key(provider, &given.join(":")).map(|_| ())
}

/// Removes EmuWiz's own saved key for a provider; `Ok(false)` when none was
/// saved. Keys the person keeps in files of their own are never touched.
pub fn forget_credentials(provider: Provider) -> Result<bool, String> {
    remove_private_key(provider)
}

/// Runs the provider's own connection test, when it has one.
pub fn test_connection(
    engine_root: &Path,
    limiter: &RequestLimiter,
    provider: Provider,
) -> Result<String, String> {
    let test = descriptor(provider)
        .and_then(|descriptor| descriptor.test_connection)
        .ok_or_else(|| "this provider has no connection test yet".to_string())?;
    test(engine_root, limiter)
}

/// The saved key for a provider, for the provider's own client. The one way a
/// provider module gets its credential: `ProviderKey::load_private` first,
/// then the key file named in the settings.
pub fn load_credential(engine_root: &Path, provider: Provider) -> Result<ProviderKey, String> {
    if private_key_path(provider).is_ok_and(|path| {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    }) {
        return ProviderKey::load_private(provider);
    }
    let files = super::keys::load_provider_key_files(engine_root)?;
    let named = match provider {
        Provider::TheGamesDb => files.thegamesdb_key_file,
        Provider::SteamGridDb => files.steamgriddb_key_file,
        Provider::Hasheous => files.hasheous_key_file,
        Provider::Igdb => files.igdb_key_file,
        Provider::MobyGames => files.mobygames_key_file,
        _ => None,
    };
    ProviderKey::load(provider.label(), named.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata_engine::limiter::SystemClock;
    use std::sync::Arc;

    fn views(engine: &Path, policy: &ProviderPolicy) -> Vec<ProviderView> {
        let limiter = RequestLimiter::with_clock(Arc::new(SystemClock), None);
        provider_views(engine, &limiter, policy, &AssetCache::new(engine), &|_| {
            false
        })
    }

    #[test]
    fn every_provider_in_the_scrape_order_is_registered_and_appears_with_no_page_code() {
        for provider in super::super::policy::SCRAPE_PROVIDERS {
            assert!(
                descriptor(provider).is_some(),
                "{} is in the scrape order but not in the registry",
                provider.label()
            );
        }
        let engine = tempfile::tempdir().unwrap();
        let rows = views(engine.path(), &ProviderPolicy::default());
        assert_eq!(rows.len(), REGISTRY.len());
        // In the person's priority order; unlisted providers last.
        let order = ProviderPolicy::default().normalised().order;
        let listed: Vec<Provider> = rows
            .iter()
            .filter(|row| row.priority.is_some())
            .map(|row| row.descriptor.provider)
            .collect();
        assert_eq!(listed, order);
        assert!(rows.iter().rev().take(2).all(|row| row.priority.is_none()));
    }

    #[test]
    fn each_row_carries_status_quota_coverage_and_consent() {
        let engine = tempfile::tempdir().unwrap();
        let rows = views(engine.path(), &ProviderPolicy::default());
        let igdb = rows
            .iter()
            .find(|row| row.descriptor.provider == Provider::Igdb)
            .unwrap();
        assert!(!igdb.credential_set);
        assert_eq!(igdb.status.line(|t| t.to_string()), "Not configured");
        assert_eq!(igdb.quota.max_concurrent, 4);
        assert_eq!(igdb.quota.per_minute, Some(240));
        assert_eq!(igdb.coverage.len(), igdb.descriptor.assets.len());
        assert!(igdb.coverage.iter().all(|(_, count)| *count == 0));
        // A provider added after the consent setting existed is off until
        // the person allows it; the providers already in use stay allowed.
        assert_eq!(igdb.consent, ConsentState::Needed);
        let hasheous = rows
            .iter()
            .find(|row| row.descriptor.provider == Provider::Hasheous)
            .unwrap();
        assert_eq!(hasheous.consent, ConsentState::Needed);
        let romm = rows
            .iter()
            .find(|row| row.descriptor.provider == Provider::Romm)
            .unwrap();
        assert_eq!(romm.consent, ConsentState::NotNeeded);
    }

    #[test]
    fn a_scrape_only_asks_providers_that_are_enabled_and_allowed() {
        let engine = tempfile::tempdir().unwrap();
        assert!(
            !ProviderPolicy::default()
                .askable_order()
                .contains(&Provider::Igdb)
        );
        set_consent(engine.path(), Provider::Igdb, true).unwrap();
        let policy = load_policy(engine.path()).unwrap();
        assert!(policy.askable_order().contains(&Provider::Igdb));
        assert!(
            policy.askable_order().contains(&Provider::SteamGridDb),
            "title-only providers already in use stay allowed when the setting is first saved"
        );
        set_enabled(engine.path(), Provider::Igdb, false).unwrap();
        assert!(
            !load_policy(engine.path())
                .unwrap()
                .askable_order()
                .contains(&Provider::Igdb)
        );
        set_consent(engine.path(), Provider::SteamGridDb, false).unwrap();
        assert!(
            !load_policy(engine.path())
                .unwrap()
                .askable_order()
                .contains(&Provider::SteamGridDb)
        );
        // No request is made to a hash service without agreement, with the
        // default policy or an old file that has no consent setting.
        assert!(
            !ProviderPolicy::default()
                .askable_order()
                .contains(&Provider::Hasheous)
        );
        std::fs::write(
            engine.path().join("policy.json"),
            br#"{"order":["hasheous","steam_grid_db"],"disabled":[],"mode":"missing_only","not_found_days":30}"#,
        )
        .unwrap();
        let old = load_policy(engine.path()).unwrap();
        assert!(!old.askable_order().contains(&Provider::Hasheous));
        assert!(old.askable_order().contains(&Provider::SteamGridDb));
        set_consent(engine.path(), Provider::Hasheous, true).unwrap();
        assert!(
            load_policy(engine.path())
                .unwrap()
                .askable_order()
                .contains(&Provider::Hasheous)
        );
        // An old policy file without the setting still parses.
        std::fs::write(
            engine.path().join("policy.json"),
            br#"{"order":["steam_grid_db"],"disabled":[],"mode":"missing_only","not_found_days":30}"#,
        )
        .unwrap();
        assert!(load_policy(engine.path()).is_ok());
    }

    #[test]
    fn priority_moves_one_place_and_stays_inside_the_list() {
        let engine = tempfile::tempdir().unwrap();
        let first = ProviderPolicy::default().normalised().order[0];
        move_priority(engine.path(), first, true).unwrap();
        assert_eq!(load_policy(engine.path()).unwrap().order[0], first);
        move_priority(engine.path(), first, false).unwrap();
        assert_ne!(load_policy(engine.path()).unwrap().order[0], first);
        assert!(move_priority(engine.path(), Provider::Manual, true).is_err());
    }

    #[test]
    fn credentials_are_refused_where_the_provider_keeps_its_own() {
        assert!(save_credentials(Provider::ScreenScraper, &["x"]).is_err());
        assert!(save_credentials(Provider::LibretroThumbnails, &["x"]).is_err());
        assert!(save_credentials(Provider::Igdb, &["only-one-half"]).is_err());
        assert!(save_credentials(Provider::SteamGridDb, &["", "  "]).is_err());
    }
}

#[cfg(test)]
mod consent_in_the_engine {
    use super::*;
    use crate::metadata_engine::policy::SCRAPE_PROVIDERS;

    #[test]
    fn the_default_policy_asks_no_provider_that_is_sent_checksums() {
        let order = ProviderPolicy::default().askable_order();
        for provider in SCRAPE_PROVIDERS {
            let sends = descriptor(provider).unwrap().sends;
            if matches!(sends, Sends::Hashes | Sends::HashesAndTitles)
                && provider != Provider::ScreenScraper
            {
                assert!(
                    !order.contains(&provider),
                    "{} would be asked",
                    provider.label()
                );
            }
        }
    }
}
