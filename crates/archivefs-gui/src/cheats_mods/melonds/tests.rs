use super::*;
fn painted(output: &egui::FullOutput) -> String {
    fn text(s: &egui::Shape, result: &mut String) {
        match s {
            egui::Shape::Text(t) => {
                result.push_str(t.galley.text());
                result.push('\n');
            }
            egui::Shape::Vec(v) => {
                for s in v {
                    text(s, result)
                }
            }
            _ => (),
        }
    }
    let mut result = String::new();
    for s in &output.shapes {
        text(&s.shape, &mut result)
    }
    result
}
#[test]
fn opening_blue_is_read_only_and_explains_supported_loading_contract() {
    let ctx = egui::Context::default();
    let mut state = MelonDsPageState::default();
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 1200.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, &mut state, Path::new("/disposable/game.nds"))
            });
        },
    );
    let text = painted(&output);
    for label in [
        "Standalone melonDS cheats",
        "1.1 Ubuntu x86-64",
        "usrcheat.dat",
        "in-game effectiveness",
        "installation History / Undo",
    ] {
        assert!(
            text.to_lowercase().contains(&label.to_lowercase()),
            "{label}: {text}"
        );
    }
    assert!(state.receiver.is_none());
    assert!(state.preview.is_none());
    assert!(state.result.is_none());
    assert!(!state.confirmed);
    assert!(!state.busy());
}
#[test]
fn interrupted_worker_reports_uncertainty_and_clears_confirmation() {
    let (tx, rx) = mpsc::channel();
    drop(tx);
    let mut state = MelonDsPageState {
        receiver: Some(rx),
        mutating: true,
        confirmed: true,
        ..Default::default()
    };
    state.poll();
    assert!(!state.busy());
    assert!(!state.confirmed);
    assert!(
        state
            .failure
            .unwrap()
            .contains("inspect History before retrying")
    );
}
#[test]
fn routed_support_requires_local_preview_and_does_not_claim_general_apply() {
    let target = CheatRouteTarget::standalone("melonds");
    assert_eq!(
        cheat_apply_support(&target),
        CheatApplySupport::LocalPreviewRequired
    );
    let decision = route_cheat_install(&CheatRouteRequest {
        platform: Some("NDS".into()),
        selected: Some(target),
        ..Default::default()
    });
    assert!(
        matches!(decision, CheatRouteDecision::Routed(_)),
        "{decision:?}"
    );
    if let CheatRouteDecision::Routed(route) = decision {
        assert!(!route.can_apply());
    }
}

#[test]
fn apply_result_shows_shared_transaction_warnings() {
    use crate::shared_apply_warnings::test_support::{assert_shows_warning, warned_result};
    let (tx, rx) = mpsc::channel();
    let mut state = MelonDsPageState {
        receiver: Some(rx),
        ..Default::default()
    };
    tx.send(Ok(Message::Applied(Box::new(warned_result()))))
        .unwrap();
    state.poll();
    assert_shows_warning(state.outcome.as_deref().unwrap());
}

