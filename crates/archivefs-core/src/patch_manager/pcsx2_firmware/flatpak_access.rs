//! What a Flatpak PCSX2 can already see, so a launch only ever ADDS access.
//!
//! A `--filesystem=<path>:ro` option given on the command line replaces what
//! the app's manifest or the user's overrides allow for that path. Granting a
//! folder read-only that the sandbox may already write to would take the right
//! away. This reads the same permission files Flatpak reads (manifest,
//! `overrides/global`, `overrides/<app id>`) and says whether a path is already
//! covered, and whether it is covered for writing.

use std::fs;
use std::path::{Path, PathBuf};

/// How much of a path the sandbox already has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlatpakAccess {
    None,
    ReadOnly,
    ReadWrite,
}

/// The app id of a Flatpak profile, from `~/.var/app/<id>/...`.
pub fn flatpak_app_id_of(config_path: &Path) -> Option<String> {
    let parts: Vec<_> = config_path.components().collect();
    parts.windows(3).find_map(|w| {
        let name = |i: usize| w[i].as_os_str().to_str();
        (name(0) == Some(".var") && name(1) == Some("app"))
            .then(|| name(2).map(str::to_string))
            .flatten()
    })
}

/// The app's own data folder, `~/.var/app/<id>`: always visible to it, always
/// writable, never granted again.
pub fn flatpak_own_folder(config_path: &Path) -> Option<PathBuf> {
    let mut own = PathBuf::new();
    let mut seen = 0u8;
    let mut components = config_path.components().peekable();
    while let Some(component) = components.next() {
        own.push(component.as_os_str());
        match (seen, component.as_os_str().to_str()) {
            (0, Some(".var")) => seen = 1,
            (1, Some("app")) => seen = 2,
            (2, Some(_)) => return Some(own),
            (_, _) => seen = 0,
        }
    }
    None
}

fn user_flatpak_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(data).join("flatpak"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share/flatpak"))
}

fn permission_files(app_id: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Some(user) = user_flatpak_dir() {
        files.push(
            user.join("app")
                .join(app_id)
                .join("current/active/metadata"),
        );
        files.push(user.join("overrides/global"));
        files.push(user.join("overrides").join(app_id));
    }
    files.push(
        PathBuf::from("/var/lib/flatpak/app")
            .join(app_id)
            .join("current/active/metadata"),
    );
    files.push(PathBuf::from("/var/lib/flatpak/overrides/global"));
    files.push(PathBuf::from("/var/lib/flatpak/overrides").join(app_id));
    files
}

/// The `filesystems=` entries of one permission file's `[Context]` group.
fn filesystem_entries(text: &str) -> Vec<String> {
    let mut in_context = false;
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_context = line == "[Context]";
        } else if in_context && let Some(list) = line.strip_prefix("filesystems=") {
            entries.extend(
                list.split(';')
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                    .map(str::to_string),
            );
        }
    }
    entries
}

/// Access the entries already give to `path` (an absolute, normalised path).
pub fn access_from_entries(entries: &[String], path: &Path, home: Option<&Path>) -> FlatpakAccess {
    let mut best = FlatpakAccess::None;
    let mut denied = false;
    for entry in entries {
        let (negated, entry) = match entry.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, entry.as_str()),
        };
        let (spec, mode) = match entry.rsplit_once(':') {
            Some((spec, "ro")) => (spec, FlatpakAccess::ReadOnly),
            Some((spec, "rw" | "create")) => (spec, FlatpakAccess::ReadWrite),
            _ => (entry, FlatpakAccess::ReadWrite),
        };
        let covers = match spec {
            "host" => true,
            "home" => home.is_some_and(|home| path.starts_with(home)),
            _ => {
                let base = if let Some(rest) = spec.strip_prefix("~/") {
                    home.map(|home| home.join(rest))
                } else if spec.starts_with('/') {
                    Some(PathBuf::from(spec))
                } else {
                    None
                };
                base.is_some_and(|base| path.starts_with(base))
            }
        };
        if !covers {
            continue;
        }
        if negated {
            denied = true;
        } else if mode == FlatpakAccess::ReadWrite || best == FlatpakAccess::None {
            best = mode;
        }
    }
    if denied { FlatpakAccess::None } else { best }
}

/// What the app `app_id` already has for `path`, from its manifest and overrides.
pub fn flatpak_existing_access(app_id: &str, path: &Path) -> FlatpakAccess {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut entries = Vec::new();
    for file in permission_files(app_id) {
        if let Ok(text) = fs::read_to_string(&file) {
            entries.extend(filesystem_entries(&text));
        }
    }
    access_from_entries(&entries, path, home.as_deref())
}
