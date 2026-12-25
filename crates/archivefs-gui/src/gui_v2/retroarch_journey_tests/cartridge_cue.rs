//! The existing Blue Play action and production discovery/preflight, in child
//! processes with disposable profiles and recording emulators only.
use super::*;
use std::os::unix::fs::PermissionsExt;

const CHILD: &str = "gui_v2::retroarch_journey_tests::cartridge_cue::child_entry";
const KIND: &str = "EMUWIZ_THREE_LAUNCH_KIND";

fn gameboy_rom() -> Vec<u8> {
    let mut bytes = vec![0; 32768];
    bytes[0x100..0x104].copy_from_slice(&[0, 0xc3, 0x50, 1]);
    let logo = [
        0xce, 0xed, 0x66, 0x66, 0xcc, 0x0d, 0, 0x0b, 3, 0x73, 0, 0x83, 0, 0x0c, 0, 0x0d, 0, 8,
        0x11, 0x1f, 0x88, 0x89, 0, 0x0e, 0xdc, 0xcc, 0x6e, 0xe6, 0xdd, 0xdd, 0xd9, 0x99, 0xbb,
        0xbb, 0x67, 0x63, 0x6e, 0x0e, 0xec, 0xcc, 0xdd, 0xdc, 0x99, 0x9f, 0xbb, 0xb9, 0x33, 0x3e,
    ];
    bytes[0x104..0x134].copy_from_slice(&logo);
    bytes[0x134..0x140].copy_from_slice(b"EMUWIZ LOOP ");
    bytes[0x14d] = archivefs_core::gb_header_evidence::compute_header_checksum(&bytes).unwrap();
    bytes[0x150..0x152].copy_from_slice(&[0x18, 0xfe]);
    bytes
}

fn fixture(root: &Path, kind: &str) -> VerifiedGameFixture {
    let (name, bytes, platform, companions) = match kind {
        "gb" => ("Synthetic Pocket (USA).gb", gameboy_rom(), "Nintendo - Game Boy", Vec::new()),
        // A synthetic idle image, not a commercial game or a known-good dump.
        "vb" => ("Synthetic Virtual (USA).vb", [0, 0x68].repeat(256 * 1024), "Nintendo - Virtual Boy", Vec::new()),
        // A Super Magic Drive dump of the synthetic Mega Drive cartridge: an
        // extension the scanner re-inspects on every pass, so a scan that
        // cannot read the file is observed rather than served from cache.
        "smd" => ("Synthetic Drive (USA).smd", archivefs_core::synthetic_media::megadrive_smd(), "Sega - Mega Drive - Genesis", Vec::new()),
        "cue" => ("Synthetic Disc.cue", b"FILE \"Track 01 ; $.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\nFILE \"Track 02 audio.bin\" BINARY\nTRACK 02 AUDIO\nINDEX 01 00:00:00\n".to_vec(), "Sony - PlayStation", vec![("Track 01 ; $.bin", ps1_raw_bin_bytes(&ps1_iso_bytes())), ("Track 02 audio.bin", vec![0; 2352 * 8])]),
        _ => panic!("unknown journey"),
    };
    let borrowed: Vec<_> = companions
        .iter()
        .map(|(name, data)| (*name, data.as_slice()))
        .collect();
    let f =
        VerifiedGameFixture::build_at_with_game(root, name, &bytes, platform, &borrowed).unwrap();
    let fake = f.fake_retroarch("mGBA").unwrap();
    // Replace only this fixture's generated GBA core with the actual route's
    // core identity and extensions. No installed emulator is discovered.
    if kind != "cue" {
        fs::remove_file(&fake.core).unwrap();
        fs::remove_file(fake.root.join("info/mgba.info")).unwrap();
        let (stem, library, system, extensions) = match kind {
            "gb" => ("gambatte", "Gambatte", "Nintendo - Game Boy", "gb|gbc"),
            "smd" => (
                "genesis_plus_gx",
                "Genesis Plus GX",
                "Sega - Mega Drive - Genesis",
                "md|smd|gen|bin",
            ),
            _ => (
                "mednafen_vb",
                "Beetle VB",
                "Nintendo - Virtual Boy",
                "vb|vboy",
            ),
        };
        let core = fake.cores_dir.join(format!("{stem}_libretro.so"));
        let source = core.with_extension("c");
        fs::write(&source, format!("struct info {{ const char *n,*v,*e; _Bool a,b; }}; void retro_get_system_info(struct info *i) {{ i->n=\"{library}\"; i->v=\"1\"; i->e=\"{extensions}\"; }}\n")).unwrap();
        assert!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .arg(&core)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            fake.root.join(format!("info/{stem}.info")),
            format!("systemname = \"{system}\"\nsupported_extensions = \"{extensions}\"\n"),
        )
        .unwrap();
    } else {
        let profile = fake.config_dir().join("duckstation");
        fs::create_dir_all(profile.join("bios")).unwrap();
        fs::write(profile.join("bios/synthetic.bin"), b"abc").unwrap();
        fs::write(profile.join("settings.ini"), "[Main]\nSetupWizardIncomplete = false\n[BIOS]\nSearchDirectory = bios\nBIOSFilename = synthetic.bin\n").unwrap();
        let bios = root.join("catalogue/synthetic-ps1-bios.dat");
        fs::write(&bios, "<datafile><header><name>Sony - PlayStation - BIOS Images</name><description>synthetic test catalogue, not real firmware</description><author>Redump</author><homepage>redump.org</homepage></header><game name=\"Synthetic BIOS\"><rom name=\"synthetic.bin\" size=\"3\" crc=\"352441c2\" md5=\"900150983cd24fb0d6963f7d28e17f72\" sha1=\"a9993e364706816aba3e25717850c26c9cd0d89d\"/></game></datafile>").unwrap();
        use archivefs_core::dat::sources::*;
        let path = f.config_dir.join("dat_sources.toml");
        let config = load_dat_sources_config_from(&path).unwrap();
        let (mut registry, problems) = DatSourceRegistry::from_config(&config);
        assert!(problems.is_empty());
        registry
            .add(DatSourceEntry::new(
                "synthetic-ps1-bios".into(),
                "Synthetic PS1 BIOS fixture".into(),
                bios,
                DatSourceKind::File,
            ))
            .unwrap();
        save_dat_sources_config_to(path, &registry.to_config()).unwrap();
    }
    let executable = fake.executable.parent().unwrap().join(if kind == "cue" {
        "duckstation-qt"
    } else {
        "retroarch"
    });
    // The record is of the game's own launch. Save tracking also starts
    // RetroArch once, without a game, to measure its default folders
    // (`--config <probe> --max-frames=3`); that run is not a launch and is
    // not recorded, so it can never stand in for one or overwrite one.
    fs::write(&executable, format!("#!/bin/sh\nif [ \"$1\" = --config ] && [ \"$3\" = --max-frames=3 ] && [ \"$#\" = 3 ]; then exit 0; fi\nrec=\"{root}/launch-record\"\n/bin/mkdir -p \"$rec\"\nprintf '%s\\n' \"$@\" > \"$rec/args.txt\"\nprintf '%s\\n' \"$$\" > \"$rec/pid\"\n/bin/sleep 1\ncode=0\nif [ -f \"{root}/exit-code\" ]; then read code < \"{root}/exit-code\"; fi\nif [ \"$code\" != 0 ]; then printf 'synthetic emulator failure\\n' >&2; fi\nexit \"$code\"\n", root=root.display())).unwrap();
    archivefs_core::verified_game_fixture::compile_native_test_executable(
        &executable,
        &fs::read_to_string(&executable).unwrap(),
    )
    .unwrap();
    f
}

