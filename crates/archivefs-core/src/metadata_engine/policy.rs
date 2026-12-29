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
/// order: what EmuWiz already holds (Hasheous ids, the RomM cache) first, then
/// the free thumbnail sets, then ScreenScraper, SteamGridDB and IGDB, and
/// the rest last. (Pictures already on disk are never asked for again: the
/// engine only asks a provider for what is still missing.)
pub const SCRAPE_PROVIDERS: [Provider; 7] = [
    Provider::Hasheous,
    Provider::Romm,
    Provider::LibretroThumbnails,
    Provider::ScreenScraper,
    Provider::SteamGridDb,
    Provider::Igdb,
    Provider::TheGamesDb,
];

/// The providers in use before the consent setting existed; a policy saved
/// then keeps asking them. Hasheous is not among them: it is sent checksums
/// of the person's game files, so it waits for an explicit yes.
const LEGACY_CONSENTED: [Provider; 4] = [
    Provider::LibretroThumbnails,
    Provider::ScreenScraper,
    Provider::TheGamesDb,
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
    /// Providers the user allowed to receive library hashes or names. `None`
    /// is a policy saved before this setting existed: the providers that
    /// were already in use stay allowed, every newer one is off until the user
    /// turns it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<BTreeSet<Provider>>,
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
            consent: None,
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

    /// Whether the user allowed `provider` to receive what it needs to
    /// answer (hashes, names). A provider that is sent nothing needs none.
    pub fn has_consent(&self, provider: Provider) -> bool {
        if super::provider_registry::descriptor(provider)
            .is_none_or(|descriptor| descriptor.sends == super::provider_registry::Sends::Nothing)
        {
            return true;
        }
        match &self.consent {
            Some(allowed) => allowed.contains(&provider),
            None => LEGACY_CONSENTED.contains(&provider),
        }
    }

    pub fn set_consent(&mut self, provider: Provider, allowed: bool) {
        let mut set = self
            .consent
            .take()
            .unwrap_or_else(|| LEGACY_CONSENTED.iter().copied().collect());
        if allowed {
            set.insert(provider);
        } else {
            set.remove(&provider);
        }
        self.consent = Some(set);
    }

    /// The providers a scrape may actually ask, highest priority first:
    /// enabled and, where library data leaves the computer, allowed.
    pub fn askable_order(&self) -> Vec<Provider> {
        self.enabled_order()
            .into_iter()
            .filter(|provider| self.has_consent(*provider))
            .collect()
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
