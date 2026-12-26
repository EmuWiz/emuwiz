//! Profile review and selection for the Amiberry ADF route, on private
//! fixtures only. The catalogue-backed click path is tested beside the ADF
//! identity tests (`database/amiga_adf_identity_amiberry_tests.rs`).
use super::*;
use crate::patch_manager::AmigaExecutable;
use std::fs;
use std::os::unix::fs::PermissionsExt;

struct Lab {
    _dir: tempfile::TempDir,
    base: PathBuf,
    exe: PathBuf,
    adf: PathBuf,
    rom: PathBuf,
}

fn lab() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(dir.path()).unwrap();
    let exe = base.join("bin/amiberry");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let adf = base.join("games/Speedball.adf");
    fs::create_dir_all(adf.parent().unwrap()).unwrap();
    let mut bytes = vec![0u8; 901_120];
    bytes[..4].copy_from_slice(b"DOS\0");
    fs::write(&adf, bytes).unwrap();
    let rom = base.join("kick13.rom");
    fs::write(&rom, b"user-supplied kickstart stand-in").unwrap();
    Lab {
        _dir: dir,
        base,
        exe,
        adf,
        rom,
    }
}

impl Lab {
    fn profile(&self, name: &str, body: &str) -> PathBuf {
        let path = self.base.join("amiberry/configs").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }
    fn plain(&self) -> String {
        format!(
            "config_description=A500\nchipset_compatible=A500\nkickstart_rom_file={}\njoyport1=joy0\n",
            self.rom.display()
        )
    }
    fn review(&self, profile: &Path) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
        review_amiberry_adf_profile(&self.exe, profile, &self.adf, &identity())
    }
    /// Discovery roots inside the lab; nothing of the machine's own.
    fn roots(&self) -> AmigaProfileDiscoveryRoots {
        AmigaProfileDiscoveryRoots {
            home: self.base.join("home"),
            xdg_config_home: self.base.join("xdg-config"),
            xdg_data_home: self.base.join("xdg-data"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
        }
    }
    fn installation(&self, configs: Vec<PathBuf>) -> AmigaProfile {
        AmigaProfile {
            profile_id: "Amiberry:test".into(),
            emulator: AmigaEmulatorKind::Amiberry,
            installation_type: AmigaInstallationType::Explicit,
            scope: crate::patch_manager::AmigaProfileScope::User,
            configuration_root: self.base.join("amiberry"),
            global_config_path: None,
            profile_paths: configs,
            executable_candidates: vec![AmigaExecutable {
                path: self.exe.clone(),
                kind: crate::patch_manager::AmigaEmulatorKind::Amiberry,
                installation_type: AmigaInstallationType::Explicit,
                version: None,
            }],
            eligible: true,
            warnings: Vec::new(),
        }
    }
}

fn identity() -> AmigaAdfLaunchIdentity {
    AmigaAdfLaunchIdentity {
        game_key: "adf-sha1:00".into(),
        source_id: "tosec-amiga".into(),
        source_revision: "2026-10-01".into(),
        catalogue_sha256: "0".repeat(64),
        entry_name: "Speedball (1988)(Image Works)(Disk 1 of 1)".into(),
        matched_algorithm: "SHA-1".into(),
        matched_value: "00".into(),
        standalone: crate::dat::amiga_adf_identity::StandaloneEvidence::TosecSingleMedium,
    }
}

#[test]
fn a_plain_profile_is_reviewed_and_the_scratch_config_names_no_media() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let reviewed = lab.review(&profile).expect("reviewable");
    assert_eq!(reviewed.request.machine_model, "A500");
    assert_eq!(reviewed.request.selected_content, lab.adf);
    assert_eq!(reviewed.request.identity_evidence, "adf-sha1:00");
    assert_eq!(reviewed.machine.floppy_mounts, vec![lab.adf.clone()]);
    assert!(!reviewed.profile_names_disk);
    let seed = reviewed.scratch_config();
    assert!(seed.contains("chipset_compatible=A500\n"));
    assert!(seed.contains(&format!("kickstart_rom_file={}\n", lab.rom.display())));
    assert!(seed.ends_with("floppy0wp=false\n"));
    assert!(!seed.contains(&lab.adf.display().to_string()));
}

#[test]
fn a_profile_naming_this_disk_is_accepted_but_its_media_line_never_reaches_the_seed() {
    let lab = lab();
    let body = format!(
        "{}floppy0={}\nfloppy0wp=false\n",
        lab.plain(),
        lab.adf.display()
    );
    let reviewed = lab.review(&lab.profile("Speedball.uae", &body)).unwrap();
    assert!(reviewed.profile_names_disk);
    assert!(!reviewed.scratch_config().contains("floppy0="));
    // The profile's own write-protect line is not carried; the route's is
    // there exactly once.
    assert_eq!(
        reviewed
            .scratch_config()
            .lines()
            .filter(|line| line.starts_with("floppy0wp="))
            .collect::<Vec<_>>(),
        vec!["floppy0wp=false"]
    );
    assert!(
        !reviewed
            .scratch_config()
            .contains(&lab.adf.display().to_string())
    );
}

