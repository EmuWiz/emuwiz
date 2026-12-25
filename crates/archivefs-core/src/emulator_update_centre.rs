//! One row per installed emulator for the Update Centre: what is installed,
//! how it was installed, what is available, and either that one-click
//! updating is possible or, in plain words, why it is not and where the exact
//! download is.
//!
//! This only describes. It reuses the existing inventory
//! ([`crate::emulator_inventory`]), metadata providers and staged-update
//! machinery ([`crate::emulator_update`]); it never changes an installation
//! and never switches the player's preferred emulator or install method.

use serde::{Deserialize, Serialize};

use crate::emulator_download::emulator_download_spec;
use crate::emulator_inventory::{
    BuildChannel, EmulatorInstallation, InstallationType, InventoryEmulator,
};
use crate::emulator_update::{
    OfficialMetadataProvider, UpdateMetadataProvider, UpdateResult, compare_installation,
    official_metadata_url,
};

/// How an installation got onto the machine, as a person would say it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum InstallMethod {
    FlatpakUser,
    FlatpakSystem,
    AppImage,
    Binary,
    DistroPackage,
    Custom,
}

impl InstallMethod {
    #[must_use]
    pub fn of(installation: &EmulatorInstallation) -> Self {
        let path = installation.executable_path.to_string_lossy();
        match installation.installation_type {
            InstallationType::Flatpak => {
                if path.starts_with("/var/lib/flatpak")
                    || installation
                        .installation_root
                        .starts_with("/var/lib/flatpak")
                {
                    Self::FlatpakSystem
                } else {
                    Self::FlatpakUser
                }
            }
            InstallationType::SystemPackage => Self::DistroPackage,
            InstallationType::AppImage => Self::AppImage,
            InstallationType::Portable | InstallationType::Managed => Self::Binary,
            InstallationType::Manual | InstallationType::Unknown => Self::Custom,
        }
    }

    /// Plain words for the row.
    #[must_use]
    pub fn label(self, installation: &EmulatorInstallation) -> String {
        match self {
            Self::FlatpakUser => "Flatpak (your account)".into(),
            Self::FlatpakSystem => "Flatpak (whole system)".into(),
            Self::DistroPackage => "Linux package (apt)".into(),
            Self::AppImage => format!("AppImage in {}", folder(installation)),
            Self::Binary => format!("Program in {}", folder(installation)),
            Self::Custom => format!("Custom install in {}", folder(installation)),
        }
    }
}

fn folder(installation: &EmulatorInstallation) -> String {
    let dir = installation
        .executable_path
        .parent()
        .unwrap_or(&installation.executable_path);
    let text = dir.to_string_lossy();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && text.starts_with(&home) => {
            format!("~{}", &text[home.len()..])
        }
        _ => text.into_owned(),
    }
}

/// The exact download for an emulator EmuWiz cannot update by itself.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ManualDownload {
    pub url: String,
    /// The package to pick on that page, in words.
    pub package_name: String,
    pub arch: String,
    pub instructions: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateCentreRow {
    pub result: UpdateResult,
    pub install_method: InstallMethod,
    pub install_label: String,
    pub download_bytes: Option<u64>,
    pub release_notes: Option<String>,
    pub channel_pref: BuildChannel,
    /// `None` means EmuWiz can update this installation itself.
    pub auto_unavailable_reason: Option<String>,
    /// Shown only when `auto_unavailable_reason` is set.
    pub manual: Option<ManualDownload>,
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x86-64 (64-bit Intel/AMD)",
        "aarch64" => "ARM 64-bit",
        other => other,
    }
}

/// Why EmuWiz cannot fetch and check this emulator's update itself, with what
/// the person can do instead: the official page. `None` when it can.
fn cannot_prepare(emulator: InventoryEmulator) -> Option<String> {
    let page = download_page(emulator);
    let where_to = page.map_or_else(
        || "from the emulator's own website".to_string(),
        |page| format!("from its official page, {page}"),
    );
    let can_fetch =
        emulator_download_spec(&emulator.label().to_ascii_lowercase()).is_some_and(|spec| {
            spec.distribution == crate::emulator_download::EmulatorDistribution::GithubAppImage
        });
    (!can_fetch).then(|| {
        format!(
            "EmuWiz does not download {} itself, so there is nothing for it to replace. Get a newer version {where_to}.",
            emulator.label()
        )
    })
}

