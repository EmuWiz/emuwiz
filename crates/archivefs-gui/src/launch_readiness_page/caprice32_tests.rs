use super::*;
use archivefs_core::launch::{
    CandidatePreference, FirmwareReadiness, LaunchBlocker, LaunchBlockerKind, LaunchContentRef,
    LaunchWarning,
};
use std::os::unix::fs::PermissionsExt;

/// The game key the test catalogue "matches". Real identity comes only from
/// a whole-file catalogue (DAT) match; this stands in for it in tests only.
const KEY: &str = "tosec-cpc-sha1:0123456789abcdef0123456789abcdef01234567";

struct Fixture {
    dir: tempfile::TempDir,
    paths: Caprice32Paths,
    program: PathBuf,
    game: PathBuf,
    plan: LaunchPlan,
}

fn dsk_bytes() -> Vec<u8> {
    let mut bytes = vec![0x22; 8192];
    bytes[..21].copy_from_slice(b"MV - CPCEMU Disk-File");
    bytes
}

/// The test catalogue holds one entry: `key` for exactly `bytes`.
fn catalogue_entry(key: &str, bytes: &[u8]) {
    use sha2::{Digest, Sha256};
    let sha: [u8; 32] = Sha256::digest(bytes).into();
    TEST_CATALOGUE.with(|slot| *slot.borrow_mut() = Some((key.into(), sha)));
}

fn write_program(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn candidate(game: &Path, profile_id: &str) -> LaunchCandidate {
    LaunchCandidate {
        target: LaunchTarget::Standalone {
            adapter_id: ADAPTER_KEY,
            profile_id: profile_id.into(),
            profile_path: None,
        },
        content: LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(game.to_owned()),
            requires_mount: false,
            provenance: "test".into(),
        },
        firmware: FirmwareReadiness::PresentUnverified,
        blockers: vec![],
        warnings: vec![LaunchWarning::new(
            LaunchWarningKind::FirmwarePresentUnverified,
            "required firmware is present but its contents were not verified",
        )],
        readiness: LaunchReadiness::ReadyWithWarnings,
        preference: CandidatePreference::SoleEligible,
    }
}

impl Fixture {
    /// A complete setup around a stand-in Caprice32 that exits with `code`,
    /// in a scratch install with its own `rom/` folder.
    fn new(code: i32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let install = root.join("install");
        std::fs::create_dir_all(install.join("rom")).unwrap();
        let program = install.join("cap32");
        write_program(&program, &format!("exit {code}"));
        for name in ["cpc6128.rom", "amsdos.rom"] {
            std::fs::write(install.join("rom").join(name), vec![0x31; 16384]).unwrap();
        }
        let game = root.join("Fixture Game (Side A).dsk");
        std::fs::write(&game, dsk_bytes()).unwrap();
        let paths = Caprice32Paths {
            setup_file: root.join("config/caprice32_setup.json"),
            seed_directory: root.join("data/caprice32"),
        };
        for edit in [
            Edit::Executable(Some(program.clone())),
            Edit::Machine(Caprice32Machine::Cpc6128),
            Edit::AcceptUnverified(true),
            Edit::AcknowledgeDisposable(true),
        ] {
            apply_edit(&paths, None, edit).unwrap();
        }
        let (_, resolution) = resolve_from(&paths).unwrap();
        assert!(resolution.eligible(), "{:?}", resolution.blockers);
        TEST_PATHS.with(|slot| *slot.borrow_mut() = Some(paths.clone()));
        catalogue_entry(KEY, &dsk_bytes());
        let plan = LaunchPlan {
            platform_id: Some(PLATFORM_ID.into()),
            game_key: Some(KEY.into()),
            candidates: vec![candidate(&game, &resolution.profile_id().unwrap())],
            summary: Default::default(),
            media_topology: None,
        };
        Self {
            dir,
            paths,
            program,
            game,
            plan,
        }
    }
    fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }
    fn run(&self, request: Request) -> Result<Box<LaunchedCaprice32>, String> {
        let base = self.root().join("run");
        std::fs::create_dir_all(&base).unwrap();
        request.execute_with(&self.paths, None, || SandboxManager::open(&base))
    }
}

