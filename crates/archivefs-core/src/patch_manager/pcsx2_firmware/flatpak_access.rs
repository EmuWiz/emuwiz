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
/// say: `/tmp`, `/var`, `/root` and `/run` (except `/run/media`, and
/// `/var/home`, where some systems keep the home folders).
fn reserved_by_flatpak(path: &Path) -> bool {
    if path.starts_with("/run/media") || path.starts_with("/var/home") {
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
    // A user folder that IS the home folder: the entry counts for nothing (as
    // Flatpak does; recalled from its source, not proven by its manual).
    match user_dirs.get(key) {
        Some(dir) if dir.as_path() == home => None,
        Some(dir) => Some(dir.clone()),
        None => Some(home.join(default)),
    }
}

/// Looks a path up as it really is (links followed), or `None` when it cannot
/// be (missing, or its storage did not answer).
pub type Resolver<'a> = &'a dyn Fn(&Path) -> Option<PathBuf>;

/// Access the entries (in the order Flatpak applies them) give to `path`, an
/// absolute, normalised path. A later entry overrides an earlier one: a `!`
/// entry takes access away; `!host:reset` drops what EARLIER files gave (one list here is one file, so it takes nothing of its own away).
#[cfg(test)]
pub fn access_from_entries(entries: &[String], path: &Path, home: Option<&Path>) -> FlatpakAccess {
    access_from_entries_resolving(
        std::slice::from_ref(&entries.to_vec()),
        path,
        home,
        &Default::default(),
        &|_| None,
    )
}

/// One `filesystems=` entry applied to the settled list: the same spec is
/// replaced; any `!x:reset` (only `host:reset` exists) is ignored here.
fn apply_entry(settled: &mut Vec<(String, bool, FlatpakAccess)>, entry: &str) {
    let (negated, entry) = match entry.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, entry),
    };
    if entry.ends_with(":reset") {
        return;
    }
    let (spec, mode) = match entry.rsplit_once(':') {
        Some((spec, "ro")) => (spec, FlatpakAccess::ReadOnly),
        Some((spec, "rw" | "create")) => (spec, FlatpakAccess::ReadWrite),
        _ => (entry, FlatpakAccess::ReadWrite),
    };
    // One spelling per place: `~` is `home`, `~/x` is `home/x`.
    let spec = spec.trim_end_matches('/');
    let spec = match spec.strip_prefix("~/") {
        Some(rest) => format!("home/{rest}"),
        None if spec == "~" => "home".to_string(),
        None => spec.to_string(),
    };
    let spec = spec.as_str();
    settled.retain(|(seen, _, _)| seen != spec);
    settled.push((spec.to_string(), negated, mode));
}

