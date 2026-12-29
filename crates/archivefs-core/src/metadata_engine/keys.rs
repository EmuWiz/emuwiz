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
use crate::metadata_aggregation::Provider;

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

/// Folder (inside the settings folder) that holds every key the owner
/// enters: the same private folder the ScreenScraper store uses, which the
/// install backup leaves out.
pub const PRIVATE_KEYS_DIRECTORY: &str = "secrets";

/// `<settings folder>/secrets/<provider slug>.key`. Only builds the path.
pub fn private_key_path(provider: Provider) -> Result<PathBuf, String> {
    let config = crate::app_dirs::config_dir()
        .map_err(|_| "the settings folder could not be found".to_string())?;
    Ok(private_key_path_in(&config, provider))
}

pub fn private_key_path_in(config_root: &Path, provider: Provider) -> PathBuf {
    config_root
        .join(PRIVATE_KEYS_DIRECTORY)
        .join(format!("{}.key", provider.slug()))
}

/// Refuses a folder (or file) that sits inside a Git worktree: a key that
/// could be committed is never accepted.
fn refuse_inside_git_worktree(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors().skip(1) {
        if std::fs::symlink_metadata(ancestor.join(".git")).is_ok() {
            return Err(
                "the private key folder is inside a Git folder, which is not allowed".to_string(),
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
fn check_private(
    metadata: &std::fs::Metadata,
    what: &str,
    forbidden_mode_bits: u32,
) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if metadata.uid() != me {
        return Err(format!("the private key {what} is not owned by you"));
    }
    if metadata.permissions().mode() & forbidden_mode_bits != 0 {
        return Err(format!(
            "the private key {what} can be read by other users; it must be owner-only"
        ));
    }
    Ok(())
}

/// Checks the private key folder: a real folder (not a link), owned by the
/// user, closed to everyone else, outside any Git worktree.
fn check_private_directory(directory: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(directory)
        .map_err(|_| "the private key folder does not exist".to_string())?;
    if !metadata.file_type().is_dir() {
        return Err("the private key folder is a link or not a folder".to_string());
    }
    #[cfg(unix)]
    check_private(&metadata, "folder", 0o077)?;
    refuse_inside_git_worktree(directory)
}

/// Saves `value` as `provider`'s key in the private folder: the folder is
/// created closed (0700) when missing and never changed when it exists, the
/// file is written owner-only (0600) through a new file and a rename, and a
/// link in the way is refused. The value is never returned or logged.
pub fn store_private_key_in(
    config_root: &Path,
    provider: Provider,
    value: &str,
) -> Result<PathBuf, String> {
    use std::io::Write;
    ProviderKey::parse(value.trim())?;
    let path = private_key_path_in(config_root, provider);
    let directory = path
        .parent()
        .ok_or_else(|| "the private key folder could not be resolved".to_string())?;
    match std::fs::symlink_metadata(directory) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(directory)
                .map_err(|_| "the private key folder could not be created".to_string())?;
        }
        Err(_) => return Err("the private key folder could not be checked".to_string()),
    }
    check_private_directory(directory)?;
    if let Ok(existing) = std::fs::symlink_metadata(&path)
        && !existing.file_type().is_file()
    {
        return Err("the key file is a link or not a regular file".to_string());
    }
    let temporary = directory.join(format!(".{}.key.new", provider.slug()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    // A leftover from an interrupted save is replaced.
    if std::fs::symlink_metadata(&temporary).is_ok_and(|metadata| metadata.file_type().is_file()) {
        let _ = std::fs::remove_file(&temporary);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|_| "the key file could not be created".to_string())?;
    let written = file
        .write_all(format!("{}\n", value.trim()).as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
        return Err("the key could not be saved".to_string());
    }
    std::fs::rename(&temporary, &path).map_err(|_| {
        let _ = std::fs::remove_file(&temporary);
        "the key could not be saved".to_string()
    })?;
    Ok(path)
}

pub fn store_private_key(provider: Provider, value: &str) -> Result<PathBuf, String> {
    let config = crate::app_dirs::config_dir()
        .map_err(|_| "the settings folder could not be found".to_string())?;
    store_private_key_in(&config, provider, value)
}

/// Removes EmuWiz's own key file for `provider`; `Ok(false)` when there was
/// none. Touches nothing else in the folder.
pub fn remove_private_key_in(config_root: &Path, provider: Provider) -> Result<bool, String> {
    let path = private_key_path_in(config_root, provider);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() => std::fs::remove_file(&path)
            .map(|()| true)
            .map_err(|_| "the key file could not be removed".to_string()),
        Ok(_) => Err("the key file is a link or not a regular file".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("the key file could not be checked".to_string()),
    }
}

pub fn remove_private_key(provider: Provider) -> Result<bool, String> {
    let config = crate::app_dirs::config_dir()
        .map_err(|_| "the settings folder could not be found".to_string())?;
    remove_private_key_in(&config, provider)
}

impl ProviderKey {
    /// Reads `provider`'s key from the private folder, re-checking the
    /// folder, the file and their owner on every read.
    pub fn load_private_in(config_root: &Path, provider: Provider) -> Result<Self, String> {
        let path = private_key_path_in(config_root, provider);
        let directory = path
            .parent()
            .ok_or_else(|| "the private key folder could not be resolved".to_string())?;
        check_private_directory(directory)?;
        let metadata = std::fs::symlink_metadata(&path)
            .map_err(|_| format!("no {} key has been entered yet", provider.label()))?;
        if !metadata.file_type().is_file() {
            return Err("the key file is a link or not a regular file".to_string());
        }
        #[cfg(unix)]
        check_private(&metadata, "file", 0o177)?;
        Self::load(provider.label(), Some(&path))
    }

    pub fn load_private(provider: Provider) -> Result<Self, String> {
        let config = crate::app_dirs::config_dir()
            .map_err(|_| "the settings folder could not be found".to_string())?;
        Self::load_private_in(&config, provider)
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

    #[cfg(unix)]
    mod private {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        /// A settings folder that is not inside a Git folder.
        fn config_root() -> tempfile::TempDir {
            tempfile::Builder::new()
                .prefix("emuwiz-keys-test")
                .tempdir_in(std::env::temp_dir())
                .unwrap()
        }

        #[test]
        fn a_stored_key_is_owner_only_in_a_closed_folder_and_reads_back() {
            let root = config_root();
            let path =
                store_private_key_in(root.path(), Provider::SteamGridDb, "not-a-real-key").unwrap();
            assert_eq!(
                path,
                private_key_path_in(root.path(), Provider::SteamGridDb)
            );
            let folder = path.parent().unwrap();
            assert_eq!(
                std::fs::metadata(folder).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let key = ProviderKey::load_private_in(root.path(), Provider::SteamGridDb).unwrap();
            assert_eq!(key.with_value(str::len), "not-a-real-key".len());
            // A second save replaces the first; nothing else is left behind.
            store_private_key_in(root.path(), Provider::SteamGridDb, "another-fake-word").unwrap();
            let names: Vec<_> = std::fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
                .collect();
            assert_eq!(names, vec!["steamgriddb.key".to_string()]);
            assert!(remove_private_key_in(root.path(), Provider::SteamGridDb).unwrap());
            assert!(!remove_private_key_in(root.path(), Provider::SteamGridDb).unwrap());
        }

        #[test]
        fn an_open_folder_an_open_file_or_a_link_is_refused_and_never_repaired() {
            let root = config_root();
            let path = store_private_key_in(root.path(), Provider::Igdb, "not-a-real-key").unwrap();
            let folder = path.parent().unwrap().to_path_buf();
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
            let error = ProviderKey::load_private_in(root.path(), Provider::Igdb).unwrap_err();
            assert!(error.contains("owner-only"), "{error}");
            assert!(store_private_key_in(root.path(), Provider::Igdb, "x-fake").is_err());
            assert_eq!(
                std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
                0o755,
                "an existing folder is never changed"
            );
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(ProviderKey::load_private_in(root.path(), Provider::Igdb).is_err());
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink("/nonexistent", &path).unwrap();
            assert!(ProviderKey::load_private_in(root.path(), Provider::Igdb).is_err());
            assert!(store_private_key_in(root.path(), Provider::Igdb, "x-fake").is_err());
        }

        #[test]
        fn a_folder_inside_a_git_worktree_is_refused() {
            let root = config_root();
            std::fs::create_dir(root.path().join(".git")).unwrap();
            let error = store_private_key_in(root.path(), Provider::MobyGames, "not-a-real-key")
                .unwrap_err();
            assert!(error.contains("Git"), "{error}");
        }

        #[test]
        fn a_missing_key_and_an_unusable_value_say_so_without_the_value() {
            let root = config_root();
            let missing = ProviderKey::load_private_in(root.path(), Provider::Igdb).unwrap_err();
            assert!(!missing.is_empty());
            let error =
                store_private_key_in(root.path(), Provider::Igdb, "bad value\n\u{1}").unwrap_err();
            assert!(!error.contains("bad value"), "{error}");
        }
    }
}