fn wait(launched: &mut LaunchedCaprice32) -> Option<i32> {
    for _ in 0..2000 {
        if let Some(report) = launched.process.process.poll() {
            return report.status.as_ref().ok().and_then(|status| status.code());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("stand-in emulator did not exit")
}

fn wait_cleanup(launched: &LaunchedCaprice32) -> CleanupOutcome {
    for _ in 0..2000 {
        let outcome = launched.process.cleanup_outcome();
        if outcome != CleanupOutcome::Running {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("workspace cleanup never finished")
}

fn blue_input(plan: &LaunchPlan) -> LaunchReadinessInput {
    LaunchReadinessInput::Plan {
        plan: plan.clone(),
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
        shadps4: None,
    }
}

fn is_caprice32_launch(action: &GamerPlayAction) -> bool {
    matches!(
        action,
        GamerPlayAction::Launch(request)
            if matches!(**request, TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Caprice32(_)))
    )
}

fn blue_request(plan: &LaunchPlan) -> Request {
    let GamerPlayAction::Launch(request) = gamer_play_action(&blue_input(plan)) else {
        panic!("Blue Play must offer the Caprice32 launch")
    };
    let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Caprice32(request)) = *request
    else {
        panic!("not a Caprice32 request")
    };
    request
}

fn ready_context(fixture: &Fixture) -> OfferContext {
    let (_, resolution) = resolve_from(&fixture.paths).unwrap();
    OfferContext {
        reason: resolution.first_blocker(),
        executable: resolution.executable_identity,
    }
}

#[test]
fn a_verified_cpc_disk_reaches_blue_play_with_every_caveat() {
    let fixture = Fixture::new(0);
    let GamerPlayAction::Launch(request) = gamer_play_action(&blue_input(&fixture.plan)) else {
        panic!("Blue Play must offer the Caprice32 launch")
    };
    assert_eq!(request.adapter_name(), "Caprice32");
    assert_eq!(
        request.unverified_status_label(),
        "Ready, temporary session, firmware unverified"
    );
    let warnings = request.unverified_warnings();
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("catalogue-verified"))
    );
    assert!(warnings.iter().any(|line| line.contains("cannot verify")));
    assert!(warnings.iter().any(|line| line.contains("discarded")));
    // Measured (4.6.0): cap32 writes a changed disk only from its F1 menu;
    // the page says so and names the steps (owner instruction 12).
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("does not write a game's saves"))
    );
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("press F1, choose Load/Save, then Save, Drive A"))
    );
    assert!(MANUAL_SAVE.contains("press F1, choose Load/Save, then Save, Drive A"));
    // Without a found command the user is told what to type.
    assert!(warnings.iter().any(|line| line.contains("|TAPE then RUN")));
}

#[test]
fn the_running_view_says_what_was_typed_or_what_to_type() {
    use archivefs_core::launch::caprice32::Caprice32Autostart;
    assert_eq!(
        start_line(Some(&Caprice32Autostart::Run("720D".into()))),
        "Caprice32 types run\"720D after reset, as found in the disk's directory."
    );
    assert!(start_line(Some(&Caprice32Autostart::Cpm)).contains("|cpm"));
    assert!(start_line(None).contains("BASIC prompt"));
}

#[test]
fn blue_play_refuses_unverified_identity_other_formats_and_archives() {
    let fixture = Fixture::new(0);
    let plan = &fixture.plan;
    // RetroArch's launch-only key: the platform is known, identity is not.
    let mut unverified = plan.clone();
    unverified.game_key = Some("unverified:fixture-game:1111222233334444".into());
    let mut keyless = plan.clone();
    keyless.game_key = None;
    // A resolved key that is not a TOSEC CPC catalogue key is not enough.
    let mut other_key = plan.clone();
    other_key.game_key = Some("romm:12345".into());
    let mut spectrum = plan.clone();
    spectrum.platform_id = Some("ZX Spectrum".into());
    let mut archive = plan.clone();
    archive.candidates[0].content.container = Some(LaunchContainerKind::Archive);
    let mut mounted = plan.clone();
    mounted.candidates[0].content.requires_mount = true;
    let mut ipf = plan.clone();
    ipf.candidates[0].content.resolved_path = Some(fixture.root().join("Game.ipf"));
    let mut relative = plan.clone();
    relative.candidates[0].content.resolved_path = Some("Game.dsk".into());
    let mut other_warning = plan.clone();
    other_warning.candidates[0]
        .warnings
        .push(LaunchWarning::new(
            LaunchWarningKind::RetroArchSaveDirectoryUnusable,
            "unrelated",
        ));
    for refused in [
        unverified,
        keyless,
        other_key,
        spectrum,
        archive,
        mounted,
        ipf,
        relative,
        other_warning,
    ] {
        assert!(
            !is_caprice32_launch(&gamer_play_action(&blue_input(&refused))),
            "{refused:?}"
        );
        assert!(
            Request::offer(&refused, &refused.candidates[0], || ready_context(&fixture)).is_err(),
            "{refused:?}"
        );
    }
}

