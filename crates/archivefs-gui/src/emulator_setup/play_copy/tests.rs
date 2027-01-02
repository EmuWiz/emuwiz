//! The rule every page follows, with explicit saved choices (never the
//! player's real choices file) and synthetic folders. Nothing is started.

use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;

const PCSX2_FLATPAK: &str = "net.pcsx2.PCSX2";

fn native(folder: &str, program: &str) -> Candidate<PathBuf> {
    Candidate {
        profile: PathBuf::from(folder),
        folder: PathBuf::from(folder),
        program: PathBuf::from(program),
        launch: LaunchInstallation::Native,
    }
}

fn flatpak(folder: &str, app_id: &str) -> Candidate<PathBuf> {
    Candidate {
        profile: PathBuf::from(folder),
        folder: PathBuf::from(folder),
        program: PathBuf::from("/usr/bin/flatpak"),
        launch: LaunchInstallation::Flatpak {
            app_id: app_id.into(),
        },
    }
}

/// The answer `decide` gives for one candidate.
fn exact(candidate: Candidate<PathBuf>) -> PlayCopy<PathBuf> {
    PlayCopy::Exact(
        candidate.profile,
        SameCopy {
            folder: candidate.folder,
            program: candidate.program,
            launch: candidate.launch,
            data: None,
        },
    )
}

/// A native copy and a Flatpak copy of one emulator, as every writer sees
/// them (PCSX2 cards, PPSSPP packs, RPCS3 mods and packages, Cemu packs).
fn two_copies() -> Vec<Candidate<PathBuf>> {
    vec![
        native("/home/a/.config/emu", "/usr/bin/emu"),
        flatpak("/home/a/.var/app/org.emu.Emu/config/emu", "org.emu.Emu"),
    ]
}

fn chosen(choice: Choice) -> SavedChoice {
    SavedChoice {
        chosen: Some(choice),
        ..SavedChoice::default()
    }
}

#[test]
fn with_a_saved_choice_the_chosen_copy_is_the_one_every_page_acts_on() {
    let native_choice = chosen(Choice::Path {
        path: "/usr/bin/emu".into(),
    });
    assert_eq!(
        decide(two_copies(), 0, &native_choice),
        exact(native("/home/a/.config/emu", "/usr/bin/emu"))
    );
    let flatpak_choice = chosen(Choice::Flatpak {
        app_id: "org.emu.Emu".into(),
    });
    assert_eq!(
        decide(two_copies(), 0, &flatpak_choice),
        exact(flatpak(
            "/home/a/.var/app/org.emu.Emu/config/emu",
            "org.emu.Emu"
        ))
    );
}

#[test]
fn with_two_copies_and_none_chosen_the_page_asks_and_names_no_copy() {
    let answer = decide(two_copies(), 0, &SavedChoice::default());
    assert_eq!(answer, PlayCopy::ChooseOne { copies: 2 });
    assert!(answer.exact().is_none());
    assert_eq!(
        answer.sentence("PPSSPP").as_deref(),
        Some("More than one PPSSPP is set up. Choose the one Play uses in Emulator Setup.")
    );
}

#[test]
fn unreadable_choices_are_never_read_as_nothing_chosen() {
    let saved = SavedChoice {
        unreadable: Some("/cfg/emulator_install_choice.json.unreadable".into()),
        ..SavedChoice::default()
    };
    // Even one copy is not taken: the player may have chosen another.
    let one = vec![native("/home/a/.config/emu", "/usr/bin/emu")];
    let answer = decide(one, 0, &saved);
    assert_eq!(
        answer,
        PlayCopy::ChoicesUnreadable {
            kept_copy: "/cfg/emulator_install_choice.json.unreadable".into()
        }
    );
    assert_eq!(
        answer.sentence("RPCS3").as_deref(),
        Some(
            "EmuWiz could not read your saved emulator choices (a copy is kept at /cfg/emulator_install_choice.json.unreadable), so it will not guess which RPCS3 to use. Open Emulator Setup."
        )
    );
}

#[test]
fn a_chosen_copy_that_is_gone_is_refused_and_no_other_copy_is_guessed() {
    let saved = SavedChoice {
        chosen: Some(Choice::Path {
            path: "/media/usb/emu/emu".into(),
        }),
        problem: Some(ChosenCopyProblem::PlaceUnavailable {
            folder: "/media/usb/emu".into(),
        }),
        ..SavedChoice::default()
    };
    let answer = decide(two_copies(), 0, &saved);
    assert_eq!(
        answer.sentence("Cemu").as_deref(),
        Some(
            "The Cemu you chose can't be used: it is in /media/usb/emu, which isn't available. Open Emulator Setup to choose again."
        )
    );
    let gone = SavedChoice {
        problem: Some(ChosenCopyProblem::Gone),
        ..saved
    };
    assert_eq!(
        decide(two_copies(), 0, &gone),
        PlayCopy::ChosenUnusable {
            reason: "it can't be found".into()
        }
    );
}

#[test]
fn nothing_startable_and_nothing_chosen_is_not_found() {
    assert_eq!(
        decide::<PathBuf>(Vec::new(), 0, &SavedChoice::default()),
        PlayCopy::NotFound
    );
}