#[test]
fn a_profile_naming_other_media_is_refused() {
    let lab = lab();
    let other = lab.base.join("games/Other.adf");
    fs::write(&other, b"other").unwrap();
    for line in [
        format!("floppy0={}", other.display()),
        format!("floppy1={}", other.display()),
        format!("floppy2={}", lab.adf.display()),
    ] {
        let body = format!("{}{line}\n", lab.plain());
        assert!(
            matches!(
                lab.review(&lab.profile("x.uae", &body)),
                Err(AmiberryAdfRefusal::OtherMedia(_))
            ),
            "{line}"
        );
    }
    for line in [
        "hardfile2=rw,DH0:/games/hd.hdf,32,1,2,512,0,,uae0".to_string(),
        "cdimage0=/games/disc.iso".to_string(),
        "filesystem2=rw,DH0:Work:/home,0".to_string(),
        "config_include=/home/other.uae".to_string(),
        "statefile=/home/state.uss".to_string(),
        "kickstart_ext_rom_file=/roms/ext.rom".to_string(),
    ] {
        let body = format!("{}{line}\n", lab.plain());
        assert!(
            matches!(
                lab.review(&lab.profile("x.uae", &body)),
                Err(AmiberryAdfRefusal::Profile(_))
            ),
            "{line}"
        );
    }
}

#[test]
fn missing_kickstart_and_wrong_machines_are_typed_refusals() {
    let lab = lab();
    let none = lab.profile("none.uae", "chipset_compatible=A500\n");
    assert_eq!(
        lab.review(&none),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::NotConfigured
        ))
    );
    let missing = lab.profile(
        "missing.uae",
        &format!(
            "chipset_compatible=A500\nkickstart_rom_file={}\n",
            lab.base.join("absent.rom").display()
        ),
    );
    assert_eq!(
        lab.review(&missing),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::Missing
        ))
    );
    let cd32 = lab.profile(
        "cd32.uae",
        &format!(
            "chipset_compatible=CD32\nkickstart_rom_file={}\n",
            lab.rom.display()
        ),
    );
    assert_eq!(
        lab.review(&cd32),
        Err(AmiberryAdfRefusal::WrongMachine("CD32".into()))
    );
    let implicit = lab.profile(
        "implicit.uae",
        &format!("kickstart_rom_file={}\n", lab.rom.display()),
    );
    assert!(matches!(
        lab.review(&implicit),
        Err(AmiberryAdfRefusal::Profile(_))
    ));
}

#[test]
fn only_adf_media_and_a_safe_executable_are_reviewed() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let dms = lab.base.join("games/Speedball.dms");
    fs::write(&dms, b"dms").unwrap();
    assert_eq!(
        review_amiberry_adf_profile(&lab.exe, &profile, &dms, &identity()),
        Err(AmiberryAdfRefusal::NotAdf)
    );
    fs::set_permissions(&lab.exe, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        lab.review(&profile),
        Err(AmiberryAdfRefusal::Profile(_))
    ));
}

#[test]
fn selection_prefers_the_profile_naming_the_disk_and_never_guesses() {
    let lab = lab();
    let plain = lab.profile("A500.uae", &lab.plain());
    let only = select_amiberry_adf_profile(
        &identity(),
        &lab.adf,
        &lab.installation(vec![plain.clone()]),
        &lab.roots(),
    );
    assert_eq!(only.unwrap().request.profile, plain);

    let second = lab.profile("A1200.uae", &lab.plain().replace("A500", "A1200"));
    assert!(matches!(
        select_amiberry_adf_profile(
            &identity(),
            &lab.adf,
            &lab.installation(vec![plain.clone(), second.clone()]),
            &lab.roots()
        ),
        Err(AmiberryAdfRefusal::Profile(_))
    ));

    let naming = lab.profile(
        "Speedball.uae",
        &format!("{}floppy0={}\n", lab.plain(), lab.adf.display()),
    );
    let chosen = select_amiberry_adf_profile(
        &identity(),
        &lab.adf,
        &lab.installation(vec![plain, second, naming.clone()]),
        &lab.roots(),
    )
    .unwrap();
    assert_eq!(chosen.request.profile, naming);
}

/// What a stock Amiberry 8.5 leaves after Configurations > Save and Quit
/// (measured 2026-12-05): its settings file `amiberry.conf` in the settings
/// folder and the saved profile, which carries Amiberry's debugger port.
#[test]
fn a_profile_saved_from_amiberrys_own_window_is_chosen_beside_its_settings_file() {
    let lab = lab();
    let settings = lab.base.join("amiberry/amiberry.conf");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "Quickstart=1\nread_config_descriptions=yes\n").unwrap();
    let saved = lab.profile("MyA500.uae", &format!("{}gdb_port=2345\n", lab.plain()));

    let mut installation = lab.installation(vec![saved.clone()]);
    installation.global_config_path = Some(settings.clone());
    let chosen =
        select_amiberry_adf_profile(&identity(), &lab.adf, &installation, &lab.roots()).unwrap();
    assert_eq!(chosen.request.profile, saved);

    // The settings file alone is no profile, and is not refused as one.
    let mut none = lab.installation(Vec::new());
    none.global_config_path = Some(settings);
    let refusal =
        select_amiberry_adf_profile(&identity(), &lab.adf, &none, &lab.roots()).unwrap_err();
    assert!(
        refusal
            .reason()
            .starts_with("No Amiberry .uae profile was found"),
        "{}",
        refusal.reason()
    );
}