#[test]
fn without_a_catalogue_match_the_click_refuses_and_nothing_starts() {
    let fixture = Fixture::new(0);
    let marker = fixture.root().join("ran");
    write_program(
        &fixture.program,
        &format!("touch '{}'\nexit 0", marker.display()),
    );
    // The program changed, so the offer is taken afresh.
    let request = blue_request(&fixture.plan);
    TEST_CATALOGUE.with(|slot| *slot.borrow_mut() = None);
    let error = fixture.run(request.clone()).err().unwrap();
    assert!(error.starts_with("Caprice32 was not started"), "{error}");
    assert!(error.contains("catalogue-verified"), "{error}");
    // These exact bytes catalogued as a different game are refused too.
    catalogue_entry(
        "tosec-cpc-sha1:ffffffffffffffffffffffffffffffffffffffff",
        &dsk_bytes(),
    );
    let error = fixture.run(request).err().unwrap();
    assert!(
        error.contains("not the game Play was offered for"),
        "{error}"
    );
    assert!(!marker.exists(), "the emulator never ran");
}

#[test]
fn an_incomplete_setup_blocks_play_and_names_caprice32_and_the_reason() {
    let fixture = Fixture::new(0);
    let mut blocked = fixture.plan.clone();
    blocked.candidates[0].readiness = LaunchReadiness::Blocked;
    blocked.candidates[0].preference = CandidatePreference::Undetermined;
    blocked.candidates[0].firmware = FirmwareReadiness::Missing;
    blocked.candidates[0].warnings.clear();
    blocked.candidates[0].blockers = vec![LaunchBlocker::new(
        LaunchBlockerKind::RequiredFirmwareMissing,
        "required firmware/BIOS is missing",
    )];
    let GamerPlayAction::BlockedTyped(blocker) = gamer_play_action(&blue_input(&blocked)) else {
        panic!("a blocked setup must never launch")
    };
    assert_eq!(blocker.kind, GamerBlockerKind::EmulatorSetupIncomplete);
    assert_eq!(blocker.heading(), "Caprice32 needs setup");
    let offer = Request::offer(&blocked, &blocked.candidates[0], || OfferContext {
        reason: Some("Caprice32 needs cpc6128.rom in /x/rom.".into()),
        executable: None,
    });
    assert_eq!(
        offer.err().as_deref(),
        Some("Caprice32 needs cpc6128.rom in /x/rom.")
    );
}

#[test]
fn a_missing_rom_is_a_visible_blocker_in_the_setup() {
    let fixture = Fixture::new(0);
    std::fs::remove_file(fixture.root().join("install/rom/amsdos.rom")).unwrap();
    let (_, resolution) = resolve_from(&fixture.paths).unwrap();
    assert_eq!(resolution.firmware, FirmwareReadiness::Missing);
    let reason = resolution.first_blocker().unwrap();
    assert!(reason.contains("amsdos.rom"), "{reason}");
    let input = standalone_profile_input().unwrap();
    assert!(!input.eligible);
    assert_eq!(input.firmware, FirmwareReadiness::Missing);
}

#[test]
fn a_blue_request_runs_reports_exit_cleans_up_relaunches_and_never_writes_the_game() {
    for code in [0, 7] {
        let fixture = Fixture::new(code);
        let request = blue_request(&fixture.plan);
        let before = std::fs::read(&fixture.game).unwrap();
        for _ in 0..2 {
            let mut launched = fixture.run(request.clone()).unwrap();
            assert_eq!(wait(&mut launched), Some(code));
            let cleanup = wait_cleanup(&launched);
            assert_eq!(exit_failure(&launched).is_some(), code != 0);
            if code == 0 {
                assert_eq!(cleanup, CleanupOutcome::Removed);
                assert!(!launched.workspace.exists());
            } else {
                let detail = exit_failure(&launched).unwrap();
                assert!(
                    detail.contains("Caprice32 started, then stopped with an error"),
                    "{detail}"
                );
            }
        }
        assert_eq!(std::fs::read(&fixture.game).unwrap(), before);
        assert_eq!(
            std::fs::read(fixture.root().join("install/rom/cpc6128.rom")).unwrap(),
            vec![0x31; 16384]
        );
        assert!(!fixture.root().join("install/cap32.cfg").exists());
    }
}

