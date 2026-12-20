//! Which release channel a person wants an installed emulator to follow
//! (stable, beta, nightly...), remembered per installation.
//!
//! This only changes which releases the Update Centre looks at. It never
//! changes the player's preferred emulator, install method or any installed
//! file, and a missing or damaged file means "no preference" so the
//! installation's own channel is used.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::emulator_inventory::BuildChannel;

const FILE_NAME: &str = "emulator_channels.json";

/// A remembered channel per installation id (the executable path).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ChannelPrefs {
    #[serde(default)]
    channels: BTreeMap<String, BuildChannel>,
}

impl ChannelPrefs {
    /// Where EmuWiz keeps the file.
    pub fn default_path() -> Option<PathBuf> {
        crate::app_dirs::config_dir()
            .ok()
            .map(|dir| dir.join(FILE_NAME))
    }

    /// Reads the file; anything unreadable is "no preference".
    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn get(&self, install_id: &str) -> Option<BuildChannel> {
        self.channels.get(install_id).copied()
    }

    /// The channel to follow: the remembered one, else the installation's own.
    #[must_use]
    pub fn effective(&self, install_id: &str, own: BuildChannel) -> BuildChannel {
        self.get(install_id).unwrap_or(own)
    }

    /// Remembers `channel` for one installation and writes the file whole or
    /// not at all. `Unknown` clears the preference.
    pub fn set(path: &Path, install_id: &str, channel: BuildChannel) -> std::io::Result<Self> {
        let mut prefs = Self::load(path);
        if channel == BuildChannel::Unknown {
            prefs.channels.remove(install_id);
        } else {
            prefs.channels.insert(install_id.to_string(), channel);
        }
        let bytes = serde_json::to_vec_pretty(&prefs).map_err(std::io::Error::other)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })?;
        Ok(prefs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_is_remembered_per_installation_and_can_be_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config").join(FILE_NAME);
        assert_eq!(ChannelPrefs::load(&path).get("/a/emu"), None);

        ChannelPrefs::set(&path, "/a/emu", BuildChannel::Nightly).unwrap();
        ChannelPrefs::set(&path, "/b/emu", BuildChannel::Beta).unwrap();
        let prefs = ChannelPrefs::load(&path);
        assert_eq!(prefs.get("/a/emu"), Some(BuildChannel::Nightly));
        assert_eq!(prefs.get("/b/emu"), Some(BuildChannel::Beta));
        assert_eq!(
            prefs.effective("/c/emu", BuildChannel::Stable),
            BuildChannel::Stable
        );

        ChannelPrefs::set(&path, "/a/emu", BuildChannel::Unknown).unwrap();
        let prefs = ChannelPrefs::load(&path);
        assert_eq!(prefs.get("/a/emu"), None);
        assert_eq!(prefs.get("/b/emu"), Some(BuildChannel::Beta));
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn a_damaged_file_means_no_preference_and_is_replaced_whole_on_the_next_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(ChannelPrefs::load(&path), ChannelPrefs::default());
        ChannelPrefs::set(&path, "/a/emu", BuildChannel::Beta).unwrap();
        assert_eq!(
            ChannelPrefs::load(&path).get("/a/emu"),
            Some(BuildChannel::Beta)
        );
    }
}