fn run(kind: &str) {
    run_scenarios(kind, None);
}

fn run_scenarios(kind: &str, only: Option<&[&str]>) {
    let owned = tempfile::tempdir().unwrap();
    let exported = std::env::var_os("EMUWIZ_THREE_LAUNCH_EXPORT").map(PathBuf::from);
    let base = exported
        .unwrap_or_else(|| owned.path().to_path_buf())
        .join(kind);
    let scenarios: &[&str] = if kind == "cue" {
        &[
            "plain",
            "failure",
            "stale",
            "missing",
            "ambiguous",
            "unsafe",
            "ordering",
        ]
    } else if kind == "smd" {
        &["plain", "stale-inspection"]
    } else {
        &["plain", "failure", "changed", "missing-core"]
    };
    let scenarios = only.unwrap_or(scenarios);
    let scenarios = if std::env::var_os("EMUWIZ_THREE_LAUNCH_BASELINE").is_some() {
        &["plain"][..]
    } else {
        scenarios
    };
    for scenario in scenarios {
        let root = base.join(scenario);
        let f = fixture(&root, kind);
        fs::write(root.join("retroarch/saves/preserved.srm"), b"existing save").unwrap();
        fs::write(
            root.join("retroarch/states/preserved.state"),
            b"existing state",
        )
        .unwrap();
        let config = root.join("retroarch/config");
        let bin = root.join("retroarch/bin");
        let before: Vec<_> = fs::read_dir(&f.games_dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                (p.clone(), fs::read(p).unwrap())
            })
            .collect();
        let protected = [
            root.join("retroarch/saves/preserved.srm"),
            root.join("retroarch/states/preserved.state"),
            root.join("retroarch/config/retroarch/retroarch.cfg"),
        ];
        let protected_before: Vec<_> = protected
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--nocapture", "--test-threads=1"])
            .env_clear()
            .envs(f.child_environment())
            .env("EMUWIZ_TEST_REAL_ENVIRONMENT", "1")
            // The full Blue fixture needs a normal application-sized stack;
            // libtest's child test thread defaults to only 2 MiB.
            .env("RUST_MIN_STACK", "8388608")
            .env("XDG_CONFIG_HOME", &config)
            .env("PATH", &bin)
            .env(ROOT, &root)
            .env(KIND, kind)
            .env(SCENARIO, scenario)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{kind}/{scenario}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{}", String::from_utf8_lossy(&output.stdout));
        for (path, bytes) in protected.iter().zip(protected_before) {
            assert_eq!(
                fs::read(path).unwrap(),
                bytes,
                "protected user file changed: {}",
                path.display()
            );
        }

        for (path, bytes) in &before {
            assert_eq!(
                fs::read(path).unwrap(),
                *bytes,
                "original changed: {}",
                path.display()
            );
        }
    }
}