#[test]
fn a_game_changed_after_play_was_offered_is_refused_at_click_time() {
    let fixture = Fixture::new(0);
    let request = blue_request(&fixture.plan);
    let mut bytes = dsk_bytes();
    bytes[4000] ^= 0xff;
    std::fs::write(&fixture.game, bytes).unwrap();
    // The catalogue matched the bytes Play was offered for, not these.
    let error = fixture.run(request).err().unwrap();
    assert!(error.starts_with("Caprice32 was not started"), "{error}");
    assert!(error.contains("catalogue-verified"), "{error}");
    assert!(
        !fixture.root().join("run/emuwiz/launch").exists()
            || std::fs::read_dir(fixture.root().join("run/emuwiz/launch"))
                .unwrap()
                .filter_map(Result::ok)
                .all(|entry| !entry.file_type().unwrap().is_dir()),
        "no workspace was created"
    );
}

#[test]
fn firmware_or_program_changed_after_offer_cannot_launch() {
    let fixture = Fixture::new(0);
    let request = blue_request(&fixture.plan);
    std::fs::write(
        fixture.root().join("install/rom/cpc6128.rom"),
        vec![0x99; 16384],
    )
    .unwrap();
    let error = fixture.run(request.clone()).err().unwrap();
    assert!(error.contains("not the files you accepted"), "{error}");
    std::fs::write(
        fixture.root().join("install/rom/cpc6128.rom"),
        vec![0x31; 16384],
    )
    .unwrap();
    // The program is replaced after the offer.
    let marker = fixture.root().join("ran");
    let replacement = fixture.root().join("install/cap32.new");
    write_program(
        &replacement,
        &format!("touch '{}'\nexit 0", marker.display()),
    );
    std::fs::rename(&replacement, &fixture.program).unwrap();
    let error = fixture.run(request.clone()).err().unwrap();
    assert!(error.contains("program changed"), "{error}");
    std::fs::remove_file(&fixture.program).unwrap();
    let error = fixture.run(request).err().unwrap();
    assert!(error.contains("not installed"), "{error}");
    assert!(!marker.exists());
}

#[test]
fn setup_edits_validate_the_program_and_bind_rom_consent() {
    let fixture = Fixture::new(0);
    let link = fixture.root().join("caprice32-link");
    std::os::unix::fs::symlink(&fixture.program, &link).unwrap();
    let error = apply_edit(&fixture.paths, None, Edit::Executable(Some(link))).unwrap_err();
    assert!(error.contains("symbolic link"), "{error}");
    // Withdrawing consent, then a ROM change, then accepting again records
    // the new bytes.
    apply_edit(&fixture.paths, None, Edit::AcceptUnverified(false)).unwrap();
    let (setup, _) = resolve_from(&fixture.paths).unwrap();
    assert!(setup.accepted_roms.is_empty());
    std::fs::write(
        fixture.root().join("install/rom/amsdos.rom"),
        vec![0x55; 16384],
    )
    .unwrap();
    apply_edit(&fixture.paths, None, Edit::AcceptUnverified(true)).unwrap();
    let (setup, resolution) = resolve_from(&fixture.paths).unwrap();
    assert!(resolution.eligible(), "{:?}", resolution.blockers);
    assert_eq!(setup.accepted_roms, resolution.current_roms);
    // Accepting while a ROM is missing changes nothing.
    std::fs::remove_file(fixture.root().join("install/rom/amsdos.rom")).unwrap();
    let error = apply_edit(&fixture.paths, None, Edit::AcceptUnverified(true)).unwrap_err();
    assert!(error.contains("Nothing was changed"), "{error}");
}

#[test]
fn an_unavailable_workspace_is_a_readable_refusal() {
    let fixture = Fixture::new(0);
    let request = blue_request(&fixture.plan);
    let missing = fixture.root().join("no-such-base");
    let error = request
        .execute_with(&fixture.paths, None, || SandboxManager::open(&missing))
        .err()
        .unwrap();
    assert!(
        error.contains("temporary launch workspace is unavailable"),
        "{error}"
    );
}