/// [`access_from_entries`] that compares everything BOTH as written and as it
/// really is (`resolve`): an entry written through a link, a linked home folder
/// and the `xdg-*` names all count. A path that might be writable is never
/// reported as only readable.
///
/// Flatpak's rules (flatpak-run, `--nofilesystem`): a later file replaces the
/// SAME entry of an earlier one; `!host:reset` drops what EARLIER files gave
/// (not the entries of its own file, in any order);
/// then the most specific (longest) matching folder decides, `host` being the
/// least specific, because a refusal "does not prevent access to a more
/// narrowly-scoped --filesystem".
pub fn access_from_entries_resolving(
    layers: &[Vec<String>],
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
    // The settled entries: (spec, refused, mode), one per spec. Each file is a
    // layer; `!host:reset` in a layer drops what the layers BEFORE it gave (what
    // is inherited), never the entries of its own file, whatever their order.
    let mut settled: Vec<(String, bool, FlatpakAccess)> = Vec::new();
    for layer in layers {
        if layer.iter().any(|entry| entry == "!host:reset") {
            settled.clear();
        }
        for entry in layer {
            apply_entry(&mut settled, entry);
        }
    }
    let homes: Vec<PathBuf> = home.map(both).unwrap_or_default();
    // Every place with the length of its REAL spelling, so a link written long
    // that leads to a short folder does not outrank a real narrower one.
    let placed = |b: &Path| -> Vec<(PathBuf, usize)> {
        let all = both(b);
        let real_len = all.last().map_or(0, |real| real.components().count());
        all.into_iter().map(|p| (p, real_len)).collect()
    };
    let rank = |a: FlatpakAccess| match a {
        FlatpakAccess::None => 0,
        FlatpakAccess::ReadOnly => 1,
        FlatpakAccess::ReadWrite => 2,
    };
    // (specificity, access) of the best match so far. The longer folder wins;
    // at an equal length the more permissive one (in doubt, never `:ro` for
    // something that may be writable).
    let mut best: Option<(usize, FlatpakAccess)> = None;
    for (spec, negated, mode) in &settled {
        let bases: Vec<(PathBuf, usize)> = match spec.as_str() {
            "host" => vec![(PathBuf::from("/"), 1)],
            "home" => homes.iter().flat_map(|h| placed(h)).collect(),
            _ if spec.starts_with("xdg-") => {
                let (name, sub) = spec.split_once('/').unwrap_or((spec, ""));
                // Never the whole home: a name that resolves to home (as written
                // or really) is left out.
                homes
                    .iter()
                    .filter_map(|h| xdg_base(name, h, user_dirs))
                    .filter(|b| !both(b).iter().any(|r| homes.contains(r)))
                    .flat_map(|b| placed(&b.join(sub)))
                    .collect()
            }
            _ if spec.starts_with("home/") => {
                let rest = spec.split_once('/').map_or("", |(_, rest)| rest);
                homes.iter().flat_map(|h| placed(&h.join(rest))).collect()
            }
            _ if spec.starts_with('/') => placed(Path::new(spec)),
            _ => Vec::new(),
        };
        let specificity = bases
            .iter()
            .filter(|(base, _)| paths.iter().any(|p| p.starts_with(base)))
            .map(|(_, len)| *len)
            .max();
        let Some(specificity) = specificity else {
            continue;
        };
        let access = if *negated { FlatpakAccess::None } else { *mode };
        let wins = match best {
            None => true,
            Some((seen, seen_access)) => {
                specificity > seen || (specificity == seen && rank(access) >= rank(seen_access))
            }
        };
        if wins {
            best = Some((specificity, access));
        }
    }
    best.map_or(FlatpakAccess::None, |(_, access)| access)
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
    let layers: Vec<Vec<String>> = permission_files(app_id)
        .iter()
        .filter_map(|file| fs::read_to_string(file).ok())
        .map(|text| filesystem_entries(&text))
        .collect();
    access_checker_with(
        layers,
        home,
        user_dirs,
        super::bounded::BoundedGate::for_entries(),
    )
}

/// [`flatpak_access_checker`] with the permission layers, home, named folders
/// and gate given.
pub fn access_checker_with(
    layers: Vec<Vec<String>>,
    home: Option<PathBuf>,
    user_dirs: std::collections::HashMap<String, PathBuf>,
    gate: super::bounded::BoundedGate,
) -> impl Fn(&Path) -> FlatpakAccess {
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
        access_from_entries_resolving(&layers, path, home.as_deref(), &user_dirs, &resolve)
    }
}

