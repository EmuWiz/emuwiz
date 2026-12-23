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

/// Folders a person has named in `user-dirs.dirs` (only its `XDG_*_DIR=` lines),
/// keyed by the lower-case name Flatpak uses (`documents`, `download`, ...).
/// `$HOME` at the start of a value is the home folder.
pub fn user_dirs_from(text: &str, home: &Path) -> std::collections::HashMap<String, PathBuf> {
    let mut dirs = std::collections::HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("XDG_") else {
            continue;
        };
        let Some((name, value)) = rest.split_once("_DIR=") else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        let path = match value.strip_prefix("$HOME") {
            Some(tail) => home.join(tail.trim_start_matches('/')),
            None if value.starts_with('/') => PathBuf::from(value),
            None => continue,
        };
        dirs.insert(name.to_ascii_lowercase().replace('_', "-"), path);
    }
    dirs
}

/// The person's `user-dirs.dirs`, read from the real configuration folder.
pub fn real_user_dirs(home: &Path) -> std::collections::HashMap<String, PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    fs::read_to_string(config.join("user-dirs.dirs"))
        .map(|text| user_dirs_from(&text, home))
        .unwrap_or_default()
}

/// What `xdg-documents` and the other Flatpak folder names stand for.
fn xdg_base(
    name: &str,
    home: &Path,
    user_dirs: &std::collections::HashMap<String, PathBuf>,
) -> Option<PathBuf> {
    let (key, default): (&str, &str) = match name {
        "xdg-desktop" => ("desktop", "Desktop"),
        "xdg-documents" => ("documents", "Documents"),
        "xdg-download" => ("download", "Downloads"),
        "xdg-music" => ("music", "Music"),
        "xdg-pictures" => ("pictures", "Pictures"),
        "xdg-public-share" => ("publicshare", "Public"),
        "xdg-templates" => ("templates", "Templates"),
        "xdg-videos" => ("videos", "Videos"),
        "xdg-config" => return Some(home.join(".config")),
        "xdg-cache" => return Some(home.join(".cache")),
        "xdg-data" => return Some(home.join(".local/share")),
        _ => return None,
    };
    Some(
        user_dirs
            .get(key)
            .cloned()
            .unwrap_or_else(|| home.join(default)),
    )
}

/// Looks a path up as it really is (links followed), or `None` when it cannot
/// be (missing, or its storage did not answer).
pub type Resolver<'a> = &'a dyn Fn(&Path) -> Option<PathBuf>;

/// Access the entries (in the order Flatpak applies them) give to `path`, an
/// absolute, normalised path. A later entry overrides an earlier one: a `!`
/// entry takes access away, `!host:reset` takes all of it away.
#[cfg(test)]
pub fn access_from_entries(entries: &[String], path: &Path, home: Option<&Path>) -> FlatpakAccess {
    access_from_entries_resolving(entries, path, home, &Default::default(), &|_| None)
}

/// [`access_from_entries`] that compares everything BOTH as written and as it
/// really is (`resolve`): an entry written through a link, a linked home folder
/// and the `xdg-*` names all count. A path that might be writable is never
/// reported as only readable.
pub fn access_from_entries_resolving(
    entries: &[String],
    path: &Path,
    home: Option<&Path>,
    user_dirs: &std::collections::HashMap<String, PathBuf>,
    resolve: Resolver,
) -> FlatpakAccess {
    let both = |p: &Path| -> Vec<PathBuf> {
        let mut all = vec![p.to_path_buf()];
        if let Some(real) = resolve(p)
            && real != p
        {
            all.push(real);
        }
        all
    };
    let paths = both(path);
    if paths.iter().any(|p| reserved_by_flatpak(p)) {
        return FlatpakAccess::None;
    }
    let homes: Vec<PathBuf> = home.map(both).unwrap_or_default();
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
        let bases: Vec<PathBuf> = match spec {
            "host" => {
                // Everything.
                best = if negated { FlatpakAccess::None } else { mode };
                continue;
            }
            "home" => homes.clone(),
            _ if spec.starts_with("xdg-") => {
                let (name, sub) = spec.split_once('/').unwrap_or((spec, ""));
                homes
                    .iter()
                    .filter_map(|h| xdg_base(name, h, user_dirs))
                    .flat_map(|b| both(&b.join(sub)))
                    .collect()
            }
            _ if spec.starts_with("~/") => homes
                .iter()
                .flat_map(|h| both(&h.join(&spec[2..])))
                .collect(),
            _ if spec.starts_with('/') => both(Path::new(spec)),
            _ => Vec::new(),
        };
        if bases
            .iter()
            .any(|base| paths.iter().any(|p| p.starts_with(base)))
        {
            best = if negated { FlatpakAccess::None } else { mode };
        }
    }
    best
}

