//! Finishes the emulator inventory so Setup, Launch and Updates agree on what
//! is installed: what a program really is (a wrapper for a Flatpak, a link to
//! a distribution package, an AppImage, a portable folder or a program built
//! by hand), who owns it, and which version it is, all without starting any
//! emulator.
//!
//! Reuses the existing pieces: PATH inventory ([`crate::emulator_inventory`]),
//! package ownership and Flatpak listing ([`crate::emulator_lifecycle`]) and
//! the known-location discovery of the launch resolver
//! ([`crate::launch::installation_support`]). Nothing is installed or
//! changed. Blocking (runs `dpkg-query`, `flatpak list`, bounded): call it
//! from a worker thread.

use std::fs;
use std::path::{Path, PathBuf};

use crate::emulator_inventory::{
    BuildChannel, EmulatorInstallation, EmulatorInventory, InstallationType, InventoryEmulator,
    InventoryWarning, SaveStateRisk, UpdateCapability, VersionConfidence, VersionSource,
};
use crate::emulator_lifecycle::{FlatpakInstallation, bounded_command, discover_flatpak};

/// What a small launcher script in `PATH` really starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WrapperTarget {
    Flatpak(String),
    Executable(PathBuf),
}

/// Reads a short `#!` script (never runs it) and says what it launches:
/// `exec flatpak run net.pcsx2.PCSX2 "$@"` is a Flatpak,
/// `exec /usr/games/mame "$@"` is that program.
#[must_use]
pub fn wrapper_target(path: &Path) -> Option<WrapperTarget> {
    use std::io::Read;
    let meta = fs::symlink_metadata(path).ok()?;
    // Flatpak's own export launcher is a link into its app folder; that one
    // form is followed (see `flatpak_export_link_target`), every other link
    // is refused as before.
    let followed;
    let path = if meta.file_type().is_symlink() {
        followed = flatpak_export_link_target(path)?;
        followed.as_path()
    } else {
        path
    };
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path).ok()?.read_to_string(&mut text).ok()?;
    wrapper_target_from_text(&text)
}

/// Where `<base>/exports/bin/<app id>` really leads, only when that is the
/// shape Flatpak makes: a file of the same name below `<base>/app/<app id>/`.
/// Any other link (elsewhere, another name) gives `None`.
fn flatpak_export_link_target(path: &Path) -> Option<PathBuf> {
    let id = path.file_name()?.to_str()?;
    let bin = path.parent()?;
    let exports = bin.parent()?;
    if bin.file_name()? != "bin" || exports.file_name()? != "exports" {
        return None;
    }
    let base = fs::canonicalize(exports.parent()?).ok()?;
    let real = fs::canonicalize(path).ok()?;
    (real.starts_with(base.join("app").join(id)) && real.file_name()?.to_str()? == id)
        .then_some(real)
}

fn unquote(token: &str) -> &str {
    token.trim_matches(['"', '\''])
}

fn wrapper_target_from_text(text: &str) -> Option<WrapperTarget> {
    if !text.starts_with("#!") {
        return None;
    }
    for line in text.lines().skip(1) {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = line.split_whitespace().map(unquote).collect();
        let Some(exec_at) = tokens.iter().position(|t| *t == "exec") else {
            continue;
        };
        let rest = &tokens[exec_at + 1..];
        let program = rest
            .iter()
            .position(|t| !t.contains('=') && !t.starts_with('-'));
        let Some(program) = program else { continue };
        let name = Path::new(rest[program]).file_name()?.to_str()?;
        if name == "flatpak" {
            let after = &rest[program + 1..];
            let run = after.iter().position(|t| *t == "run")?;
            let id = after[run + 1..].iter().find(|t| {
                !t.starts_with('-') && t.contains('.') && !t.contains('/') && !t.contains('$')
            })?;
            return Some(WrapperTarget::Flatpak((*id).to_string()));
        }
        if rest[program].starts_with('/') && !rest[program].contains('$') {
            return Some(WrapperTarget::Executable(PathBuf::from(rest[program])));
        }
        return None;
    }
    None
}

/// `0.264+dfsg.1-1ubuntu0.1~esm1` is MAME 0.264; `3.7.1+dfsg1-2build3` is
/// VICE 3.7.1. Epoch, packaging revision and repack markers are not the
/// program's version.
#[must_use]
pub fn upstream_version(package_version: &str) -> String {
    let v = package_version.trim();
    let v = v.split_once(':').map_or(v, |(epoch, rest)| {
        if epoch.chars().all(|c| c.is_ascii_digit()) {
            rest
        } else {
            v
        }
    });
    let v = v.split(['+', '~']).next().unwrap_or(v);
    let v = match v.rsplit_once('-') {
        Some((upstream, revision))
            if revision.chars().next().is_some_and(|c| c.is_ascii_digit()) =>
        {
            upstream
        }
        _ => v,
    };
    v.to_string()
}

/// One installed package that owns a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Owner {
    pub manager: &'static str,
    pub package: String,
    pub package_version: Option<String>,
}

/// Asks the distribution's own package database which package owns `path`.
/// `None` means no package owns it: a genuinely self-managed program.
#[must_use]
pub fn package_owner(path: &Path) -> Option<Owner> {
    let real = fs::canonicalize(path).ok()?;
    let p = real.to_str()?;
    if let Ok(out) = bounded_command("dpkg-query", &["-S", "--", p]) {
        // `pkg[, pkg2]: /path` per line; diversion notes are not owners.
        let line = out
            .lines()
            .find(|l| !l.starts_with("diversion by") && l.contains(": "))?;
        let package = line
            .split(": ")
            .next()?
            .split([',', ':'])
            .next()?
            .trim()
            .to_string();
        if !package.is_empty() {
            let version = bounded_command("dpkg-query", &["-W", "-f=${Version}", &package]).ok();
            return Some(Owner {
                manager: "dpkg",
                package,
                package_version: version,
            });
        }
    }
    if let Ok(out) = bounded_command(
        "rpm",
        &["-qf", "--qf", "%{NAME} %{VERSION}-%{RELEASE}\n", "--", p],
    ) {
        let mut parts = out.lines().next()?.split_whitespace();
        let package = parts.next()?.to_string();
        return Some(Owner {
            manager: "rpm",
            package,
            package_version: parts.next().map(str::to_string),
        });
    }
    None
}

fn under(path: &Path, root: Option<&Path>) -> bool {
    root.is_some_and(|r| path.starts_with(r))
}

