use super::*;
use archivefs_core::emulator_environment::{
    HostReadOnlyFilesystem,
    retroarch::{DiscoveryEnvironment, discover_retroarch_environment},
};

fn fixture() -> (tempfile::TempDir, RetroArchEnvironmentReport) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    for d in ["bin", "cores", "info", "config/retroarch"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::copy("/bin/true", root.join("bin/retroarch")).unwrap();
    std::fs::write(root.join("cores/yabause_libretro.so"), b"synthetic").unwrap();
    std::fs::write(root.join("info/yabause_libretro.info"),"display_name = \"Sega - Saturn (Yabause)\"\nsystemname = \"Saturn\"\nsupported_extensions = \"cue|chd\"\n").unwrap();
    std::fs::write(
        root.join("config/retroarch/retroarch.cfg"),
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
            root.join("cores").display(),
            root.join("info").display()
        ),
    )
    .unwrap();
    let e = DiscoveryEnvironment {
        home: Some(root.as_os_str().into()),
        xdg_config_home: Some(root.join("config").into()),
        path: Some(root.join("bin").into()),
        explicit_executables: vec![root.join("bin/retroarch")],
        user_flatpak_root: root.join("uf"),
        system_flatpak_root: root.join("sf"),
        app_image_search_roots: vec![],
        desktop_file_roots: vec![],
    };
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, &e).unwrap();
    (t, report)
}

#[test]
fn preference_round_trips_and_invalid_or_linked_files_fail_closed() {
    let (temp, report) = fixture();
    let p = &report.profiles[0];
    let selected = SaturnCoreSelection::capture(p, &p.cores[0]).unwrap();
    let path = temp.path().join("emuwiz/saturn_core_selection.json");
    assert!(load_at(&path).unwrap().is_none());
    save_at(&path, &selected).unwrap();
    assert_eq!(load_at(&path).unwrap(), Some(selected.clone()));
    let target = temp.path().join("do-not-change");
    std::fs::write(&target, b"keep").unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(load_at(&path).is_err());
    assert!(save_at(&path, &selected).is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"invalid json").unwrap();
    assert!(load_at(&path).is_err());
}

fn text(shapes: &[egui::epaint::ClippedShape]) -> String {
    fn collect(shape: &egui::epaint::Shape, out: &mut String) {
        match shape {
            egui::epaint::Shape::Text(t) => out.push_str(&t.galley.job.text),
            egui::epaint::Shape::Vec(v) => {
                for s in v {
                    collect(s, out)
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    for s in shapes {
        collect(&s.shape, &mut out);
    }
    out
}

#[test]
fn chooser_shows_real_identity_availability_and_never_selects_by_rendering() {
    let (temp, report) = fixture();
    let path = temp.path().join("selection.json");
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_at(ui, &report, &path, &temp.path().join("flatpak.json"))
        });
    });
    let rendered = text(&output.shapes);
    assert!(rendered.contains("Sega - Saturn (Yabause)"));
    assert!(rendered.contains("Available"));
    assert!(rendered.contains("No Saturn core selected"));
    assert!(!path.exists());
    let p = &report.profiles[0];
    save_at(
        &path,
        &SaturnCoreSelection::capture(p, &p.cores[0]).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(temp.path().join("cores/yabause_libretro.so")).unwrap();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_at(ui, &report, &path, &temp.path().join("flatpak.json"))
        });
    });
    assert!(!text(&output.shapes).contains("Available — native core discovered"));
}