/// Two programs that both start one settings folder, nothing chosen: Play
/// would have to ask which, so the page asks too (never "not found").
#[test]
fn one_settings_folder_two_programs_and_none_chosen_asks_which() {
    let answer = decide::<PathBuf>(Vec::new(), 1, &SavedChoice::default());
    assert_eq!(answer, PlayCopy::ChooseOne { copies: 2 });
    // Beside another copy that does bind, still asked, never that copy.
    let answer = decide(
        vec![native("/home/a/.config/emu", "/usr/bin/emu")],
        1,
        &SavedChoice::default(),
    );
    assert_eq!(answer, PlayCopy::ChooseOne { copies: 2 });
}

/// Writers that plan from a profile picked on their own page (PCSX2 and
/// PPSSPP cheats) write only when that profile's folder is Play's.
#[test]
fn a_picked_profile_is_written_only_when_it_is_the_copy_play_uses() {
    let play = exact(native("/n/PCSX2", "/n/pcsx2-qt"));
    assert_eq!(
        writes_into_play_copy("PCSX2", Path::new("/n/PCSX2"), &play),
        Ok(())
    );
    let refused = writes_into_play_copy("PCSX2", Path::new("/f/PCSX2"), &play).unwrap_err();
    assert!(refused.contains("/n/PCSX2"), "{refused}");
    assert!(refused.contains("nothing was changed"), "{refused}");
    let undecided: PlayCopy<PathBuf> = PlayCopy::ChooseOne { copies: 2 };
    assert_eq!(
        writes_into_play_copy("PCSX2", Path::new("/n/PCSX2"), &undecided).err(),
        undecided.sentence("PCSX2")
    );
    let none: PlayCopy<PathBuf> = PlayCopy::NotFound;
    assert!(writes_into_play_copy("PCSX2", Path::new("/n/PCSX2"), &none).is_err());
}

#[test]
fn a_write_is_refused_when_the_copy_play_uses_changed_since_the_plan() {
    let same = exact(native("/home/a/.config/emu", "/usr/bin/emu"));
    let planned = same.same_copy().cloned().unwrap();
    assert_eq!(still_the_copy("PCSX2", &planned, &same), Ok(()));
    let refused = Err(
        "The PCSX2 Play uses changed since this page was opened. Nothing was changed. Look again."
            .to_string(),
    );
    let other = exact(flatpak(
        "/home/a/.var/app/org.emu.Emu/config/emu",
        "org.emu.Emu",
    ));
    assert_eq!(still_the_copy("PCSX2", &planned, &other), refused);
    // The same settings folder started by another program is another copy.
    let other_program = exact(native("/home/a/.config/emu", "/opt/emu/emu"));
    assert_eq!(still_the_copy("PCSX2", &planned, &other_program), refused);
    // And so is the same program keeping its data somewhere else.
    let moved_data = PlayCopy::Exact(
        PathBuf::from("/home/a/.config/emu"),
        SameCopy {
            data: Some("/games/dev_hdd0".into()),
            ..planned.clone()
        },
    );
    assert_eq!(still_the_copy("PCSX2", &planned, &moved_data), refused);
    for now in [
        PlayCopy::<PathBuf>::ChooseOne { copies: 2 },
        PlayCopy::NotFound,
        PlayCopy::ChosenUnusable {
            reason: "it can't be found".into(),
        },
    ] {
        assert_eq!(still_the_copy("PCSX2", &planned, &now), refused);
    }
}

fn program(path: PathBuf) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A native PCSX2 on a private PATH and the user Flatpak, each with its own
/// settings folder, all inside a temporary folder.
#[test]
fn pcsx2_native_beside_its_flatpak_follows_the_saved_choice_with_play_s_binding() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let native_program = program(bin.join("pcsx2-qt"));
    program(bin.join("flatpak"));
    let roots = Pcsx2ProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("config"),
        xdg_data_home: root.join("data"),
        documents_home: root.join("home/Documents"),
        flatpak_system_root: root.join("system-flatpak/flatpak"),
        appimage_directory: None,
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        path_override: Some(vec![bin]),
    };
    let native_settings = roots.xdg_config_home.join("PCSX2");
    let flatpak_settings = roots
        .home
        .join(".var/app")
        .join(PCSX2_FLATPAK)
        .join("config/PCSX2");
    for folder in [&native_settings, &flatpak_settings] {
        fs::create_dir_all(folder.join("inis")).unwrap();
    }
    let metadata = roots
        .xdg_data_home
        .join("flatpak/app")
        .join(PCSX2_FLATPAK)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(metadata, b"[Application]\n").unwrap();

    // The finders are told to ignore the real choices file; the choice is
    // the explicit one passed in.
    let answer = |saved: SavedChoice| {
        emulator_install_choice::without_choice(|| pcsx2_play_copy(&roots, &saved))
            .map(|profile| profile.configuration_path)
    };
    let native = answer(chosen(Choice::Path {
        path: native_program.clone(),
    }));
    assert_eq!(native.exact(), Some(&native_settings));
    // What makes it that copy: its folder and the program Play starts.
    let native_copy = native.same_copy().unwrap();
    assert_eq!(native_copy.folder, native_settings);
    assert_eq!(native_copy.program, native_program);
    assert_eq!(
        answer(chosen(Choice::Flatpak {
            app_id: PCSX2_FLATPAK.into()
        }))
        .exact(),
        Some(&flatpak_settings)
    );
    assert_eq!(
        answer(SavedChoice::default()),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let gone = SavedChoice {
        chosen: Some(Choice::Path {
            path: root.join("removed/pcsx2-qt"),
        }),
        problem: Some(ChosenCopyProblem::Gone),
        ..SavedChoice::default()
    };
    assert!(matches!(answer(gone), PlayCopy::ChosenUnusable { .. }));
}