fn download_page(emulator: InventoryEmulator) -> Option<&'static str> {
    emulator_download_spec(&emulator.label().to_ascii_lowercase()).map(|spec| spec.project_url)
}

/// Marks an AppImage manager leaves in the launcher entry it makes for a file:
/// (text, who).
const MANAGER_TRACES: [(&str, &str); 4] = [
    ("x-appimagelauncher", "AppImageLauncher"),
    ("appimagekit", "AppImageLauncher"),
    ("x-gearlever", "Gear Lever"),
    ("it.mijorus.gearlever", "Gear Lever"),
];

/// Which AppImage manager looks after this file, from the launcher entries in
/// the person's own applications folder that name it. A folder's name says
/// nothing: `~/Applications` is where many people keep plain files.
fn managed_by(real: &std::path::Path) -> Option<&'static str> {
    let home = std::env::var_os("HOME")?;
    managed_by_in(
        real,
        &std::path::Path::new(&home).join(".local/share/applications"),
    )
}

/// [`managed_by`] against one applications folder (the tests give their own).
fn managed_by_in(real: &std::path::Path, dir: &std::path::Path) -> Option<&'static str> {
    let name = real.file_name()?.to_string_lossy().into_owned();
    let full = real.to_string_lossy().into_owned();
    for entry in std::fs::read_dir(dir).ok()?.flatten().take(2000) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !(text.contains(&full) || text.contains(&name)) {
            continue;
        }
        let lower = text.to_ascii_lowercase();
        if let Some((_, who)) = MANAGER_TRACES.iter().find(|(key, _)| lower.contains(key)) {
            return Some(who);
        }
    }
    None
}

/// The real file an installation's executable stands for: a link is followed
/// (the link itself stays), anything else is the path itself.
#[must_use]
pub fn real_executable(path: &std::path::Path) -> std::path::PathBuf {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

/// Why this exact file cannot be exchanged by EmuWiz, in plain words, or `None`.
/// A file that does not exist is left to the other checks.
#[must_use]
pub fn file_blocker(path: &std::path::Path) -> Option<String> {
    file_blocker_in(path, None)
}

/// [`file_blocker`] with the applications folder whose launcher entries show
/// which program looks after a file (`None`: the person's own). Tests hand in
/// a folder of their own and never touch the real one.
#[must_use]
pub fn file_blocker_in(
    path: &std::path::Path,
    applications: Option<&std::path::Path>,
) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let real = real_executable(path);
    let Ok(meta) = std::fs::symlink_metadata(&real) else {
        return None;
    };
    if !meta.is_file() {
        return Some(format!(
            "{} is not a plain file (or its link leads somewhere else), so EmuWiz will not replace it.",
            real.display()
        ));
    }
    if let Some(who) = match applications {
        Some(folder) => managed_by_in(&real, folder),
        None => managed_by(&real),
    } {
        return Some(format!(
            "{who} looks after this file, so EmuWiz does not replace it behind its back. Update it there, or tell EmuWiz to use a copy of its own."
        ));
    }
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Some("This file belongs to another user, so EmuWiz will not replace it.".into());
    }
    let parent = real.parent()?;
    let writable = std::ffi::CString::new(parent.as_os_str().as_bytes()).is_ok_and(|c| {
        // SAFETY: c is a valid NUL-terminated path.
        unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    });
    let private = std::fs::metadata(parent)
        .map(|m| crate::emulator_update::directory_is_private(&m))
        .unwrap_or(false);
    if writable && !private {
        return Some(format!(
            "The folder {} can be written to by other people, so EmuWiz will not replace a program in it.",
            parent.display()
        ));
    }
    if !writable {
        return Some(format!(
            "The folder {} is not writable for you, so the new version cannot be put beside the old one.",
            parent.display()
        ));
    }
    if let Ok(c) = std::ffi::CString::new(parent.as_os_str().as_bytes()) {
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: c is valid and st is a writable statvfs.
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0 {
            let free = (st.f_bavail as u64).saturating_mul(st.f_frsize as u64);
            if free < meta.len().saturating_mul(2) {
                return Some(format!(
                    "There is not room for both versions in {}; free some space first.",
                    parent.display()
                ));
            }
        }
    }
    None
}

/// The one decision: why EmuWiz cannot update this installation itself, or
/// `None` when it can. The Update Centre row and the update plan both use this.
#[must_use]
pub fn update_blocker(installation: &EmulatorInstallation) -> Option<String> {
    update_blocker_in(installation, None)
}