/// Where the squashfs image starts inside a type-2 AppImage: the end of its
/// ELF runtime (section headers last). `None` for anything that is not a
/// plain type-2 AppImage (type 1, a script, another ELF). The file is only
/// read, never executed.
fn appimage_squashfs_offset(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let mut h = [0u8; 64];
    f.read_exact(&mut h).ok()?;
    // ELF64 little endian, with the AppImage type-2 marker `AI\x02` at 8.
    if &h[0..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 || &h[8..11] != b"AI\x02" {
        return None;
    }
    let shoff = u64::from_le_bytes(h[40..48].try_into().ok()?);
    let shentsize = u64::from(u16::from_le_bytes(h[58..60].try_into().ok()?));
    let shnum = u64::from(u16::from_le_bytes(h[60..62].try_into().ok()?));
    let offset = shoff.checked_add(shentsize.checked_mul(shnum)?)?;
    let mut magic = [0u8; 4];
    f.seek(SeekFrom::Start(offset)).ok()?;
    f.read_exact(&mut magic).ok()?;
    (&magic == b"hsqs").then_some(offset)
}

/// Unpacks just `pattern` from the AppImage's squashfs into `scratch` with
/// `unsquashfs` (bounded to 10 s). The AppImage itself is never run.
fn appimage_extract(path: &Path, offset: u64, pattern: &str, scratch: &Path) -> bool {
    // An absolute path can never be read as an option.
    if !path.is_absolute() {
        return false;
    }
    let Ok(mut child) = std::process::Command::new("unsquashfs")
        .args(["-no-progress", "-force", "-offset"])
        .arg(offset.to_string())
        .arg("-dest")
        .arg(scratch.join("squashfs-root"))
        .arg(path)
        .arg(pattern)
        .current_dir(scratch)
        .env_clear()
        .env("HOME", scratch)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return false,
        }
        if started.elapsed() > std::time::Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn version_in_text(text: &str) -> Option<String> {
    let clean = |v: &str| {
        let v = v.trim().trim_start_matches(['v', 'V']).to_string();
        v.starts_with(|c: char| c.is_ascii_digit()).then_some(v)
    };
    text.lines()
        .find_map(|l| l.strip_prefix("X-AppImage-Version=").and_then(clean))
        .or_else(|| {
            // AppStream: `<release version="1.20.4" ...>`.
            let at = text.find("<release ")?;
            let rest = &text[at..];
            let v = rest.split("version=\"").nth(1)?.split('"').next()?;
            clean(v)
        })
}

/// The version an AppImage declares in its own desktop entry
/// (`X-AppImage-Version`) or AppStream metadata, read from its files without
/// running it. `None` when it is not a type-2 AppImage, `unsquashfs` is
/// missing, or the image declares no version.
#[must_use]
pub fn appimage_declared_version(path: &Path) -> Option<String> {
    UNSETTLED.with(|flag| flag.set(false));
    let offset = appimage_squashfs_offset(path)?;
    let scratch = tempfile::Builder::new()
        .prefix("emuwiz-appimage-meta-")
        .tempdir()
        .ok()?;
    let root = scratch.path().join("squashfs-root");
    for pattern in ["*.desktop", "usr/share/metainfo/*", "usr/share/appdata/*"] {
        if !appimage_extract(path, offset, pattern, scratch.path()) {
            mark_unsettled();
            continue;
        }
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            // One unreadable folder does not end the search.
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten().take(32) {
                let p = entry.path();
                let Ok(meta) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.is_dir() && dirs.len() < 8 {
                    dirs.push(p);
                } else if meta.is_file()
                    && meta.len() < 1_000_000
                    && let Ok(text) = fs::read_to_string(&p)
                    && let Some(v) = version_in_text(&text)
                {
                    return Some(v);
                }
            }
        }
    }
    duckstation_binary_version(path, offset, scratch.path(), &root)
}

/// The tokens a program file holds as text: runs of printable characters.
fn printable_tokens(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(|byte| !byte.is_ascii_graphic())
        .filter(|token| !token.is_empty() && token.len() <= 40)
}

/// DuckStation's own version string, as the program file holds it twice: the
/// release number alone (`0.1-13173`) and with the commit it was built from
/// (`0.1-13173-gada626051`). Both must be there and agree; anything else is
/// not a version EmuWiz reads (never a guess from a lone number).
fn duckstation_version_in_bytes(bytes: &[u8]) -> Option<String> {
    let tokens: std::collections::HashSet<&[u8]> = printable_tokens(bytes).collect();
    tokens.iter().find_map(|token| {
        let text = std::str::from_utf8(token).ok()?;
        let (release, commit) = text.rsplit_once("-g")?;
        let number = release.strip_prefix("0.1-")?;
        let release_ok =
            (3..=7).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
        let commit_ok =
            (7..=12).contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit());
        (release_ok && commit_ok && tokens.contains(release.as_bytes()))
            .then(|| release.to_string())
    })
}

/// DuckStation's AppImage declares no version in its desktop entry or
/// metadata, so its version is read from its own program file inside the
/// image: one file, extracted into `scratch` within the same time limit, never
/// run. `None` for any other AppImage.
fn duckstation_binary_version(
    path: &Path,
    offset: u64,
    scratch: &Path,
    root: &Path,
) -> Option<String> {
    const LIMIT: u64 = 128 * 1024 * 1024;
    if !root.join("org.duckstation.DuckStation.desktop").is_file() {
        return None;
    }
    // Not being able to look (time limit, size cap, unreadable) is "not known
    // yet", never remembered as the final answer for the file.
    if !appimage_extract(path, offset, "usr/bin/duckstation-qt", scratch) {
        mark_unsettled();
        return None;
    }
    let program = root.join("usr/bin/duckstation-qt");
    let Ok(meta) = fs::symlink_metadata(&program) else {
        mark_unsettled();
        return None;
    };
    // A file over the cap stays over the cap: that is a final "not known".
    if !meta.is_file() || meta.len() > LIMIT {
        return None;
    }
    let Ok(bytes) = fs::read(&program) else {
        mark_unsettled();
        return None;
    };
    duckstation_version_in_bytes(&bytes)
}

std::thread_local! {
    /// Set while a version is being looked up when the look itself failed
    /// (a time limit, a size cap, an unreadable file), so "no version" is not
    /// the file's final answer.
    static UNSETTLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn mark_unsettled() {
    UNSETTLED.with(|flag| flag.set(true));
}

/// The launcher Flatpak itself exports for `app_id` (`exports/bin/<app id>`
/// in the user's or the system's Flatpak folder), only when it really starts
/// that application. `None` when there is none: nothing is guessed.
fn flatpak_export_launcher(
    app_id: &str,
    scope: Option<&str>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let base = if scope == Some("system") {
        PathBuf::from("/var/lib/flatpak")
    } else if let Some(dir) = std::env::var_os("FLATPAK_USER_DIR") {
        PathBuf::from(dir)
    } else {
        home?.join(".local/share/flatpak")
    };
    let launcher = base.join("exports/bin").join(app_id);
    matches!(wrapper_target(&launcher), Some(WrapperTarget::Flatpak(id)) if id == app_id)
        .then_some(launcher)
}

fn flatpak_for<'a>(apps: &'a [FlatpakInstallation], id: &str) -> Option<&'a FlatpakInstallation> {
    let mut hits = apps.iter().filter(|a| a.app_id == id);
    let first = hits.next()?;
    // Prefer the user's own installation, then the first listed.
    let user = std::iter::once(first)
        .chain(hits)
        .find(|a| a.scope.as_deref() == Some("user"));
    user.or(Some(first))
}

fn set_version(
    i: &mut EmulatorInstallation,
    version: String,
    source: VersionSource,
    conf: VersionConfidence,
) {
    i.version = Some(version);
    i.version_source = source;
    i.version_confidence = conf;
    i.warnings
        .retain(|w| !w.message.contains("version could not be verified"));
}

fn new_installation(emulator: InventoryEmulator, path: PathBuf) -> EmulatorInstallation {
    EmulatorInstallation {
        emulator,
        installation_root: path.parent().unwrap_or(&path).to_path_buf(),
        executable_path: path,
        version: None,
        version_confidence: VersionConfidence::Unknown,
        version_source: VersionSource::Unknown,
        channel: BuildChannel::Unknown,
        installation_type: InstallationType::Unknown,
        update_capability: UpdateCapability::ManualUnknown,
        preferred: None,
        save_state_risk: if matches!(
            emulator,
            InventoryEmulator::Dolphin
                | InventoryEmulator::Rpcs3
                | InventoryEmulator::Pcsx2
                | InventoryEmulator::Ppsspp
                | InventoryEmulator::DuckStation
                | InventoryEmulator::Xemu
        ) {
            SaveStateRisk::VersionSensitive
        } else {
            SaveStateRisk::Unknown
        },
        warnings: Vec::new(),
    }
}