/// The owner's machine: the xemu Flatpak is the saved choice, beside another
/// xemu. Every copy used to be labelled an ordinary program, so the choice
/// matched none and the page said it needed attention.
#[test]
fn xemu_s_chosen_flatpak_is_the_copy_in_use() {
    use archivefs_core::patch_manager::{
        XEMU_FLATPAK_APP_ID, XemuProfileDiscoveryRoots, set_xemu_flatpak_launcher_for_test,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = root.join("home");
    let bin = root.join("bin");
    let native_program = program(bin.join("xemu"));
    let launcher = program(root.join("flatpak"));
    let flatpak_settings = home
        .join(".var/app")
        .join(XEMU_FLATPAK_APP_ID)
        .join("data/xemu/xemu");
    let native_settings = home.join(".local/share/xemu/xemu");
    for folder in [&flatpak_settings, &native_settings] {
        write_file(&folder.join("xemu.toml"), b"");
    }
    fs::create_dir_all(
        home.join(".local/share/flatpak/app")
            .join(XEMU_FLATPAK_APP_ID),
    )
    .unwrap();
    let roots = XemuProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        candidate_executables: Vec::new(),
        once: None,
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![bin]),
    };
    set_xemu_flatpak_launcher_for_test(Some(launcher.clone()));
    let answer = |choice: Choice| {
        emulator_install_choice::without_choice(|| xemu_play_copy(&roots, &chosen(choice)))
            .same_copy()
            .cloned()
    };
    let flatpak = answer(Choice::Flatpak {
        app_id: XEMU_FLATPAK_APP_ID.into(),
    });
    let native = answer(Choice::Path {
        path: native_program.clone(),
    });
    set_xemu_flatpak_launcher_for_test(None);
    let flatpak = flatpak.expect("the chosen Flatpak is the copy in use");
    assert_eq!(flatpak.folder, flatpak_settings);
    assert_eq!(flatpak.program, launcher);
    assert_eq!(native.unwrap().program, native_program);
}

// ---------------------------------------------------------------------
// Each writer with two copies, through Play's real discovery and binding
// ---------------------------------------------------------------------

const PPSSPP_FLATPAK: &str = "org.ppsspp.PPSSPP";
const RPCS3_FLATPAK: &str = "net.rpcs3.RPCS3";

/// A user Flatpak deployment of `app_id`, as Flatpak itself records it.
fn flatpak_deployed(data_home: &Path, app_id: &str) {
    let metadata = data_home
        .join("flatpak/app")
        .join(app_id)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(metadata, b"[Application]\n").unwrap();
}

fn write_file(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// Every file under `folder` with its bytes: a refused write changes none.
fn snapshot(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = fs::read(&path).unwrap();
                found.push((path, bytes));
            }
        }
    }
    found.sort();
    found
}

fn gone_choice(root: &Path, program: &str) -> SavedChoice {
    SavedChoice {
        chosen: Some(Choice::Path {
            path: root.join("removed").join(program),
        }),
        problem: Some(ChosenCopyProblem::Gone),
        ..SavedChoice::default()
    }
}

