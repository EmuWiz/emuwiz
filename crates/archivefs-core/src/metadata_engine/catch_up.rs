//! The person's controls for all automatic artwork work: on or off, paused,
//! which providers it may ask, and how many requests a day it may make.
//! [`super::runner::with_engine`] applies them to every background run. These
//! limits are on top of each provider's own, and apply only to the automatic
//! work, never to "Get artwork" pressed by the person.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::limiter::RequestLimiter;
use super::policy::ProviderPolicy;
use super::provider_registry::{has_needed_key, is_free};
use crate::metadata_aggregation::Provider;

pub const SETTINGS_FILE_NAME: &str = "catch-up-settings.json";
const MAX_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatchUpSettings {
    #[serde(default = "on")]
    pub enabled: bool,
    #[serde(default)]
    pub paused: bool,
    /// Requests a day, counting all of today's; a provider not listed has no
    /// extra limit, and 0 means it is never asked automatically.
    #[serde(default)]
    pub daily_limits: BTreeMap<Provider, u32>,
    /// Requests a day to all providers together before the automatic work
    /// waits for the next day; `None` is no limit of its own.
    #[serde(default = "daily_total")]
    pub daily_total: Option<u32>,
    /// Providers not known to be free that the person lets the automatic work
    /// ask all the same.
    #[serde(default)]
    pub cost_agreed: BTreeSet<Provider>,
}

/// What [`CatchUpSettings::daily_total`] is until the person changes it.
pub const DAILY_TOTAL: u32 = 2_000;

fn daily_total() -> Option<u32> {
    Some(DAILY_TOTAL)
}

fn on() -> bool {
    true
}

impl Default for CatchUpSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            paused: false,
            daily_limits: BTreeMap::new(),
            daily_total: daily_total(),
            cost_agreed: BTreeSet::new(),
        }
    }
}

impl CatchUpSettings {
    /// A file that is there but cannot be read means "off": the person may
    /// have switched it off, and nothing is sent on a guess.
    pub fn load(engine_root: &Path) -> Self {
        match super::read_json::<Self>(&engine_root.join(SETTINGS_FILE_NAME), MAX_BYTES) {
            Ok(settings) => settings.unwrap_or_default(),
            Err(_) => Self {
                enabled: false,
                ..Self::default()
            },
        }
    }

    pub fn save(&self, engine_root: &Path) -> Result<(), String> {
        super::write_json(&engine_root.join(SETTINGS_FILE_NAME), self)
    }

    pub fn may_run(&self) -> bool {
        self.enabled && !self.paused
    }

    /// Until when the automatic work waits because today's requests are used
    /// up (Unix seconds).
    pub fn used_up_until(&self, limiter: &RequestLimiter, now: u64) -> Option<u64> {
        self.daily_total
            .is_some_and(|total| limiter.used_today_in_all() >= total)
            .then(|| (now / 86_400 + 1) * 86_400)
    }

    /// The online providers the automatic work may ask, in the person's
    /// order: allowed by them, set up, and free or agreed to. RomM is not
    /// among them: it answers from its copy on this computer.
    pub fn may_ask(&self, engine_root: &Path, policy: &ProviderPolicy) -> Vec<Provider> {
        self.may_ask_with(policy, &|provider| has_needed_key(engine_root, provider))
    }

    fn may_ask_with(
        &self,
        policy: &ProviderPolicy,
        has_key: &dyn Fn(Provider) -> bool,
    ) -> Vec<Provider> {
        let mut providers = policy.askable_order();
        providers.retain(|provider| {
            *provider != Provider::Romm
                && has_key(*provider)
                && (is_free(*provider) || self.cost_agreed.contains(provider))
        });
        providers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_providers_a_person_uses_stay_in_use_after_an_upgrade() {
        // Saved by an earlier version, which had no other settings.
        let policy: ProviderPolicy = serde_json::from_str(
            r#"{"order":["hasheous","romm","libretro_thumbnails","screen_scraper",
                "steam_grid_db","igdb","the_games_db"],
                "consent":["hasheous","libretro_thumbnails","screen_scraper",
                "steam_grid_db","igdb","the_games_db"]}"#,
        )
        .unwrap();
        let settings = CatchUpSettings::default();
        let asked = settings.may_ask_with(&policy, &|_| true);
        for provider in [
            Provider::Hasheous,
            Provider::LibretroThumbnails,
            Provider::SteamGridDb,
            Provider::Igdb,
            Provider::TheGamesDb,
        ] {
            assert!(asked.contains(&provider), "{provider:?}");
        }
        // One they switched off stays off.
        let mut without = policy.clone();
        without.set_consent(Provider::TheGamesDb, false);
        let asked = settings.may_ask_with(&without, &|_| true);
        assert!(!asked.contains(&Provider::TheGamesDb));
        // One sold as a paid plan waits for a yes.
        let mut paid = policy.clone();
        paid.order.push(Provider::MobyGames);
        paid.set_consent(Provider::MobyGames, true);
        let asked = settings.may_ask_with(&paid, &|_| true);
        assert!(!asked.contains(&Provider::MobyGames));
        // Without its key it is not among them, so saving the key is a change
        // and every game is asked about again.
        let keyless = settings.may_ask_with(&policy, &|provider| provider != Provider::SteamGridDb);
        assert!(!keyless.contains(&Provider::SteamGridDb));
    }

    #[test]
    fn the_daily_total_is_there_until_the_person_lifts_it() {
        let root = tempfile::tempdir().unwrap();
        // Saved by a version that did not have it.
        std::fs::write(root.path().join(SETTINGS_FILE_NAME), "{}").unwrap();
        assert_eq!(
            CatchUpSettings::load(root.path()).daily_total,
            Some(DAILY_TOTAL)
        );
        let lifted = CatchUpSettings {
            daily_total: None,
            ..CatchUpSettings::default()
        };
        lifted.save(root.path()).unwrap();
        assert_eq!(CatchUpSettings::load(root.path()).daily_total, None);
    }

    #[test]
    fn catch_up_settings_are_kept_and_an_unreadable_file_means_off() {
        let root = tempfile::tempdir().unwrap();
        assert!(CatchUpSettings::load(root.path()).may_run());
        let settings = CatchUpSettings {
            paused: true,
            daily_limits: BTreeMap::from([(Provider::Hasheous, 40)]),
            ..CatchUpSettings::default()
        };
        settings.save(root.path()).unwrap();
        assert_eq!(CatchUpSettings::load(root.path()), settings);
        assert!(!settings.may_run());
        std::fs::write(root.path().join(SETTINGS_FILE_NAME), "not json").unwrap();
        assert!(!CatchUpSettings::load(root.path()).may_run());
    }
}
