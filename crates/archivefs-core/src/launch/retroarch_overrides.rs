//! Read-only discovery of the RetroArch override files a cheat launch could
//! be affected by.
//!
//! RetroArch applies, in order, a per-core override
//! (`<config>/<core library name>/<core library name>.cfg`), a per-content-
//! directory override (`.../<content folder name>.cfg`) and a per-game override
//! (`.../<content file stem>.cfg`) on top of `retroarch.cfg`. A cheat launch
//! pins a few settings (see [`RETROARCH_MANDATORY_KEYS`]) in its own generated
//! profile and keeps the person's overrides (Stage B, owner 2026-12-02: Play
//! with cheats is ordinary Play), so the planner refuses when an override
//! that exists would set one of those keys: then the saves or the cheats
//! would no longer go where was planned.
//!
//! This module only looks. It never follows a link, opens nothing but regular
//! files (no-follow, non-blocking, size-bounded), and treats anything it cannot
//! read safely as a reason to refuse cheat launching rather than guessing.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::cheat_launch_plan::{RETROARCH_MANDATORY_KEYS, RetroArchOverrideFinding};
use super::process_spawn::open_regular_file_nonblocking;
use crate::patch_manager::is_safe_cheat_name_part;

const MAX_OVERRIDE_BYTES: u64 = 256 * 1024;

/// An override location that could not be examined safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiableOverride {
    pub path: PathBuf,
    pub reason: String,
}

/// The settings file that was read, bound so it can be re-checked before launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigBinding {
    /// RetroArch's settings file (always a regular file; a link is refused).
    pub path: PathBuf,
    identity: FileIdentity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileIdentity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

impl ConfigBinding {
    /// The settings file must still be the very regular file that was read.
    /// A path swapped for a link, a pipe or another file is refused. Call this
    /// immediately before launching.
    pub fn ensure_unchanged(&self) -> Result<(), String> {
        match open_regular_file_nonblocking(&self.path).and_then(|f| f.metadata()) {
            Ok(metadata) if FileIdentity::of(&metadata) == self.identity => Ok(()),
            _ => Err(format!(
                "RetroArch's settings file {} changed since it was checked, so the cheat launch was not started. Try again.",
                self.path.display()
            )),
        }
    }
}

/// The one explanation used wherever a symlinked settings file stops a cheat
/// launch (override checking, the launch worker and profile construction all
/// refuse links the same way).
#[must_use]
pub fn symlinked_settings_message(path: &Path) -> String {
    format!(
        "RetroArch's settings file {} is a symbolic link, and EmuWiz does not follow symbolic links for RetroArch's settings (so it cannot launch RetroArch from here, with or without cheats). Replace the link with a regular copy of the file, or launch RetroArch yourself.",
        path.display()
    )
}

/// The one explanation used when RetroArch's settings file does not exist: a
/// cheat launch carries the user's own settings into its temporary profile, so
/// it will not start from defaults.
#[must_use]
pub fn missing_settings_message(path: Option<&Path>) -> String {
    let place = path.map_or_else(
        || "retroarch.cfg".to_string(),
        |path| path.display().to_string(),
    );
    format!(
        "RetroArch's settings file ({place}) was not found, and a cheat launch needs it so your controls and video options carry over. To create it, open RetroArch once from its own menu and quit normally (Main Menu > Quit RetroArch); it writes retroarch.cfg on exit. Or restore a backup copy of retroarch.cfg to that place. Then try again. The game still launches normally without cheats."
    )
}

/// What the override files for one core and one game say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverrideDiscovery {
    /// Existing override files that set a setting the cheat launch pins.
    pub findings: Vec<RetroArchOverrideFinding>,
    /// Every existing override file for this core and game that was read,
    /// whatever it sets. Save protection reads these for settings such as
    /// `savefiles_in_content_dir` that the cheat launch does not pin.
    pub applicable: Vec<PathBuf>,
    /// Locations that exist but could not be read safely (a link, a non-regular
    /// file, oversized, unreadable). Cheat launching must be refused while any
    /// remain: their contents are unknown.
    pub unverifiable: Vec<UnverifiableOverride>,
    /// RetroArch's own settings file could not be used safely (for example a
    /// link that is broken, loops, or leaves the home folder). Reported
    /// separately so the explanation never blames an override file.
    pub configuration_problem: Option<String>,
    /// The settings file that was read, for the pre-launch recheck.
    pub configuration: Option<ConfigBinding>,
}

impl OverrideDiscovery {
    /// Plain-language reason cheat launching is unavailable, if it is.
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        if let Some(problem) = &self.configuration_problem {
            return Some(problem.clone());
        }
        if let Some(bad) = self.unverifiable.first() {
            return Some(format!(
                "RetroArch override {} could not be checked safely ({}). Fix or remove it, or launch without cheats.",
                bad.path.display(),
                bad.reason
            ));
        }
        None
    }
}