#[cfg(test)]
fn access_from_files(files: Vec<PathBuf>, path: &Path, home: Option<&Path>) -> FlatpakAccess {
    let layers: Vec<Vec<String>> = files
        .iter()
        .filter_map(|file| fs::read_to_string(file).ok())
        .map(|text| filesystem_entries(&text))
        .collect();
    access_from_entries_resolving(&layers, path, home, &Default::default(), &|_| None)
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
    use std::collections::HashMap;

    // Invented places under /mnt/t (never /tmp, which Flatpak never shows) and a
    // pretend resolver that follows these "links": a path starting with a key
    // continues under its value.
    fn follow(links: &'static [(&'static str, &'static str)]) -> impl Fn(&Path) -> Option<PathBuf> {
        move |p: &Path| {
            links.iter().find_map(|(from, to)| {
                p.strip_prefix(from)
                    .ok()
                    .map(|rest| Path::new(to).join(rest))
            })
        }
    }

    fn entries(list: &[&str]) -> Vec<String> {
        list.iter().map(|e| e.to_string()).collect()
    }

    fn at(list: &[&str], path: &str, home: Option<&str>) -> FlatpakAccess {
        access_from_entries_resolving(
            &[entries(list)],
            Path::new(path),
            home.map(Path::new),
            &HashMap::new(),
            &|_| None,
        )
    }

    #[test]
    fn an_override_written_through_a_link_covers_the_real_folder() {
        let resolve = follow(&[("/mnt/t/shortcut", "/mnt/t/games")]);
        let list = vec![entries(&["/mnt/t/shortcut:rw"])];
        let none = HashMap::new();
        let seen = access_from_entries_resolving(
            &list,
            Path::new("/mnt/t/games/bios"),
            None,
            &none,
            &resolve,
        );
        assert_eq!(seen, FlatpakAccess::ReadWrite);
        // Without following links the same entry would have been missed.
        assert_eq!(
            access_from_entries(&list[0], Path::new("/mnt/t/games/bios"), None),
            FlatpakAccess::None
        );
    }

    #[test]
    fn a_linked_home_still_counts_as_home() {
        let resolve = follow(&[("/mnt/t/homelink", "/mnt/t/data")]);
        let none = HashMap::new();
        let home = Path::new("/mnt/t/homelink/u");
        let bios = Path::new("/mnt/t/data/u/bios");
        for list in [&["home"][..], &["~/bios"][..], &["home/bios"][..]] {
            let seen =
                access_from_entries_resolving(&[entries(list)], bios, Some(home), &none, &resolve);
            assert_eq!(seen, FlatpakAccess::ReadWrite, "{list:?}");
        }
        assert_eq!(
            at(&["~"], "/mnt/t/u/x", Some("/mnt/t/u")),
            FlatpakAccess::ReadWrite
        );
    }

    #[test]
    fn the_xdg_names_are_recognised_also_when_translated() {
        let home = Path::new("/home/u");
        let docs = Path::new("/home/u/Documents/bios");
        let none: HashMap<String, PathBuf> = HashMap::new();
        let seen = |list: &[&str], dirs: &HashMap<String, PathBuf>| {
            access_from_entries_resolving(&[entries(list)], docs, Some(home), dirs, &|_| None)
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
        let german = Path::new("/home/u/Dokumente/b");
        assert_eq!(
            access_from_entries_resolving(
                &[entries(&["xdg-documents"])],
                german,
                Some(home),
                &translated,
                &|_| None
            ),
            FlatpakAccess::ReadWrite
        );
        // A user-dirs value that is the home folder itself is ignored: the
        // default name applies, not "the whole home".
        let silly = user_dirs_from("XDG_DOCUMENTS_DIR=\"$HOME/\"\n", home);
        assert_eq!(
            access_from_entries_resolving(
                &[entries(&["xdg-documents"])],
                Path::new("/home/u/other"),
                Some(home),
                &silly,
                &|_| None
            ),
            FlatpakAccess::None
        );
        // The same through a linked home: Documents named as the real home.
        let resolve = follow(&[("/mnt/t/homelink", "/mnt/t/data")]);
        let named = user_dirs_from(
            "XDG_DOCUMENTS_DIR=\"/mnt/t/data/u\"\n",
            Path::new("/mnt/t/homelink/u"),
        );
        assert_eq!(
            access_from_entries_resolving(
                &[entries(&["xdg-documents"])],
                Path::new("/mnt/t/data/u/other"),
                Some(Path::new("/mnt/t/homelink/u")),
                &named,
                &resolve,
            ),
            FlatpakAccess::None
        );
    }

    #[test]
    fn a_narrower_grant_survives_a_wider_refusal_in_either_order() {
        for (a, b) in [("/mnt/usb/bios", "!host"), ("!host", "/mnt/usb/bios")] {
            assert_eq!(
                at(&[a, b], "/mnt/usb/bios/x", None),
                FlatpakAccess::ReadWrite,
                "{a};{b}"
            );
        }
        for (a, b) in [("~/Games/bios", "!home"), ("!home", "~/Games/bios")] {
            assert_eq!(
                at(&[a, b], "/mnt/t/u/Games/bios/x", Some("/mnt/t/u")),
                FlatpakAccess::ReadWrite,
                "{a};{b}"
            );
        }
        for (a, b) in [
            ("!/mnt/usb/bios", "/mnt/usb"),
            ("/mnt/usb", "!/mnt/usb/bios"),
        ] {
            assert_eq!(
                at(&[a, b], "/mnt/usb/bios/x", None),
                FlatpakAccess::None,
                "{a};{b}"
            );
        }
        for (a, b) in [
            ("/mnt/usb/bios:ro", "/mnt/usb"),
            ("/mnt/usb", "/mnt/usb/bios:ro"),
        ] {
            assert_eq!(
                at(&[a, b], "/mnt/usb/bios/x", None),
                FlatpakAccess::ReadOnly,
                "{a};{b}"
            );
        }
    }

    fn layered(layers: &[&[&str]], path: &str) -> FlatpakAccess {
        let layers: Vec<Vec<String>> = layers.iter().map(|l| entries(l)).collect();
        access_from_entries_resolving(&layers, Path::new(path), None, &HashMap::new(), &|_| None)
    }

    #[test]
    fn a_later_file_replaces_the_same_entry() {
        let one = |layers: &[&[&str]]| layered(layers, "/mnt/a/x");
        assert_eq!(one(&[&["/mnt/a"], &["/mnt/a:ro"]]), FlatpakAccess::ReadOnly);
        assert_eq!(
            one(&[&["/mnt/a:ro"], &["/mnt/a"]]),
            FlatpakAccess::ReadWrite
        );
        assert_eq!(one(&[&["/mnt/a"], &["!/mnt/a"]]), FlatpakAccess::None);
    }

    #[test]
    fn a_reset_drops_what_earlier_files_gave_never_its_own_files_entries() {
        let one = |layers: &[&[&str]]| layered(layers, "/mnt/usb/bios/x");
        // The same file, in both orders: the bios folder stays writable.
        assert_eq!(
            one(&[&["/mnt/usb/bios", "!host:reset"]]),
            FlatpakAccess::ReadWrite
        );
        assert_eq!(
            one(&[&["!host:reset", "/mnt/usb/bios"]]),
            FlatpakAccess::ReadWrite
        );
        // Manifest, then a later file with the reset: the manifest's entry is dropped...
        assert_eq!(
            one(&[&["/mnt/usb/bios"], &["!host:reset"]]),
            FlatpakAccess::None
        );
        // ...unless the later file names it again itself (either order).
        assert_eq!(
            one(&[&["/mnt/usb/bios"], &["!host:reset", "/mnt/usb/bios:ro"]]),
            FlatpakAccess::ReadOnly
        );
        assert_eq!(
            one(&[&["/mnt/usb/bios"], &["/mnt/usb/bios:ro", "!host:reset"]]),
            FlatpakAccess::ReadOnly
        );
        // A reset in an earlier file does not touch a later file.
        assert_eq!(
            one(&[&["!host:reset"], &["/mnt/usb/bios"]]),
            FlatpakAccess::ReadWrite
        );
        // Only host:reset clears; any other reset form is not a clear-all.
        assert_eq!(
            one(&[&["/mnt/usb/bios"], &["!home:reset"]]),
            FlatpakAccess::ReadWrite
        );
    }

    #[test]
    fn a_home_under_var_home_is_not_reserved() {
        assert_eq!(
            at(&["home"], "/var/home/u/bios", Some("/var/home/u")),
            FlatpakAccess::ReadWrite
        );
        assert_eq!(at(&["host"], "/var/tmp/x", None), FlatpakAccess::None);
        assert_eq!(at(&["host"], "/tmp/x", None), FlatpakAccess::None);
        assert_eq!(
            at(&["host"], "/var/home/u/x", None),
            FlatpakAccess::ReadWrite
        );
    }

    #[test]
    fn at_an_equal_length_the_more_permissive_entry_wins_and_tilde_is_home() {
        // /mnt/a (rw) and its link spelling name the same folder: never :ro.
        let resolve = follow(&[("/mnt/t/alias", "/mnt/t/real")]);
        let none = HashMap::new();
        for list in [
            &["/mnt/t/alias:ro", "/mnt/t/real"][..],
            &["/mnt/t/real", "/mnt/t/alias:ro"][..],
        ] {
            let seen = access_from_entries_resolving(
                &[entries(list)],
                Path::new("/mnt/t/real/x"),
                None,
                &none,
                &resolve,
            );
            assert_eq!(seen, FlatpakAccess::ReadWrite, "{list:?}");
        }
        // `~/x` replaces `home/x` (same place), later wins.
        assert_eq!(
            at(&["home/x", "~/x:ro"], "/mnt/t/u/x/y", Some("/mnt/t/u")),
            FlatpakAccess::ReadOnly
        );
        assert_eq!(
            at(&["~/x:ro", "home/x"], "/mnt/t/u/x/y", Some("/mnt/t/u")),
            FlatpakAccess::ReadWrite
        );
        assert_eq!(
            at(&["home:ro", "~"], "/mnt/t/u/y", Some("/mnt/t/u")),
            FlatpakAccess::ReadWrite
        );
    }

    #[test]
    fn lengths_are_compared_in_the_real_spelling() {
        // A refusal written through a LONG link that leads to a SHORT real
        // folder must not outrank a narrower grant that really is deeper.
        let resolve = follow(&[("/mnt/t/a/b/c/d/e/link", "/mnt/t/short")]);
        let none = HashMap::new();
        let seen = access_from_entries_resolving(
            &[entries(&["/mnt/t/short/deep", "!/mnt/t/a/b/c/d/e/link"])],
            Path::new("/mnt/t/a/b/c/d/e/link/deep/x"),
            None,
            &none,
            &resolve,
        );
        assert_eq!(seen, FlatpakAccess::ReadWrite);
    }

    /// Real links on a real disk, through the checker and its gate. The folder
    /// is under /dev/shm: Flatpak never shows an app /tmp, which a temporary
    /// folder would be under.
    #[test]
    fn real_links_through_the_checker() {
        use std::os::unix::fs::symlink;
        let shm = Path::new("/dev/shm");
        // Fails loudly rather than passing without running: this check needs a
        // real disk that is not under /tmp.
        assert!(
            shm.is_dir(),
            "no /dev/shm here: the real-links check cannot run"
        );
        let root = shm.join(format!("archivefs-n3-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("games/bios")).unwrap();
        fs::create_dir_all(root.join("data/u/Documents")).unwrap();
        symlink(root.join("games"), root.join("shortcut")).unwrap();
        symlink(root.join("data"), root.join("homelink")).unwrap();
        let real_root = fs::canonicalize(&root).unwrap();
        let layers = vec![entries(&[&format!("{}/shortcut:rw", root.display())])];
        let check = access_checker_with(
            layers,
            Some(root.join("homelink/u")),
            HashMap::new(),
            crate::patch_manager::pcsx2_firmware::bounded::BoundedGate::for_entries(),
        );
        assert_eq!(
            check(&real_root.join("games/bios")),
            FlatpakAccess::ReadWrite
        );
        assert_eq!(check(&real_root.join("data")), FlatpakAccess::None);
        let home_check = access_checker_with(
            vec![entries(&["xdg-documents"])],
            Some(root.join("homelink/u")),
            HashMap::new(),
            crate::patch_manager::pcsx2_firmware::bounded::BoundedGate::for_entries(),
        );
        assert_eq!(
            home_check(&real_root.join("data/u/Documents/bios")),
            FlatpakAccess::ReadWrite
        );
        assert_eq!(
            home_check(&real_root.join("data/u/other")),
            FlatpakAccess::None
        );
        fs::remove_dir_all(root).unwrap();
    }
}