fn emulator_named(id: &str) -> Option<InventoryEmulator> {
    use InventoryEmulator::*;
    [
        Mame,
        Dolphin,
        Rpcs3,
        Pcsx2,
        Ppsspp,
        DuckStation,
        Xemu,
        ShadPs4,
        Flycast,
        Stella,
        Hatari,
        FsUae,
        Azahar,
        Vice,
        Atari800,
        ScummVm,
        DosBox,
        Caprice32,
        Beebjit,
        Cemu,
        Amiberry,
        Mesen,
        Mgba,
        Vita3k,
        Xenia,
        Eden,
        Rmg,
        MelonDs,
    ]
    .into_iter()
    .find(|e| e.label().eq_ignore_ascii_case(id))
}

/// Completes `inventory` in place. `home` and `flatpaks` are injected so the
/// logic is testable; [`enrich_inventory`] supplies the real ones.
pub fn enrich_with(
    inventory: &mut EmulatorInventory,
    home: Option<&Path>,
    flatpaks: &[FlatpakInstallation],
    owner_of: &dyn Fn(&Path) -> Option<Owner>,
    appimages: &[(String, PathBuf, bool)],
    appimage_version: &dyn Fn(&Path) -> Option<String>,
) {
    // Programs the launch resolver found in the usual places (AppImages,
    // portable folders, xemu-kvm): the same list Setup already shows.
    for (id, path, portable) in appimages {
        let Some(emulator) = emulator_named(id) else {
            continue;
        };
        if inventory
            .installations
            .iter()
            .any(|i| i.emulator == emulator && same_real_file(&i.executable_path, path))
        {
            continue;
        }
        let mut item = new_installation(emulator, path.clone());
        // Only a real AppImage is one: a loose program (such as a hand-built
        // xemu) is a manual install and is never replaced.
        item.installation_type = if *portable {
            InstallationType::Portable
        } else if appimage_squashfs_offset(path).is_some() {
            InstallationType::AppImage
        } else {
            InstallationType::Manual
        };
        inventory.installations.push(item);
    }
    // An ordinary Flatpak (installed with `flatpak install`, no launcher script
    // of the player's own) is an installation too: its own export launcher
    // names it, so it gets a version and an update status like any other.
    for app in flatpaks {
        // One row per application, for the installation the rest of this
        // function reads the scope and version from: the user's own first.
        if flatpak_for(flatpaks, &app.app_id).is_none_or(|chosen| chosen.scope != app.scope) {
            continue;
        }
        let Some(emulator) =
            crate::emulator_lifecycle::flatpak_emulator_id(&app.app_id).and_then(emulator_named)
        else {
            continue;
        };
        let already_listed = inventory.installations.iter().any(|i| {
            i.emulator == emulator
                && matches!(
                    wrapper_target(&i.executable_path),
                    Some(WrapperTarget::Flatpak(id)) if id == app.app_id
                )
        });
        if already_listed {
            continue;
        }
        if let Some(launcher) = flatpak_export_launcher(&app.app_id, app.scope.as_deref(), home) {
            inventory
                .installations
                .push(new_installation(emulator, launcher));
        }
    }
    let mut kept: Vec<EmulatorInstallation> = Vec::new();
    for mut i in std::mem::take(&mut inventory.installations) {
        // 1. A launcher script stands for what it launches.
        let mut flatpak_id = None;
        for _ in 0..3 {
            match wrapper_target(&i.executable_path) {
                Some(WrapperTarget::Flatpak(id)) => {
                    flatpak_id = Some(id);
                    break;
                }
                Some(WrapperTarget::Executable(target)) if target.is_file() => {
                    i.installation_root = target.parent().unwrap_or(&target).to_path_buf();
                    i.executable_path = target;
                }
                _ => break,
            }
        }
        if let Some(id) = flatpak_id {
            i.installation_type = InstallationType::Flatpak;
            i.update_capability = UpdateCapability::Flatpak;
            // The scope comes from `flatpak list`, not from where the
            // wrapper script lives: a system install behind a home-folder
            // wrapper is a system install (never updated as the user's own).
            if flatpak_for(flatpaks, &id).is_some_and(|a| a.scope.as_deref() == Some("system")) {
                i.installation_root = PathBuf::from("/var/lib/flatpak/app").join(&id);
            }
            if let Some(app) = flatpak_for(flatpaks, &id)
                && i.version.is_none()
                && let Some(v) = app.version.as_deref()
            {
                set_version(
                    &mut i,
                    v.trim_start_matches(['v', 'V']).to_string(),
                    VersionSource::PackageMetadata,
                    VersionConfidence::PackageMetadata,
                );
            }
            kept.push(i);
            continue;
        }
        // 2. Who owns the file? A package manager's answer beats the path.
        let real =
            fs::canonicalize(&i.executable_path).unwrap_or_else(|_| i.executable_path.clone());
        let mut owned = false;
        if !under(&real, home)
            && let Some(owner) = owner_of(&real)
        {
            i.installation_type = InstallationType::SystemPackage;
            i.update_capability = UpdateCapability::PackageManager;
            if let Some(v) = owner.package_version.as_deref() {
                set_version(
                    &mut i,
                    v.to_string(),
                    VersionSource::PackageMetadata,
                    VersionConfidence::PackageMetadata,
                );
            }
            i.warnings.push(InventoryWarning {
                message: format!("Installed by {} package {}.", owner.manager, owner.package),
            });
            owned = true;
        }
        if !owned {
            let name = real
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            let is_image = name.to_ascii_lowercase().ends_with(".appimage");
            if i.installation_type == InstallationType::Unknown {
                i.installation_type = if is_image {
                    InstallationType::AppImage
                } else {
                    InstallationType::Manual
                };
            }
            if i.update_capability == UpdateCapability::ManualUnknown {
                i.update_capability = UpdateCapability::UpstreamRelease;
            }
            // What EmuWiz installed here is the best witness of the version: a
            // name (the file's or a link to it) keeps saying the old one.
            if let Some(v) = crate::emulator_update::recorded_version(&real) {
                set_version(
                    &mut i,
                    v,
                    VersionSource::PackageMetadata,
                    VersionConfidence::PackageMetadata,
                );
            } else if is_image
                && (i.version.is_none() || i.version_source == VersionSource::FileName)
                && let Some(named) = i
                    .version
                    .clone()
                    .or_else(|| crate::emulator_inventory::version_from_file_name(&name))
                && let Some(own) = appimage_version(&real)
            {
                // The program's own record before the name of its file, which
                // anyone can change; said when the two disagree.
                if own.trim_start_matches('v') != named {
                    i.warnings.push(InventoryWarning {
                        message: format!(
                            "Its file name says {named}, but the program's own record says {own}."
                        ),
                    });
                }
                set_version(
                    &mut i,
                    own,
                    VersionSource::PackageMetadata,
                    VersionConfidence::PackageMetadata,
                );
            } else if i.version.is_none() {
                let named = crate::emulator_inventory::version_from_file_name(&name);
                if let Some(v) = named {
                    set_version(
                        &mut i,
                        v,
                        VersionSource::FileName,
                        VersionConfidence::FileName,
                    );
                } else if let Some(v) = sibling_name_version(&real) {
                    // Two witnesses that disagree (a link name, the program's
                    // own record) leave the version unknown: said, never
                    // compared into an "update available".
                    if is_image
                        && let Some(own) = appimage_version(&real)
                        && own != v
                    {
                        i.warnings.push(InventoryWarning {
                            message: format!(
                                "Version unclear: {v} by its name, but its own record says {own}."
                            ),
                        });
                        kept.push(i);
                        continue;
                    }
                    // The player's own naming: a link such as
                    // `Cemu-2.6-x86_64.AppImage` pointing at this file.
                    set_version(
                        &mut i,
                        v,
                        VersionSource::FileName,
                        VersionConfidence::FileName,
                    );
                } else if is_image && let Some(v) = appimage_version(&real) {
                    set_version(
                        &mut i,
                        v,
                        VersionSource::PackageMetadata,
                        VersionConfidence::PackageMetadata,
                    );
                }
            }
            if !is_image && i.installation_type == InstallationType::Manual && !under(&real, home) {
                i.warnings.push(InventoryWarning {
                    message: "Installed by hand outside any package manager.".into(),
                });
            }
        }
        kept.push(i);
    }
    // 3. One program reached by several names is one installation.
    kept.sort_by(|a, b| (a.emulator, &a.executable_path).cmp(&(b.emulator, &b.executable_path)));
    kept.dedup_by(|b, a| {
        let same = a.emulator == b.emulator && a.executable_path == b.executable_path;
        if same {
            // Merge, never drop: keep what either entry knew.
            if a.version.is_none() && b.version.is_some() {
                a.version = b.version.take();
                a.version_source = b.version_source;
                a.version_confidence = b.version_confidence;
            }
            a.preferred = a.preferred.or(b.preferred);
            a.warnings.append(&mut b.warnings);
        }
        same
    });
    // 4. VICE is one suite: its machine programs are not separate emulators.
    kept.sort_by_key(|i| {
        let vice_rank = i.emulator == InventoryEmulator::Vice
            && i.executable_path.file_name().and_then(|n| n.to_str()) != Some("x64sc");
        (i.emulator, vice_rank, i.executable_path.clone())
    });
    let machines: Vec<String> = kept
        .iter()
        .filter(|i| i.emulator == InventoryEmulator::Vice)
        .filter_map(|i| i.executable_path.file_name()?.to_str().map(str::to_string))
        .collect();
    if machines.len() > 1 {
        let mut seen_suite = false;
        kept.retain_mut(|i| {
            if i.emulator != InventoryEmulator::Vice {
                return true;
            }
            if seen_suite {
                return false;
            }
            seen_suite = true;
            i.warnings.push(InventoryWarning {
                message: format!("VICE suite; machines: {}.", machines.join(", ")),
            });
            true
        });
    }
    inventory.installations = kept;
}