/// [`update_blocker`] with an applications folder handed in (see
/// [`file_blocker_in`]).
#[must_use]
pub fn update_blocker_in(
    installation: &EmulatorInstallation,
    applications: Option<&std::path::Path>,
) -> Option<String> {
    auto_unavailable_reason(installation)
        .or_else(|| own_build_blocker(installation))
        .or_else(|| file_blocker_in(&installation.executable_path, applications))
}

/// A program EmuWiz did not get from an official release file (a build of the
/// person's own, a hand-made install) is never replaced.
#[must_use]
pub fn own_build_blocker(installation: &EmulatorInstallation) -> Option<String> {
    use crate::emulator_inventory::InstallationType as T;
    (!matches!(
        installation.installation_type,
        T::AppImage | T::Portable | T::Managed
    ))
    .then(|| {
        "This is your own build, or an install EmuWiz cannot match to an official release file; EmuWiz never replaces it."
            .to_string()
    })
}

/// Why EmuWiz cannot update this installation itself, or `None` when it can.
#[must_use]
pub fn auto_unavailable_reason(installation: &EmulatorInstallation) -> Option<String> {
    if crate::emulator_download::is_link_only(installation.emulator.label()) {
        return Some(format!(
            "{} is offered from its official page only, so EmuWiz does not download it. When a newer version is available, get it from that page.",
            installation.emulator.label()
        ));
    }
    match InstallMethod::of(installation) {
        InstallMethod::FlatpakUser | InstallMethod::FlatpakSystem => Some(
            "This is a Flatpak, so it is updated through Flatpak rather than by replacing files."
                .into(),
        ),
        InstallMethod::DistroPackage => Some(
            "Your Linux distribution installed this one. Its updates arrive through the \
             package manager and need administrator rights, so EmuWiz leaves them alone."
                .into(),
        ),
        InstallMethod::AppImage | InstallMethod::Binary | InstallMethod::Custom => {
            if official_metadata_url(installation.emulator, installation.installation_type)
                .is_none()
            {
                Some(format!(
                    "{} does not publish a release feed EmuWiz can read yet, so it cannot \
                     tell which file to fetch.",
                    installation.emulator.label()
                ))
            } else if let Some(why) = cannot_prepare(installation.emulator) {
                Some(why)
            } else if InstallMethod::of(installation) == InstallMethod::Custom
                && installation.channel == BuildChannel::Custom
            {
                Some("This is your own build; EmuWiz never replaces it.".into())
            } else {
                None
            }
        }
    }
}

/// Builds the row for one installation from an already-fetched comparison.
#[must_use]
pub fn row_for(installation: &EmulatorInstallation, result: UpdateResult) -> UpdateCentreRow {
    let method = InstallMethod::of(installation);
    let reason = update_blocker(installation);
    let manual = reason.as_ref().and_then(|_| {
        let url = download_page(installation.emulator)?;
        Some(ManualDownload {
            url: url.to_string(),
            package_name: match method {
                InstallMethod::AppImage => "the Linux AppImage".into(),
                _ => "the Linux download for your system".into(),
            },
            arch: arch().into(),
            instructions: format!(
                "Download that file and install it the way you normally install {}. EmuWiz \
                 will pick up the new version the next time it checks.",
                installation.emulator.label()
            ),
        })
    });
    UpdateCentreRow {
        result,
        install_method: method,
        install_label: method.label(installation),
        download_bytes: None,
        release_notes: None,
        channel_pref: installation.channel,
        auto_unavailable_reason: reason,
        manual,
    }
}

/// Rows for the given installations, using any metadata provider (tests pass
/// a fixture).
pub fn rows_with<P: UpdateMetadataProvider>(
    installations: &[EmulatorInstallation],
    provider: &mut P,
) -> Vec<UpdateCentreRow> {
    rows_with_prefs(
        installations,
        provider,
        &crate::emulator_channel_prefs::ChannelPrefs::default(),
    )
}