#[test]
fn game_boy_blue_play_journey() {
    run("gb");
}
/// #437: X twice in Big Picture starts a ready game through the real Play
/// path (the recording fake RetroArch), a game whose core went missing is
/// refused by that same path, a Play pressed before the checks finish waits
/// for them, and one cancelled with Back never fires on a later visit.
#[test]
fn game_boy_big_picture_double_x_journey() {
    run_scenarios(
        "gb",
        Some(&[
            "big-picture",
            "big-picture-missing-core",
            "big-picture-unchecked",
            "big-picture-unchecked-cancel",
        ]),
    );
}
/// #437 on the ordinary Library shelf: X twice on a card that was never
/// checked waits for its checks and starts it through the real Play path; one
/// whose core went missing is refused there and never reaches the emulator.
#[test]
fn game_boy_library_double_x_journey() {
    run_scenarios(
        "gb",
        Some(&["library-double-x", "library-double-x-missing-core"]),
    );
}
/// Job 5: A on the game, A on its Play, then A on the Launch page's focused
/// Play starts a ready game through the same planner request as X twice; a
/// game whose core went missing is refused by it and never reaches the
/// emulator.
#[test]
fn game_boy_big_picture_focused_play_journey() {
    run_scenarios("gb", Some(&["bp-play", "bp-play-missing-core"]));
}

#[test]
fn virtual_boy_blue_play_journey() {
    run("vb");
}
#[test]
fn cue_bin_blue_play_journey() {
    run("cue");
}
/// A scan that cannot finish reading the cartridge withdraws Play in Blue
/// (the row keeps its platform and history, and says to rescan); a completed
/// rescan restores Play through the same readiness path.
#[test]
fn mega_drive_blue_play_journey_withdraws_readiness_after_an_incomplete_inspection() {
    run("smd");
}

/// Partial read -> stale evidence -> Play withdrawn -> completed retry ->
/// Play restored, through the real Blue Launch page. The fault is a file the
/// scan cannot open; the file itself is never changed.
fn stale_inspection_journey(f: &VerifiedGameFixture, root: &Path) {
    let row = || {
        archivefs_core::Database::open_read_only(&f.database_path)
            .unwrap()
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|row| row.absolute_path == f.rom_path)
            .expect("the cartridge is catalogued")
    };
    let scan = |reason: &str| {
        archivefs_core::scan_source_folder_at(
            &f.config_path,
            &f.database_path,
            &f.games_dir,
            reason,
        )
        .unwrap()
    };
    let before = row();
    assert_eq!(
        before.platform_source.as_deref(),
        Some("registry_detector"),
        "{before:?}"
    );
    assert_ne!(
        before.last_known_health,
        archivefs_core::ArchiveHealth::RetryAvailable.to_string()
    );

    // Play is offered while the evidence is current.
    let mut blue = Blue::open_game(f);
    blue.wait_for_readiness();
    blue.guard_executables(root);
    drop(blue);

    // A scan that cannot read the file.
    fs::set_permissions(&f.rom_path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&f.rom_path).is_ok() {
        // root can read anything; the refusal cannot be staged.
        fs::set_permissions(&f.rom_path, fs::Permissions::from_mode(0o644)).unwrap();
        return;
    }
    let summary = scan("journey-fault");
    fs::set_permissions(&f.rom_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        summary
            .platform_assignment_warnings
            .iter()
            .any(|(path, text)| path == &f.rom_path && text.contains("inspection incomplete")),
        "{:?}",
        summary.platform_assignment_warnings
    );
    let stale = row();
    assert_eq!(
        stale.last_known_health,
        archivefs_core::ArchiveHealth::RetryAvailable.to_string()
    );
    assert_eq!(
        stale.platform, before.platform,
        "the assignment is kept as history"
    );
    assert_eq!(stale.platform_source, before.platform_source);
    assert_eq!(stale.size_bytes, before.size_bytes);
    assert_eq!(
        stale.modified_time_unix_seconds,
        before.modified_time_unix_seconds
    );

    // The file reads fine again, but the catalogue's last inspection did not
    // finish: Blue must not offer Play from that evidence, and must say why
    // and what to do.
    let mut blue = Blue::open_game(f);
    blue.wait_until(|b| b.shown("Rescan to finish checking"), 25);
    assert!(
        !blue.saw(PLAY),
        "stale evidence authorised Play: {:?}",
        blue.seen
    );
    assert!(
        !blue
            .seen
            .iter()
            .any(|s| s.to_lowercase().contains("corrupt")),
        "{:?}",
        blue.seen
    );
    drop(blue);

    // The retry completes.
    let summary = scan("journey-retry");
    assert!(
        summary.platform_assignment_warnings.is_empty(),
        "{:?}",
        summary.platform_assignment_warnings
    );
    let restored = row();
    assert_ne!(
        restored.last_known_health,
        archivefs_core::ArchiveHealth::RetryAvailable.to_string()
    );
    assert_eq!(restored.platform, before.platform);
    let mut blue = Blue::open_game(f);
    blue.wait_for_readiness();
    blue.guard_executables(root);
    assert!(!blue.shown("Rescan to finish checking"), "{:?}", blue.last);
}

