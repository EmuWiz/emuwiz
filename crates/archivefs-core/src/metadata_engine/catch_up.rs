//! The person's controls for the automatic artwork catch-up: on or off,
//! paused, and how many requests a day it may make to each provider. These
//! limits are on top of each provider's own, and apply only to the automatic
//! work, never to "Get artwork" pressed by the person.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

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
}

#[cfg(test)]
mod tests {
    use super::*;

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