/// [`enrich_with`] against this machine.
pub fn enrich_inventory(inventory: &mut EmulatorInventory) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let flatpaks = discover_flatpak().unwrap_or_default();
    let mut appimages: Vec<(String, PathBuf, bool)> =
        crate::launch::installation_known::KnownInstallRoots::from_environment()
            .map(|known| crate::launch::installation_support::discover_known_programs(&known))
            .unwrap_or_default()
            .iter()
            .map(|a| {
                (
                    a.emulator_id.to_string(),
                    a.path.clone(),
                    a.portable_marker.is_some(),
                )
            })
            .collect();
    add_chosen_programs(&mut appimages, &crate::emulator_install_choice::all());
    enrich_with(
        inventory,
        home.as_deref(),
        &flatpaks,
        &package_owner,
        &appimages,
        &cached_appimage_version,
    );
}

/// Whether two paths are one file (callers compare only within one emulator:
/// several programs may be links to one launcher): a link and the file it leads to are one
/// program. A path that cannot be resolved compares as text.
fn same_real_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The program the player chose in Emulator Setup is an installation too,
/// wherever it lies: Setup lists it, so the update check lists it as well
/// (a place outside the usual folders is no reason to leave it out). Only a
/// file that exists; a Flatpak choice is found through Flatpak.
fn add_chosen_programs(
    programs: &mut Vec<(String, PathBuf, bool)>,
    choices: &std::collections::BTreeMap<String, crate::emulator_install_choice::Choice>,
) {
    for (id, choice) in choices {
        let Some(path) = choice.path() else {
            continue;
        };
        if path.is_file()
            && !programs
                .iter()
                .any(|(known_id, known, _)| known_id == id && same_real_file(known, path))
        {
            programs.push((id.clone(), path.to_path_buf(), false));
        }
    }
}

const VERSION_CACHE_FILE: &str = "emulator_version_cache.json";
const VERSION_CACHE_MAX: usize = 256;

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct VersionCache {
    entries: std::collections::BTreeMap<String, CacheEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
struct CacheEntry {
    size: u64,
    mtime: u64,
    version: Option<String>,
}

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let m = fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((m.len(), mtime))
}

/// `compute` for one AppImage, remembered on disk until the file's size or
/// modification time changes (so a page open never re-reads every AppImage).
/// A missing or damaged cache just means computing again.
fn cached_version_with(
    cache_file: Option<&Path>,
    path: &Path,
    compute: &dyn Fn(&Path) -> Option<String>,
) -> Option<String> {
    let stamp = file_stamp(path);
    let key = path.to_string_lossy().into_owned();
    let mut cache: VersionCache = cache_file
        .and_then(|f| fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if let (Some((size, mtime)), Some(hit)) = (stamp, cache.entries.get(&key))
        && hit.size == size
        && hit.mtime == mtime
    {
        return hit.version.clone();
    }
    UNSETTLED.with(|flag| flag.set(false));
    let version = compute(path);
    let unsettled = version.is_none() && UNSETTLED.with(std::cell::Cell::get);
    if !unsettled && let (Some((size, mtime)), Some(file)) = (stamp, cache_file) {
        cache.entries.insert(
            key,
            CacheEntry {
                size,
                mtime,
                version: version.clone(),
            },
        );
        while cache.entries.len() > VERSION_CACHE_MAX {
            let Some(first) = cache.entries.keys().next().cloned() else {
                break;
            };
            cache.entries.remove(&first);
        }
        if let Some(dir) = file.parent()
            && fs::create_dir_all(dir).is_ok()
            && let Ok(mut tmp) = tempfile::NamedTempFile::new_in(dir)
            && let Ok(bytes) = serde_json::to_vec(&cache)
        {
            use std::io::Write;
            if tmp.write_all(&bytes).is_ok() {
                let _ = tmp.persist(file);
            }
        }
    }
    version
}

fn cached_appimage_version(path: &Path) -> Option<String> {
    let file = crate::app_dirs::data_dir()
        .ok()
        .map(|d| d.join(VERSION_CACHE_FILE));
    cached_version_with(file.as_deref(), path, &gated_appimage_version)
}

/// Files whose version look could not finish in this session: they are not
/// looked at again until EmuWiz is restarted.
static UNFINISHED_THIS_SESSION: std::sync::Mutex<Option<std::collections::HashSet<PathBuf>>> =
    std::sync::Mutex::new(None);

/// The look at an AppImage's version, asked through the path gate so storage
/// that does not answer is not waited for. A look that did not answer or could
/// not finish is not remembered as the file's answer and is not repeated at
/// every refresh: once per session per file.
fn gated_appimage_version(path: &Path) -> Option<String> {
    let session = |change: &dyn Fn(&mut std::collections::HashSet<PathBuf>) -> bool| {
        let mut held = UNFINISHED_THIS_SESSION
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        change(held.get_or_insert_with(Default::default))
    };
    if session(&|set| set.contains(path)) {
        mark_unsettled();
        return None;
    }
    let owned = path.to_path_buf();
    let answer = crate::bounded_paths::PathGate::new().ask(path, move || {
        let version = appimage_declared_version(&owned);
        (version, UNSETTLED.with(std::cell::Cell::get))
    });
    match answer {
        Some((version, false)) => version,
        Some((version, true)) => {
            session(&|set| set.insert(path.to_path_buf()));
            mark_unsettled();
            version
        }
        None => {
            session(&|set| set.insert(path.to_path_buf()));
            mark_unsettled();
            None
        }
    }
}

/// A version carried by another name in the same folder that resolves to
/// `real` (a symlink the player or an installer made). Read-only, bounded.
fn sibling_name_version(real: &Path) -> Option<String> {
    let dir = real.parent()?;
    std::fs::read_dir(dir)
        .ok()?
        .take(200)
        .flatten()
        .filter(|e| e.path() != real)
        .filter(|e| std::fs::canonicalize(e.path()).ok().as_deref() == Some(real))
        .find_map(|e| {
            crate::emulator_inventory::version_from_file_name(&e.file_name().to_string_lossy())
        })
}

/// The newest version the distribution's own repositories offer for
/// `package`, from the local package lists (no network, no root).
#[must_use]
pub fn apt_candidate(package: &str) -> Option<(String, String)> {
    let out = bounded_command("apt-cache", &["policy", package]).ok()?;
    let candidate = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("Candidate:"))?
        .trim()
        .to_string();
    (candidate != "(none)").then(|| (upstream_version(&candidate), candidate))
}