/// PPSSPP texture packs: a native PPSSPP on a private PATH and the user
/// Flatpak, each with its own settings folder. The page's install runs on
/// a worker whose first step is `install_target_unchanged`; that recheck is
/// what is driven here (the worker closure itself is not callable alone).
#[test]
fn ppsspp_native_beside_its_flatpak_packs_go_only_to_the_chosen_copy() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    let native_program = program(bin.join("ppsspp"));
    program(bin.join("flatpak"));
    let home = root.join("home");
    let roots = PpssppProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home: home.clone(),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![bin]),
    };
    let native_settings = roots.xdg_config_home.join("ppsspp");
    let flatpak_settings = home
        .join(".var/app")
        .join(PPSSPP_FLATPAK)
        .join("config/ppsspp");
    for folder in [&native_settings, &flatpak_settings] {
        write_file(&folder.join("PSP/SYSTEM/ppsspp.ini"), b"[General]\n");
    }
    flatpak_deployed(&roots.xdg_data_home, PPSSPP_FLATPAK);
    let answer = |saved: SavedChoice| {
        emulator_install_choice::without_choice(|| ppsspp_play_copy(&roots, &saved))
    };
    let folder = |answer: &PlayCopy<PpssppProfile>| {
        answer
            .exact()
            .map(|profile| profile.configuration_path.clone())
    };

    // (a) The chosen copy is the one, with its own settings folder.
    let native = answer(chosen(Choice::Path {
        path: native_program.clone(),
    }));
    let flatpak = answer(chosen(Choice::Flatpak {
        app_id: PPSSPP_FLATPAK.into(),
    }));
    assert_eq!(folder(&native), Some(native_settings.clone()));
    assert_eq!(folder(&flatpak), Some(flatpak_settings.clone()));
    let planned = native.same_copy().cloned().unwrap();
    assert_eq!(planned.program, native_program);

    // (b) None chosen: the page asks, and the install's recheck refuses
    // before anything is written.
    let before = (snapshot(&native_settings), snapshot(&flatpak_settings));
    let unchosen = answer(SavedChoice::default());
    assert_eq!(
        unchosen.without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let refused = Err(changed_sentence("PPSSPP"));
    assert_eq!(
        crate::ppsspp_texture_mod_page::install_target_unchanged(&planned, &unchosen),
        refused
    );
    assert_eq!(
        (snapshot(&native_settings), snapshot(&flatpak_settings)),
        before
    );

    // (c) Planned for the native copy, Play now uses the Flatpak: refused.
    assert_eq!(
        crate::ppsspp_texture_mod_page::install_target_unchanged(&planned, &native),
        Ok(())
    );
    assert_eq!(
        crate::ppsspp_texture_mod_page::install_target_unchanged(&planned, &flatpak),
        refused
    );

    // The real install, planned for the chosen (native) copy: refused while
    // Play uses the Flatpak or none is chosen; then the pack lands in the
    // native folder only.
    let destination =
        archivefs_core::patch_manager::ppsspp_texture_destination_root(native.exact().unwrap())
            .unwrap();
    assert!(destination.starts_with(&native_settings), "{destination:?}");
    let pack = root.join("pack");
    write_file(&pack.join("new.png"), b"texture");
    let plan = crate::ppsspp_texture_mod_page::inspect_pack(
        pack.clone(),
        archivefs_core::patch_manager::PpssppTextureIdentity {
            disc_id: "ULUS-12345".into(),
            platform: archivefs_core::game_identity::IdentityPlatform::Psp,
        },
        root.join("game.iso"),
        destination.clone(),
    )
    .unwrap();
    let transaction = archivefs_core::patch_manager::build_ppsspp_texture_pack_transaction_plan(
        &plan,
        &native.exact().unwrap().profile_id,
        &pack,
    )
    .unwrap();
    let records = || -> Result<(PathBuf, PathBuf), String> {
        Ok((root.join("history"), root.join("backups")))
    };
    let flatpak_before = snapshot(&flatpak_settings);
    for now in [&flatpak, &unchosen] {
        let result = crate::ppsspp_texture_mod_page::install_if_still_the_copy(
            &transaction,
            &planned,
            now,
            records,
        );
        assert_eq!(result.err(), Some(changed_sentence("PPSSPP")));
    }
    assert!(!destination.join("ULUS-12345/new.png").exists());
    let installed = crate::ppsspp_texture_mod_page::install_if_still_the_copy(
        &transaction,
        &planned,
        &native,
        records,
    )
    .unwrap();
    assert_eq!(
        installed.apply.journal.status,
        archivefs_core::patch_manager::SharedApplyStatus::Success
    );
    assert_eq!(
        fs::read(destination.join("ULUS-12345/new.png")).unwrap(),
        b"texture"
    );
    assert_eq!(snapshot(&flatpak_settings), flatpak_before);
    assert!(matches!(
        answer(gone_choice(root, "ppsspp")),
        PlayCopy::ChosenUnusable { .. }
    ));
}

/// A PS3 mod folder for `BLUS30000` (its PARAM.SFO names it), reviewed
/// against a verified identity for `profile`'s games folder: the plan the
/// RPCS3 mods page builds, and its destination.
fn rpcs3_reviewed_mod(
    machine: &Rpcs3Machine,
    profile: &Rpcs3Profile,
) -> (
    archivefs_core::patch_manager::SharedTransactionPlan,
    PathBuf,
) {
    use archivefs_core::game_identity::{
        GameIdentityReport, IdentityConfidence, IdentityEvidence, IdentityImageFormat,
        IdentityKind, IdentityPlatform, IdentityProvenance, IdentityStatus,
    };
    use archivefs_core::patch_manager::{
        build_rpcs3_ordinary_mod_plan, build_rpcs3_ordinary_mod_transaction_plan,
        inspect_rpcs3_ordinary_mod, rpcs3_ordinary_mod_destination_root,
    };
    const TITLE: &str = "BLUS30000";
    let key = b"TITLE_ID\0";
    let mut sfo = vec![0u8; 20 + 16 + key.len() + TITLE.len() + 1];
    sfo[0..4].copy_from_slice(b"\0PSF");
    sfo[8..12].copy_from_slice(&36u32.to_le_bytes());
    sfo[12..16].copy_from_slice(&((36 + key.len()) as u32).to_le_bytes());
    sfo[16..20].copy_from_slice(&1u32.to_le_bytes());
    sfo[22..24].copy_from_slice(&0x0204u16.to_le_bytes());
    sfo[24..28].copy_from_slice(&((TITLE.len() + 1) as u32).to_le_bytes());
    sfo[28..32].copy_from_slice(&((TITLE.len() + 1) as u32).to_le_bytes());
    sfo[36..36 + key.len()].copy_from_slice(key);
    sfo[36 + key.len()..36 + key.len() + TITLE.len()].copy_from_slice(TITLE.as_bytes());
    let package = machine.root.join("mod-package");
    write_file(&package.join("PS3_GAME/PARAM.SFO"), &sfo);
    write_file(&package.join("PS3_GAME/USRDIR/mod/file.bin"), b"new mod");
    let game = machine.root.join("game.iso");
    let identity = GameIdentityReport {
        archive_path: game.clone(),
        platform: IdentityPlatform::PlayStation3,
        format: IdentityImageFormat::Iso,
        evidence: vec![IdentityEvidence {
            kind: IdentityKind::Ps3TitleId,
            status: IdentityStatus::Verified,
            value: Some(TITLE.to_string()),
            confidence: IdentityConfidence::ExactBytes,
            provenance: IdentityProvenance {
                archive_path: game,
                member_path: None,
                member_index: None,
                method: "test fixture".into(),
            },
            diagnostic: "verified test identity".into(),
        }],
        warnings: Vec::new(),
        bytes_read: 1,
        archive_members_inspected: 0,
        metadata_paths_inspected: 1,
        nested_container_depth: 0,
        complete: true,
    };
    let inspection = inspect_rpcs3_ordinary_mod(&package).unwrap();
    let destination = rpcs3_ordinary_mod_destination_root(profile, TITLE).unwrap();
    let plan = build_rpcs3_ordinary_mod_plan(&inspection, &identity, &destination).unwrap();
    let transaction =
        build_rpcs3_ordinary_mod_transaction_plan(&plan, &profile.profile_id).unwrap();
    (transaction, destination)
}