/// Every file under `folder`: a refused install adds none.
fn files_under(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// A native melonDS (on a private PATH) beside the user Flatpak, each with
/// its own settings folder and cheat folder, all in a temporary folder.
/// Cheats go only into the melonDS Play uses: with none chosen nothing is
/// loaded (before, melonDS's own scan took the native copy whatever Play
/// used), a chosen Flatpak is refused, and the install is refused when
/// Play's copy changed after the preview. Saved choices are passed in;
/// the player's real choices file is never read.
#[test]
fn melonds_cheats_go_only_into_the_copy_play_uses() {
    use crate::emulator_setup::play_copy::{SavedChoice, changed_sentence, melonds_play_copy};
    use archivefs_core::emulator_install_choice::{Choice, without_choice};
    use sha2::Digest;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    const FLATPAK: &str = "net.kuribo64.melonDS";
    let sha256 = |path: &Path| -> String {
        sha2::Sha256::digest(fs::read(path).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let native_program = bin.join("melonDS");
    fs::write(&native_program, b"synthetic melonDS 1.1").unwrap();
    fs::write(bin.join("flatpak"), b"#!/bin/sh\nexit 0\n").unwrap();
    for program in [&native_program, &bin.join("flatpak")] {
        fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let home = root.join("home");
    let roots = MelonDsProfileDiscoveryRoots {
        home: home.clone(),
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
        appimage_directory: None,
        path_override: Some(vec![bin.clone()]),
    };
    let native_settings = roots.xdg_config_home.join("melonDS");
    let flatpak_settings = home.join(".var/app").join(FLATPAK).join("config/melonDS");
    let native_cheats = root.join("native-cheats");
    let flatpak_cheats = root.join("flatpak-cheats");
    for (settings, cheats) in [
        (&native_settings, &native_cheats),
        (&flatpak_settings, &flatpak_cheats),
    ] {
        fs::create_dir_all(settings).unwrap();
        fs::create_dir_all(cheats).unwrap();
        fs::write(
            settings.join("melonDS.toml"),
            format!(
                "[Instance0]\nCheatFilePath = {:?}\nEnableCheats = false\n",
                cheats.to_str().unwrap()
            ),
        )
        .unwrap();
    }
    let metadata = roots
        .xdg_data_home
        .join("flatpak/app")
        .join(FLATPAK)
        .join("current/active/metadata");
    fs::create_dir_all(metadata.parent().unwrap()).unwrap();
    fs::write(&metadata, b"[Application]\n").unwrap();
    let rom = root.join("game.nds");
    fs::write(&rom, b"disposable DS cartridge bytes").unwrap();
    let source = root.join("inputs/local.mch");
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::write(&source, b"ROOT\nCODE 0 Lives\n02000000 00000009\n").unwrap();
    let env = Environment {
        roots: roots.clone(),
        memory: None,
        history: root.join("history"),
        backups: root.join("backups"),
    };
    let nothing_written = || {
        assert!(files_under(&native_cheats).is_empty());
        assert!(files_under(&flatpak_cheats).is_empty());
    };

    // Every finder (Play's and the installer's) ignores the real choices
    // file on this thread; the choice is the one passed in.
    without_choice(|| {
        let answer = |chosen: Option<Choice>| {
            melonds_play_copy(
                &roots,
                &SavedChoice {
                    chosen,
                    ..SavedChoice::default()
                },
            )
        };
        let native = answer(Some(Choice::Path {
            path: native_program.clone(),
        }));
        let flatpak = answer(Some(Choice::Flatpak {
            app_id: FLATPAK.into(),
        }));
        let unchosen = answer(None);

        // None chosen: melonDS's own scan would take the native copy (what
        // the page used to write into); the page now asks instead.
        let own_scan = select_melonds_cheat_profile(&roots, None).unwrap();
        assert_eq!(own_scan.configuration_path, native_settings);
        match cheat_target(unchosen.clone()) {
            Ok(CheatTarget::Unanswered(PlayCopy::ChooseOne { copies: 2 })) => {}
            Ok(CheatTarget::Unanswered(other)) => panic!("{other:?}"),
            Ok(CheatTarget::Copy(profile, _)) => panic!("{:?}", profile.configuration_path),
            Err(refusal) => panic!("{refusal}"),
        }

        // A chosen Flatpak: refused by name, nothing loaded.
        let refusal = match cheat_target(flatpak.clone()) {
            Err(refusal) => refusal,
            Ok(_) => panic!("the Flatpak copy must not take native cheats"),
        };
        assert!(
            refusal.contains(&flatpak_settings.display().to_string()),
            "{refusal}"
        );
        nothing_written();

        // The chosen native copy: preview, then the install is refused
        // while Play uses another copy or none, and lands only in the
        // native copy's cheat folder once Play uses it again.
        let Ok(CheatTarget::Copy(profile, planned)) = cheat_target(native.clone()) else {
            panic!("the chosen native copy is the target");
        };
        assert_eq!(profile.configuration_path, native_settings);
        assert_eq!(planned.program, native_program);
        let request = MelonDsInstallRequest {
            rom: rom.clone(),
            expected_rom_sha256: sha256(&rom),
            source: source.clone(),
            expected_source_sha256: sha256(&source),
            selected: vec![(0, true)],
            profile_id: profile.profile_id.clone(),
        };
        let preview = preview_melonds_install(&request, &env.roots, None).unwrap();
        assert_eq!(preview.destination, native_cheats.join("game.mch"));
        let flatpak_settings_before = files_under(&flatpak_settings);
        for now in [&flatpak, &unchosen] {
            let refused = install_if_still_the_copy(&preview, &env, &planned, now);
            assert_eq!(refused.err(), Some(changed_sentence("melonDS")));
        }
        nothing_written();
        let installed = install_if_still_the_copy(&preview, &env, &planned, &native).unwrap();
        assert_eq!(installed.journal.status, SharedApplyStatus::Success);
        assert_eq!(
            files_under(&native_cheats),
            vec![native_cheats.join("game.mch")]
        );
        assert!(files_under(&flatpak_cheats).is_empty());
        assert_eq!(files_under(&flatpak_settings), flatpak_settings_before);
    });
}