#[test]
fn child_entry() {
    let Some(root) = std::env::var_os(KIND).and_then(|_| std::env::var_os(ROOT)) else {
        return;
    };
    let root = PathBuf::from(root);
    let kind = std::env::var(KIND).unwrap();
    let scenario = std::env::var(SCENARIO).unwrap();
    let mut f = VerifiedGameFixture::reopen(&root).unwrap();
    f.games_dir = root.join(match kind.as_str() {
        "cue" => "games/psx",
        "gb" => "games/gb",
        "smd" => "games",
        _ => "games/vb",
    });
    f.rom_path = f.games_dir.join(match kind.as_str() {
        "gb" => "Synthetic Pocket (USA).gb",
        "vb" => "Synthetic Virtual (USA).vb",
        "smd" => "Synthetic Drive (USA).smd",
        _ => "Synthetic Disc.cue",
    });
    if scenario == "stale-inspection" {
        stale_inspection_journey(&f, &root);
        return;
    }
    let record = root.join("launch-record");
    if record.exists() {
        fs::remove_dir_all(&record).unwrap();
    }
    if scenario == "failure" {
        fs::write(root.join("exit-code"), "7\n").unwrap();
    } else if root.join("exit-code").exists() {
        fs::remove_file(root.join("exit-code")).unwrap();
    }
    let mut blue = if kind == "cue" {
        let report = archivefs_core::game_identity::inspect_catalogued_game_identity(
            &f.rom_path,
            Some("PSX"),
        );
        assert!(matches!(
            archivefs_core::launch::canonical_identity_from_game_report(&report).0,
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(_)
        ));
        Blue::open_game(&f)
    } else {
        Blue::open(&f)
    };
    let play = if kind == "cue" {
        "Launch duckstation"
    } else {
        PLAY
    };
    blue.wait_until(|b| b.shown(play), 25);
    if kind != "cue" {
        blue.guard_executables(&root);
    }
    if let Some(rest) = scenario.strip_prefix("library-double-x") {
        library_double_x(&mut blue, &root, &f.rom_path, &kind, !rest.is_empty());
        return;
    }
    if let Some(rest) = scenario.strip_prefix("bp-play") {
        big_picture_focused_play(&mut blue, &root, &f.rom_path, &kind, !rest.is_empty());
        return;
    }
    if let Some(rest) = scenario.strip_prefix("big-picture-unchecked") {
        big_picture_unchecked(&mut blue, &root, &f.rom_path, &kind, !rest.is_empty());
        return;
    }
    if let Some(rest) = scenario.strip_prefix("big-picture") {
        big_picture_double_x(&mut blue, &root, &f.rom_path, &kind, !rest.is_empty());
        return;
    }
    let mut restore = None;
    match scenario.as_str() {
        "changed" => {
            let old = fs::read(&f.rom_path).unwrap();
            let mut changed = old.clone();
            changed[1024] ^= 1;
            fs::write(&f.rom_path, changed).unwrap();
            restore = Some((f.rom_path.clone(), old));
        }
        "missing-core" => {
            let core = root.join(format!("retroarch/cores/{}_libretro.so", core_stem(&kind)));
            let old = fs::read(&core).unwrap();
            fs::remove_file(&core).unwrap();
            restore = Some((core, old));
        }
        "missing" => {
            let path = f.games_dir.join("Track 02 audio.bin");
            let old = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            restore = Some((path, old));
        }
        "ambiguous" => {
            fs::copy(&f.rom_path, f.games_dir.join("Second.cue")).unwrap();
        }
        "unsafe" => {
            let path = f.games_dir.join("Track 02 audio.bin");
            let old = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(f.games_dir.join("Track 01 ; $.bin"), &path).unwrap();
            restore = Some((path, old));
        }
        "stale" => {
            let path = f.games_dir.join("Track 02 audio.bin");
            let old = fs::read(&path).unwrap();
            let stamp = fs::metadata(&path).unwrap().modified().unwrap();
            let mut changed = old.clone();
            changed[0] ^= 1;
            fs::write(&path, changed).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(stamp))
                .unwrap();
            restore = Some((path, old));
        }
        "ordering" => {
            let old = fs::read(&f.rom_path).unwrap();
            fs::write(
                &f.rom_path,
                String::from_utf8(old.clone())
                    .unwrap()
                    .replace("TRACK 02", "TRACK 01"),
            )
            .unwrap();
            restore = Some((f.rom_path.clone(), old));
        }
        _ => {}
    }
    let refusing = !matches!(scenario.as_str(), "plain" | "failure");
    if kind == "cue" && refusing && scenario != "stale" {
        blue.paint();
        blue.wait_until(|b| !b.shown(play), 10);
    } else {
        blue.click(play);
        if refusing {
            blue.wait_until(
                |b| {
                    b.shown("not started")
                        || b.shown("could not")
                        || b.shown("failed")
                        || record.join("args.txt").exists()
                },
                20,
            );
        } else {
            blue.wait_until(
                |b| {
                    record.join("pid").exists()
                        && b.shown(if kind == "cue" {
                            "DuckStation running"
                        } else {
                            "RetroArch running"
                        })
                },
                20,
            );
            let pid = fs::read_to_string(record.join("pid")).unwrap();
            assert!(
                blue.shown(&format!("PID {}", pid.trim())),
                "{:?}",
                blue.last
            );
            let args = blue.wait_for_exit(&record);
            assert_eq!(Path::new(args.last().unwrap()), f.rom_path);
            if kind != "cue" {
                assert_core(
                    &args,
                    &root.join(format!("retroarch/cores/{}_libretro.so", core_stem(&kind))),
                );
            } else {
                assert_eq!(
                    args,
                    [
                        "-batch".to_string(),
                        "--".to_string(),
                        f.rom_path.display().to_string()
                    ]
                );
            }
            if scenario == "failure" {
                assert!(
                    blue.seen
                        .iter()
                        .any(|s| s.contains("stopped with an error") || s.contains("failed")),
                    "{:?}",
                    blue.seen
                );
            }
        }
    }
    if refusing {
        assert!(!record.join("args.txt").exists());
    }
    if scenario == "ambiguous" {
        fs::remove_file(f.games_dir.join("Second.cue")).unwrap();
    }
    if kind == "cue" && scenario == "stale" {
        blue.click("Recheck CUE/BIN files");
        assert!(
            !record.join("args.txt").exists(),
            "rechecking is not permission to launch"
        );
        blue.wait_until(|b| b.shown(play), 10);
        blue.click(play);
        blue.wait_for_exit(&record);
    }
    if kind == "cue" && scenario == "plain" {
        let first = fs::read_to_string(record.join("pid")).unwrap();
        blue.click("Launch DuckStation again (recheck)");
        blue.wait_until(
            |b| {
                fs::read_to_string(record.join("pid"))
                    .is_ok_and(|pid| !pid.is_empty() && pid != first)
                    && b.shown("DuckStation running")
            },
            20,
        );
        blue.wait_until(
            |b| {
                !b.app
                    .native_workflows
                    .as_ref()
                    .unwrap()
                    .app
                    .launch_standalone
                    .is_active()
            },
            20,
        );
        assert!(blue.shown("DuckStation exited normally"), "{:?}", blue.last);
    }
    if let Some((path, bytes)) = restore {
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            fs::remove_file(&path).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }
    println!(
        "BLUE_LAUNCH {kind}/{scenario}: ok; displayed={:?}",
        blue.seen
    );
}