/// A native RPCS3 on a private PATH and the user Flatpak, each with its own
/// settings folder (`config.yml`).
struct Rpcs3Machine {
    _temp: tempfile::TempDir,
    root: PathBuf,
    roots: Rpcs3ProfileDiscoveryRoots,
    native_program: PathBuf,
    native_settings: PathBuf,
    flatpak_settings: PathBuf,
}

fn rpcs3_machine() -> Rpcs3Machine {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let bin = root.join("bin");
    let native_program = program(bin.join("rpcs3"));
    program(bin.join("flatpak"));
    let home = root.join("home");
    let roots = Rpcs3ProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home: home.clone(),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        selected_executable: None,
        path_override: Some(vec![bin]),
    };
    let native_settings = roots.xdg_config_home.join("rpcs3");
    let flatpak_settings = home
        .join(".var/app")
        .join(RPCS3_FLATPAK)
        .join("config/rpcs3");
    for folder in [&native_settings, &flatpak_settings] {
        write_file(&folder.join("config.yml"), b"Core:\n");
    }
    flatpak_deployed(&roots.xdg_data_home, RPCS3_FLATPAK);
    Rpcs3Machine {
        _temp: temp,
        root,
        roots,
        native_program,
        native_settings,
        flatpak_settings,
    }
}

impl Rpcs3Machine {
    fn answer(&self, saved: SavedChoice) -> PlayCopy<Rpcs3Profile> {
        emulator_install_choice::without_choice(|| rpcs3_play_copy(&self.roots, &saved))
    }

    fn native(&self) -> PlayCopy<Rpcs3Profile> {
        self.answer(chosen(Choice::Path {
            path: self.native_program.clone(),
        }))
    }

    fn flatpak(&self) -> PlayCopy<Rpcs3Profile> {
        self.answer(chosen(Choice::Flatpak {
            app_id: RPCS3_FLATPAK.into(),
        }))
    }
}