/// What the app `app_id` already has for `path`, from its manifest and overrides.
/// For several paths in one answer use [`flatpak_access_checker`], which reads
/// the permission files and follows each link only once.
pub fn flatpak_existing_access(app_id: &str, path: &Path) -> FlatpakAccess {
    flatpak_access_checker(app_id)(path)
}

/// A checker for one answer: the permission files are read once, ONE path gate
/// is shared (so a dead mount costs its wait once, not once per path), and
/// each place is resolved at most once (the answer, also "did not answer", is
/// remembered). A place that does not answer is compared as written only.
/// Blocking: call it on a worker, never on the window thread.
pub fn flatpak_access_checker(app_id: &str) -> impl Fn(&Path) -> FlatpakAccess {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let user_dirs = home.as_deref().map(real_user_dirs).unwrap_or_default();
    let mut entries = Vec::new();
    for file in permission_files(app_id) {
        if let Ok(text) = fs::read_to_string(&file) {
            entries.extend(filesystem_entries(&text));
        }
    }
    let gate = crate::bounded_paths::PathGate::new();
    let seen: std::cell::RefCell<std::collections::HashMap<PathBuf, Option<PathBuf>>> =
        Default::default();
    move |path: &Path| {
        let resolve = |p: &Path| {
            if let Some(known) = seen.borrow().get(p) {
                return known.clone();
            }
            let owned = p.to_path_buf();
            let real = gate.ask(p, move || fs::canonicalize(owned).ok()).flatten();
            seen.borrow_mut().insert(p.to_path_buf(), real.clone());
            real
        };
        access_from_entries_resolving(&entries, path, home.as_deref(), &user_dirs, &resolve)
    }
}

#[cfg(test)]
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

#[cfg(test)]
mod link_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn real(p: &Path) -> Option<PathBuf> {
        fs::canonicalize(p).ok()
    }

    fn tree(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "archivefs-flatpak-link-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::canonicalize(root).unwrap()
    }

    fn entries(list: &[&str]) -> Vec<String> {
        list.iter().map(|e| e.to_string()).collect()
    }

    #[test]
    fn an_override_written_through_a_link_covers_the_real_folder() {
        let root = tree("override");
        fs::create_dir_all(root.join("games/bios")).unwrap();
        symlink(root.join("games"), root.join("shortcut")).unwrap();
        let entry = format!("{}/shortcut:rw", root.display());
        let at = root.join("games/bios");
        let seen = access_from_entries_resolving(
            &entries(&[&entry]),
            &at,
            None,
            &Default::default(),
            &real,
        );
        assert_eq!(seen, FlatpakAccess::ReadWrite);
        // Without following links the same entry would have been missed.
        assert_eq!(
            access_from_entries(&entries(&[&entry]), &at, None),
            FlatpakAccess::None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_linked_home_still_counts_as_home() {
        let root = tree("home");
        fs::create_dir_all(root.join("data/home/u/bios")).unwrap();
        symlink(root.join("data/home"), root.join("home")).unwrap();
        let home = root.join("home/u");
        let at = root.join("data/home/u/bios");
        let seen = access_from_entries_resolving(
            &entries(&["home"]),
            &at,
            Some(&home),
            &Default::default(),
            &real,
        );
        assert_eq!(seen, FlatpakAccess::ReadWrite);
        let seen = access_from_entries_resolving(
            &entries(&["~/bios"]),
            &at,
            Some(&home),
            &Default::default(),
            &real,
        );
        assert_eq!(seen, FlatpakAccess::ReadWrite);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_xdg_names_are_recognised_also_when_translated() {
        let home = Path::new("/home/u");
        let docs = Path::new("/home/u/Documents/bios");
        let none: std::collections::HashMap<String, PathBuf> = Default::default();
        let seen = |list: &[&str], dirs: &std::collections::HashMap<String, PathBuf>| {
            access_from_entries_resolving(&entries(list), docs, Some(home), dirs, &|_| None)
        };
        assert_eq!(seen(&["xdg-documents"], &none), FlatpakAccess::ReadWrite);
        assert_eq!(
            seen(&["xdg-documents/bios:ro"], &none),
            FlatpakAccess::ReadOnly
        );
        assert_eq!(seen(&["xdg-download"], &none), FlatpakAccess::None);
        let translated = user_dirs_from(
            "XDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\nOTHER=\"/x\"\n",
            home,
        );
        assert_eq!(seen(&["xdg-documents"], &translated), FlatpakAccess::None);
        assert_eq!(
            access_from_entries_resolving(
                &entries(&["xdg-documents"]),
                Path::new("/home/u/Dokumente/b"),
                Some(home),
                &translated,
                &|_| None
            ),
            FlatpakAccess::ReadWrite
        );
    }
}