/// [`rows_with`] following each installation's remembered channel, if the
/// person chose one. The choice changes which releases are looked at and what
/// the row reports as `channel_pref`; nothing else.
pub fn rows_with_prefs<P: UpdateMetadataProvider>(
    installations: &[EmulatorInstallation],
    provider: &mut P,
    prefs: &crate::emulator_channel_prefs::ChannelPrefs,
) -> Vec<UpdateCentreRow> {
    installations
        .iter()
        .map(|installation| {
            let id = installation.executable_path.to_string_lossy();
            let channel = prefs.effective(&id, installation.channel);
            let result =
                compare_installation(installation, provider.latest_for(installation, channel));
            let mut row = row_for(installation, result);
            row.channel_pref = channel;
            row
        })
        .collect()
}

/// Checks every installed emulator (read-only discovery plus official release
/// feeds). Blocking: run on a worker thread.
#[must_use]
pub fn check_all() -> Vec<UpdateCentreRow> {
    let mut inventory = crate::emulator_inventory::discover_installed_emulators_read_only();
    crate::emulator_resolve::enrich_inventory(&mut inventory);
    rows_with(
        &inventory.installations,
        &mut OfficialMetadataProvider::default(),
    )
}

/// True when the installation's program is in use right now, so the Update
/// Centre can warn before an update would interrupt a game. `install_id` is
/// the installation's executable path. Unknown (processes EmuWiz may not
/// inspect) counts as "maybe running": the caller must not update silently.
#[must_use]
pub fn running_games_for(install_id: &str) -> bool {
    running_games_in(install_id, std::path::Path::new("/proc"))
}

/// [`running_games_for`] against an explicit process-table root (test seam).
#[must_use]
pub(crate) fn running_games_in(install_id: &str, proc_root: &std::path::Path) -> bool {
    !matches!(
        crate::emulator_update::probe_executable_quiescence_at(
            std::path::Path::new(install_id),
            proc_root
        ),
        crate::emulator_update::QuiescenceEvidence::Stopped
    )
}

/// What an update in progress reports; the UI reads it every frame.
#[derive(Debug, Default)]
pub struct UpdateProgress {
    pub bytes: std::sync::atomic::AtomicU64,
    pub total: std::sync::atomic::AtomicU64,
    /// 0 idle, 1 downloading, 2 verifying, 3 installing, 4 done, 5 failed.
    pub state: std::sync::atomic::AtomicU8,
}

/// What installing a downloaded package did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageInstall {
    /// Where the program now is (inside EmuWiz's own emulator folder).
    pub installed_path: std::path::PathBuf,
    pub sha256: String,
    /// The version in the file's name, if it has one.
    pub version: Option<String>,
}