/// RPCS3 ordinary mods: the install runs `install_after_check`, which is
/// driven here with an install that would write into the folder.
#[test]
fn rpcs3_native_beside_its_flatpak_mods_go_only_to_the_chosen_copy() {
    use crate::rpcs3_ordinary_mod_page::{install_after_check, install_target_unchanged};
    let machine = rpcs3_machine();
    let folder = |answer: &PlayCopy<Rpcs3Profile>| {
        answer
            .exact()
            .map(|profile| profile.configuration_path.clone())
    };
    let native = machine.native();
    let flatpak = machine.flatpak();
    // (a)
    assert_eq!(folder(&native), Some(machine.native_settings.clone()));
    assert_eq!(folder(&flatpak), Some(machine.flatpak_settings.clone()));
    let planned = native.same_copy().cloned().unwrap();
    // dev_hdd0 is part of the copy: here RPCS3's default place.
    assert_eq!(planned.data, Some(machine.native_settings.join("dev_hdd0")));

    // (b) None chosen: asked, and the install never runs.
    let unchosen = machine.answer(SavedChoice::default());
    assert_eq!(
        unchosen.without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let before = (
        snapshot(&machine.native_settings),
        snapshot(&machine.flatpak_settings),
    );
    let mut installed = false;
    let result = install_after_check(&planned, &unchosen, || {
        installed = true;
        fs::write(machine.native_settings.join("mod.bin"), b"mod").map_err(|e| e.to_string())
    });
    assert_eq!(result, Err(changed_sentence("RPCS3")));
    assert!(!installed);
    assert_eq!(
        (
            snapshot(&machine.native_settings),
            snapshot(&machine.flatpak_settings)
        ),
        before
    );

    // (c)
    assert_eq!(install_target_unchanged(&planned, &native), Ok(()));
    assert_eq!(
        install_target_unchanged(&planned, &flatpak),
        Err(changed_sentence("RPCS3"))
    );
    // Still the chosen copy: the install runs, into that copy only.
    let flatpak_before = snapshot(&machine.flatpak_settings);
    let installed_into = install_after_check(&planned, &native, || {
        let target = planned.folder.join("mod.bin");
        fs::write(&target, b"mod").map_err(|e| e.to_string())?;
        Ok(target)
    });
    assert_eq!(installed_into, Ok(machine.native_settings.join("mod.bin")));
    assert_eq!(snapshot(&machine.flatpak_settings), flatpak_before);

    // The real install the page runs after its check: a reviewed mod for the
    // native copy is refused while Play uses the Flatpak or none is chosen,
    // then lands in the native copy's games folder only.
    let (plan, destination) = rpcs3_reviewed_mod(&machine, native.exact().unwrap());
    assert!(
        destination.starts_with(&machine.native_settings),
        "{destination:?}"
    );
    let installed_file = destination.join("USRDIR/mod/file.bin");
    let real_install = || {
        crate::rpcs3_ordinary_mod_page::apply_transaction_with(
            &plan,
            machine.root.join("history"),
            machine.root.join("backups"),
        )
    };
    let flatpak_before = snapshot(&machine.flatpak_settings);
    for now in [&flatpak, &unchosen] {
        let refused = install_after_check(&planned, now, || Ok(real_install()));
        assert_eq!(refused.err(), Some(changed_sentence("RPCS3")));
        assert!(!installed_file.exists());
    }
    let applied = install_after_check(&planned, &native, || Ok(real_install())).unwrap();
    assert_eq!(
        applied.apply.journal.status,
        archivefs_core::patch_manager::SharedApplyStatus::Success
    );
    assert_eq!(fs::read(&installed_file).unwrap(), b"new mod");
    assert_eq!(snapshot(&machine.flatpak_settings), flatpak_before);
    assert!(matches!(
        machine.answer(gone_choice(&machine.root, "rpcs3")),
        PlayCopy::ChosenUnusable { .. }
    ));
}

/// PS3 packages: `start` installs with the emulator of a fresh check. The
/// pure parts are driven: which settings folder a package would go to (or
/// the sentence instead) and the recheck against the previewed folder.
/// `start` itself would launch RPCS3's installer, so it is not called.
#[test]
fn rpcs3_native_beside_its_flatpak_packages_go_only_to_the_chosen_copy() {
    use crate::launch_readiness_page::ps3_package::{
        install_target_unchanged, package_target_copy, package_target_folder,
    };
    let machine = rpcs3_machine();
    // (a)
    assert_eq!(
        package_target_folder(machine.native()),
        Ok(machine.native_settings.clone())
    );
    assert_eq!(
        package_target_folder(machine.flatpak()),
        Ok(machine.flatpak_settings.clone())
    );
    // (b) None chosen: no emulator, so there is nothing to start.
    assert_eq!(
        package_target_folder(machine.answer(SavedChoice::default())),
        Err(
            "More than one RPCS3 is set up. Choose the one Play uses in Emulator Setup."
                .to_string()
        )
    );
    // (c)
    let native = package_target_copy(machine.native()).unwrap();
    let flatpak = package_target_copy(machine.flatpak()).unwrap();
    assert_eq!(install_target_unchanged(Some(&native), &native), Ok(()));
    assert_eq!(
        install_target_unchanged(Some(&native), &flatpak),
        Err(changed_sentence("RPCS3"))
    );
    assert_eq!(
        install_target_unchanged(None, &flatpak),
        Err(changed_sentence("RPCS3"))
    );
}

/// Cemu graphic packs. Cemu's discovery offers no Flatpak program, and a
/// native program comes only from the real `PATH`, so two different
/// programs cannot be set up here without touching the process
/// environment. The two copies are two portable settings folders started
/// by one EmuWiz-known AppImage: the program alone cannot tell them apart,
/// so even with it chosen the page asks and nothing is written.
#[test]
fn cemu_two_settings_folders_are_never_guessed_and_packs_go_only_to_the_one() {
    use crate::cemu_graphic_pack_page::{install_after_check, install_target_unchanged};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let apps = root.join("apps");
    let appimage = program(apps.join("Cemu.AppImage"));
    let folder_a = root.join("portable-a");
    let folder_b = root.join("portable-b");
    for folder in [&folder_a, &folder_b] {
        fs::create_dir_all(folder).unwrap();
    }
    let roots = |portable: Vec<PathBuf>| CemuProfileDiscoveryRoots {
        home: root.join("home"),
        xdg_config_home: root.join("home/.config"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: portable,
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: Some(apps.clone()),
    };
    let answer = |portable: Vec<PathBuf>, saved: SavedChoice| {
        emulator_install_choice::without_choice(|| cemu_play_copy(&roots(portable), &saved))
    };
    let the_program = || {
        chosen(Choice::Path {
            path: appimage.clone(),
        })
    };
    let both = vec![folder_a.clone(), folder_b.clone()];

    // (a) One settings folder for the chosen program: that folder.
    let only_a = answer(vec![folder_a.clone()], the_program());
    let only_b = answer(vec![folder_b.clone()], the_program());
    assert_eq!(
        only_a
            .exact()
            .map(|profile| profile.configuration_path.clone()),
        Some(folder_a.clone())
    );

    // (b) Two folders, none chosen (or only the shared program chosen):
    // asked, and the install never runs.
    let unchosen = answer(both.clone(), SavedChoice::default());
    assert_eq!(
        unchosen.without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    assert_eq!(
        answer(both, the_program()).without_profile(),
        PlayCopy::ChooseOne { copies: 2 }
    );
    let before = (snapshot(&folder_a), snapshot(&folder_b));
    let mut installed = false;
    let planned = only_a.same_copy().cloned().unwrap();
    let result = install_after_check(&planned, &unchosen, || {
        installed = true;
        fs::write(folder_a.join("pack.txt"), b"pack").map_err(|e| e.to_string())
    });
    assert_eq!(result, Err(changed_sentence("Cemu")));
    assert!(!installed);
    assert_eq!((snapshot(&folder_a), snapshot(&folder_b)), before);

    // (c)
    assert_eq!(install_target_unchanged(&planned, &only_a), Ok(()));
    assert_eq!(
        install_target_unchanged(&planned, &only_b),
        Err(changed_sentence("Cemu"))
    );
    assert!(matches!(
        answer(vec![folder_a.clone()], gone_choice(root, "Cemu.AppImage")),
        PlayCopy::ChosenUnusable { .. }
    ));
}

// ---------------------------------------------------------------------
// Every page names the same chosen copy and settings folder
// ---------------------------------------------------------------------

/// Where a chosen copy is.
#[derive(Clone, Copy, Debug)]
enum Where {
    OnPath,
    AppImage,
    UnusualFolder,
}

const WHERE: [Where; 3] = [Where::OnPath, Where::AppImage, Where::UnusualFolder];

/// The copy and settings folder each page names for one chosen copy.
#[derive(Debug, PartialEq)]
struct Named {
    /// Play: the binding its readiness marks eligible and starts.
    play: Vec<(PathBuf, PathBuf)>,
    /// Emulator Setup, Cheats and Mods: the play copy every writer uses.
    setup: Option<(PathBuf, PathBuf)>,
    /// Mr Wizzy and Saves: `installation_for_play`'s facts (Wizzy's
    /// `emulator_text` renders exactly `facts.program` and
    /// `facts.settings_folder`, #1225). `None` where the emulator is not
    /// covered there yet.
    facts: Option<(PathBuf, PathBuf)>,
}

fn chosen_program_at(root: &Path, place: Where, path_name: &str, appimage: &str) -> PathBuf {
    match place {
        Where::OnPath => program(root.join("bin").join(path_name)),
        Where::AppImage => program(root.join("home/Applications").join(appimage)),
        Where::UnusualFolder => program(root.join("somewhere/unusual").join(path_name)),
    }
}

/// Chooses `exe` (in memory, on this thread) and asks each page.
fn with_choice<R>(id: &str, exe: &Path, ask: impl FnOnce() -> R) -> R {
    let choice = Choice::Path {
        path: exe.to_path_buf(),
    };
    emulator_install_choice::set_in_memory_for_test(id, Some(choice));
    let answer = ask();
    emulator_install_choice::set_in_memory_for_test(id, None);
    answer
}

fn pcsx2_named(root: &Path) -> Named {
    let home = root.join("home");
    let roots = Pcsx2ProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        documents_home: home.join("Documents"),
        home,
        flatpak_system_root: root.join("system-flatpak"),
        appimage_directory: None,
        portable_configuration_roots: Vec::new(),
        // Exactly what `from_environment` takes.
        explicit_executables: emulator_install_choice::chosen_programs("PCSX2"),
        path_override: Some(vec![root.join("bin")]),
    };
    let discovery = archivefs_core::patch_manager::discover_pcsx2_profiles(&roots).unwrap();
    let play: Vec<(PathBuf, PathBuf)> = discovery
        .profiles
        .iter()
        .filter_map(|profile| {
            archivefs_core::patch_manager::resolve_pcsx2_native_launch_binding(profile, &roots)
                .ok()
                .map(|binding| (binding.executable, profile.configuration_path.clone()))
        })
        .collect();
    let saved = chosen(Choice::Path {
        path: emulator_install_choice::chosen_program("PCSX2").unwrap(),
    });
    let setup = pcsx2_play_copy(&roots, &saved)
        .same_copy()
        .map(|copy| (copy.program.clone(), copy.folder.clone()));
    let facts = discovery.profiles.iter().find_map(|profile| {
        match archivefs_core::launch::play_installation::pcsx2_installation_on_roots(
            &profile.profile_id,
            &roots,
        ) {
            archivefs_core::launch::play_installation::PlayInstallation::Exact(facts) => {
                let facts = *facts;
                Some((facts.program, facts.settings_folder))
            }
            _ => None,
        }
    });
    Named { play, setup, facts }
}

fn melonds_named(root: &Path) -> Named {
    let home = root.join("home");
    let config = home.join(".config");
    let roots = MelonDsProfileDiscoveryRoots {
        xdg_data_home: home.join(".local/share"),
        home,
        xdg_config_home: config,
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: emulator_install_choice::chosen_programs("melonDS"),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![root.join("bin")]),
    };
    let play: Vec<(PathBuf, PathBuf)> =
        archivefs_core::patch_manager::discover_melonds_profiles(&roots)
            .profiles
            .iter()
            .filter_map(|profile| {
                archivefs_core::patch_manager::resolve_melonds_native_launch_binding(profile)
                    .ok()
                    .map(|binding| (binding.executable, profile.configuration_path.clone()))
            })
            .collect();
    let saved = chosen(Choice::Path {
        path: emulator_install_choice::chosen_program("melonDS").unwrap(),
    });
    let setup = melonds_play_copy(&roots, &saved)
        .same_copy()
        .map(|copy| (copy.program.clone(), copy.folder.clone()));
    // `installation_for_play` does not cover melonDS yet (NotYetShared):
    // Mr Wizzy and Saves name no melonDS copy.
    Named {
        play,
        setup,
        facts: None,
    }
}

/// For each chosen copy (on PATH, an AppImage in `~/Applications`, a
/// program in an unusual folder found only because it was chosen), Play,
/// Emulator Setup, Cheats, Mods, Saves and Mr Wizzy name that copy and the
/// emulator's ordinary settings folder.
///
/// Not in this table: DuckStation, PPSSPP, RPCS3 and Cemu use the same
/// `play_copy` answers (their own tests above), and Cemu's and the
/// program-only emulators' discovery reads the process `PATH`; the
/// program-only emulators' Play binding is covered in core
/// (`patch_manager::chosen_copy_binding_tests`) and they have no Cheats,
/// Mods or Saves page that resolves a copy of its own. Flatpak copies are
/// covered by the two-copies tests above; FLATPAK_NOT_STARTABLE ones
/// (Amiberry floppy-only, Flycast, mGBA, RMG, Azahar) cannot be started.
#[test]
fn every_page_names_the_chosen_copy_and_its_settings_folder() {
    type Ask = fn(&Path) -> Named;
    let rows: [(&str, &str, &str, &str, Ask); 2] = [
        (
            "PCSX2",
            "pcsx2-qt",
            "pcsx2-v2.2.0-x64-Qt.AppImage",
            "PCSX2",
            pcsx2_named,
        ),
        (
            "melonDS",
            "melonDS",
            "melonDS-x86_64.AppImage",
            "melonDS",
            melonds_named,
        ),
    ];
    for (id, path_name, appimage, folder, ask) in rows {
        for place in WHERE {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            fs::create_dir_all(root.join("bin")).unwrap();
            let settings = root.join("home/.config").join(folder);
            fs::create_dir_all(settings.join("inis")).unwrap();
            fs::write(settings.join("melonDS.toml"), "").unwrap();
            let exe = chosen_program_at(root, place, path_name, appimage);
            let named = with_choice(id, &exe, || ask(root));
            let copy = (exe.clone(), settings.clone());
            assert_eq!(named.play, vec![copy.clone()], "{id} {place:?}: Play");
            assert_eq!(
                named.setup.as_ref(),
                Some(&copy),
                "{id} {place:?}: Emulator Setup, Cheats and Mods"
            );
            if let Some(facts) = &named.facts {
                assert_eq!(facts, &copy, "{id} {place:?}: Saves and Mr Wizzy");
            }
        }
    }
}

// ---------------------------------------------------------------------
// A PCSX2 AppImage uses ~/.config/PCSX2, whatever marker is beside it
// ---------------------------------------------------------------------

/// The owner's PCSX2: an AppImage with an empty `portable.ini` beside it,
/// the PCSX2 Flatpak and `~/.config/PCSX2`. PCSX2 reads a portable marker
/// only beside its own binary inside the image (PCSX2 af128f3b, see
/// `installation_known::PCSX2`), and a real start showed it using
/// `$XDG_CONFIG_HOME/PCSX2`. Chosen in Emulator Setup, in `~/Applications`
/// or in a folder of its own, Play's binding, Setup's play copy (Cheats and
/// Mods write through it) and the facts Saves and Mr Wizzy show all name
/// `~/.config/PCSX2`, never the folder beside the AppImage or the Flatpak's.
#[test]
fn a_chosen_pcsx2_appimage_with_a_marker_beside_it_is_named_with_the_ordinary_folder() {
    for folder in ["home/Applications", "games/ps2"] {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        let home = root.join("home");
        let beside = root.join(folder);
        let appimage = program(beside.join("pcsx2-v2.2.0-linux-appimage-x64-Qt.AppImage"));
        write_file(&beside.join("portable.ini"), b"");
        fs::create_dir_all(beside.join("inis")).unwrap();
        fs::create_dir_all(home.join(".config/PCSX2/inis")).unwrap();
        fs::create_dir_all(home.join(".var/app/net.pcsx2.PCSX2/config/PCSX2/inis")).unwrap();
        flatpak_deployed(&home.join(".local/share"), PCSX2_FLATPAK);
        program(root.join("bin/flatpak"));
        program(root.join("bin/pcsx2-qt"));

        let named = with_choice("PCSX2", &appimage, || {
            let picked = emulator_install_choice::chosen_programs("PCSX2");
            let roots = Pcsx2ProfileDiscoveryRoots {
                xdg_config_home: home.join(".config"),
                xdg_data_home: home.join(".local/share"),
                documents_home: home.join("Documents"),
                home: home.clone(),
                flatpak_system_root: root.join("system/flatpak"),
                appimage_directory: None,
                portable_configuration_roots: Vec::new(),
                explicit_executables: picked,
                path_override: Some(vec![root.join("bin")]),
            };
            let discovery = archivefs_core::patch_manager::discover_pcsx2_profiles(&roots).unwrap();
            let play: Vec<(PathBuf, PathBuf)> = discovery
                .profiles
                .iter()
                .filter_map(|profile| {
                    archivefs_core::patch_manager::resolve_pcsx2_native_launch_binding(
                        profile, &roots,
                    )
                    .ok()
                    .map(|binding| (binding.executable, profile.configuration_path.clone()))
                })
                .collect();
            let saved = chosen(Choice::Path {
                path: appimage.clone(),
            });
            let setup = pcsx2_play_copy(&roots, &saved)
                .same_copy()
                .map(|copy| (copy.program.clone(), copy.folder.clone()));
            let facts = discovery.profiles.iter().find_map(|profile| {
                match archivefs_core::launch::play_installation::pcsx2_installation_on_roots(
                    &profile.profile_id,
                    &roots,
                ) {
                    archivefs_core::launch::play_installation::PlayInstallation::Exact(facts) => {
                        Some((facts.program.clone(), facts.settings_folder.clone()))
                    }
                    _ => None,
                }
            });
            Named { play, setup, facts }
        });
        let expected = (appimage.clone(), home.join(".config/PCSX2"));
        assert_eq!(
            named,
            Named {
                play: vec![expected.clone()],
                setup: Some(expected.clone()),
                facts: Some(expected),
            },
            "{folder}"
        );
    }
}
