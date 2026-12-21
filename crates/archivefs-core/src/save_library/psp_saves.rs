//! Where PSP saves are, and which game each belongs to.
//!
//! A PSP save is a folder, `PSP/SAVEDATA/<disc id><name>/`, whose own
//! `PARAM.SFO` records the folder name it was made under. That name starts
//! with the game's disc id, so a save names its game itself: neither the
//! folder's current name nor a title is used as evidence.
//!
//! Everything here only reads.

use crate::emulator_install_choice::Choice;
use crate::game_identity::{
    IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
};
use crate::patch_manager::ppsspp_local::{
    PpssppInstallationType, PpssppProfile, PpssppProfileDiscoveryRoots, discover_ppsspp_profiles,
};
use crate::persistent_state_inventory::{
    PersistentStateRoot, PersistentStateType, StateEmulator, StateInstallation, StatePathOrigin,
};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_SFO_BYTES: u64 = 256 * 1024;

/// The disc id a save folder name starts with (`UCUS98737` in
/// `UCUS98737DATA00`): four capitals and five digits.
pub fn product_code(directory: &str) -> Option<&str> {
    let head = directory.get(..9)?;
    let (letters, digits) = head.split_at(4);
    (letters.bytes().all(|b| b.is_ascii_uppercase()) && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some(head)
}

/// Evidence of the game a PSP save folder belongs to, or `None` when `folder`
/// is not one: it must sit directly in `PSP/SAVEDATA` and hold a readable
/// `PARAM.SFO` that records a product code. A candidate, never verified: the
/// console's save signature is not checked.
pub fn save_folder_identity(folder: &Path) -> Option<IdentityEvidence> {
    let named = |path: &Path, name: &str| {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    };
    let savedata = folder.parent()?;
    if !named(savedata, "SAVEDATA") || !named(savedata.parent()?, "PSP") {
        return None;
    }
    let sfo_path = folder.join("PARAM.SFO");
    let meta = fs::symlink_metadata(&sfo_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SFO_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(&sfo_path)
        .ok()?
        .take(MAX_SFO_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let sfo = crate::param_sfo::parse_param_sfo(&bytes)?;
    let code = product_code(sfo.get_text("SAVEDATA_DIRECTORY")?)?.to_string();
    Some(IdentityEvidence {
        kind: IdentityKind::PspDiscId,
        status: IdentityStatus::Candidate,
        value: Some(code),
        confidence: IdentityConfidence::StructuredMetadata,
        provenance: IdentityProvenance {
            archive_path: sfo_path,
            member_path: None,
            member_index: None,
            method: "PARAM.SFO SAVEDATA_DIRECTORY".into(),
        },
        diagnostic: "disc id at the start of the save folder name recorded inside PARAM.SFO".into(),
    })
}

/// The bytes of the plain files directly inside a save folder.
pub fn save_folder_bytes(folder: &Path) -> u64 {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| fs::symlink_metadata(entry.path()).ok())
        .filter(fs::Metadata::is_file)
        .map(|meta| meta.len())
        .sum()
}

/// The PSP save folders of every PPSSPP installation found (standalone and
/// Flatpak) and of RetroArch's PPSSPP core (inside RetroArch's own save
/// folder, as its settings say). Only folders that exist are returned.
pub fn savedata_roots() -> Vec<PersistentStateRoot> {
    let mut roots = Vec::new();
    if let Ok(environment) = PpssppProfileDiscoveryRoots::from_environment() {
        roots.extend(ppsspp_roots(
            &discover_ppsspp_profiles(&environment).profiles,
            crate::emulator_install_choice::get("PPSSPP").as_ref(),
        ));
    }
    roots.extend(retroarch_roots(&retroarch_save_folders()));
    roots
}

fn ppsspp_roots(profiles: &[PpssppProfile], chosen: Option<&Choice>) -> Vec<PersistentStateRoot> {
    profiles
        .iter()
        .filter(|profile| real_folder(&profile.savedata_path))
        .map(|profile| {
            let flatpak = profile.installation_type == PpssppInstallationType::FlatpakUser;
            let mut root = savedata_root(StateEmulator::Ppsspp, profile.savedata_path.clone());
            root.path_origin = if flatpak {
                StatePathOrigin::Flatpak
            } else {
                StatePathOrigin::Native
            };
            root.installation = Some(StateInstallation {
                installation_id: profile.profile_id.clone(),
                executable: None,
                version: None,
                profile: None,
                firmware_context: None,
                selected: match chosen {
                    Some(Choice::Flatpak { .. }) => flatpak,
                    Some(Choice::Path { .. }) => !flatpak,
                    None => false,
                },
            });
            root
        })
        .collect()
}

fn retroarch_save_folders() -> Vec<PathBuf> {
    use crate::emulator_environment::HostReadOnlyFilesystem;
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, PathPurpose, discover_retroarch_environment,
    };
    discover_retroarch_environment(
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .map(|report| {
        report
            .profiles
            .iter()
            .flat_map(|profile| profile.paths.iter())
            .filter(|path| path.purpose == PathPurpose::Saves)
            .filter_map(|path| path.resolved_path.as_ref())
            .filter(|path| !path.lossy)
            .map(|path| PathBuf::from(&path.display))
            .collect()
    })
    .unwrap_or_default()
}

fn retroarch_roots(save_folders: &[PathBuf]) -> Vec<PersistentStateRoot> {
    save_folders
        .iter()
        .map(|folder| folder.join("PSP/SAVEDATA"))
        .filter(|folder| real_folder(folder))
        .map(|folder| savedata_root(StateEmulator::RetroArch, folder))
        .collect()
}

fn savedata_root(emulator: StateEmulator, folder: PathBuf) -> PersistentStateRoot {
    PersistentStateRoot::configured(emulator, folder, Some(PersistentStateType::NativeSave))
}

fn real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// A PSP game file's own disc id, read from its header (small, bounded reads;
/// the file name is never consulted).
pub fn game_disc_id(game: &Path) -> Option<String> {
    crate::game_identity::inspect_game_identity(game, Some("psp"))
        .verified_psp_disc_id()
        .map(str::to_string)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::persistent_state_inventory::inventory_persistent_state;
    use tempfile::tempdir;

    /// A minimal PARAM.SFO with one text entry.
    pub(crate) fn sfo(key: &str, value: &str) -> Vec<u8> {
        let (key, value) = (format!("{key}\0"), format!("{value}\0"));
        let mut out = vec![0, b'P', b'S', b'F'];
        for word in [0x0101, 36, 36 + key.len() as u32, 1] {
            out.extend_from_slice(&u32::to_le_bytes(word));
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0204u16.to_le_bytes());
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(value.as_bytes());
        out
    }

    fn save(savedata: &Path, folder: &str, declared: &str) -> PathBuf {
        let path = savedata.join(folder);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("PARAM.SFO"), sfo("SAVEDATA_DIRECTORY", declared)).unwrap();
        fs::write(path.join("DATA.BIN"), [7u8; 100]).unwrap();
        fs::write(path.join("ICON0.PNG"), [1u8; 10]).unwrap();
        path
    }

    #[test]
    fn a_psp_save_folder_is_one_save_named_by_its_own_param_sfo() {
        let temp = tempdir().unwrap();
        let savedata = temp.path().join("PSP/SAVEDATA");
        // Renamed by hand: the SFO still says whose it is.
        let path = save(&savedata, "my old save", "UCUS98737DATA00");
        fs::create_dir_all(savedata.join("not a save")).unwrap();
        let retroarch = retroarch_roots(&[temp.path().to_path_buf()]);
        assert_eq!(retroarch.len(), 1);
        // The same folder reached from a broader root is listed once.
        let broad = PersistentStateRoot::configured(StateEmulator::RetroArch, temp.path(), None);
        let inventory = inventory_persistent_state(&[broad, retroarch[0].clone()]);
        assert_eq!(inventory.records.len(), 1, "{:?}", inventory.records);
        let record = &inventory.records[0];
        assert_eq!(record.path, path);
        assert_eq!(record.state_type, PersistentStateType::NativeSave);
        assert_eq!(record.game_identity[0].value.as_deref(), Some("UCUS98737"));
        assert_eq!(record.game_identity[0].status, IdentityStatus::Candidate);
        assert!(record.size_bytes > 110);
    }

    #[test]
    fn a_folder_without_its_own_proof_names_no_game() {
        let temp = tempdir().unwrap();
        let savedata = temp.path().join("PSP/SAVEDATA");
        let nameless = save(&savedata, "UCUS98737DATA00", "whatever");
        assert_eq!(save_folder_identity(&nameless), None);
        let elsewhere = save(&temp.path().join("other"), "UCUS98737", "UCUS98737");
        assert_eq!(save_folder_identity(&elsewhere), None);
    }

    #[test]
    fn standalone_and_flatpak_ppsspp_are_both_found_and_the_chosen_one_is_marked() {
        let home = tempdir().unwrap();
        for base in [".config/ppsspp", ".var/app/org.ppsspp.PPSSPP/config/ppsspp"] {
            fs::create_dir_all(home.path().join(base).join("PSP/SYSTEM")).unwrap();
            save(
                &home.path().join(base).join("PSP/SAVEDATA"),
                "UCUS98737A",
                "UCUS98737A",
            );
        }
        let environment = PpssppProfileDiscoveryRoots {
            home: home.path().to_path_buf(),
            xdg_config_home: home.path().join(".config"),
            xdg_data_home: home.path().join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        let chosen = Choice::Flatpak {
            app_id: "org.ppsspp.PPSSPP".into(),
        };
        let roots = ppsspp_roots(
            &discover_ppsspp_profiles(&environment).profiles,
            Some(&chosen),
        );
        assert_eq!(roots.len(), 2);
        for root in &roots {
            assert_eq!(
                root.installation.as_ref().unwrap().selected,
                root.path_origin == StatePathOrigin::Flatpak
            );
        }
        assert_eq!(inventory_persistent_state(&roots).records.len(), 2);
    }
}
