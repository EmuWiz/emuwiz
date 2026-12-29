//! Where the user's provider keys come from.
//!
//! A key is never typed into a settings file, an environment variable or a
//! command line. The settings file names a *key file*; the key is read from
//! it at the moment a provider is asked, with the same checks as the RomM
//! token file (regular file, not a link, owner-only permissions, small).
//! Nothing here can print a key: [`ProviderKey`] has no accessor that returns
//! it, and its `Debug` output is a fixed word.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::identity_source::romm::config::RommToken;
use crate::identity_source::settings::load_token_file;

pub const PROVIDER_SETTINGS_FILE_NAME: &str = "providers.json";
const MAX_SETTINGS_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderKeyFiles {
    /// File holding the user's own TheGamesDB API key.
    #[serde(default)]
    pub thegamesdb_key_file: Option<PathBuf>,
    /// File holding the user's own SteamGridDB API key.
    #[serde(default)]
    pub steamgriddb_key_file: Option<PathBuf>,
    /// File holding the user's Hasheous application ("client API") key.
    /// Optional: Hasheous hash lookups work without one.
    #[serde(default)]
    pub hasheous_key_file: Option<PathBuf>,
    /// File holding the user's own IGDB key.
    #[serde(default)]
    pub igdb_key_file: Option<PathBuf>,
    /// File holding the user's own MobyGames API key.
    #[serde(default)]
    pub mobygames_key_file: Option<PathBuf>,
}

pub fn provider_settings_path(engine_root: &Path) -> PathBuf {
    engine_root.join(PROVIDER_SETTINGS_FILE_NAME)
}

pub fn load_provider_key_files(engine_root: &Path) -> Result<ProviderKeyFiles, String> {
    let mut files: ProviderKeyFiles =
        super::read_json(&provider_settings_path(engine_root), MAX_SETTINGS_BYTES)?
            .unwrap_or_default();
    // One Hasheous key for every Hasheous lookup: when no key file is named
    // here, the standard one in the settings folder is used if it exists, so
    // Game Details, the bulk lookup and the metadata engine need no second
    // setting. Only its existence is checked here; it is read, with the
    // owner-only checks, when a lookup is made.
    if files.hasheous_key_file.is_none()
        && let Some(path) = default_hasheous_key_file()
    {
        files.hasheous_key_file = Some(path);
    }
    Ok(files)
}

/// The standard Hasheous key file in the settings folder, if it exists.
pub fn default_hasheous_key_file() -> Option<PathBuf> {
    let path = crate::app_dirs::config_path(HASHEOUS_KEY_FILE_NAME).ok()?;
    std::fs::symlink_metadata(&path).ok().map(|_| path)
}

/// The file name of the standard Hasheous key file.
pub const HASHEOUS_KEY_FILE_NAME: &str = "hasheous-key";

pub fn save_provider_key_files(engine_root: &Path, files: &ProviderKeyFiles) -> Result<(), String> {
    super::write_json(&provider_settings_path(engine_root), files)
}

/// The folder, inside the engine folder, of keys typed into EmuWiz.
pub const KEYS_DIRECTORY_NAME: &str = "keys";

/// Puts a key the user typed into its own owner-only file and returns the
/// file, to be named in [`ProviderKeyFiles`]. The value is checked first and
/// appears in no error.
pub fn store_typed_key(engine_root: &Path, name: &str, value: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    let value = value.trim();
    ProviderKey::parse(value)?;
    let folder = engine_root.join(KEYS_DIRECTORY_NAME);
    let failed = |error: std::io::Error| format!("the key could not be saved ({})", error.kind());
    std::fs::create_dir_all(&folder).map_err(failed)?;
    let path = folder.join(name);
    let partial = folder.join(format!("{name}.new"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .map_err(failed)?;
        options.mode(0o600);
    }
    // Left by a save that was cut short.
    match std::fs::remove_file(&partial) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(failed(error)),
        _ => {}
    }
    let mut file = options.open(&partial).map_err(failed)?;
    file.write_all(value.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(failed)?;
    std::fs::rename(&partial, &path).map_err(failed)?;
    Ok(path)
}

/// A provider key held in memory for the length of a scrape.
#[derive(Clone)]
pub struct ProviderKey(RommToken);

impl std::fmt::Debug for ProviderKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ProviderKey(redacted)")
    }
}

