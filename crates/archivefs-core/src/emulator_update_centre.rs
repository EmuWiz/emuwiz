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
                if path.starts_with("/var/lib/flatpak") {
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

fn download_page(emulator: InventoryEmulator) -> Option<&'static str> {
    emulator_download_spec(&emulator.label().to_ascii_lowercase()).map(|spec| spec.project_url)
}

/// Why EmuWiz cannot update this installation itself, or `None` when it can.
#[must_use]
pub fn auto_unavailable_reason(installation: &EmulatorInstallation) -> Option<String> {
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
            } else if InstallMethod::of(installation) == InstallMethod::Custom
                && installation.channel == BuildChannel::Custom
            {
                Some(
                    "This is a custom build. EmuWiz will not replace it with an official one."
                        .into(),
                )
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
    let reason = auto_unavailable_reason(installation);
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
            let result = compare_installation(
                installation,
                provider.latest(installation.emulator, channel),
            );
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
    let inventory = crate::emulator_inventory::discover_installed_emulators_read_only();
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

    #[test]
    fn an_appimage_of_a_known_feed_is_one_click_and_others_explain_why() {
        let dolphin = install(
            InventoryEmulator::Dolphin,
            "/home/u/Applications/Dolphin/d.AppImage",
            InstallationType::AppImage,
        );
        assert!(auto_unavailable_reason(&dolphin).is_none());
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
        let shad = install(
            InventoryEmulator::ShadPs4,
            "/home/u/Applications/shadPS4/shadps4",
            InstallationType::Manual,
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
        // shadPS4 now has a feed, so it is one-click and needs no manual page.
        assert!(row.auto_unavailable_reason.is_none());
        assert!(row.manual.is_none());
    }
}