/// The version Flathub (or the app's own remote) currently publishes for an
/// installed Flatpak, via `flatpak remote-info`. Read-only; installs nothing.
pub fn flatpak_remote_version(app_id: &str) -> Result<String, FlatpakRemoteError> {
    flatpak_remote_version_in(app_id, None)
}

/// The origin and installation (`user` or `system`) of `app_id` in the text
/// `flatpak list --columns=application,origin,installation` printed. With
/// `scope` named, only that installation counts; otherwise the user's own
/// first, then the first listed.
fn listed_origin(list: &str, app_id: &str, scope: Option<&str>) -> Option<(String, String)> {
    let mut hits = list.lines().filter_map(|l| {
        let f: Vec<&str> = l.split('\t').map(str::trim).collect();
        if f.first() != Some(&app_id) {
            return None;
        }
        Some((f.get(1)?.to_string(), f.get(2)?.to_string()))
    });
    match scope {
        Some(wanted) => hits.find(|(_, installation)| installation == wanted),
        None => {
            let all: Vec<_> = hits.collect();
            all.iter()
                .find(|(_, installation)| installation == "user")
                .or(all.first())
                .cloned()
        }
    }
}

/// [`flatpak_remote_version`] for the installation (`user` or `system`) the
/// row is about, so the version asked for and the program that would be
/// updated are one installation.
pub fn flatpak_remote_version_in(
    app_id: &str,
    scope: Option<&str>,
) -> Result<String, FlatpakRemoteError> {
    let list = run_with_timeout(
        "flatpak",
        &["list", "--app", "--columns=application,origin,installation"],
        std::time::Duration::from_secs(5),
    )
    .map_err(FlatpakRemoteError::Unreachable)?;
    let found = listed_origin(&list, app_id, scope);
    let (remote, scope) = found.ok_or(FlatpakRemoteError::NotInstalledHere)?;
    let scope_flag = if scope == "user" {
        "--user"
    } else {
        "--system"
    };
    let out = run_with_timeout(
        "flatpak",
        &["remote-info", scope_flag, &remote, app_id],
        std::time::Duration::from_secs(20),
    )
    .map_err(FlatpakRemoteError::Unreachable)?;
    out.lines()
        .find_map(|l| l.trim().strip_prefix("Version:"))
        .map(|v| v.trim().trim_start_matches(['v', 'V']).to_string())
        .filter(|v| !v.is_empty())
        .ok_or(FlatpakRemoteError::NoVersionField)
}

/// Why Flathub's version could not be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FlatpakRemoteError {
    NotInstalledHere,
    /// `flatpak remote-info` failed or timed out: the remote is unreachable.
    Unreachable(String),
    /// The remote answered but publishes no `Version:` for the application.
    NoVersionField,
}