impl ProviderKey {
    /// Reads the key from its file. The error names the file and what is
    /// wrong with it, never any of its contents.
    pub fn load(provider_label: &str, path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Err(format!(
                "no {provider_label} key file is set. Put your own {provider_label} API key in a file only you can read (chmod 600) and choose that file in the provider's settings."
            ));
        };
        load_token_file(Some(path)).map(Self).map_err(|refusal| {
            use crate::identity_source::settings::TokenFileRefusal as Refusal;
            let why = match refusal {
                Refusal::NotConfigured { .. } | Refusal::Missing { .. } => {
                    "the file does not exist"
                }
                Refusal::IsSymlink { .. } => "it is a link, not a file",
                Refusal::NotRegularFile { .. } => "it is not a regular file",
                Refusal::PermissionsTooOpen { .. } => {
                    "other users can read it; make it owner-only (chmod 600)"
                }
                Refusal::TooLarge { .. } => "it is too large to be a key",
                Refusal::Unreadable { .. } => "it could not be read",
                Refusal::Invalid { .. } => "it does not contain a usable key",
            };
            format!(
                "the {provider_label} key file {} cannot be used: {why}",
                path.display()
            )
        })
    }

    /// Tests and callers that already hold a validated value.
    pub fn parse(value: &str) -> Result<Self, String> {
        RommToken::parse(value)
            .map(Self)
            .map_err(|_| "the key is empty or contains characters a key cannot have".to_string())
    }

    /// Runs `use_value` with the key. The only way the key leaves this type.
    pub fn with_value<T>(&self, use_value: impl FnOnce(&str) -> T) -> T {
        self.0
            .with_header_value(|header| use_value(header.strip_prefix("Bearer ").unwrap_or(header)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_read_from_an_owner_only_file_and_never_shown() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("key");
        std::fs::write(&path, "abc123-not-a-real-key\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let error = ProviderKey::load("TheGamesDB", Some(&path)).unwrap_err();
            assert!(!error.contains("abc123"), "{error}");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let key = ProviderKey::load("TheGamesDB", Some(&path)).unwrap();
        assert_eq!(format!("{key:?}"), "ProviderKey(redacted)");
        assert_eq!(key.with_value(str::len), "abc123-not-a-real-key".len());
        let missing = ProviderKey::load("TheGamesDB", None).unwrap_err();
        assert!(missing.contains("no TheGamesDB key file is set"));
    }

    #[test]
    fn a_typed_key_is_kept_owner_only_and_can_be_replaced() {
        let root = tempfile::tempdir().unwrap();
        let first = store_typed_key(root.path(), "a-key", " not-a-real-key \n").unwrap();
        let second = store_typed_key(root.path(), "a-key", "another-test-word").unwrap();
        assert_eq!(first, second);
        let key = ProviderKey::load("SteamGridDB", Some(&second)).unwrap();
        assert_eq!(key.with_value(str::len), "another-test-word".len());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&second).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let refused = store_typed_key(root.path(), "a-key", "two words").unwrap_err();
        assert!(!refused.contains("two words"), "{refused}");
        assert!(store_typed_key(root.path(), "a-key", "  ").is_err());
        assert_eq!(std::fs::read(&second).unwrap(), b"another-test-word");
    }

    #[test]
    fn key_file_settings_round_trip_and_hold_paths_only() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            load_provider_key_files(root.path()).unwrap(),
            ProviderKeyFiles::default()
        );
        let files = ProviderKeyFiles {
            thegamesdb_key_file: Some(PathBuf::from("/home/u/.config/emuwiz/tgdb-key")),
            steamgriddb_key_file: None,
            hasheous_key_file: Some(PathBuf::from("/home/u/.config/emuwiz/hasheous-key")),
            ..ProviderKeyFiles::default()
        };
        save_provider_key_files(root.path(), &files).unwrap();
        assert_eq!(load_provider_key_files(root.path()).unwrap(), files);
    }
}