fn double_x(blue: &mut Blue) {
    use crate::gui_v2::big_picture::nav::{Button, Control, PadEvent};
    let control = Control::Button(Button::West);
    for _ in 0..2 {
        let state = blue.app.big_picture.as_mut().expect("Big Picture is open");
        state.inject(PadEvent::Pressed { device: 1, control });
        state.inject(PadEvent::Released { device: 1, control });
        blue.paint();
    }
}

/// X twice on the game's card on the ordinary Library shelf.
fn library_double_x(blue: &mut Blue, root: &Path, rom: &Path, kind: &str, refused: bool) {
    use crate::gui_v2::big_picture::nav::{Button, Control, PadEvent};
    let record = root.join("launch-record");
    let core = root.join(format!("retroarch/cores/{}_libretro.so", core_stem(kind)));
    if refused {
        fs::remove_file(&core).unwrap();
    }
    let game = blue.game;
    let mut fresh = crate::gui_v2::native_workflows::NativeWorkflows::new(blue.context.clone());
    fresh.app.launch_retroarch.use_probe(Arc::new(TestProbe));
    blue.app.native_workflows = Some(Box::new(fresh));
    blue.app.router.current = Route::BrowsePlay;
    blue.paint();
    blue.app.focus_library_card_for_test(game);
    blue.paint();
    blue.paint();
    let control = Control::Button(Button::West);
    for _ in 0..2 {
        let shell = blue.app.pad_shell.as_mut().expect("the ordinary shell");
        shell.inject(PadEvent::Pressed { device: 1, control });
        shell.inject(PadEvent::Released { device: 1, control });
        blue.paint();
    }
    assert_eq!(
        blue.app.router.current,
        Route::Task {
            section: Section::Launch,
            game
        },
        "{:?}",
        blue.last
    );
    assert_eq!(
        blue.app.native_workflows.as_ref().unwrap().play_pending(),
        None,
        "its checks had not run, so nothing is queued"
    );
    if refused {
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(100));
            blue.paint();
        }
        assert!(
            !blue
                .app
                .native_workflows
                .as_ref()
                .unwrap()
                .launch_was_requested(game)
        );
        assert!(!record.join("args.txt").exists());
        return;
    }
    blue.wait_until(
        |b| b.app.native_workflows.as_ref().unwrap().play_offered(game),
        45,
    );
    assert!(
        !record.join("args.txt").exists(),
        "a press made before the checks passed never starts the game"
    );
    blue.app.router.current = Route::BrowsePlay;
    blue.paint();
    blue.app.focus_library_card_for_test(game);
    blue.paint();
    blue.paint();
    for _ in 0..2 {
        let shell = blue.app.pad_shell.as_mut().expect("the ordinary shell");
        shell.inject(PadEvent::Pressed { device: 1, control });
        shell.inject(PadEvent::Released { device: 1, control });
        blue.paint();
    }
    blue.wait_until(|_| record.join("args.txt").exists(), 45);
    blue.guard_executables(root);
    let args = fs::read_to_string(record.join("args.txt")).unwrap();
    let args: Vec<String> = args.lines().map(str::to_string).collect();
    assert_eq!(Path::new(args.last().unwrap()), rom);
    assert_core(&args, &core);
}