/// Amiberry 8.5 saves a profile from its own window with the Kickstart
/// named by file name alone, looked up in `~/Amiberry/ROMs` (measured
/// 2026-12-05: `kickstart_rom_file=kick34005.A500`). #753 acceptance at
/// 151ae17a refused it as "needs an absolute literal path".
#[test]
fn a_saved_profile_naming_its_kickstart_by_file_name_finds_it_in_amiberrys_roms_folder() {
    let lab = lab();
    let amiberry = lab.base.join("home/Amiberry");
    let roms = amiberry.join("ROMs");
    fs::create_dir_all(&roms).unwrap();
    fs::copy(&lab.rom, roms.join("kick34005.A500")).unwrap();
    let saved = amiberry.join("Configurations/MyA500.uae");
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    let body = "config_description=\nchipset_compatible=A500\nkickstart_rom_file=kick34005.A500\ngdb_port=2345\n";
    fs::write(&saved, body).unwrap();

    let reviewed = lab.review(&saved).unwrap();
    let rom = roms.join("kick34005.A500");
    assert_eq!(
        reviewed.machine.kickstart_path.as_deref(),
        Some(rom.as_path())
    );
    let config = reviewed.scratch_config();
    assert!(
        config.contains(&format!("kickstart_rom_file={}\n", rom.display())),
        "{config}"
    );
    assert!(
        !config.contains("kickstart_rom_file=kick34005.A500"),
        "{config}"
    );

    // A missing ROM is a Kickstart step, as for an absolute path.
    fs::remove_file(&rom).unwrap();
    assert!(matches!(
        lab.review(&saved),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::Missing
        ))
    ));

    // Outside Amiberry's Configurations folder, and for anything but a
    // plain file name, an absolute path is still required.
    let elsewhere = lab.profile("Other.uae", body);
    for (profile, value) in [
        (&elsewhere, "kick34005.A500"),
        (&saved, "../ROMs/kick34005.A500"),
        (&saved, "~/kick34005.A500"),
        (&saved, "$HOME/kick34005.A500"),
    ] {
        fs::write(
            profile,
            format!("chipset_compatible=A500\nkickstart_rom_file={value}\n"),
        )
        .unwrap();
        let refusal = lab.review(profile).unwrap_err();
        assert!(
            refusal.reason().contains("absolute literal path"),
            "{value}: {}",
            refusal.reason()
        );
    }
}

/// #773 review follow-up: a bare Kickstart name in a saved profile never
/// leaves Amiberry's ROMs folder or binds anything but a plain file there:
/// a symlink in ROMs/ is not followed, a bare ".." is not a file name, and a
/// name with a tab in it is refused, each even when the target exists.
#[test]
fn a_saved_profiles_kickstart_name_cannot_leave_the_roms_folder() {
    let lab = lab();
    let amiberry = lab.base.join("home/Amiberry");
    let roms = amiberry.join("ROMs");
    fs::create_dir_all(&roms).unwrap();
    let saved = amiberry.join("Configurations/MyA500.uae");
    fs::create_dir_all(saved.parent().unwrap()).unwrap();
    let review = |value: &str| {
        fs::write(
            &saved,
            format!("chipset_compatible=A500\nkickstart_rom_file={value}\n"),
        )
        .unwrap();
        lab.review(&saved)
    };

    std::os::unix::fs::symlink(&lab.rom, roms.join("linked.A500")).unwrap();
    let linked = review("linked.A500");
    assert!(linked.is_err(), "a symlink in ROMs/ was followed");

    let parent = review("..").unwrap_err();
    assert!(
        parent.reason().contains("absolute literal path"),
        "{}",
        parent.reason()
    );

    fs::copy(&lab.rom, roms.join("kick\t34005.A500")).unwrap();
    let tab = review("kick\t34005.A500");
    assert!(tab.is_err(), "a name with a tab was bound");

    // The same folder still binds a plain name (the refusals above are
    // about the names, not the folder).
    fs::copy(&lab.rom, roms.join("kick34005.A500")).unwrap();
    assert!(review("kick34005.A500").is_ok());
}

#[test]
fn a_kickstart_step_is_reported_when_no_profile_can_run() {
    let lab = lab();
    let profile = lab.profile("A500.uae", "chipset_compatible=A500\n");
    assert_eq!(
        select_amiberry_adf_profile(
            &identity(),
            &lab.adf,
            &lab.installation(vec![profile]),
            &lab.roots()
        ),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::NotConfigured
        ))
    );
}

/// Profiles saved by Amiberry 8.5.0 itself (`tests/fixtures/amiberry/`).
const REAL_PROFILES: [(&str, &str); 2] = [
    (
        "A500",
        include_str!("../../tests/fixtures/amiberry/A500.uae"),
    ),
    (
        "A1200",
        include_str!("../../tests/fixtures/amiberry/A1200.uae"),
    ),
];

