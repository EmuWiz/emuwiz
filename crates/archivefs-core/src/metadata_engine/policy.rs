//! Provider priority, fallback and scraping mode.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::metadata_aggregation::Provider;

pub const POLICY_FILE_NAME: &str = "policy.json";
const MAX_POLICY_BYTES: u64 = 64 * 1024;

/// How long "this provider does not know this game" is remembered before the
/// provider is asked again.
pub const DEFAULT_NOT_FOUND_DAYS: u32 = 30;

/// Providers the engine can fetch from or read a cache of, in the default
/// order: sources keyed by proven evidence first, name searches last.
pub const SCRAPE_PROVIDERS: [Provider; 7] = [
    Provider::Hasheous,
    Provider::LibretroThumbnails,
    Provider::ScreenScraper,
    Provider::TheGamesDb,
    Provider::Igdb,
    Provider::Romm,
    Provider::SteamGridDb,
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrapeMode {
    /// Ask a provider only for what no stronger or earlier source supplied,
    /// and never ask the same provider about the same game twice.
    #[default]
    MissingOnly,
    /// Ask every enabled provider again. Corrections, verified facts and
    /// confirmed or dismissed suggestions are still kept.
    Refresh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderPolicy {
    /// Highest priority first.
    #[serde(default)]
    pub order: Vec<Provider>,
    #[serde(default)]
    pub disabled: BTreeSet<Provider>,
    #[serde(default)]
    pub mode: ScrapeMode,
    #[serde(default = "default_not_found_days")]
    pub not_found_days: u32,
    /// Preferred artwork regions, highest first (`wor`, `eu`, `us`, `jp`...).
    /// Empty means no preference.
    #[serde(default)]
    pub regions: Vec<String>,
    /// Providers the owner has agreed may be sent information about their
    /// library (see [`library_information_sent`]). Empty means none.
    #[serde(default)]
    pub consented: BTreeSet<Provider>,
}

/// What a provider is sent about the owner's library, in plain words, or
/// `None` when it receives nothing from the library (a game's title typed in
/// by the person, a local cache, or an id it already gave). A provider with a
/// statement is asked only after the owner agreed to exactly that.
pub fn library_information_sent(provider: Provider) -> Option<&'static str> {
    match provider {
        Provider::Hasheous => Some(
            "Sends the checksums (CRC, MD5 and SHA-1) of your game files to Hasheous, a \
             community service, to find out which game each file is. It does not send file \
             names or folders.",
        ),
        _ => None,
    }
}

fn default_not_found_days() -> u32 {
    DEFAULT_NOT_FOUND_DAYS
}

impl Default for ProviderPolicy {
    fn default() -> Self {
        Self {
            order: SCRAPE_PROVIDERS.to_vec(),
            disabled: BTreeSet::new(),
            mode: ScrapeMode::MissingOnly,
            not_found_days: DEFAULT_NOT_FOUND_DAYS,
            regions: Vec::new(),
            consented: BTreeSet::new(),
        }
    }
}

impl ProviderPolicy {
    /// The saved order with duplicates and unknown entries removed and every
    /// scrape provider the file did not mention appended in default order, so
    /// a provider added by a later version is used without editing the file.
    pub fn normalised(mut self) -> Self {
        let mut order = Vec::new();
        for provider in self
            .order
            .iter()
            .copied()
            .chain(SCRAPE_PROVIDERS.iter().copied())
        {
            if SCRAPE_PROVIDERS.contains(&provider) && !order.contains(&provider) {
                order.push(provider);
            }
        }
        self.order = order;
        self.disabled
            .retain(|provider| SCRAPE_PROVIDERS.contains(provider));
        self.consented
            .retain(|provider| library_information_sent(*provider).is_some());
        self
    }

    /// Enabled providers, highest priority first.
    pub fn enabled_order(&self) -> Vec<Provider> {
        self.clone()
            .normalised()
            .order
            .into_iter()
            .filter(|provider| !self.disabled.contains(provider))
            .collect()
    }

    /// Whether this provider must not be asked yet: it is sent information
    /// about the library and the owner has not agreed to that.
    pub fn awaits_consent(&self, provider: Provider) -> bool {
        library_information_sent(provider).is_some() && !self.consented.contains(&provider)
    }

    /// Replaces the order from provider slugs, highest priority first.
    /// Providers not named keep their relative order after the named ones.
    pub fn set_order_from_slugs(&mut self, slugs: &[&str]) -> Result<(), String> {
        let mut order = Vec::new();
        for slug in slugs {
            let provider = Provider::from_slug(slug)
                .filter(|provider| SCRAPE_PROVIDERS.contains(provider))
                .ok_or_else(|| {
                    format!(
                        "\"{slug}\" is not a metadata provider. Providers: {}",
                        SCRAPE_PROVIDERS
                            .iter()
                            .map(|provider| provider.slug())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?;
            if !order.contains(&provider) {
                order.push(provider);
            }
        }
        order.extend(
            self.clone()
                .normalised()
                .order
                .into_iter()
                .filter(|provider| !order.contains(provider))
                .collect::<Vec<_>>(),
        );
        self.order = order;
        Ok(())
    }

    pub fn not_found_seconds(&self) -> u64 {
        u64::from(self.not_found_days) * 24 * 60 * 60
    }
}

pub fn policy_path(engine_root: &Path) -> PathBuf {
    engine_root.join(POLICY_FILE_NAME)
}

/// The saved policy, or the default when none was saved.
pub fn load_policy(engine_root: &Path) -> Result<ProviderPolicy, String> {
    Ok(
        super::read_json::<ProviderPolicy>(&policy_path(engine_root), MAX_POLICY_BYTES)?
            .unwrap_or_default()
            .normalised(),
    )
}

pub fn save_policy(engine_root: &Path, policy: &ProviderPolicy) -> Result<(), String> {
    super::write_json(&policy_path(engine_root), &policy.clone().normalised())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_order_lists_every_scrape_provider_once() {
        let policy = ProviderPolicy::default();
        assert_eq!(policy.enabled_order(), SCRAPE_PROVIDERS.to_vec());
    }

    #[test]
    fn a_saved_order_is_kept_and_new_providers_are_appended() {
        let policy = ProviderPolicy {
            order: vec![Provider::TheGamesDb, Provider::Local, Provider::TheGamesDb],
            ..Default::default()
        }
        .normalised();
        assert_eq!(policy.order[0], Provider::TheGamesDb);
        assert_eq!(policy.order.len(), SCRAPE_PROVIDERS.len());
        assert!(!policy.order.contains(&Provider::Local));
    }

    #[test]
    fn a_provider_that_is_sent_checksums_waits_for_the_owners_agreement() {
        let mut policy = ProviderPolicy::default();
        assert!(policy.awaits_consent(Provider::Hasheous));
        assert!(!policy.awaits_consent(Provider::Romm));
        assert!(!policy.awaits_consent(Provider::SteamGridDb));
        let statement = library_information_sent(Provider::Hasheous).unwrap();
        assert!(statement.contains("checksums") && statement.contains("does not send file"));
        policy.consented.insert(Provider::Hasheous);
        assert!(!policy.awaits_consent(Provider::Hasheous));
        // An old policy file has no such field: nobody has agreed.
        let old: ProviderPolicy = serde_json::from_str("{\"order\":[]}").unwrap();
        assert!(old.awaits_consent(Provider::Hasheous));
    }

    #[test]
    fn a_disabled_provider_is_left_out_of_the_chain() {
        let mut policy = ProviderPolicy::default();
        policy.disabled.insert(Provider::Romm);
        assert!(!policy.enabled_order().contains(&Provider::Romm));
    }

    #[test]
    fn priority_set_by_name_puts_named_providers_first_and_refuses_unknown_names() {
        let mut policy = ProviderPolicy::default();
        policy
            .set_order_from_slugs(&["steamgriddb", "romm"])
            .unwrap();
        assert_eq!(&policy.order[..2], &[Provider::SteamGridDb, Provider::Romm]);
        assert_eq!(policy.order.len(), SCRAPE_PROVIDERS.len());
        let error = policy.set_order_from_slugs(&["mobygames"]).unwrap_err();
        assert!(error.contains("is not a metadata provider"), "{error}");
    }

    #[test]
    fn the_policy_round_trips_through_its_file_and_defaults_when_absent() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(load_policy(root.path()).unwrap(), ProviderPolicy::default());
        let mut policy = ProviderPolicy::default();
        policy.set_order_from_slugs(&["thegamesdb"]).unwrap();
        policy.mode = ScrapeMode::Refresh;
        policy.disabled.insert(Provider::SteamGridDb);
        save_policy(root.path(), &policy).unwrap();
        assert_eq!(load_policy(root.path()).unwrap(), policy);
    }

    #[test]
    fn a_damaged_policy_file_is_an_error_not_a_silent_default() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(policy_path(root.path()), b"{ not json").unwrap();
        assert!(load_policy(root.path()).is_err());
    }
}
