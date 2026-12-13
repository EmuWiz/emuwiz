use super::*;
use std::fs;

/// An image of the right size that says it is TOS 1.04, as EmuTOS does.
pub(crate) fn image(version: &str, kib: u16, language: &str) -> Vec<u8> {
    let mut bytes = vec![0x60, 0x2e, 0x01, 0x04];
    bytes.extend_from_slice(format!("made up {version} {kib} {language}").as_bytes());
    bytes.resize(usize::from(kib) * 1024, 0);
    bytes
}

pub(super) fn made_up() -> impl Iterator<Item = &'static str> {
    [
        ("1.3", 192, "uk"),
        ("1.3", 192, "de"),
        ("1.4", 192, "uk"),
        ("1.3", 256, "uk"),
        ("1.3", 512, "uk"),
        ("1.3", 1024, "multi"),
    ]
    .into_iter()
    .map(|(version, kib, language)| {
        let digest: String = Sha256::digest(image(version, kib, language))
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        &*Box::leak(format!("{version} {kib} {language} {digest}").into_boxed_str())
    })
}

pub(crate) fn roots(dir: &Path) -> HatariProfileDiscoveryRoots {
    HatariProfileDiscoveryRoots {
        home: dir.join("home"),
        xdg_config_home: dir.join("config"),
        xdg_data_home: dir.join("data"),
        explicit_config_roots: vec![],
        portable_config_roots: vec![],
        explicit_executables: vec![],
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![]),
    }
}

fn put(dir: &Path, name: &str, version: &str, kib: u16, language: &str) -> PathBuf {
    let folder = dir.join("config/hatari");
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join(name);
    fs::write(&path, image(version, kib, language)).unwrap();
    fs::canonicalize(path).unwrap()
}

#[test]
fn the_released_list_is_whole() {
    let mut seen = std::collections::HashSet::new();
    for line in KNOWN.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        assert_eq!(words.len(), 4, "{line}");
        assert!(VERSIONS.contains(&words[0]), "{line}");
        assert!(["192", "256", "512", "1024"].contains(&words[1]), "{line}");
        assert!(words[3].len() == 64 && seen.insert(words[3]), "{line}");
    }
    assert_eq!(seen.len(), 166);
}

#[test]
fn emutos_is_known_by_its_bytes_and_never_by_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let real = put(dir.path(), "my old rom.img", "1.3", 192, "uk");
    let folder = real.parent().unwrap();
    let mut changed = image("1.3", 192, "uk");
    changed[5000] = 1;
    fs::write(folder.join("etos192uk.img"), &changed).unwrap();
    let found = find_for(HatariMachineModel::St, &roots(dir.path()), "en_GB").unwrap();
    assert_eq!(
        (found.path.as_path(), found.version),
        (real.as_path(), "1.3")
    );
    // Changed in place: it is looked at again.
    fs::write(&real, &changed).unwrap();
    assert!(at(&real).is_none());
}

#[test]
fn the_image_fits_the_machine_and_the_tested_version_comes_first() {
    let dir = tempfile::tempdir().unwrap();
    let roots = roots(dir.path());
    let found =
        |machine| find_for(machine, &roots, "de_DE.UTF-8").map(|i| (i.version, i.kib, i.language));
    use HatariMachineModel as M;
    assert_eq!(found(M::St), None);
    put(dir.path(), "m.img", "1.3", 1024, "multi");
    for machine in [M::St, M::Ste, M::Tt, M::Falcon] {
        assert_eq!(found(machine), Some(("1.3", 1024, "multi")));
    }
    put(dir.path(), "a.img", "1.4", 192, "uk");
    assert_eq!(found(M::St), Some(("1.4", 192, "uk")));
    // The 192K image is for a plain ST only.
    assert_eq!(found(M::Ste), Some(("1.3", 1024, "multi")));
    put(dir.path(), "b.img", "1.3", 192, "uk");
    assert_eq!(found(M::St), Some(("1.3", 192, "uk")));
    put(dir.path(), "c.img", "1.3", 192, "de");
    assert_eq!(found(M::St), Some(("1.3", 192, "de")));
    put(dir.path(), "d.img", "1.3", 512, "uk");
    put(dir.path(), "e.img", "1.3", 256, "uk");
    assert_eq!(found(M::Ste), Some(("1.3", 256, "uk")));
    assert_eq!(found(M::Falcon), Some(("1.3", 512, "uk")));
    assert_eq!(found(M::Unknown), None);
}

#[test]
fn the_missing_message_names_the_official_page_the_file_and_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let roots = roots(dir.path());
    let st = missing_message(HatariMachineModel::St, &roots);
    for words in [
        OFFICIAL_SOURCE,
        "emutos-192k-1.3.zip",
        "etos192uk.img",
        "free replacement",
    ] {
        assert!(st.contains(words), "{st}");
    }
    assert!(st.contains(&*dir.path().join("config/hatari").to_string_lossy()));
    assert!(missing_message(HatariMachineModel::Ste, &roots).contains("etos256uk.img"));
}

#[test]
fn hatari_that_was_never_set_up_gets_a_plain_st_and_a_players_profile_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("emuwiz");
    let mut plain = roots(dir.path());
    // No Hatari at all: nothing to set up, nothing written.
    let same = roots_with_default_profile(plain.clone(), &data);
    assert!(same.explicit_config_roots.is_empty() && !data.exists());

    let program = dir.path().join("hatari");
    fs::write(&program, b"#!/bin/sh\n").unwrap();
    plain.explicit_executables = vec![program];
    let with = roots_with_default_profile(plain.clone(), &data);
    let profiles = discover_hatari_profiles(&with).profiles;
    assert_eq!(profiles.len(), 1);
    assert!(profiles[0].eligible && profiles[0].config_path.starts_with(&data));
    assert_eq!(machine_of(&profiles[0]), HatariMachineModel::St);
    assert!(!dir.path().join("config").exists(), "Hatari's own folder");

    let own = dir.path().join("config/hatari/hatari.cfg");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, "[System]\nnModelType = 1\n").unwrap();
    let with = roots_with_default_profile(plain, &data);
    let profiles = discover_hatari_profiles(&with).profiles;
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].config_path, own);
}

#[test]
fn an_own_tos_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let emutos = put(dir.path(), "etos.img", "1.3", 192, "uk");
    let config = dir.path().join("config/hatari/hatari.cfg");
    fs::write(
        &config,
        "[System]\nnModelType = 0\n[ROM]\nszTosImageFileName = own.img\n",
    )
    .unwrap();
    let mut roots = roots(dir.path());
    roots.explicit_executables = vec![emutos.clone()];
    let profile = discover_hatari_profiles(&roots).profiles.remove(0);
    let image = at(&emutos);
    // Named in the settings but not there: EmuTOS stands in.
    let mut inspection = own(&profile);
    assert!(stand_in(&mut inspection, image.as_ref()));
    assert_eq!(inspection.health.tos.path.as_ref(), Some(&emutos));
    // There: the player's own TOS, whatever it is.
    let own_tos = config.with_file_name("own.img");
    fs::write(&own_tos, b"the player's TOS").unwrap();
    let mut inspection = own(&profile);
    assert!(!stand_in(&mut inspection, image.as_ref()));
    assert_eq!(inspection.health.tos.path.as_ref(), Some(&own_tos));
}