#[test]
fn cleanup_outcomes_are_reported_in_words() {
    assert_eq!(cleanup_line(&CleanupOutcome::Running), None);
    assert!(
        cleanup_line(&CleanupOutcome::Removed)
            .unwrap()
            .contains("removed")
    );
    let refused = cleanup_line(&CleanupOutcome::Refused {
        path: "/tmp/ws".into(),
        reason: "busy".into(),
    })
    .unwrap();
    assert!(refused.contains("were not changed"), "{refused}");
}

#[test]
fn the_setup_panel_draws_without_starting_or_changing_anything() {
    let fixture = Fixture::new(0);
    let before = std::fs::read(&fixture.paths.setup_file).unwrap();
    let mut state = StandaloneLaunchState::default();
    let ctx = egui::Context::default();
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_offer(ui, &mut state, Err("Choose the CPC model".into()));
        });
    });
    assert!(!state.is_active());
    assert!(state.caprice32.message.is_none());
    assert_eq!(std::fs::read(&fixture.paths.setup_file).unwrap(), before);
}

fn retroarch_cap32_candidate(game: &Path, preference: CandidatePreference) -> LaunchCandidate {
    use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    LaunchCandidate {
        target: LaunchTarget::RetroArchCore {
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            platform_id: PLATFORM_ID,
            core_stem: "cap32".into(),
        },
        content: LaunchContentRef {
            kind: None,
            container: Some(LaunchContainerKind::PlainFile),
            resolved_path: Some(game.to_owned()),
            requires_mount: false,
            provenance: "test".into(),
        },
        firmware: FirmwareReadiness::NotRequired,
        blockers: vec![],
        warnings: vec![],
        readiness: LaunchReadiness::Ready,
        preference,
    }
}

/// RetroArch's cap32 route is the automatic one: a ready native Caprice32
/// beside it never takes Play, and launches only once explicitly chosen.
#[test]
fn native_caprice32_never_takes_play_from_retroarch_cap32() {
    let fixture = Fixture::new(0);
    let mut both = fixture.plan.clone();
    both.candidates[0].preference = CandidatePreference::Undetermined;
    both.candidates.insert(
        0,
        retroarch_cap32_candidate(&fixture.game, CandidatePreference::SoleEligible),
    );
    assert!(!is_caprice32_launch(&gamer_play_action(&blue_input(&both))));
    assert!(caprice32_launchable(&both, &both.candidates[1]));
    let mut chosen = both.clone();
    chosen.candidates[0].preference = CandidatePreference::Undetermined;
    chosen.candidates[1].preference = CandidatePreference::Remembered;
    assert!(is_caprice32_launch(&gamer_play_action(&blue_input(
        &chosen
    ))));
    // Tied other routes never let native win by default either.
    let mut tied = fixture.plan.clone();
    tied.candidates[0].preference = CandidatePreference::Undetermined;
    for _ in 0..2 {
        let mut tie = retroarch_cap32_candidate(&fixture.game, CandidatePreference::Undetermined);
        tie.warnings.push(LaunchWarning::new(
            LaunchWarningKind::MultipleEligibleProfiles,
            "more than one eligible profile exists for this platform and none is remembered",
        ));
        tie.readiness = LaunchReadiness::ReadyWithWarnings;
        tied.candidates.insert(0, tie);
    }
    assert!(!is_caprice32_launch(&gamer_play_action(&blue_input(&tied))));
}

#[test]
fn tests_never_see_the_developers_own_setup() {
    TEST_PATHS.with(|slot| *slot.borrow_mut() = None);
    let Snapshot::Current(Ok((setup, resolution))) = current() else {
        panic!("tests resolve synchronously")
    };
    assert_eq!(setup, Caprice32Setup::default());
    assert!(resolution.discovered.is_empty());
    assert!(standalone_profile_input().is_none());
}

#[test]
fn an_unchecked_setup_is_blocked_with_a_truthful_reason_and_cannot_launch() {
    let fixture = Fixture::new(0);
    let unknown = unknown_profile_input();
    assert!(!unknown.eligible);
    let mut plan = fixture.plan.clone();
    plan.candidates[0].target = LaunchTarget::Standalone {
        adapter_id: ADAPTER_KEY,
        profile_id: unknown.profile_id.clone(),
        profile_path: None,
    };
    plan.candidates[0].readiness = LaunchReadiness::Blocked;
    plan.candidates[0].warnings.clear();
    plan.candidates[0].blockers = vec![LaunchBlocker::new(
        LaunchBlockerKind::ProfileIneligible,
        "the discovered profile is not eligible",
    )];
    for (reason, checking) in [(CHECKING, true), (UNAVAILABLE, false)] {
        let offer = Request::offer(&plan, &plan.candidates[0], || OfferContext {
            reason: Some(reason.into()),
            executable: None,
        });
        let shown = offer.err().unwrap();
        assert_eq!(shown, reason);
        assert_eq!(is_checking(&shown), checking);
    }
    // A request forged for the placeholder profile is refused at click.
    let mut forged = fixture.plan.clone();
    forged.candidates[0].target = plan.candidates[0].target.clone();
    let request =
        Request::offer(&forged, &forged.candidates[0], || ready_context(&fixture)).unwrap();
    assert!(fixture.run(request).is_err());
}