/// `saved` with `key=value` replacing that key's line, or appended.
fn with_setting(saved: &str, key: &str, value: &str) -> String {
    let prefix = format!("{key}=");
    let mut found = false;
    let mut text: String = saved
        .lines()
        .map(|line| {
            if line.starts_with(&prefix) {
                found = true;
                format!("{key}={value}\n")
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    if !found {
        text.push_str(&format!("{key}={value}\n"));
    }
    text
}

#[test]
fn profiles_saved_by_amiberry_itself_are_accepted_and_only_safe_settings_are_carried() {
    let lab = lab();
    for (model, saved) in REAL_PROFILES {
        // As saved, the profile has no Kickstart: every other line passes.
        assert!(matches!(
            lab.review(&lab.profile("saved.uae", saved)),
            Err(AmiberryAdfRefusal::KickstartNotReady(
                AmigaKickstartState::NotConfigured
            ))
        ));
        let body = with_setting(saved, "kickstart_rom_file", &lab.rom.display().to_string());
        let reviewed = lab
            .review(&lab.profile(&format!("{model}.uae"), &body))
            .unwrap_or_else(|refusal| panic!("{model}: {refusal:?}"));
        assert_eq!(reviewed.request.machine_model, model);
        let seed = reviewed.scratch_config();
        assert!(seed.contains(&format!("chipset_compatible={model}\n")));
        assert!(seed.ends_with("floppy0wp=false\n"));
        for dropped in [
            "/home/user",
            "amiberry.rom_path",
            "amiberry.soundcard",
            "joyportname0",
            "use_gui",
            "bsdsocket_emu",
            "whdload_",
            "cart_file",
            "floppy1=",
            "gfx_api",
        ] {
            assert!(!seed.contains(dropped), "{model} carried {dropped}");
        }
        for line in seed.lines() {
            let (key, value) = line.split_once('=').unwrap();
            assert!(
                key == "floppy0wp"
                    || matches!(
                        keys::classify(key),
                        Some(
                            KeyClass::Machine
                                | KeyClass::Carry
                                | KeyClass::Kickstart
                                | KeyClass::RomBoard
                        )
                    ),
                "{model} carried {key}"
            );
            assert!(key == "kickstart_rom_file" || plain_value(value), "{line}");
        }
        // The same profile naming this disk in floppy0 is accepted too.
        let named = with_setting(&body, "floppy0", &lab.adf.display().to_string());
        let reviewed = lab.review(&lab.profile("named.uae", &named)).unwrap();
        assert!(reviewed.profile_names_disk);
    }
    let a1200 = with_setting(
        REAL_PROFILES[1].1,
        "kickstart_rom_file",
        &lab.rom.display().to_string(),
    );
    let seed = lab
        .review(&lab.profile("A1200.uae", &a1200))
        .unwrap()
        .scratch_config();
    for carried in [
        "chipset=aga\n",
        "cpu_model=68020\n",
        "chipmem_size=4\n",
        "ide=a600/a1200\n",
        "ide_mb_rom_file=:ENABLED\n",
        "sound_output=exact\n",
        "joyport0=mouse\n",
    ] {
        assert!(seed.contains(carried), "missing {carried}");
    }
}

#[test]
fn saved_profiles_that_attach_media_or_unchecked_values_are_still_refused() {
    let lab = lab();
    let other = lab.base.join("games/Other.adf");
    fs::write(&other, b"other").unwrap();
    let other = other.display().to_string();
    for (_, saved) in REAL_PROFILES {
        let body = with_setting(saved, "kickstart_rom_file", &lab.rom.display().to_string());
        for (key, value) in [
            ("floppy0", other.as_str()),
            ("floppy1", other.as_str()),
            ("cart_file", other.as_str()),
            ("flash_file", other.as_str()),
            ("rtc_file", other.as_str()),
            ("whdload_filename", other.as_str()),
            ("whdload_slave", "Game.slave"),
            ("config_hardware_path", other.as_str()),
            ("ide_mb_rom_file", other.as_str()),
            ("ghostscript_parameters", "-sDEVICE=x"),
        ] {
            let refused = lab.review(&lab.profile("x.uae", &with_setting(&body, key, value)));
            assert!(
                matches!(refused, Err(AmiberryAdfRefusal::OtherMedia(_))),
                "{key}: {refused:?}"
            );
        }
        for (key, value) in [
            ("hardfile2", "rw,DH0:x.hdf,32,1,2,512,0,,uae"),
            ("cdimage0", other.as_str()),
            ("filesystem2", "rw,DH1:Work:/home"),
            ("statefile", other.as_str()),
            ("lua", other.as_str()),
            ("kickstart_ext_rom_file", other.as_str()),
            ("cpu_model", other.as_str()),
            ("gfx_width", "../720"),
            ("joyport1", "~/device"),
        ] {
            let refused = lab.review(&lab.profile("x.uae", &with_setting(&body, key, value)));
            assert!(
                matches!(refused, Err(AmiberryAdfRefusal::Profile(_))),
                "{key}: {refused:?}"
            );
        }
    }
}

#[test]
fn saved_display_choices_replace_the_profiles_own_display_settings() {
    use crate::launch::amiga_display::{AmigaBorders, AmigaDisplaySettings, AmigaScaling};
    let lab = lab();
    let body = format!(
        "{}gfx_fullscreen_amiga=false\namiberry.scaling_method=1\ngfx_overscanmode=extreme\n",
        lab.plain()
    );
    let reviewed = lab.review(&lab.profile("A500.uae", &body)).unwrap();
    // No choice saved: the profile's own display settings are kept.
    let own = reviewed.scratch_config();
    assert_eq!(
        own,
        reviewed.scratch_config_with(&AmigaDisplaySettings::default())
    );
    assert!(own.contains("gfx_fullscreen_amiga=false\n"));
    assert!(own.contains("amiberry.scaling_method=1\n"));
    let display = AmigaDisplaySettings {
        aspect_correction: Some(true),
        scaling: Some(AmigaScaling::Sharp),
        borders: Some(AmigaBorders::Cropped),
        fullscreen: Some(true),
    };
    let config = reviewed.scratch_config_with(&display);
    for line in [
        "amiberry.gfx_correct_aspect=1",
        "amiberry.scaling_method=0",
        "amiberry.gfx_auto_crop=true",
        "gfx_fullscreen_amiga=fullwindow",
        // Not part of the choice: the profile's value stays.
        "gfx_overscanmode=extreme",
        "chipset_compatible=A500",
    ] {
        assert_eq!(config.lines().filter(|l| *l == line).count(), 1, "{line}");
    }
    assert!(!config.contains("gfx_fullscreen_amiga=false"));
    assert!(!config.contains("amiberry.scaling_method=1"));
    assert!(config.ends_with("floppy0wp=false\n"));
    // A display choice never brings media or a path in.
    assert!(!config.contains(&lab.adf.display().to_string()));
}

#[test]
fn the_launched_copy_must_hash_to_the_catalogue_value() {
    let hex = |digest: &[u8]| -> String { digest.iter().map(|b| format!("{b:02x}")).collect() };
    let bytes = b"DOS\0 a disk";
    let sha1 = hex(&<sha1::Sha1 as sha1::Digest>::digest(bytes));
    assert!(dat_digest_matches(bytes, "SHA-1", &sha1));
    assert!(dat_digest_matches(bytes, "sha1", &sha1.to_uppercase()));
    let md5 = hex(&<md5::Md5 as md5::Digest>::digest(bytes));
    assert!(dat_digest_matches(bytes, "MD5", &md5));
    let sha256 = hex(&Sha256::digest(bytes));
    assert!(dat_digest_matches(bytes, "SHA-256", &sha256));
    assert!(!dat_digest_matches(b"DOS\0 a dish", "SHA-1", &sha1));
    assert!(!dat_digest_matches(bytes, "CRC32", "00000000"));
    assert!(!dat_digest_matches(bytes, "SHA-1", " "));
}

/// Amiberry's Flatpak in the lab: the Flatpak's own settings folder (with
/// `profiles`), optionally the application itself under the person's or the
/// system's Flatpak folder, and optionally a stand-in `flatpak` program.
/// The `flatpak` program and system-wide Flatpaks are looked for only in the
/// lab (for this test's thread).
struct FlatpakLab {
    lab: Lab,
    roots: AmigaProfileDiscoveryRoots,
    system_data: PathBuf,
    bin: PathBuf,
}

fn flatpak_lab() -> FlatpakLab {
    let lab = lab();
    let roots = lab.roots();
    let system_data = lab.base.join("system-data");
    let bin = lab.base.join("flatpak-bin");
    fs::create_dir_all(&bin).unwrap();
    TEST_FLATPAK_HOST.with(|host| {
        *host.borrow_mut() = Some((vec![bin.clone()], system_data.clone()));
    });
    FlatpakLab {
        lab,
        roots,
        system_data,
        bin,
    }
}

impl FlatpakLab {
    fn config_root(&self) -> PathBuf {
        self.roots
            .home
            .join(".var/app")
            .join(AMIBERRY_FLATPAK_APP_ID)
            .join("config/amiberry")
    }
    fn profile(&self, name: &str, body: &str) -> PathBuf {
        let path = self.config_root().join("configs").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }
    /// The Flatpak's settings folder as discovery reports it.
    fn installation(&self, configs: Vec<PathBuf>) -> AmigaProfile {
        let mut profile = self.lab.installation(configs);
        profile.installation_type = AmigaInstallationType::FlatpakUser;
        profile.configuration_root = self.config_root();
        // A native Amiberry on PATH is listed for every Amiberry settings
        // folder; the Flatpak's folder never uses it.
        profile
    }
    /// Installs build `build` under `data` as Flatpak lays it out.
    fn deploy(&self, data: &Path, build: &str) {
        let app = data.join("flatpak/app").join(AMIBERRY_FLATPAK_APP_ID);
        let builds = app.join("x86_64/stable");
        fs::create_dir_all(builds.join(build)).unwrap();
        fs::write(builds.join(build).join("metadata"), "[Application]\n").unwrap();
        let _ = fs::remove_file(app.join("current"));
        std::os::unix::fs::symlink("x86_64/stable", app.join("current")).unwrap();
        let _ = fs::remove_file(builds.join("active"));
        std::os::unix::fs::symlink(build, builds.join("active")).unwrap();
    }
    fn flatpak_program(&self) -> PathBuf {
        let path = self.bin.join("flatpak");
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
    fn select(
        &self,
        configs: Vec<PathBuf>,
    ) -> Result<ReviewedAmiberryAdfProfile, AmiberryAdfRefusal> {
        select_amiberry_adf_profile(
            &identity(),
            &self.lab.adf,
            &self.installation(configs),
            &self.roots,
        )
    }
}

/// Owner instruction 19 (2026-12-05): an Amiberry installed only as a
/// Flatpak is a program this route starts. The profile in the Flatpak's own
/// settings folder is reviewed like any other, and the launch is bound to
/// the `flatpak` program, the application id, the person's Flatpak folder
/// and the installed build.
#[test]
fn a_flatpak_installation_is_reviewed_and_bound_to_its_program_and_build() {
    let f = flatpak_lab();
    let profile = f.profile("A500.uae", &f.lab.plain());
    f.deploy(&f.roots.xdg_data_home, "build-1");
    let flatpak = f.flatpak_program();
    assert!(amiberry_adf_program_present(
        &f.installation(vec![profile.clone()]),
        &f.roots
    ));
    let reviewed = f.select(vec![profile.clone()]).expect("reviewable");
    assert_eq!(reviewed.request.executable, flatpak);
    assert_eq!(reviewed.request.profile, profile);
    assert_eq!(
        reviewed.program,
        AmiberryProgram {
            executable: flatpak,
            installation: LaunchInstallation::Flatpak {
                app_id: AMIBERRY_FLATPAK_APP_ID.into()
            },
            flatpak_user_dir: Some(f.roots.xdg_data_home.join("flatpak")),
            flatpak_build: Some("build-1".into()),
        }
    );
    // The native executable the lab also has is never used for the
    // Flatpak's settings folder.
    assert_ne!(reviewed.request.executable, f.lab.exe);
}

/// The copy chosen in Emulator Setup decides: a chosen Flatpak is started
/// with its own settings folder, and a chosen native Amiberry is never
/// replaced by the Flatpak beside it.
#[test]
fn the_chosen_amiberry_decides_between_the_flatpak_and_a_native_copy() {
    use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
    let _guard = test_guard();
    let f = flatpak_lab();
    let profile = f.profile("A500.uae", &f.lab.plain());
    f.deploy(&f.roots.xdg_data_home, "build-1");
    f.flatpak_program();
    set_in_memory_for_test(
        "Amiberry",
        Some(Choice::Flatpak {
            app_id: AMIBERRY_FLATPAK_APP_ID.into(),
        }),
    );
    let flatpak_present =
        amiberry_adf_program_present(&f.installation(vec![profile.clone()]), &f.roots);
    let flatpak_chosen = f.select(vec![profile.clone()]);
    set_in_memory_for_test(
        "Amiberry",
        Some(Choice::Path {
            path: f.lab.exe.clone(),
        }),
    );
    let native_present =
        amiberry_adf_program_present(&f.installation(vec![profile.clone()]), &f.roots);
    let native_chosen = f.select(vec![profile]);
    set_in_memory_for_test("Amiberry", None);
    assert!(flatpak_present);
    let reviewed = flatpak_chosen.expect("the chosen Flatpak is started");
    assert_eq!(
        reviewed.program.installation,
        LaunchInstallation::Flatpak {
            app_id: AMIBERRY_FLATPAK_APP_ID.into()
        }
    );
    assert_eq!(
        reviewed.program.flatpak_user_dir,
        Some(f.roots.xdg_data_home.join("flatpak"))
    );
    assert!(!native_present);
    let refusal = native_chosen.unwrap_err();
    assert!(
        refusal
            .reason()
            .contains("You chose another copy of Amiberry"),
        "{}",
        refusal.reason()
    );
}

/// A system-wide Flatpak needs no folder named to `flatpak`; a person's own
/// installation is preferred when both exist, as `flatpak run` prefers it.
#[test]
fn a_system_wide_flatpak_is_started_without_naming_a_user_folder() {
    let f = flatpak_lab();
    let profile = f.profile("A500.uae", &f.lab.plain());
    f.deploy(&f.system_data, "system-build");
    f.flatpak_program();
    let reviewed = f.select(vec![profile.clone()]).expect("reviewable");
    assert_eq!(reviewed.program.flatpak_user_dir, None);
    assert_eq!(reviewed.program.flatpak_build, Some("system-build".into()));

    f.deploy(&f.roots.xdg_data_home, "own-build");
    let reviewed = f.select(vec![profile]).expect("reviewable");
    assert_eq!(
        reviewed.program.flatpak_user_dir,
        Some(f.roots.xdg_data_home.join("flatpak"))
    );
    assert_eq!(reviewed.program.flatpak_build, Some("own-build".into()));
}

/// What is missing is said in plain words: the Flatpak itself, the
/// `flatpak` program, a profile, or the Kickstart.
#[test]
fn a_flatpak_installation_that_cannot_start_says_what_is_missing() {
    let f = flatpak_lab();
    let profile = f.profile("A500.uae", &f.lab.plain());
    // The settings folder alone (Amiberry's Flatpak was removed).
    assert!(!amiberry_adf_program_present(
        &f.installation(vec![profile.clone()]),
        &f.roots
    ));
    let refusal = f.select(vec![profile.clone()]).unwrap_err();
    assert!(
        refusal
            .reason()
            .contains("the Amiberry Flatpak is not installed"),
        "{}",
        refusal.reason()
    );

    // Installed, but there is no `flatpak` program to start it with.
    f.deploy(&f.roots.xdg_data_home, "build-1");
    assert!(amiberry_adf_program_present(
        &f.installation(vec![profile.clone()]),
        &f.roots
    ));
    let refusal = f.select(vec![profile.clone()]).unwrap_err();
    assert!(
        refusal
            .reason()
            .contains("the flatpak program itself was not found"),
        "{}",
        refusal.reason()
    );

    // Startable, with no profile saved yet.
    f.flatpak_program();
    let refusal = f.select(Vec::new()).unwrap_err();
    assert!(
        refusal.reason().contains("No Amiberry .uae profile"),
        "{}",
        refusal.reason()
    );

    // A profile without a Kickstart is the Kickstart step, not a failure.
    let bare = f.profile("bare.uae", "chipset_compatible=A500\n");
    assert_eq!(
        f.select(vec![bare]),
        Err(AmiberryAdfRefusal::KickstartNotReady(
            AmigaKickstartState::NotConfigured
        ))
    );
    let refusal = AmiberryAdfRefusal::KickstartNotReady(AmigaKickstartState::NotConfigured);
    assert!(refusal.reason().contains("no usable Kickstart ROM"));
    assert!(f.select(vec![profile]).is_ok());
}

/// A native installation is unchanged: its arguments are not wrapped, it is
/// given no Flatpak folder, and it still needs an executable to be listed.
#[test]
fn a_native_installation_is_still_started_directly() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let installation = lab.installation(vec![profile]);
    assert!(amiberry_adf_program_present(&installation, &lab.roots()));
    let reviewed =
        select_amiberry_adf_profile(&identity(), &lab.adf, &installation, &lab.roots()).unwrap();
    assert_eq!(
        reviewed.program,
        AmiberryProgram {
            executable: lab.exe.clone(),
            installation: LaunchInstallation::Native,
            flatpak_user_dir: None,
            flatpak_build: None,
        }
    );
    let arguments = vec![OsString::from("-G")];
    let plan = flatpak_visibility(Path::new("/w/config/amiberry.uae"), None, None, &lab.adf);
    assert_eq!(
        reviewed
            .program
            .installation
            .wrap_arguments(&plan, arguments.clone()),
        Ok(arguments)
    );
    let mut bare = installation;
    bare.executable_candidates.clear();
    assert!(!amiberry_adf_program_present(&bare, &lab.roots()));
}

/// Exactly what the measured session needed (2026-12-05, Amiberry 8.5.0
/// Flatpak with its own host access removed): the scratch configuration and
/// the Kickstart read-only, the kept disk's real file read-write, and the
/// folder of the private link read-only. Nothing else, and a path Flatpak
/// would misread is refused, not passed on.
#[test]
fn a_flatpak_is_shown_only_the_four_things_the_session_needs() {
    let config = Path::new("/run/user/1000/emuwiz/launch/t1/config/amiberry.uae");
    let kickstart = Path::new("/home/person/Amiga/kick31.rom");
    let kept = Path::new("/home/person/.local/share/emuwiz/game-working/0123/Speedball.adf");
    let handed = Path::new("/home/person/.local/share/emuwiz/game-working/by-name/4567/disk.adf");
    let plan = flatpak_visibility(config, Some(kickstart), Some(kept), handed);
    let installation = LaunchInstallation::flatpak(AMIBERRY_FLATPAK_APP_ID).unwrap();
    let wrapped = installation
        .wrap_arguments(&plan, vec!["-0".into(), handed.into(), "-G".into()])
        .unwrap();
    let expected: Vec<OsString> = [
        "run",
        "--filesystem=/run/user/1000/emuwiz/launch/t1/config/amiberry.uae:ro",
        "--filesystem=/home/person/Amiga/kick31.rom:ro",
        "--filesystem=/home/person/.local/share/emuwiz/game-working/0123/Speedball.adf",
        "--filesystem=/home/person/.local/share/emuwiz/game-working/by-name/4567:ro",
        AMIBERRY_FLATPAK_APP_ID,
        "-0",
        "/home/person/.local/share/emuwiz/game-working/by-name/4567/disk.adf",
        "-G",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    assert_eq!(wrapped, expected);

    // A Kickstart whose name Flatpak would split at the colon.
    let odd = flatpak_visibility(
        config,
        Some(Path::new("/home/person/Amiga/kick:31.rom")),
        Some(kept),
        handed,
    );
    assert!(installation.wrap_arguments(&odd, Vec::new()).is_err());
}

/// Owner instruction 15 (#753): a refused game file must not read as an
/// emulator that still needs setting up. One row per refusal reason.
#[test]
fn each_refusal_says_whether_it_is_about_the_game_file_or_the_setup() {
    use crate::dat::amiga_adf_identity::AmigaAdfIdentityRefusal as Identity;
    use AmiberryAdfRefusal as R;
    for (refusal, about_file) in [
        (R::NotAdf, true),
        (R::IdentityChanged, true),
        (R::ContentMismatch, true),
        (R::NotSingleFloppy("may be one disk of a set".into()), true),
        (R::Identity(Identity::NotAdf), true),
        (R::Identity(Identity::NotAmiga), true),
        (R::Identity(Identity::FileChanged), true),
        // Not the file: the catalogue, the installation, its profile.
        (R::Identity(Identity::NoCurrentMatch), false),
        (R::Identity(Identity::CatalogueStale), false),
        (R::Database("locked".into()), false),
        (R::ProfileNotFound, false),
        (R::Profile("outside the reviewed subset".into()), false),
        (R::OtherMedia("names another disk".into()), false),
        (R::WrongMachine("CD32".into()), false),
        (R::Changed, false),
        (R::Preflight("refused".into()), false),
        (R::Sandbox("no bwrap".into()), false),
    ] {
        assert_eq!(refusal.is_about_the_game_file(), about_file, "{refusal:?}");
    }
}

/// Moves the lab's disk to `store/` and returns the library row that reaches
/// it through a followed folder link (`library/Amiga` -> `store`).
fn behind_a_folder_link(lab: &Lab) -> (PathBuf, PathBuf) {
    let store = lab.base.join("store");
    fs::create_dir_all(&store).unwrap();
    let real = store.join("Speedball.adf");
    fs::rename(&lab.adf, &real).unwrap();
    fs::create_dir_all(lab.base.join("library")).unwrap();
    std::os::unix::fs::symlink(&store, lab.base.join("library/Amiga")).unwrap();
    (lab.base.join("library/Amiga/Speedball.adf"), real)
}

fn identity_of(path: &Path) -> crate::launch::process_spawn::CapturedFileIdentity {
    crate::launch::process_spawn::CapturedFileIdentity::capture(&fs::metadata(path).unwrap())
}

/// Defect 1 at 9c0916a4 (verified route): a disk below a folder link is bound
/// at its real file, and the row stays the disk's path (the key of its kept
/// disk). The canonical check itself is unchanged.
#[test]
fn a_disk_below_a_folder_link_is_reviewed_with_the_row_kept_as_its_path() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let (row, real) = behind_a_folder_link(&lab);

    let reviewed = review_amiberry_adf_profile(&lab.exe, &profile, &row, &identity()).unwrap();

    assert_eq!(reviewed.request.selected_content, row);
    assert_eq!(reviewed.machine.floppy_mounts, vec![row.clone()]);
    assert_eq!(reviewed.request.content_identity, identity_of(&real));
    // A disk whose own path is a link is still refused by the canonical check.
    let link = lab.base.join("store/link.adf");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(review_amiberry_adf_profile(&lab.exe, &profile, &link, &identity()).is_err());
}

/// Defect 1, "Try anyway" route: the same binding for an unverified key.
#[test]
fn a_disk_below_a_folder_link_is_reviewed_for_try_anyway() {
    let lab = lab();
    let profile = lab.profile("A500.uae", &lab.plain());
    let (row, real) = behind_a_folder_link(&lab);
    let program = AmiberryProgram {
        executable: lab.exe.clone(),
        installation: LaunchInstallation::Native,
        flatpak_user_dir: None,
        flatpak_build: None,
    };
    let key = unverified_adf_key(&row).unwrap().game_key;

    let reviewed = review_for_key(&program, &profile, &row, &key).unwrap();

    assert_eq!(reviewed.request.selected_content, row);
    assert_eq!(reviewed.request.identity_evidence, key);
    assert_eq!(reviewed.request.content_identity, identity_of(&real));
}

/// Defect 1, Flatpak Amiberry: selected and reviewed the same way.
#[test]
fn a_disk_below_a_folder_link_is_reviewed_for_a_flatpak_amiberry() {
    let f = flatpak_lab();
    let profile = f.profile("A500.uae", &f.lab.plain());
    f.deploy(&f.roots.xdg_data_home, "build-1");
    f.flatpak_program();
    let (row, real) = behind_a_folder_link(&f.lab);

    let reviewed =
        select_amiberry_adf_profile(&identity(), &row, &f.installation(vec![profile]), &f.roots)
            .unwrap();

    assert_eq!(reviewed.request.selected_content, row);
    assert_eq!(reviewed.request.content_identity, identity_of(&real));
    assert!(matches!(
        reviewed.program.installation,
        LaunchInstallation::Flatpak { .. }
    ));
}