#[test]
fn chosen_saturn_core_bios_blocker_is_not_hidden_by_other_cores() {
    use super::super::{
        GamerBlockerKind, GamerPlayAction, LaunchReadinessInput, gamer_play_action,
    };
    use archivefs_core::launch::*;
    let (_temp, report) = fixture();
    let p = &report.profiles[0];
    let selected = SaturnCoreSelection::capture(p, &p.cores[0]).unwrap();
    let content = LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(std::path::PathBuf::from("/test.cue")),
        requires_mount: false,
        provenance: "test".into(),
    };
    let mut plan = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Saturn".into(),
            game_key: "TEST".into(),
        }),
        &content,
        &[],
        &report,
        &[],
    );
    let mut alternative = plan.candidates[0].clone();
    if let LaunchTarget::RetroArchCore { core_stem, .. } = &mut alternative.target {
        *core_stem = "another_saturn_core".into();
    }
    alternative.blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::AmbiguousCore,
        "multiple installed cores",
    ));
    plan.candidates[0].blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::AmbiguousCore,
        "multiple installed cores",
    ));
    alternative.warnings.push(LaunchWarning {
        kind: LaunchWarningKind::MultipleEligibleProfiles,
        detail: "multiple profiles".into(),
    });
    plan.candidates.insert(0, alternative);
    plan.candidates[1].blockers.push(LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "selected BIOS missing",
    ));
    saturn_core_selection::apply(&mut plan, &report, Ok(Some(&selected)));
    let input = LaunchReadinessInput::Plan {
        plan,
        retroarch: None,
        retroarch_scanned: true,
        standalone_scans_complete: true,
        own_search_running: false,
        dolphin: None,
        pcsx2: None,
        duckstation: None,
        ppsspp: None,
        rpcs3: None,
        xemu: None,
        xenia: None,
        melonds: None,
        cemu: None,
        flycast: None,
        xroar: None,
        azahar: None,
        vita3k: None,
        vice: None,
        amiga_whdload: None,
        #[cfg(target_os = "linux")]
        shadps4: None,
    };
    let GamerPlayAction::BlockedTyped(blocker) = gamer_play_action(&input) else {
        panic!("BIOS must block Play");
    };
    assert_eq!(blocker.kind, GamerBlockerKind::EmulatorSetupIncomplete);
    assert!(blocker.detail.contains("selected BIOS missing"));
}

/// The native fixture plus an installed user-scope Flatpak RetroArch with
/// its own Kronos core, set up as RetroArch 1.22.2 leaves it after its first
/// run (core information inside the application).
fn fixture_with_flatpak(flatpak_cores: &[&str]) -> (tempfile::TempDir, RetroArchEnvironmentReport) {
    let (t, _) = fixture();
    let root = t.path();
    std::fs::copy("/bin/true", root.join("bin/flatpak")).unwrap();
    let info = root.join("uf/app/org.libretro.RetroArch/current/active/files/share/libretro/info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(
        info.join("kronos_libretro.info"),
        "display_name = \"Sega - Saturn (Kronos)\"\nsystemname = \"Saturn\"\nsupported_extensions = \"cue|chd\"\n",
    )
    .unwrap();
    let config = root.join(".var/app/org.libretro.RetroArch/config/retroarch");
    std::fs::create_dir_all(config.join("cores")).unwrap();
    std::fs::write(
        config.join("retroarch.cfg"),
        "libretro_directory = \"~/.var/app/org.libretro.RetroArch/config/retroarch/cores\"\nlibretro_info_path = \"/app/share/libretro/info\"\n",
    )
    .unwrap();
    for stem in flatpak_cores {
        std::fs::write(
            config.join(format!("cores/{stem}_libretro.so")),
            b"synthetic",
        )
        .unwrap();
    }
    let report = rediscover(root);
    (t, report)
}

/// Both installations as a user with no installation choice saved has them.
fn rediscover(root: &Path) -> RetroArchEnvironmentReport {
    let e = DiscoveryEnvironment {
        home: Some(root.as_os_str().into()),
        xdg_config_home: Some(root.join("config").into()),
        path: Some(root.join("bin").into()),
        explicit_executables: vec![],
        user_flatpak_root: root.join("uf"),
        system_flatpak_root: root.join("sf"),
        app_image_search_roots: vec![],
        desktop_file_roots: vec![],
    };
    discover_retroarch_environment(&HostReadOnlyFilesystem, &e).unwrap()
}