/// Finds the override files for `core_library_name` and `content_path` under
/// the configuration folder implied by `real_config_path` (RetroArch's
/// `retroarch.cfg`), or by its `rgui_config_directory` when it sets one.
///
/// `home` is the user's home folder; it expands a leading `~` in
/// `rgui_config_directory` the way RetroArch does. A symlinked settings file is
/// refused (the shared RetroArch discovery does not follow one either).
#[must_use]
pub fn discover_retroarch_overrides(
    real_config_path: &Path,
    core_library_name: &str,
    content_path: &Path,
    home: Option<&Path>,
) -> OverrideDiscovery {
    let mut discovery = OverrideDiscovery::default();
    if !is_safe_cheat_name_part(core_library_name) {
        discovery.configuration_problem =
            Some("The core's library name is not usable, so cheats are unavailable for it.".into());
        return discovery;
    }
    // RetroArch's settings file, resolved safely if it is a managed link.
    let (text, binding) = match read_configuration(real_config_path) {
        Ok(Some(found)) => (found.0, Some(found.1)),
        Ok(None) => (String::new(), None), // no settings file: RetroArch defaults
        Err(problem) => {
            discovery.configuration_problem = Some(problem);
            return discovery;
        }
    };
    discovery.configuration = binding;
    // Where RetroArch keeps override files (the last assignment wins).
    let configured = text
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == "rgui_config_directory")
                .then(|| value.trim().trim_matches('"').to_string())
        })
        .last();
    let root = match override_root(real_config_path, configured.as_deref(), home) {
        Ok(root) => root,
        Err(reason) => {
            discovery.configuration_problem = Some(format!(
                "RetroArch's settings set rgui_config_directory to {:?}, which EmuWiz cannot use ({reason}), so cheats are unavailable. The game still launches normally.",
                configured.unwrap_or_default()
            ));
            return discovery;
        }
    };
    let Some(root) = root else {
        discovery.configuration_problem =
            Some("No RetroArch configuration folder could be derived.".into());
        return discovery;
    };
    let mut unverifiable = |path: &Path, reason: &str| {
        discovery.unverifiable.push(UnverifiableOverride {
            path: path.to_path_buf(),
            reason: reason.to_string(),
        });
    };

    // The override folders must be real directories if they exist at all.
    match real_directory(&root) {
        Ok(false) => return discovery, // no overrides folder: nothing applies
        Ok(true) => {}
        Err(reason) => {
            unverifiable(&root, &reason);
            return discovery;
        }
    }
    let core_dir = root.join(core_library_name);
    match real_directory(&core_dir) {
        Ok(false) => return discovery,
        Ok(true) => {}
        Err(reason) => {
            unverifiable(&core_dir, &reason);
            return discovery;
        }
    }

    for name in override_names(core_library_name, content_path) {
        // Every name RetroArch could read a file by is looked at, also one
        // longer than EmuWiz's own cheat file names may be: RetroArch has no
        // such limit. One that cannot be looked at (too long for the folder,
        // say) is unverifiable, which refuses cheats; never passed over.
        if !can_be_file_name(&name) {
            continue; // RetroArch reads nothing there
        }
        let path = core_dir.join(format!("{name}.cfg"));
        match examine(&path) {
            Ok(None) => {}
            Ok(Some(text)) => {
                discovery.applicable.push(path.clone());
                let keys: Vec<String> = RETROARCH_MANDATORY_KEYS
                    .iter()
                    .filter(|key| sets_key(&text, key))
                    .map(|key| (*key).to_string())
                    .collect();
                if !keys.is_empty() {
                    discovery
                        .findings
                        .push(RetroArchOverrideFinding { path, keys });
                }
            }
            Err(reason) => discovery
                .unverifiable
                .push(UnverifiableOverride { path, reason }),
        }
    }
    discovery
}

/// Whether RetroArch could read an override file named after `name`: any
/// length (a name too long for the folder is then an error, never skipped),
/// but not empty, `.`, `..`, or with a `/` or NUL.
fn can_be_file_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\0'])
}

/// The names of the override files RetroArch applies over `retroarch.cfg`
/// for `content_path` started with `core_library_name`, in the order it
/// applies them, each later one over the earlier: the core's, the content
/// folder's, the game's. RetroArch loads a name that comes twice at both
/// places, so its last place counts: it is listed once, there.
pub(crate) fn override_names(core_library_name: &str, content_path: &Path) -> Vec<String> {
    let content_folder = content_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str());
    let content_stem = content_path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.rsplit_once('.').map(|(stem, _)| stem).or(Some(n)));
    let mut names = vec![core_library_name.to_string()];
    for name in [content_folder, content_stem].into_iter().flatten() {
        names.retain(|known| known != name);
        names.push(name.to_string());
    }
    names
}