fn press(blue: &mut Blue, button: crate::gui_v2::big_picture::nav::Button) {
    use crate::gui_v2::big_picture::nav::{Control, PadEvent};
    let control = Control::Button(button);
    let state = blue.app.big_picture.as_mut().expect("Big Picture is open");
    state.inject(PadEvent::Pressed { device: 1, control });
    state.inject(PadEvent::Released { device: 1, control });
    blue.paint();
}

/// X twice straight from the shelf, before the game has ever been checked.
fn big_picture_unchecked(blue: &mut Blue, root: &Path, rom: &Path, kind: &str, cancel: bool) {
    use crate::gui_v2::big_picture::{Step, nav::Button};
    let record = root.join("launch-record");
    let game = blue.game;
    let step = |b: &Blue| b.app.big_picture.as_ref().map(|state| state.step());
    // A fresh start: no Launch page has been drawn, so nothing is selected or
    // checked, exactly as when Big Picture opens on a cold library. (Only the
    // disposable profile's probe is set, as `Blue::open_game` does.)
    let mut fresh = crate::gui_v2::native_workflows::NativeWorkflows::new(blue.context.clone());
    fresh.app.launch_retroarch.use_probe(Arc::new(TestProbe));
    blue.app.native_workflows = Some(Box::new(fresh));
    blue.app.router.current = Route::BrowsePlay;
    blue.app.enter_big_picture(&blue.context);
    blue.paint();
    double_x(blue);
    assert_eq!(step(blue), Some(Step::Launch(game)), "{:?}", blue.last);
    let pending = |b: &Blue| b.app.native_workflows.as_ref().unwrap().play_pending();
    assert_eq!(
        pending(blue),
        None,
        "the checks were still running, so nothing is queued: {:?}",
        blue.last
    );
    if cancel {
        // Back leaves the Launch page while the checks are still running.
        press(blue, Button::East);
        assert_eq!(step(blue), Some(Step::Game(game)));
        // Let the checks finish off the page, then come back with Start.
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(100));
            blue.paint();
        }
        press(blue, Button::Start);
        blue.wait_until(|b| b.shown(PLAY), 25);
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(100));
            blue.paint();
        }
        assert_eq!(pending(blue), None);
        assert!(
            !record.join("pid").exists(),
            "a cancelled Play never starts the game on a later visit"
        );
        blue.guard_executables(root);
        return;
    }
    blue.wait_until(
        |b| b.app.native_workflows.as_ref().unwrap().play_offered(game),
        45,
    );
    assert!(
        !record.join("pid").exists(),
        "a press made before the checks passed never starts the game"
    );
    blue.paint();
    let play = blue
        .app
        .big_picture
        .as_ref()
        .unwrap()
        .play_button()
        .unwrap();
    blue.context.memory_mut(|m| m.request_focus(play));
    blue.paint();
    press(blue, Button::South);
    blue.wait_until(|_| record.join("pid").exists(), 45);
    blue.guard_executables(root);
    blue.wait_until(
        |b| record.join("args.txt").exists() && step(b) == Some(Step::Browse),
        45,
    );
    let args = fs::read_to_string(record.join("args.txt")).unwrap();
    let args: Vec<String> = args.lines().map(str::to_string).collect();
    assert_eq!(Path::new(args.last().unwrap()), rom);
    assert_core(
        &args,
        &root.join(format!("retroarch/cores/{}_libretro.so", core_stem(kind))),
    );
}