fn selections(report: &RetroArchEnvironmentReport) -> (SaturnCoreSelection, SaturnCoreSelection) {
    let pick = |kind: ProfileKind| {
        let p = report
            .profiles
            .iter()
            .find(|p| p.profile_kind == kind && !p.cores.is_empty())
            .unwrap();
        let core = p
            .cores
            .iter()
            .find(|c| {
                archivefs_core::launch::platform_map::retroarch_platform_matches(&c.info, "Saturn")
            })
            .unwrap();
        SaturnCoreSelection::capture(p, core).unwrap()
    };
    (pick(ProfileKind::Native), pick(ProfileKind::Flatpak))
}

#[test]
fn the_last_choice_wins_and_a_native_choice_stays_readable_by_an_older_emuwiz() {
    let (temp, report) = fixture_with_flatpak(&["kronos"]);
    let (native, flatpak) = selections(&report);
    assert_eq!(flatpak.core_stem, "kronos");
    let native_file = temp.path().join("emuwiz/saturn_core_selection.json");
    let flatpak_file = temp
        .path()
        .join("emuwiz/saturn_core_selection_flatpak.json");
    assert_eq!(load_choice_at(&native_file, &flatpak_file).unwrap(), None);

    // A Flatpak choice never goes into the file an older EmuWiz reads.
    save_choice_at(&native_file, &flatpak_file, &flatpak).unwrap();
    assert!(!native_file.exists());
    assert_eq!(
        load_choice_at(&native_file, &flatpak_file).unwrap(),
        Some(flatpak.clone())
    );

    // Choosing a native core again supersedes it, deleting nothing.
    save_choice_at(&native_file, &flatpak_file, &native).unwrap();
    assert!(flatpak_file.exists());
    assert_eq!(
        load_choice_at(&native_file, &flatpak_file).unwrap(),
        Some(native.clone())
    );
    let older_view = std::fs::read(&native_file).unwrap();
    assert!(!String::from_utf8_lossy(&older_view).contains("flatpak"));
    assert_eq!(load_at(&native_file).unwrap(), Some(native.clone()));

    // And the Flatpak one again; the native file is left exactly as it was.
    save_choice_at(&native_file, &flatpak_file, &flatpak).unwrap();
    assert_eq!(
        load_choice_at(&native_file, &flatpak_file).unwrap(),
        Some(flatpak.clone())
    );
    assert_eq!(std::fs::read(&native_file).unwrap(), older_view);

    // An older EmuWiz choosing another native core changes the native file,
    // which supersedes the Flatpak choice here too.
    let mut changed = older_view.clone();
    changed.push(b' ');
    std::fs::write(&native_file, &changed).unwrap();
    assert_eq!(
        load_choice_at(&native_file, &flatpak_file).unwrap(),
        Some(native)
    );

    // A broken Flatpak file fails closed, never silently native.
    std::fs::write(&flatpak_file, b"not json").unwrap();
    assert!(load_choice_at(&native_file, &flatpak_file).is_err());
}

#[test]
fn chooser_offers_flatpak_cores_and_says_how_to_install_a_missing_one() {
    let (temp, report) = fixture_with_flatpak(&["kronos"]);
    let path = temp.path().join("selection.json");
    let flatpak_path = temp.path().join("flatpak.json");
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| show_at(ui, &report, &path, &flatpak_path));
    });
    let rendered = text(&output.shapes);
    assert!(rendered.contains("Sega - Saturn (Kronos)"), "{rendered}");
    assert!(
        rendered.contains("Available — installed in the Flatpak RetroArch"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Available — native core discovered"),
        "{rendered}"
    );
    assert!(!rendered.contains("has no Saturn core"), "{rendered}");
    assert!(
        !path.exists() && !flatpak_path.exists(),
        "rendering never selects"
    );

    let (temp, report) = fixture_with_flatpak(&[]);
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_at(
                ui,
                &report,
                &temp.path().join("a.json"),
                &temp.path().join("b.json"),
            )
        });
    });
    let rendered = text(&output.shapes);
    assert!(
        rendered.contains("The Flatpak RetroArch has no Saturn core")
            && rendered.contains("Online Updater"),
        "{rendered}"
    );
}

