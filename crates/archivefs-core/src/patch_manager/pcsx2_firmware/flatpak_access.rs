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
    for component in config_path.components() {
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

/// The permission files that apply to the app, in the order Flatpak applies
/// them (later overrides earlier): the manifest, then the overrides of the
/// installation it is installed in, then the user's own overrides (they apply
/// to a system install too). Only the install that will actually run is read:
/// the user installation when the app is installed there, else the system one.
fn permission_files(app_id: &str) -> Vec<PathBuf> {
    permission_files_in(app_id, user_flatpak_dir(), Path::new("/var/lib/flatpak"))
}

/// [`permission_files`] with the user and system installation folders given.
fn permission_files_in(app_id: &str, user: Option<PathBuf>, system: &Path) -> Vec<PathBuf> {
    if let Some(user) = &user
        && user.join("app").join(app_id).exists()
    {
        return vec![
            user.join("app")
                .join(app_id)
                .join("current/active/metadata"),
            user.join("overrides/global"),
            user.join("overrides").join(app_id),
        ];
    }
    let mut files = vec![
        system
            .join("app")
            .join(app_id)
            .join("current/active/metadata"),
        system.join("overrides/global"),
        system.join("overrides").join(app_id),
    ];
    if let Some(user) = user {
        files.push(user.join("overrides/global"));
        files.push(user.join("overrides").join(app_id));
    }
    files
}

/// Folders Flatpak never shows an app from the host, whatever the permissions
/// say: `/tmp`, `/var`, `/root` and `/run` (except `/run/media`).
fn reserved_by_flatpak(path: &Path) -> bool {
    if path.starts_with("/run/media") {
        return false;
    }
    ["/tmp", "/var", "/root", "/run"]
        .iter()
        .any(|reserved| path.starts_with(reserved))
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

/// Access the entries (in the order Flatpak applies them) give to `path`, an
/// absolute, normalised path. A later entry overrides an earlier one: a `!`
/// entry takes access away, `!host:reset` takes all of it away.
pub fn access_from_entries(entries: &[String], path: &Path, home: Option<&Path>) -> FlatpakAccess {
    if reserved_by_flatpak(path) {
        return FlatpakAccess::None;
    }
    let mut best = FlatpakAccess::None;
    for entry in entries {
        let (negated, entry) = match entry.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, entry.as_str()),
        };
        if negated && entry.ends_with(":reset") {
            best = FlatpakAccess::None;
            continue;
        }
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
        best = if negated { FlatpakAccess::None } else { mode };
    }
    best
}

/// What the app `app_id` already has for `path`, from its manifest and overrides.
pub fn flatpak_existing_access(app_id: &str, path: &Path) -> FlatpakAccess {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    access_from_files(permission_files(app_id), path, home.as_deref())
}

fn access_from_files(files: Vec<PathBuf>, path: &Path, home: Option<&Path>) -> FlatpakAccess {
    let mut entries = Vec::new();
    for file in files {
        if let Ok(text) = fs::read_to_string(&file) {
            entries.extend(filesystem_entries(&text));
        }
    }
    access_from_entries(&entries, path, home)
}

#[cfg(test)]
mod order_tests {
    use super::*;

    fn tree(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "archivefs-flatpak-order-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn put(file: PathBuf, filesystems: &str) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, format!("[Context]\nfilesystems={filesystems}\n")).unwrap();
    }

    #[test]
    fn the_user_wide_override_reaches_an_app_installed_for_the_user() {
        let root = tree("user");
        let (user, system) = (root.join("user"), root.join("system"));
        fs::create_dir_all(user.join("app/x.App")).unwrap();
        put(user.join("overrides/global"), "host;");
        // A system-wide override does not apply to a user installation.
        put(system.join("overrides/global"), "!host;");
        let files = permission_files_in("x.App", Some(user.clone()), &system);
        let usb = Path::new("/mnt/usbdrive/bios");
        assert_eq!(
            access_from_files(files.clone(), usb, None),
            FlatpakAccess::ReadWrite
        );
        // The app's own override comes after the user-wide one and wins.
        put(user.join("overrides/x.App"), "!/mnt/usbdrive;");
        let files = permission_files_in("x.App", Some(user), &system);
        assert_eq!(access_from_files(files, usb, None), FlatpakAccess::None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_system_installation_reads_its_own_overrides_then_the_users() {
        let root = tree("system");
        let (user, system) = (root.join("user"), root.join("system"));
        fs::create_dir_all(&user).unwrap();
        put(system.join("overrides/global"), "/mnt/a;");
        put(system.join("overrides/x.App"), "/mnt/b:ro;");
        put(user.join("overrides/global"), "/mnt/c;");
        let files = permission_files_in("x.App", Some(user), &system);
        let at = |p: &str| access_from_files(files.clone(), Path::new(p), None);
        assert_eq!(at("/mnt/a/x"), FlatpakAccess::ReadWrite);
        assert_eq!(at("/mnt/b/x"), FlatpakAccess::ReadOnly);
        assert_eq!(at("/mnt/c/x"), FlatpakAccess::ReadWrite);
        assert_eq!(at("/mnt/d/x"), FlatpakAccess::None);
        fs::remove_dir_all(root).unwrap();
    }
}