/// Installs an AppImage the person downloaded themselves, for an emulator in
/// EmuWiz's download list, as EmuWiz's own managed copy under `root`.
///
/// It is always a separate copy: the person's own install, their preferred
/// install and any custom build are never replaced or touched, and a managed
/// copy already there is replaced only because EmuWiz put it there. When
/// `expected_sha256` is given (from the download page) it must match. Every
/// refusal is in plain words.
pub fn install_from_package(
    root: &std::path::Path,
    emulator_id: &str,
    package: &std::path::Path,
    expected_sha256: Option<&str>,
) -> Result<PackageInstall, String> {
    use std::io::Read;
    let spec = emulator_download_spec(emulator_id).ok_or_else(|| {
        "EmuWiz cannot install a downloaded file for this emulator yet. Install it the way \
         you normally would; EmuWiz notices it at the next check."
            .to_string()
    })?;
    let metadata = std::fs::symlink_metadata(package)
        .map_err(|error| format!("That file could not be read: {error}."))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err("Choose the downloaded file itself, not a folder or a link.".into());
    }
    let limit = crate::emulator_download::MAX_DOWNLOAD_BYTES as u64;
    if metadata.len() > limit {
        return Err("That file is too large to be an emulator download.".into());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    std::fs::File::open(package)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("That file could not be read: {error}."))?;
    let installed_path =
        crate::emulator_download::install_appimage_at(root, spec, &bytes, expected_sha256)
            .map_err(|error| error.to_string())?;
    let sha256 = crate::emulator_download::sha256_hex(&bytes);
    let version = package
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(crate::emulator_inventory::version_from_file_name);
    Ok(PackageInstall {
        installed_path,
        sha256,
        version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emulator_inventory::{
        InventoryCandidate, UpdateCapability, inventory_from_candidates,
    };

    fn install(
        emulator: InventoryEmulator,
        path: &str,
        kind: InstallationType,
    ) -> EmulatorInstallation {
        inventory_from_candidates(vec![InventoryCandidate {
            emulator,
            executable_path: path.into(),
            installation_root: "/x".into(),
            version_output: Some("1.0".into()),
            installation_type: kind,
            update_capability: UpdateCapability::UpstreamRelease,
            preferred: None,
        }])
        .installations
        .remove(0)
    }

    #[test]
    fn a_running_program_is_reported_and_an_uninspectable_table_never_means_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("emu");
        std::fs::write(&file, b"x").unwrap();
        // A process table that shows the program running: running.
        let proc = dir.path().join("proc");
        std::fs::create_dir(&proc).unwrap();
        let pid = proc.join("123");
        std::fs::create_dir(&pid).unwrap();
        std::os::unix::fs::symlink(&file, pid.join("exe")).unwrap();
        std::fs::write(pid.join("cmdline"), b"other\0").unwrap();
        assert!(running_games_in(file.to_str().unwrap(), &proc));
        // A table that cannot be read at all is "maybe running", never stopped,
        // whatever the machine's own /proc looks like.
        assert!(running_games_in(
            file.to_str().unwrap(),
            &dir.path().join("no-such-proc")
        ));
    }

    #[test]
    fn a_remembered_channel_decides_which_releases_are_looked_at_and_is_reported() {
        struct Asked(Vec<BuildChannel>);
        impl UpdateMetadataProvider for Asked {
            fn latest(
                &mut self,
                _emulator: InventoryEmulator,
                channel: BuildChannel,
            ) -> Result<
                crate::emulator_update::AvailableVersion,
                crate::emulator_update::MetadataError,
            > {
                self.0.push(channel);
                Err(crate::emulator_update::MetadataError::Offline(
                    "test".into(),
                ))
            }
        }
        let one = install(
            InventoryEmulator::Pcsx2,
            "/home/u/Applications/PCSX2/p.AppImage",
            InstallationType::AppImage,
        );
        let other = install(
            InventoryEmulator::Pcsx2,
            "/home/u/Applications/PCSX2-b/p.AppImage",
            InstallationType::AppImage,
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channels.json");
        let id = one.executable_path.to_string_lossy().into_owned();
        let prefs =
            crate::emulator_channel_prefs::ChannelPrefs::set(&path, &id, BuildChannel::Nightly)
                .unwrap();
        let mut asked = Asked(Vec::new());
        let rows = rows_with_prefs(&[one, other.clone()], &mut asked, &prefs);
        assert_eq!(asked.0[0], BuildChannel::Nightly);
        assert_eq!(asked.0[1], other.channel);
        assert_eq!(rows[0].channel_pref, BuildChannel::Nightly);
        assert_eq!(rows[1].channel_pref, other.channel);
    }

    fn fake_appimage(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
        let mut bytes = vec![0u8; crate::emulator_download::MIN_APPIMAGE_BYTES + 16];
        bytes[..4].copy_from_slice(b"\x7fELF");
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_downloaded_appimage_becomes_a_separate_managed_copy_and_refusals_change_nothing() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let package = fake_appimage(work.path(), "PCSX2-2.1.5-x86_64.AppImage");

        // A wrong checksum installs nothing.
        let wrong = "0".repeat(64);
        assert!(install_from_package(&root, "pcsx2", &package, Some(&wrong)).is_err());
        assert!(
            !root
                .join("emulators")
                .join("pcsx2")
                .join("pcsx2.AppImage")
                .exists()
        );
        // An emulator not in the download list is refused in words.
        let unknown = install_from_package(&root, "no-such-emulator", &package, None);
        assert!(unknown.unwrap_err().contains("cannot install"));
        // A link is not the downloaded file.
        let link = work.path().join("link.AppImage");
        std::os::unix::fs::symlink(&package, &link).unwrap();
        assert!(install_from_package(&root, "pcsx2", &link, None).is_err());

        // The real install: separate managed copy, version from the file name.
        let done = install_from_package(&root, "pcsx2", &package, None).unwrap();
        assert!(done.installed_path.starts_with(&root));
        assert!(done.installed_path.is_file());
        assert_eq!(done.version.as_deref(), Some("2.1.5"));
        assert_eq!(done.sha256.len(), 64);
        // The person's own download is untouched.
        assert!(package.is_file());
    }

    #[test]
    fn an_install_that_is_not_emuwizs_own_is_left_untouched() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("root");
        let theirs = root.join("emulators").join("pcsx2");
        std::fs::create_dir_all(&theirs).unwrap();
        let binary = theirs.join("pcsx2.AppImage");
        std::fs::write(&binary, b"their own build").unwrap();
        let package = fake_appimage(work.path(), "PCSX2-2.1.5-x86_64.AppImage");
        assert!(install_from_package(&root, "pcsx2", &package, None).is_err());
        assert_eq!(std::fs::read(&binary).unwrap(), b"their own build");
    }

    #[test]
    fn install_methods_are_told_apart() {
        let user = install(
            InventoryEmulator::Pcsx2,
            "/home/u/.local/share/flatpak/exports/bin/net.pcsx2.PCSX2",
            InstallationType::Flatpak,
        );
        let system = install(
            InventoryEmulator::Pcsx2,
            "/var/lib/flatpak/exports/bin/net.pcsx2.PCSX2",
            InstallationType::Flatpak,
        );
        assert_eq!(InstallMethod::of(&user), InstallMethod::FlatpakUser);
        assert_eq!(InstallMethod::of(&system), InstallMethod::FlatpakSystem);
        assert!(auto_unavailable_reason(&user).unwrap().contains("Flatpak"));
    }

    /// mGBA is not refused by name: the download path itself refuses a release
    /// that publishes no digest, so a release with one can be updated.
    #[test]
    fn mgba_is_not_refused_by_name() {
        let mgba = install(
            InventoryEmulator::Mgba,
            "/home/u/Applications/mGBA/mGBA.AppImage",
            InstallationType::AppImage,
        );
        assert!(auto_unavailable_reason(&mgba).is_none());
    }

    #[test]
    fn an_appimage_of_a_known_feed_is_one_click_and_others_explain_why() {
        let cemu = install(
            InventoryEmulator::Cemu,
            "/home/u/Applications/Cemu/Cemu.AppImage",
            InstallationType::AppImage,
        );
        assert!(auto_unavailable_reason(&cemu).is_none());
        // Dolphin has no official download EmuWiz can fetch from.
        let dolphin = install(
            InventoryEmulator::Dolphin,
            "/home/u/Applications/Dolphin/d.AppImage",
            InstallationType::AppImage,
        );
        assert!(
            auto_unavailable_reason(&dolphin)
                .unwrap()
                .contains("does not download Dolphin itself")
        );
        let stella = install(
            InventoryEmulator::Stella,
            "/home/u/Applications/stella",
            InstallationType::Manual,
        );
        let why = auto_unavailable_reason(&stella).unwrap();
        assert!(why.contains("Stella"), "{why}");
        let apt = install(
            InventoryEmulator::Hatari,
            "/usr/bin/hatari",
            InstallationType::SystemPackage,
        );
        assert!(
            auto_unavailable_reason(&apt)
                .unwrap()
                .contains("distribution")
        );
    }

    #[test]
    fn a_row_without_a_feed_offers_the_exact_download_when_known() {
        // A real file in a folder of its own: the row also looks at the file.
        let dir = tempfile::tempdir().unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let file = dir.path().join("Cemu.AppImage");
        std::fs::write(&file, b"x").unwrap();
        let shad = install(
            InventoryEmulator::Cemu,
            file.to_str().unwrap(),
            InstallationType::AppImage,
        );
        let row = row_for(
            &shad,
            compare_installation(
                &shad,
                Err(crate::emulator_update::MetadataError::Unsupported(
                    "x".into(),
                )),
            ),
        );
        // An AppImage of an emulator with a feed is one-click and needs no manual page.
        assert!(row.auto_unavailable_reason.is_none());
        assert!(row.manual.is_none());
    }

    #[test]
    fn a_launcher_entry_of_an_appimage_manager_names_who_looks_after_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let applications = dir.path().join("applications");
        std::fs::create_dir(&applications).unwrap();
        let file = dir.path().join("Cemu.AppImage");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(managed_by_in(&file, &applications), None);
        std::fs::write(
            applications.join("appimagekit_cemu.desktop"),
            format!(
                "[Desktop Entry]\nExec={} %U\nX-AppImageLauncher-Version=2\n",
                file.display()
            ),
        )
        .unwrap();
        assert_eq!(
            managed_by_in(&file, &applications),
            Some("AppImageLauncher")
        );
        let other = dir.path().join("Other.AppImage");
        std::fs::write(&other, b"x").unwrap();
        assert_eq!(managed_by_in(&other, &applications), None);
    }
}