/// Runs a read-only provider command with its own time limit (a network
/// call needs far longer than a local package query).
fn run_with_timeout(
    command: &str,
    args: &[&str],
    limit: std::time::Duration,
) -> Result<String, String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Drain the output while waiting so a large answer cannot fill the pipe.
    let mut stdout = child.stdout.take().ok_or("no output pipe")?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut bytes = Vec::new();
        let _ = stdout.by_ref().take(1 << 20).read_to_end(&mut bytes);
        bytes
    });
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "{command} did not answer within {} s",
                limit.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    let bytes = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("{command} exited with {status}"));
    }
    String::from_utf8(bytes).map_err(|_| "provider output was not UTF-8".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_scripts_resolve_to_their_real_target() {
        let f = "#!/usr/bin/env bash\nexec flatpak run \"net.pcsx2.PCSX2\" \"$@\"\n";
        assert_eq!(
            wrapper_target_from_text(f),
            Some(WrapperTarget::Flatpak("net.pcsx2.PCSX2".into()))
        );
        let f = "#!/usr/bin/env bash\nexec flatpak run --branch=stable --arch=x86_64 org.azahar_emu.Azahar \"$@\"\n";
        assert_eq!(
            wrapper_target_from_text(f),
            Some(WrapperTarget::Flatpak("org.azahar_emu.Azahar".into()))
        );
        let f = "#!/usr/bin/env bash\n\nexec /usr/games/mame \"$@\"\n";
        assert_eq!(
            wrapper_target_from_text(f),
            Some(WrapperTarget::Executable("/usr/games/mame".into()))
        );
        assert_eq!(wrapper_target_from_text("#!/bin/sh\necho hi\n"), None);
        assert_eq!(wrapper_target_from_text("not a script exec /x"), None);
    }

    #[test]
    fn package_versions_reduce_to_the_programs_own_version() {
        assert_eq!(upstream_version("0.264+dfsg.1-1ubuntu0.1~esm1"), "0.264");
        assert_eq!(upstream_version("3.7.1+dfsg1-2build3"), "3.7.1");
        assert_eq!(upstream_version("2.4.1+dfsg-2build2"), "2.4.1");
        assert_eq!(upstream_version("1:2.8.0+dfsg-1build5"), "2.8.0");
        assert_eq!(upstream_version("2.8.0-1"), "2.8.0");
    }

    fn found(e: InventoryEmulator, path: &str) -> EmulatorInstallation {
        new_installation(e, path.into())
    }

    #[test]
    fn a_package_owned_binary_is_a_distribution_install_not_custom() {
        let mut inv = EmulatorInventory {
            installations: vec![found(InventoryEmulator::Hatari, "/usr/bin/hatari")],
            ..Default::default()
        };
        let owner = |_: &Path| {
            Some(Owner {
                manager: "dpkg",
                package: "hatari".into(),
                package_version: Some("2.4.1+dfsg-2build2".into()),
            })
        };
        enrich_with(
            &mut inv,
            Some(Path::new("/home/u")),
            &[],
            &owner,
            &[],
            &|_| None,
        );
        let i = &inv.installations[0];
        assert_eq!(i.installation_type, InstallationType::SystemPackage);
        assert_eq!(i.version.as_deref(), Some("2.4.1+dfsg-2build2"));
        assert_eq!(i.version_source, VersionSource::PackageMetadata);
    }

    #[test]
    fn vice_machines_collapse_into_one_suite() {
        let mut inv = EmulatorInventory {
            installations: ["x64sc", "x128", "xvic"]
                .iter()
                .map(|n| found(InventoryEmulator::Vice, &format!("/usr/bin/{n}")))
                .collect(),
            ..Default::default()
        };
        let owner = |_: &Path| {
            Some(Owner {
                manager: "dpkg",
                package: "vice".into(),
                package_version: Some("3.7.1+dfsg1-2build3".into()),
            })
        };
        enrich_with(&mut inv, None, &[], &owner, &[], &|_| None);
        assert_eq!(inv.installations.len(), 1);
        assert!(
            inv.installations[0]
                .warnings
                .iter()
                .any(|w| w.message.contains("x128"))
        );
    }

    #[test]
    fn a_hand_built_program_with_no_owner_stays_manual() {
        let mut inv = EmulatorInventory {
            installations: vec![found(InventoryEmulator::Beebjit, "/usr/local/bin/beebjit")],
            ..Default::default()
        };
        enrich_with(
            &mut inv,
            Some(Path::new("/home/u")),
            &[],
            &|_| None,
            &[],
            &|_| None,
        );
        assert_eq!(
            inv.installations[0].installation_type,
            InstallationType::Manual
        );
    }

    #[test]
    fn programs_found_by_the_launch_resolver_join_the_inventory_once() {
        let mut inv = EmulatorInventory::default();
        let images = vec![
            (
                "Cemu".to_string(),
                PathBuf::from("/home/u/Applications/Cemu/Cemu-2.6-x86_64.AppImage"),
                false,
            ),
            (
                "Mesen".to_string(),
                PathBuf::from("/home/u/Applications/Mesen/Mesen"),
                false,
            ),
        ];
        enrich_with(
            &mut inv,
            Some(Path::new("/home/u")),
            &[],
            &|_| None,
            &images,
            &|_| None,
        );
        let cemu: Vec<_> = inv
            .installations
            .iter()
            .filter(|i| i.emulator == InventoryEmulator::Cemu)
            .collect();
        assert_eq!(cemu.len(), 1, "joined once");
        assert_eq!(inv.installations.len(), 2, "Mesen joins as its own entry");
        let i = cemu[0];
        assert_eq!(i.emulator, InventoryEmulator::Cemu);
        // Not a readable AppImage on disk, so it is not called one.
        assert_eq!(i.installation_type, InstallationType::Manual);
        assert_eq!(i.version.as_deref(), Some("2.6"));
    }

    /// Launch, Save Centre, Cheats and Mods take their programs from the
    /// launch resolver. The Setup inventory must show exactly those programs
    /// at exactly those paths, drop none of them, and leave the player's
    /// xemu-kvm choice alone beside an ordinary xemu.
    #[test]
    fn the_inventory_shows_every_program_the_launch_resolver_found_at_the_same_path() {
        let mut inv = EmulatorInventory::default();
        let images = vec![
            (
                "xemu".to_string(),
                PathBuf::from("/home/u/bin/xemu-kvm"),
                false,
            ),
            (
                "xemu".to_string(),
                PathBuf::from("/home/u/Applications/xemu/xemu-v0.8.0-x86_64.AppImage"),
                false,
            ),
            (
                "Cemu".to_string(),
                PathBuf::from("/home/u/Applications/Cemu/Cemu-2.6-x86_64.AppImage"),
                false,
            ),
        ];
        let before = images.clone();
        enrich_with(
            &mut inv,
            Some(Path::new("/home/u")),
            &[],
            &|_| None,
            &images,
            &|_| None,
        );
        assert_eq!(images, before, "the launch resolver's list is not altered");
        let shown: Vec<_> = inv
            .installations
            .iter()
            .map(|i| i.executable_path.clone())
            .collect();
        for (_, path, _) in &images {
            assert!(
                shown.contains(path),
                "{} is missing from the inventory: {shown:?}",
                path.display()
            );
        }
    }

    /// The program Launch assesses (`discover_known_programs`, the same call
    /// Cheats' profile discovery builds on) is the one Setup shows and the
    /// one that stays selected: xemu-kvm in `~/Applications` keeps its path
    /// and its own config root (its folder), beside any other xemu.
    #[test]
    fn launch_and_setup_resolve_the_same_program_and_root() {
        use crate::launch::installation_known::KnownInstallRoots;
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let apps = home.path().join("Applications");
        fs::create_dir_all(&apps).unwrap();
        let kvm = apps.join("xemu-kvm");
        fs::write(&kvm, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&kvm, fs::Permissions::from_mode(0o755)).unwrap();
        let roots = KnownInstallRoots {
            home: home.path().to_path_buf(),
            user_data: home.path().join(".local/share"),
            system_data: home.path().join("var-lib"),
            path_dirs: Vec::new(),
        };
        let launch = crate::launch::installation_support::discover_known_programs(&roots);
        assert!(
            launch.iter().any(|p| p.path == kvm),
            "Launch's resolver finds xemu-kvm"
        );
        let images: Vec<(String, PathBuf, bool)> = launch
            .iter()
            .map(|a| {
                (
                    a.emulator_id.to_string(),
                    a.path.clone(),
                    a.portable_marker.is_some(),
                )
            })
            .collect();
        let mut inv = EmulatorInventory::default();
        enrich_with(
            &mut inv,
            Some(home.path()),
            &[],
            &|_| None,
            &images,
            &|_| None,
        );
        let shown = inv
            .installations
            .iter()
            .find(|i| i.executable_path == kvm)
            .expect("Setup shows the program Launch resolves");
        assert_eq!(shown.emulator, InventoryEmulator::Xemu);
        assert_eq!(shown.installation_type, InstallationType::Manual);
        assert_eq!(
            shown.installation_root, apps,
            "config root is the program's own folder"
        );
    }

    /// An ordinary Flatpak (no launcher script of the player's own) is an
    /// installation: found by the launcher Flatpak exports (a link into the
    /// app's own folder, as Flatpak makes it), with the version `flatpak
    /// list` gives. One that exports no launcher is not guessed at, and a
    /// link that leads anywhere else is not followed.
    #[cfg(unix)]
    #[test]
    fn an_ordinary_flatpak_is_an_installation_with_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join(".local/share/flatpak");
        let exports = base.join("exports/bin");
        let real = base.join("app/org.ppsspp.PPSSPP/current/active/export/bin");
        fs::create_dir_all(&exports).unwrap();
        fs::create_dir_all(&real).unwrap();
        fs::write(
            real.join("org.ppsspp.PPSSPP"),
            "#!/bin/sh\nexec /usr/bin/flatpak run --branch=stable --arch=x86_64 org.ppsspp.PPSSPP \"$@\"\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "../../app/org.ppsspp.PPSSPP/current/active/export/bin/org.ppsspp.PPSSPP",
            exports.join("org.ppsspp.PPSSPP"),
        )
        .unwrap();
        // A link that leads elsewhere is refused.
        let elsewhere = dir.path().join("elsewhere");
        fs::write(
            &elsewhere,
            "#!/bin/sh\nexec flatpak run org.ppsspp.PPSSPP \"$@\"\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&elsewhere, exports.join("net.pcsx2.PCSX2")).unwrap();
        assert_eq!(wrapper_target(&exports.join("net.pcsx2.PCSX2")), None);
        assert!(matches!(
            wrapper_target(&exports.join("org.ppsspp.PPSSPP")),
            Some(WrapperTarget::Flatpak(id)) if id == "org.ppsspp.PPSSPP"
        ));
        let app = |id: &str, version: &str| FlatpakInstallation {
            app_id: id.into(),
            installed_ref: None,
            version: Some(version.into()),
            branch: Some("stable".into()),
            scope: Some("user".into()),
        };
        let mut inv = EmulatorInventory::default();
        enrich_with(
            &mut inv,
            Some(dir.path()),
            &[
                app("org.ppsspp.PPSSPP", "1.19.3"),
                app("net.pcsx2.PCSX2", "2.0.0"),
            ],
            &|_| None,
            &[],
            &|_| None,
        );
        assert_eq!(inv.installations.len(), 1, "{:?}", inv.installations);
        let i = &inv.installations[0];
        assert_eq!(i.emulator, InventoryEmulator::Ppsspp);
        assert_eq!(i.installation_type, InstallationType::Flatpak);
        assert_eq!(i.update_capability, UpdateCapability::Flatpak);
        assert_eq!(i.version.as_deref(), Some("1.19.3"));
        // Listed once even when a launcher of the player's own names it too.
        let own = dir.path().join("ppsspp");
        fs::write(
            &own,
            "#!/bin/sh\nexec flatpak run org.ppsspp.PPSSPP \"$@\"\n",
        )
        .unwrap();
        let mut inv = EmulatorInventory {
            installations: vec![found(InventoryEmulator::Ppsspp, own.to_str().unwrap())],
            ..Default::default()
        };
        enrich_with(
            &mut inv,
            Some(dir.path()),
            &[app("org.ppsspp.PPSSPP", "1.19.3")],
            &|_| None,
            &[],
            &|_| None,
        );
        assert_eq!(inv.installations.len(), 1, "{:?}", inv.installations);
    }

    /// The version asked for belongs to the installation the row is about; a
    /// system-wide-only Flatpak is never asked about as a user one.
    #[test]
    fn the_flatpak_scope_asked_about_is_the_rows_own() {
        let list = "org.ppsspp.PPSSPP\tflathub\tsystem\norg.ppsspp.PPSSPP\tflathub\tuser\nnet.pcsx2.PCSX2\tflathub\tsystem\n";
        let user = listed_origin(list, "org.ppsspp.PPSSPP", None).unwrap();
        assert_eq!(user.1, "user");
        let system = listed_origin(list, "org.ppsspp.PPSSPP", Some("system")).unwrap();
        assert_eq!(system.1, "system");
        // System-wide only: asked for as user, it is not installed there.
        assert_eq!(listed_origin(list, "net.pcsx2.PCSX2", Some("user")), None);
        assert_eq!(
            listed_origin(list, "net.pcsx2.PCSX2", None).unwrap().1,
            "system"
        );
    }

    #[test]
    fn flatpak_wrapper_takes_the_flatpak_version_and_lane() {
        let dir = tempfile::tempdir().unwrap();
        let wrapper = dir.path().join("azahar");
        fs::write(
            &wrapper,
            "#!/usr/bin/env bash\nexec flatpak run org.azahar_emu.Azahar \"$@\"\n",
        )
        .unwrap();
        let mut inv = EmulatorInventory {
            installations: vec![found(InventoryEmulator::Azahar, wrapper.to_str().unwrap())],
            ..Default::default()
        };
        let fp = FlatpakInstallation {
            app_id: "org.azahar_emu.Azahar".into(),
            installed_ref: None,
            version: Some("2127.1.1".into()),
            branch: Some("stable".into()),
            scope: Some("user".into()),
        };
        enrich_with(&mut inv, Some(dir.path()), &[fp], &|_| None, &[], &|_| None);
        let i = &inv.installations[0];
        assert_eq!(i.installation_type, InstallationType::Flatpak);
        assert_eq!(i.version.as_deref(), Some("2127.1.1"));
    }

    #[test]
    fn real_release_shapes_compare_for_the_emulators_that_were_unusable() {
        use crate::emulator_update::{compare_versions, release_version};
        use std::cmp::Ordering::{Equal, Greater, Less};
        // RPCS3: tag is an opaque build id, the title carries the version.
        let latest = release_version("build-1f2e2eb9", Some("Build 0.0.43-20376-1f2e2eb9"));
        assert_eq!(latest, "0.0.43-20376-1f2e2eb9");
        assert_eq!(
            compare_versions("0.0.42-19872-48d2b248", &latest),
            Some(Less)
        );
        assert_eq!(compare_versions(&latest, &latest), Some(Equal));
        // PCSX2, xemu, Azahar, MAME.
        assert_eq!(
            compare_versions("v2.8.2", &release_version("v2.9.1", None)),
            Some(Less)
        );
        assert_eq!(
            compare_versions("0.8.136", &release_version("v0.8.136", None)),
            Some(Equal)
        );
        assert_eq!(
            compare_versions("2127.1.1", &release_version("2127.1.1", None)),
            Some(Equal)
        );
        assert_eq!(release_version("mame0278", None), "0.278");
        assert_eq!(compare_versions("0.264", "0.278"), Some(Less));
        assert_eq!(compare_versions("0.278", "0.264"), Some(Greater));
    }

    /// Prints this machine's resolved inventory and its local update lanes.
    /// Run only inside the isolated sandbox (see the task evidence folder):
    /// `cargo test -p archivefs-core --lib real_inventory -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the real machine; sandbox only"]
    fn real_inventory_report() {
        let mut inv = crate::emulator_inventory::discover_installed_emulators_read_only();
        enrich_inventory(&mut inv);
        for i in &inv.installations {
            println!(
                "{:<12} {:<14?} {:<14} {:<10?} {}{}",
                i.emulator.label(),
                i.installation_type,
                i.version.as_deref().unwrap_or("UNKNOWN"),
                i.version_source,
                i.executable_path.display(),
                i.warnings
                    .iter()
                    .map(|w| format!(" [{}]", w.message))
                    .collect::<String>(),
            );
        }
        if std::env::var_os("EMUWIZ_REAL_INVENTORY_NETWORK").is_some() {
            let rows = crate::emulator_update_centre::rows_with(
                &inv.installations,
                &mut crate::emulator_update::OfficialMetadataProvider::default(),
            );
            for r in rows {
                println!(
                    "UPDATE {:<12} {:?} installed={:?} latest={:?} src={:?} auto_reason={:?} warn={:?}",
                    r.result.emulator.label(),
                    r.result.status,
                    r.result.installed_version,
                    r.result.available_version,
                    r.result.source,
                    r.auto_unavailable_reason,
                    r.result.warning,
                );
            }
        }
    }

    #[test]
    fn an_appimages_own_metadata_gives_its_version() {
        assert_eq!(
            version_in_text("[Desktop Entry]\nName=X\nX-AppImage-Version=v1.20.4\n").as_deref(),
            Some("1.20.4")
        );
        assert_eq!(
            version_in_text("<component><releases><release version=\"2.6\" date=\"1\"/>")
                .as_deref(),
            Some("2.6")
        );
        assert_eq!(version_in_text("[Desktop Entry]\nName=X\n"), None);
    }

    #[test]
    fn distribution_versions_order_by_the_package_managers_rules() {
        use crate::emulator_update::debian_compare;
        use std::cmp::Ordering::{Equal, Greater, Less};
        assert_eq!(
            debian_compare("3.7.1+dfsg1-2build3", "3.7.1+dfsg1-2build4"),
            Less
        );
        assert_eq!(
            debian_compare("3.7.1+dfsg1-2build3", "3.7.1+dfsg1-2build3"),
            Equal
        );
        assert_eq!(debian_compare("1.0~rc1", "1.0"), Less);
        assert_eq!(debian_compare("1:1.0", "2.0"), Greater);
        assert_eq!(
            debian_compare("0.264+dfsg.1-1ubuntu0.1~esm1", "0.264+dfsg.1-1ubuntu0.1"),
            Less
        );
        assert_eq!(debian_compare("0.10", "0.9"), Greater);
    }

    #[test]
    fn duckstation_version_is_read_only_when_the_release_and_its_commit_string_agree() {
        let both = b"junk\x00v1.2\x000.1-13173\x00more\x000.1-13173-gada626051\x00end";
        assert_eq!(
            duckstation_version_in_bytes(both).as_deref(),
            Some("0.1-13173")
        );
        // A lone number, or a commit string whose release is not also there,
        // or a different program's text, is not a version EmuWiz reads.
        assert_eq!(duckstation_version_in_bytes(b"x\x000.1-13173\x00y"), None);
        assert_eq!(
            duckstation_version_in_bytes(b"x\x000.1-13173-gada626051\x00y"),
            None
        );
        assert_eq!(
            duckstation_version_in_bytes(b"0.1-99999\x000.1-13173-gada626051\x00"),
            None
        );
        assert_eq!(
            duckstation_version_in_bytes(b"0.14.0\x00v2.9.237\x00"),
            None
        );
        assert_eq!(duckstation_version_in_bytes(b""), None);
    }

    #[test]
    fn a_script_named_appimage_is_never_run_to_read_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");
        let fake = dir.path().join("Fake.AppImage");
        fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(appimage_declared_version(&fake), None);
        assert!(!marker.exists());
    }

    #[test]
    fn a_version_is_read_once_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("X.AppImage");
        fs::write(&image, b"one").unwrap();
        let cache = dir.path().join("cache.json");
        let calls = std::cell::Cell::new(0);
        let compute = |_: &Path| {
            calls.set(calls.get() + 1);
            Some("1.2.3".to_string())
        };
        assert_eq!(
            cached_version_with(Some(&cache), &image, &compute).as_deref(),
            Some("1.2.3")
        );
        assert_eq!(
            cached_version_with(Some(&cache), &image, &compute).as_deref(),
            Some("1.2.3")
        );
        assert_eq!(calls.get(), 1);
        fs::write(&image, b"a different, larger file").unwrap();
        cached_version_with(Some(&cache), &image, &compute);
        assert_eq!(calls.get(), 2);
        fs::write(&cache, b"{ damaged").unwrap();
        assert_eq!(
            cached_version_with(Some(&cache), &image, &compute).as_deref(),
            Some("1.2.3")
        );
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn a_look_that_could_not_finish_is_not_remembered_as_no_version() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("X.AppImage");
        fs::write(&image, b"one").unwrap();
        let cache = dir.path().join("cache.json");
        let calls = std::cell::Cell::new(0);
        let timed_out = |_: &Path| {
            calls.set(calls.get() + 1);
            mark_unsettled();
            None
        };
        assert_eq!(cached_version_with(Some(&cache), &image, &timed_out), None);
        assert_eq!(cached_version_with(Some(&cache), &image, &timed_out), None);
        assert_eq!(calls.get(), 2, "a look that failed is tried again");
        // A finished look that found nothing IS remembered until the file changes.
        let nothing = |_: &Path| {
            calls.set(calls.get() + 1);
            None
        };
        assert_eq!(cached_version_with(Some(&cache), &image, &nothing), None);
        assert_eq!(cached_version_with(Some(&cache), &image, &nothing), None);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn a_link_named_with_a_version_names_the_file_it_points_at() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path())
            .unwrap()
            .join("Cemu.AppImage");
        std::fs::write(&real, b"x").unwrap();
        assert_eq!(sibling_name_version(&real), None);
        std::os::unix::fs::symlink(&real, real.with_file_name("Cemu-2.6-x86_64.AppImage")).unwrap();
        assert_eq!(sibling_name_version(&real).as_deref(), Some("2.6"));
    }

    /// Cemu's AppImage lists only its first release in its own metadata
    /// (2.0) though it is 2.6: two witnesses disagree, so it is said, not guessed.
    /// A file called `PPSSPP-1.19.0` that holds 1.20.4: the program's own
    /// record is shown and the difference is said. Without a record the name
    /// still counts.
    #[test]
    fn an_appimages_own_record_comes_before_its_file_name() {
        let shown = |own: Option<&str>| {
            let mut inv = EmulatorInventory::default();
            let images = vec![(
                "PPSSPP".to_string(),
                PathBuf::from("/home/u/Applications/PPSSPP-1.19.0.AppImage"),
                false,
            )];
            enrich_with(
                &mut inv,
                Some(Path::new("/home/u")),
                &[],
                &|_| None,
                &images,
                &|_| own.map(str::to_string),
            );
            inv.installations.remove(0)
        };
        let recorded = shown(Some("1.20.4"));
        assert_eq!(recorded.version.as_deref(), Some("1.20.4"));
        assert!(
            recorded
                .warnings
                .iter()
                .any(|w| w.message.contains("file name says 1.19.0")),
            "{:?}",
            recorded.warnings
        );
        let same = shown(Some("v1.19.0"));
        assert!(
            !same
                .warnings
                .iter()
                .any(|w| w.message.contains("file name says"))
        );
        assert_eq!(shown(None).version.as_deref(), Some("1.19.0"));
    }

    #[test]
    fn a_link_name_and_an_appimages_own_version_that_disagree_leave_it_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let real = home.join("Applications/Cemu/Cemu.AppImage");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, b"x").unwrap();
        std::os::unix::fs::symlink(
            &real,
            home.join("Applications/Cemu/Cemu-2.6-x86_64.AppImage"),
        )
        .unwrap();
        let mut inv = EmulatorInventory::default();
        enrich_with(
            &mut inv,
            Some(&home),
            &[],
            &|_| None,
            &[("Cemu".to_string(), real.clone(), false)],
            &|_| Some("2.0".to_string()),
        );
        let cemu = inv
            .installations
            .iter()
            .find(|i| i.emulator == InventoryEmulator::Cemu)
            .unwrap();
        assert_eq!(cemu.version, None, "disagreeing witnesses: unknown");
        assert!(
            cemu.warnings
                .iter()
                .any(|w| w.message.contains("2.6 by its name"))
        );
    }

    #[test]
    fn a_program_chosen_outside_the_usual_folders_is_an_installation_too() {
        use crate::emulator_install_choice::Choice;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("Cemu-2.5-x86_64.AppImage");
        fs::write(&program, b"x").unwrap();
        let mut choices = std::collections::BTreeMap::new();
        choices.insert(
            "cemu".to_string(),
            Choice::Path {
                path: program.clone(),
            },
        );
        choices.insert(
            "dolphin".to_string(),
            Choice::Path {
                path: dir.path().join("gone"),
            },
        );
        choices.insert(
            "rpcs3".to_string(),
            Choice::Flatpak {
                app_id: "net.rpcs3.RPCS3".into(),
            },
        );
        let mut programs = Vec::new();
        add_chosen_programs(&mut programs, &choices);
        assert_eq!(programs, vec![("cemu".to_string(), program.clone(), false)]);
        // Already known: not added twice.
        add_chosen_programs(&mut programs, &choices);
        assert_eq!(programs.len(), 1);
    }

    #[test]
    fn a_chosen_link_and_the_real_file_are_one_program_either_way_round() {
        use crate::emulator_install_choice::Choice;
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("Cemu-2.5-x86_64.AppImage");
        fs::write(&real, b"x").unwrap();
        let link = dir.path().join("Cemu.AppImage");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let choose = |path: &Path| {
            let mut choices = std::collections::BTreeMap::new();
            choices.insert(
                "cemu".to_string(),
                Choice::Path {
                    path: path.to_path_buf(),
                },
            );
            choices
        };
        // A known real file, a chosen link to it.
        let mut programs = vec![("cemu".to_string(), real.clone(), false)];
        add_chosen_programs(&mut programs, &choose(&link));
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].1, real, "the entry already there is kept");
        // A known link, the real file chosen.
        let mut programs = vec![("cemu".to_string(), link.clone(), false)];
        add_chosen_programs(&mut programs, &choose(&real));
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].1, link, "the entry already there is kept");
    }

    #[test]
    fn two_emulators_that_are_links_to_one_program_stay_two_entries() {
        use crate::emulator_install_choice::Choice;
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("launcher");
        fs::write(&launcher, b"x").unwrap();
        let link = dir.path().join("cemu-link");
        std::os::unix::fs::symlink(&launcher, &link).unwrap();
        let mut choices = std::collections::BTreeMap::new();
        choices.insert("cemu".to_string(), Choice::Path { path: link });
        let mut programs = vec![("dolphin".to_string(), launcher, false)];
        add_chosen_programs(&mut programs, &choices);
        assert_eq!(
            programs.len(),
            2,
            "another emulator's launcher is not this one"
        );
    }
}