/// A Saturn plan the way Launch details builds one, with the Saturn choice
/// read back from the chooser's own files.
fn saturn_plan(
    report: &RetroArchEnvironmentReport,
    content: &Path,
    native: &Path,
    flatpak: &Path,
) -> LaunchPlan {
    use archivefs_core::launch::planning::{
        CanonicalIdentityStatus, ResolvedIdentity, build_launch_plan,
    };
    let mut plan = build_launch_plan(
        &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Saturn".into(),
            game_key: "T-7101G".into(),
        }),
        &archivefs_core::launch::LaunchContentRef {
            kind: None,
            container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
            resolved_path: Some(content.to_path_buf()),
            requires_mount: false,
            provenance: "test".into(),
        },
        &[],
        report,
        &[],
    );
    let selected = load_choice_at(native, flatpak);
    saturn_core_selection::apply(
        &mut plan,
        report,
        selected.as_ref().map(|s| s.as_ref()).map_err(Clone::clone),
    );
    plan
}

#[test]
fn a_flatpak_saturn_core_chosen_in_launch_details_is_what_play_previews() {
    let (temp, report) = fixture_with_flatpak(&["kronos"]);
    let root = temp.path();
    let content = root.join("Game (Saturn).cue");
    std::fs::write(&content, "FILE \"Game.bin\" BINARY\n").unwrap();
    let (native_path, flatpak_path) = (root.join("native.json"), root.join("flatpak.json"));
    let (_, flatpak) = selections(&report);
    save_choice_at(&native_path, &flatpak_path, &flatpak).unwrap();

    let plan = saturn_plan(&report, &content, &native_path, &flatpak_path);
    let ready: Vec<_> = plan
        .candidates
        .iter()
        .filter(|c| c.readiness == archivefs_core::launch::LaunchReadiness::Ready)
        .collect();
    let [candidate] = ready.as_slice() else {
        panic!(
            "exactly the chosen Flatpak core is ready: {:?}",
            plan.candidates
        );
    };
    assert!(matches!(&candidate.target,
        archivefs_core::launch::LaunchTarget::RetroArchCore { profile, core_stem, .. }
            if profile.profile_kind == ProfileKind::Flatpak && core_stem == "kronos"));
    let spec = super::super::launch_command_preview(
        &plan,
        candidate,
        Some(
            &super::super::retroarch_launch_context(&report).with_flatpak_save_grants(
                crate::emulator_setup::flatpak_save_grants::Snapshot::known(
                    [("kronos".to_string(), Ok(Vec::new()))].into(),
                ),
            ),
        ),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect("the chosen Flatpak core previews a command");
    let mut game_folder = std::ffi::OsString::from("--filesystem=");
    game_folder.push(root);
    game_folder.push(":ro");
    assert_eq!(spec.executable, root.join("bin/flatpak"));
    assert_eq!(
        spec.arguments,
        vec![
            "run".into(),
            game_folder,
            "org.libretro.RetroArch".into(),
            "-L".into(),
            root.join(".var/app/org.libretro.RetroArch/config/retroarch/cores/kronos_libretro.so")
                .into_os_string(),
            content.clone().into_os_string(),
        ]
    );

    // The chosen core is removed from the Flatpak: Launch details names it
    // with how to install it, and the native Saturn core is not used instead.
    std::fs::remove_file(
        root.join(".var/app/org.libretro.RetroArch/config/retroarch/cores/kronos_libretro.so"),
    )
    .unwrap();
    let report = rediscover(root);
    let plan = saturn_plan(&report, &content, &native_path, &flatpak_path);
    assert_eq!(plan.summary.ready, 0, "{:?}", plan.candidates);
    let details: Vec<_> = plan
        .candidates
        .iter()
        .flat_map(|c| c.blockers.iter().map(|b| b.detail.clone()))
        .collect();
    assert!(
        details.iter().any(|d| d.contains("kronos")
            && d.contains("Flatpak RetroArch")
            && d.contains("Online Updater")),
        "{details:?}"
    );
}