fn big_picture_double_x(blue: &mut Blue, root: &Path, rom: &Path, kind: &str, refused: bool) {
    use crate::gui_v2::big_picture::{Step, nav::Button};
    let record = root.join("launch-record");
    if refused {
        let core = format!("retroarch/cores/{}_libretro.so", core_stem(kind));
        fs::remove_file(root.join(core)).unwrap();
    }
    blue.app.enter_big_picture(&blue.context);
    blue.paint();
    blue.paint();
    double_x(blue);
    let game = blue.game;
    let step = |b: &Blue| b.app.big_picture.as_ref().map(|state| state.step());
    assert_eq!(step(blue), Some(Step::Launch(game)), "{:?}", blue.last);
    if refused {
        // Nothing was queued before the checks answered: press Play now.
        blue.wait_until(
            |b| b.app.native_workflows.as_ref().unwrap().play_offered(game),
            20,
        );
        blue.paint();
        let play = blue
            .app
            .big_picture
            .as_ref()
            .unwrap()
            .play_button()
            .unwrap();
        blue.context.memory_mut(|m| m.request_focus(play));
        blue.paint();
        press(blue, Button::South);
        blue.wait_until(
            |b| {
                b.shown("not started")
                    || b.shown("could not")
                    || b.shown("failed")
                    || record.join("args.txt").exists()
            },
            20,
        );
        assert!(
            !record.join("args.txt").exists(),
            "a refused game never reaches the emulator"
        );
    } else {
        // X twice before the shelf's checks answered opens the Launch step
        // with Play off; nothing starts until the checks pass and Play is
        // pressed.
        blue.wait_until(
            |b| b.app.native_workflows.as_ref().unwrap().play_offered(game),
            20,
        );
        assert!(
            !record.join("pid").exists(),
            "a press made before the checks passed never starts the game"
        );
        blue.paint();
        let play = blue
            .app
            .big_picture
            .as_ref()
            .unwrap()
            .play_button()
            .unwrap();
        blue.context.memory_mut(|m| m.request_focus(play));
        blue.paint();
        press(blue, Button::South);
        blue.wait_until(|_| record.join("pid").exists(), 20);
        // The session ends back on the shelf, which says the game closed (the
        // recording emulator exits at once, so it reads as a quick close).
        blue.wait_until(
            |b| record.join("args.txt").exists() && step(b) == Some(Step::Browse),
            45,
        );
        assert!(
            blue.shown("Synthetic Pocket (USA) closed"),
            "{:?}",
            blue.last
        );
        let args: Vec<String> = fs::read_to_string(record.join("args.txt"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(Path::new(args.last().unwrap()), rom);
        assert_core(
            &args,
            &root.join(format!("retroarch/cores/{}_libretro.so", core_stem(kind))),
        );
    }
}

fn big_picture_focused_play(blue: &mut Blue, root: &Path, rom: &Path, kind: &str, refused: bool) {
    use crate::gui_v2::big_picture::{
        Step,
        nav::{Button, Control, Direction, PadEvent},
    };
    let record = root.join("launch-record");
    if refused {
        let core = format!("retroarch/cores/{}_libretro.so", core_stem(kind));
        fs::remove_file(root.join(core)).unwrap();
    }
    blue.app.enter_big_picture(&blue.context);
    blue.paint();
    blue.paint();
    let game = blue.game;
    let step = |b: &Blue| b.app.big_picture.as_ref().map(|state| state.step());
    if refused {
        // The shelf has no answer yet, so Start offers Play on the Launch
        // page; the planner must still refuse it there.
        press(blue, Button::Start);
    } else {
        press(blue, Button::South);
        assert_eq!(step(blue), Some(Step::Game(game)), "{:?}", blue.last);
        blue.paint();
        press(blue, Button::South);
    }
    assert_eq!(step(blue), Some(Step::Launch(game)), "{:?}", blue.last);
    blue.paint();
    let play = blue.app.big_picture.as_ref().unwrap().play_button();
    assert!(play.is_some(), "{:?}", blue.last);
    assert!(
        !record.join("pid").exists(),
        "opening the page starts nothing"
    );
    // Play is off until the checks answer; then it takes focus. (With the
    // core removed after the scan, the checks still say Ready: the launch's
    // own final checks refuse it below.)
    blue.wait_until(
        |b| b.app.native_workflows.as_ref().unwrap().play_offered(game),
        20,
    );
    blue.paint();
    blue.paint();
    assert_eq!(blue.context.memory(|m| m.focused()), play, "Play has focus");
    if !refused {
        // Down reaches the page's own controls; Up walks back to Play.
        let focused = |b: &Blue| b.context.memory(|m| m.focused());
        let walk = |blue: &mut Blue, direction: Direction| {
            let control = Control::Direction(direction);
            let state = blue.app.big_picture.as_mut().expect("Big Picture is open");
            state.inject(PadEvent::Pressed { device: 1, control });
            state.inject(PadEvent::Released { device: 1, control });
            blue.paint();
            blue.paint();
        };
        walk(blue, Direction::Down);
        assert!(
            focused(blue).is_some() && focused(blue) != play,
            "{:?}",
            blue.last
        );
        for _ in 0..40 {
            if focused(blue) == play {
                break;
            }
            walk(blue, Direction::Up);
        }
        assert_eq!(focused(blue), play, "Up comes back to Play");
    }
    press(blue, Button::South);
    if refused {
        blue.wait_until(
            |b| {
                b.shown("cannot start")
                    || b.shown("not started")
                    || b.shown("could not")
                    || b.shown("failed")
                    || record.join("args.txt").exists()
            },
            20,
        );
        assert!(
            !record.join("args.txt").exists(),
            "a refused game never reaches the emulator"
        );
        return;
    }
    blue.wait_until(|_| record.join("pid").exists(), 20);
    blue.guard_executables(root);
    blue.wait_until(
        |b| record.join("args.txt").exists() && step(b) == Some(Step::Browse),
        45,
    );
    let args: Vec<String> = fs::read_to_string(record.join("args.txt"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(Path::new(args.last().unwrap()), rom);
    assert_core(
        &args,
        &root.join(format!("retroarch/cores/{}_libretro.so", core_stem(kind))),
    );
}

fn ps1_iso_bytes() -> Vec<u8> {
    const ISO_SECTOR_SIZE: usize = 2_048;
    const SECTORS: usize = 24;

    fn directory_record(name: &[u8], extent: u32, size: u32, directory: bool) -> Vec<u8> {
        let length = 33 + name.len() + usize::from(name.len().is_multiple_of(2));
        let mut record = vec![0_u8; length];
        record[0] = length as u8;
        record[2..6].copy_from_slice(&extent.to_le_bytes());
        record[6..10].copy_from_slice(&extent.to_be_bytes());
        record[10..14].copy_from_slice(&size.to_le_bytes());
        record[14..18].copy_from_slice(&size.to_be_bytes());
        record[25] = if directory { 2 } else { 0 };
        record[28..30].copy_from_slice(&1_u16.to_le_bytes());
        record[30..32].copy_from_slice(&1_u16.to_be_bytes());
        record[32] = name.len() as u8;
        record[33..33 + name.len()].copy_from_slice(name);
        record
    }

    let mut iso = vec![0_u8; SECTORS * ISO_SECTOR_SIZE];
    let pvd = 16 * ISO_SECTOR_SIZE;
    iso[pvd] = 1;
    iso[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
    iso[pvd + 6] = 1;
    let root = directory_record(&[0], 20, ISO_SECTOR_SIZE as u32, true);
    iso[pvd + 156..pvd + 156 + root.len()].copy_from_slice(&root);
    let terminator = 17 * ISO_SECTOR_SIZE;
    iso[terminator] = 255;
    iso[terminator + 1..terminator + 6].copy_from_slice(b"CD001");
    iso[terminator + 6] = 1;

    let cnf = b"BOOT = cdrom:\\SLUS_123.45;1\r\nTCB = 4\r\n";
    let root_offset = 20 * ISO_SECTOR_SIZE;
    let cnf_record = directory_record(b"SYSTEM.CNF;1", 21, cnf.len() as u32, false);
    iso[root_offset..root_offset + cnf_record.len()].copy_from_slice(&cnf_record);

    let cnf_offset = 21 * ISO_SECTOR_SIZE;
    iso[cnf_offset..cnf_offset + cnf.len()].copy_from_slice(cnf);
    let executable_name = b"SLUS_123.45;1";
    let executable_record = directory_record(executable_name, 22, 12, false);
    let executable_record_offset = root_offset + cnf_record.len();
    iso[executable_record_offset..executable_record_offset + executable_record.len()]
        .copy_from_slice(&executable_record);
    let executable_offset = 22 * ISO_SECTOR_SIZE;
    iso[executable_offset..executable_offset + 12].copy_from_slice(b"PS-X EXE\0\0\0\0");
    iso
}

fn ps1_raw_bin_bytes(image: &[u8]) -> Vec<u8> {
    use archivefs_core::raw_cd_sector::{
        LOGICAL_BLOCK_BYTES, MODE1_USER_DATA_OFFSET, RAW_SECTOR_BYTES, SYNC_PATTERN,
    };

    image
        .chunks_exact(LOGICAL_BLOCK_BYTES)
        .flat_map(|logical| {
            let mut sector = [0_u8; RAW_SECTOR_BYTES];
            sector[..SYNC_PATTERN.len()].copy_from_slice(&SYNC_PATTERN);
            sector[15] = 1;
            sector[MODE1_USER_DATA_OFFSET..MODE1_USER_DATA_OFFSET + LOGICAL_BLOCK_BYTES]
                .copy_from_slice(logical);
            sector
        })
        .collect()
}

/// The stub core each cartridge journey installs.
fn core_stem(kind: &str) -> &'static str {
    match kind {
        "gb" => "gambatte",
        "smd" => "genesis_plus_gx",
        _ => "mednafen_vb",
    }
}