/// The override files RetroArch applies for `content_path` in the core's
/// folder `core_dir`, in order ([`override_names`]), with what each says:
/// `None` when it is not there. Read as safely as for cheats: a link, a file
/// that is not a regular one or too large is an error, never guessed at.
/// Every name RetroArch could build a file from is looked at, the long ones
/// the cheat name rule leaves out too (RetroArch has no such limit): one
/// that cannot be looked at (too long for the folder, say) is an error, so a
/// file RetroArch would read is never passed over. Only a name that cannot
/// be a file's (empty, `.`, `..`, with a `/` or NUL) is skipped.
pub(crate) fn override_layers(
    core_dir: &Path,
    core_library_name: &str,
    content_path: &Path,
) -> Result<Vec<(PathBuf, Option<String>)>, String> {
    let mut layers = Vec::new();
    for name in override_names(core_library_name, content_path) {
        if !can_be_file_name(&name) {
            continue; // RetroArch reads nothing there
        }
        let path = core_dir.join(format!("{name}.cfg"));
        let text = examine(&path).map_err(|reason| {
            format!(
                "RetroArch's settings file {} could not be read safely ({reason})",
                path.display()
            )
        })?;
        layers.push((path, text));
    }
    Ok(layers)
}

/// The folder RetroArch keeps its override files in: `configured` (its
/// `rgui_config_directory`), or `config/` beside the settings file when that
/// is not set. A value that cannot be resolved is an error, never guessed.
pub(crate) fn override_root(
    settings_file: &Path,
    configured: Option<&str>,
    home: Option<&Path>,
) -> Result<Option<PathBuf>, &'static str> {
    match configured {
        None | Some("") | Some("default") => {
            Ok(settings_file.parent().map(|parent| parent.join("config")))
        }
        Some(value) => expand_directory(value, home).map(Some),
    }
}

/// A settings value without quotes or a trailing `#` comment.
fn setting_value(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"')
        && let Some(end) = rest.find('"')
    {
        return rest[..end].to_string();
    }
    raw.split('#').next().unwrap_or("").trim().to_string()
}

/// One RetroArch settings file's text, read into its settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SettingsLayer {
    from: PathBuf,
    values: std::collections::HashMap<String, String>,
    /// Settings it gives two different values.
    contradicted: Vec<String>,
    /// It takes in other files, which are not read.
    includes: bool,
}

impl SettingsLayer {
    /// Reads `text` of the file `from`, keeping only the settings in `keys`.
    pub(crate) fn read(from: &Path, text: &str, keys: &[&str]) -> Self {
        let mut layer = Self {
            from: from.to_path_buf(),
            ..Self::default()
        };
        // A leading UTF-8 byte-order mark must not hide the first line's key.
        for line in text.strip_prefix('\u{feff}').unwrap_or(text).lines() {
            let line = line.trim();
            if line.starts_with("#include") || line.starts_with("#reference") {
                layer.includes = true;
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let (key, value) = (key.trim().to_string(), setting_value(value));
            if !keys.contains(&key.as_str()) {
                continue;
            }
            if let Some(previous) = layer.values.insert(key.clone(), value.clone())
                && previous != value
                && !layer.contradicted.contains(&key)
            {
                layer.contradicted.push(key);
            }
        }
        layer
    }

    /// Whether the file says anything about the settings it was read for, or
    /// takes in files that could.
    pub(crate) fn has_a_say(&self) -> bool {
        self.includes || !self.values.is_empty()
    }
}

/// The settings RetroArch uses for one start: its settings file, then the
/// override files of that start over it, in the order [`override_names`]
/// gives them. The last file that sets something wins.
pub(crate) struct EffectiveSettings<'a>(pub(crate) Vec<&'a SettingsLayer>);

impl EffectiveSettings<'_> {
    /// The value in use and the file it comes from; `None` when no file sets it.
    pub(crate) fn get(&self, key: &str) -> Option<(&str, &Path)> {
        self.0.iter().rev().find_map(|layer| {
            let value = layer.values.get(key)?;
            Some((value.as_str(), layer.from.as_path()))
        })
    }

    /// The files that take in others that are not read: what they set is unknown.
    pub(crate) fn with_includes(&self) -> impl Iterator<Item = &Path> {
        let with = self.0.iter().filter(|layer| layer.includes);
        with.map(|layer| layer.from.as_path())
    }

    /// The settings one file gives two different values, with that file.
    pub(crate) fn contradicted(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.0.iter().flat_map(|layer| {
            let keys = layer.contradicted.iter();
            keys.map(move |key| (key.as_str(), layer.from.as_path()))
        })
    }
}