/// #753 acceptance: a Caprice32 that is not on PATH could not be chosen from
/// Blue, because no candidate (and so no setup panel) existed until a program
/// was found. Emulator Setup's program choice saves the same setting.
#[test]
fn a_program_off_path_chosen_in_emulator_setup_makes_caprice32_a_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("elsewhere")).unwrap();
    let program = root.join("elsewhere/cap32");
    write_program(&program, "exit 0");
    let paths = Caprice32Paths {
        setup_file: root.join("config/caprice32_setup.json"),
        seed_directory: root.join("data/caprice32"),
    };
    TEST_PATHS.with(|slot| *slot.borrow_mut() = Some(paths.clone()));
    // Tests have no PATH: nothing is found, so nothing is offered.
    assert!(standalone_profile_input().is_none());
    assert_eq!(selected_program(), None);
    // A relative or linked path is refused and nothing is saved.
    assert!(select_program(PathBuf::from("cap32")).is_err());
    let link = root.join("cap32-link");
    std::os::unix::fs::symlink(&program, &link).unwrap();
    assert!(select_program(link).is_err());
    assert!(standalone_profile_input().is_none());
    // The real program file is saved as the setup's own program.
    select_program(program.clone()).unwrap();
    assert_eq!(
        load_setup(&paths.setup_file).unwrap().executable,
        Some(program.clone())
    );
    assert_eq!(selected_program(), Some(program.clone()));
    let input = standalone_profile_input().expect("now a candidate, so the panel is reachable");
    assert_eq!(input.adapter_id, ADAPTER_KEY);
    assert_eq!(input.profile_path, Some(program));
    // Model, ROMs and consent are still the Launch page's to complete.
    assert!(!input.eligible);
    TEST_PATHS.with(|slot| *slot.borrow_mut() = None);
}

/// Owner instruction 15 (#753): choosing CPC 464 for a disk game was a
/// silent dead end (cassette prompt). The Model row explains it and offers
/// a model that has its disc ROM files, best first.
#[test]
fn the_cpc_464_choice_says_it_cannot_run_disk_games_and_offers_a_model_that_can() {
    use Caprice32Machine::{Cpc464, Cpc664, Cpc6128};
    let note = no_disc_rom_note(Some(Cpc464), &[Cpc6128, Cpc664]).expect("a note");
    assert!(
        note.text
            .starts_with("CPC 464 cannot run disk games: like the real tape-only machine, it has only cpc464.rom and no disc ROM"),
        "{}",
        note.text
    );
    assert!(
        note.text.contains("including the disc ROM"),
        "{}",
        note.text
    );
    assert!(
        note.text.contains("Tape (.cdt) games work"),
        "{}",
        note.text
    );
    assert!(
        note.text.contains("For disk games, use CPC 6128"),
        "{}",
        note.text
    );
    assert_eq!(note.offer, Some(Cpc6128));
    // Only the 664's files are there: that is the one offered.
    let note = no_disc_rom_note(Some(Cpc464), &[Cpc664]).unwrap();
    assert_eq!(note.offer, Some(Cpc664));
    assert!(note.text.contains("use CPC 664"), "{}", note.text);
    // No model with a disc ROM has its files: say what is needed, add nothing.
    let note = no_disc_rom_note(Some(Cpc464), &[]).unwrap();
    assert_eq!(note.offer, None);
    for needed in [
        "cpc6128.rom",
        "cpc664.rom",
        "amsdos.rom",
        "EmuWiz never supplies ROMs",
    ] {
        assert!(note.text.contains(needed), "{needed}: {}", note.text);
    }
    // A model with the disc ROM, or no choice yet, needs no note.
    for machine in [Some(Cpc6128), Some(Cpc664), None] {
        assert_eq!(no_disc_rom_note(machine, &[Cpc6128]), None);
    }
}
