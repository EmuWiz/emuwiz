//! RetroArch settings for one private copy (`game_working_copy`) only.
//!
//! RetroArch reads a settings file and an options file named after the folder
//! its content is in, and a copy's folder is named by 24 hexadecimal digits,
//! which no library folder is. `retroarch.cfg`, a core's options and every
//! file that is already there are left as they are; what a player sets for
//! games of one name comes before what is set for a folder.

use std::path::{Path, PathBuf};

use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::{
    DiscoveryEnvironment, ProfileRef, config_key_occurrences, discover_retroarch_environment,
    resolve_configured_value,
};

const MAX_BYTES: u64 = 1024 * 1024;

pub(super) fn read(path: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    let mut text = String::new();
    match std::fs::File::open(path) {
        Ok(file) => file
            .take(MAX_BYTES)
            .read_to_string(&mut text)
            .map(|_| Some(text))
            .map_err(|e| format!("{} could not be read: {e}", path.display())),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(format!("{} could not be read: {e}", path.display())),
    }
}

/// The value RetroArch uses for `key`: the first of repeated ones.
pub(super) fn value(text: &str, key: &str) -> Option<String> {
    config_key_occurrences(text, &[key])
        .occurrences
        .into_iter()
        .next()
        .map(|(_, _, value)| value)
}

/// The folder of a private copy, which RetroArch is started in.
pub(super) fn copy_folder(started: &Path) -> Option<&str> {
    started
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|name| name.len() == 24 && name.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A `retroarch.cfg`, which is only read.
pub(super) struct Settings {
    text: String,
    parent: PathBuf,
    home: Option<PathBuf>,
}

impl Settings {
    pub(super) fn of(wanted: &ProfileRef) -> Result<Self, String> {
        let environment = DiscoveryEnvironment::from_process_environment();
        let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
            .map_err(|error| format!("RetroArch could not be inspected: {error}"))?;
        let profile = report
            .profiles
            .iter()
            .find(|profile| {
                profile.profile_kind == wanted.profile_kind && profile.scope == wanted.scope
            })
            .ok_or("the selected RetroArch settings could not be found")?;
        let home = environment.home.as_ref().map(PathBuf::from);
        Self::at(Path::new(&profile.config_file.path.display), home)
    }

    /// The system folders the RetroArchs on this computer name, also those the
    /// player did not choose.
    pub(super) fn all_system_folders() -> Vec<PathBuf> {
        let environment = DiscoveryEnvironment {
            explicit_executables: Vec::new(),
            ..DiscoveryEnvironment::from_process_environment()
        };
        let home = environment.home.as_ref().map(PathBuf::from);
        discover_retroarch_environment(&HostReadOnlyFilesystem, &environment)
            .map(|report| report.profiles)
            .unwrap_or_default()
            .iter()
            .filter_map(|profile| {
                Self::at(Path::new(&profile.config_file.path.display), home.clone())
                    .ok()?
                    .path_of("system_directory")
            })
            .collect()
    }

    pub(super) fn at(config: &Path, home: Option<PathBuf>) -> Result<Self, String> {
        let parent = config.parent().ok_or("RetroArch settings have no folder")?;
        Ok(Self {
            text: read(config)?.ok_or("RetroArch settings could not be read")?,
            parent: parent.to_path_buf(),
            home,
        })
    }

    pub(super) fn value(&self, key: &str) -> Option<String> {
        value(&self.text, key)
    }

    pub(super) fn on(&self, key: &str, default: bool) -> bool {
        self.value(key)
            .map_or(default, |v| matches!(v.as_str(), "true" | "1"))
    }

    pub(super) fn path_of(&self, key: &str) -> Option<PathBuf> {
        let raw = self
            .value(key)
            .filter(|raw| !raw.is_empty() && raw != "default")?;
        let resolved = match &self.home {
            Some(home) => resolve_configured_value(&raw, home)?,
            None => PathBuf::from(raw),
        };
        resolved.is_absolute().then_some(resolved)
    }

    /// Where `core` (its own name) has its options and settings.
    pub(super) fn core_folder(&self, core: &str) -> Result<PathBuf, String> {
        let key = "rgui_config_directory";
        match self.path_of(key) {
            Some(folder) => Ok(folder.join(core)),
            None if self
                .value(key)
                .is_none_or(|raw| raw.is_empty() || raw == "default") =>
            {
                Ok(self.parent.join("config").join(core))
            }
            // Files in the wrong folder would not be read.
            None => Err(
                "RetroArch's configuration folder (rgui_config_directory) is not one EmuWiz \
                 can follow"
                    .into(),
            ),
        }
    }

    /// The core's options in use.
    fn core_options(&self, core: &str) -> Result<String, String> {
        let mut files = Vec::new();
        if !self.on("global_core_options", false) {
            files.push(self.core_folder(core)?.join(format!("{core}.opt")));
        }
        files.push(
            self.path_of("core_options_path")
                .unwrap_or_else(|| self.parent.join("retroarch-core-options.cfg")),
        );
        let mut text = None;
        for file in files {
            text = read(&file)?;
            if text.is_some() {
                break;
            }
        }
        Ok(text.unwrap_or_default())
    }

    /// The game's own options file, where RetroArch would read one: named
    /// after the content started, in the core's folder.
    pub(super) fn game_options(
        &self,
        core: &str,
        started: &Path,
    ) -> Result<Option<PathBuf>, String> {
        self.specific_options(core, started.file_stem())
    }

    /// The options file for the folder the content was started from.
    fn folder_options(&self, core: &str, started: &Path) -> Result<Option<PathBuf>, String> {
        self.specific_options(core, started.parent().and_then(Path::file_name))
    }

    fn specific_options(
        &self,
        core: &str,
        name: Option<&std::ffi::OsStr>,
    ) -> Result<Option<PathBuf>, String> {
        if !self.on("game_specific_options", true) {
            return Ok(None);
        }
        let Some(name) = name else {
            return Ok(None);
        };
        let mut file = name.to_os_string();
        file.push(".opt");
        Ok(Some(self.core_folder(core)?.join(file)))
    }

    /// The core options RetroArch reads for content started from `started`,
    /// picked as RetroArch 1.22.2 does (runloop_init_core_options_path): the
    /// game's own file, then its folder's (both only with
    /// game_specific_options), then the core's, then the global one. Only
    /// the first that is there is read, never a mix.
    pub(super) fn options_in_use(&self, core: &str, started: &Path) -> Result<String, String> {
        let specific = [
            self.game_options(core, started)?,
            self.folder_options(core, started)?,
        ];
        for file in specific.into_iter().flatten() {
            if let Some(text) = read(&file)? {
                return Ok(text);
            }
        }
        self.core_options(core)
    }

    /// The core's own value for `option`.
    pub(super) fn option(&self, core: &str, option: &str) -> Result<Option<String>, String> {
        Ok(value(&self.core_options(core)?, option))
    }

    /// The core's options in use that start with `prefix`, without those in
    /// `leaving_out`, a line each.
    pub(super) fn options(
        &self,
        core: &str,
        prefix: &str,
        leaving_out: &[&str],
    ) -> Result<String, String> {
        let text = self.core_options(core)?;
        Ok(text
            .strip_prefix('\u{feff}')
            .unwrap_or(&text)
            .lines()
            .filter(|line| {
                line.split_once('=').is_some_and(|(name, _)| {
                    name.trim().starts_with(prefix) && !leaving_out.contains(&name.trim())
                })
            })
            .flat_map(|line| [line, "\n"])
            .collect())
    }
}