/// Every override file in the core's folder `core_dir`: the name RetroArch
/// finds it by, and its text or why it cannot be read safely.
#[allow(clippy::type_complexity)]
pub(crate) fn override_files(
    core_dir: &Path,
) -> Result<Vec<(String, PathBuf, Result<String, String>)>, String> {
    let unreadable = |error: std::io::Error| {
        format!(
            "RetroArch's settings folder {} could not be read ({error})",
            core_dir.display()
        )
    };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(core_dir).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        // A game whose name is not text is never matched to a file by name.
        let name = path.file_name().and_then(|name| name.to_str());
        let Some(name) = name.and_then(|name| name.strip_suffix(".cfg")) else {
            continue;
        };
        let text = match examine(&path) {
            Ok(Some(text)) => Ok(text),
            Ok(None) => continue,
            Err(reason) => Err(format!(
                "RetroArch's settings file {} could not be read safely ({reason})",
                path.display()
            )),
        };
        files.push((name.to_string(), path.clone(), text));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// Expands RetroArch's `~` for a directory value. Other shortcuts (`:` is the
/// application folder) and `~user` forms are not resolvable and are refused.
/// Expands a RetroArch directory setting the way RetroArch does: a leading
/// `~/` is the home folder; `~user`, `:` shortcuts and relative paths are
/// refused rather than guessed.
pub fn expand_directory(value: &str, home: Option<&Path>) -> Result<PathBuf, &'static str> {
    if let Some(rest) = value.strip_prefix('~') {
        let home = home
            .filter(|h| h.is_absolute())
            .ok_or("the home folder is unknown")?;
        return match rest {
            "" => Ok(home.to_path_buf()),
            _ => match rest.strip_prefix('/') {
                Some(tail) => Ok(home.join(tail)),
                None => Err("a ~user shortcut"),
            },
        };
    }
    if value.starts_with(':') {
        return Err("a shortcut for RetroArch's own folder");
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("a relative path")
    }
}

/// `Ok(true)` a real directory, `Ok(false)` absent, `Err` anything else.
fn real_directory(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(metadata) if metadata.file_type().is_symlink() => Err("it is a link".into()),
        Ok(_) => Err("it is not a folder".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Reads a regular override file: `Ok(None)` if absent, the text otherwise.
fn examine(path: &Path) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    }
    read_regular_text(path).map(Some)
}

fn read_regular_text(path: &Path) -> Result<String, String> {
    let file = open_regular_file_nonblocking(path)
        .map_err(|e| format!("not a readable regular file: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_OVERRIDE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_OVERRIDE_BYTES {
        return Err("larger than an override file can be".into());
    }
    String::from_utf8(bytes).map_err(|_| "not text".to_string())
}

/// Reads RetroArch's settings file. Only a regular file is read, opened without
/// following links and without blocking, and checked to be the file that was
/// inspected. A link is refused (see [`symlinked_settings_message`]): following
/// one safely needs the shared RetroArch discovery to do so too, and a cheat
/// launch must never run with a different policy from the launch it builds on.
/// `Ok(None)` means there is no file.
fn read_configuration(path: &Path) -> Result<Option<(String, ConfigBinding)>, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "RetroArch's settings file {} could not be inspected ({e}), so cheats are unavailable.",
                path.display()
            ));
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(symlinked_settings_message(path));
    }
    if !metadata.is_file() {
        return Err(format!(
            "RetroArch's settings file {} is not a regular file, so cheats are unavailable.",
            path.display()
        ));
    }
    let file = open_regular_file_nonblocking(path).map_err(|e| {
        format!(
            "RetroArch's settings file {} could not be opened safely ({e}), so cheats are unavailable.",
            path.display()
        )
    })?;
    let opened = file.metadata().map_err(|e| {
        format!(
            "RetroArch's settings file {} could not be read ({e}).",
            path.display()
        )
    })?;
    if (opened.dev(), opened.ino()) != (metadata.dev(), metadata.ino()) {
        return Err(format!(
            "RetroArch's settings file {} changed while it was being opened, so cheats are unavailable.",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_OVERRIDE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            format!(
                "RetroArch's settings file {} could not be read ({e}).",
                path.display()
            )
        })?;
    if bytes.len() as u64 > MAX_OVERRIDE_BYTES {
        return Err(format!(
            "RetroArch's settings file {} is larger than EmuWiz reads, so cheats are unavailable.",
            path.display()
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        format!(
            "RetroArch's settings file {} is not text, so cheats are unavailable.",
            path.display()
        )
    })?;
    Ok(Some((
        text,
        ConfigBinding {
            path: path.to_path_buf(),
            identity: FileIdentity::of(&opened),
        },
    )))
}

fn sets_key(text: &str, key: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        !line.starts_with('#')
            && line
                .split_once('=')
                .is_some_and(|(name, _)| name.trim() == key)
    })
}

#[cfg(test)]
mod tests;
