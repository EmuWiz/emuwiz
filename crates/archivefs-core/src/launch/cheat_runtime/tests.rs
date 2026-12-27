//! Generic backbone tests. Every fixture is a real temp directory; a fake
//! process stands in for the emulator so each exit path can be driven.

use std::cell::Cell;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::launch::cheat_launch_plan::{FingerprintKind, LaunchStateClass};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Env {
    base: PathBuf,
    roots: CheatRuntimeRoots,
}

impl Env {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "emuwiz-cheat-runtime-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let approved = base.join("approved");
        Self {
            roots: CheatRuntimeRoots {
                approved_root: approved,
            },
            base,
        }
    }

    fn user_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.base.join("user").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn root_for(&self, id: &str) -> PathBuf {
        self.roots.approved_root.join(workspace_name(id))
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Restore permissions a test may have removed, then delete the temp tree.
        fn open_up(path: &Path) {
            if let Ok(meta) = fs::symlink_metadata(path) {
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
                    if let Ok(entries) = fs::read_dir(path) {
                        for entry in entries.flatten() {
                            open_up(&entry.path());
                        }
                    }
                }
            }
        }
        open_up(&self.base);
        let _ = fs::remove_dir_all(&self.base);
    }
}

struct Built {
    plan: CheatRuntimePlan,
    config: PathBuf,
    cheat: PathBuf,
}

fn cheat_info() -> ReceiptCheat {
    ReceiptCheat {
        logical_id: "lives".into(),
        variant_id: "v1".into(),
        title: "Infinite Lives".into(),
        provider: "local".into(),
        source_id: "a".into(),
    }
}

fn build_with(
    env: &Env,
    id: &str,
    expectations: Vec<LaunchStateExpectation>,
    sources: Vec<SourceBinding>,
) -> Built {
    let root = env.root_for(id);
    let sub = root.join("retroarch");
    let config = sub.join("profile.cfg");
    let cheat = sub.join("cheats").join("Core").join("Game.cht");
    let plan = CheatRuntimePlan::new(CheatRuntimePlanParts {
        launch_id: id.into(),
        adapter_id: "test-emulator".into(),
        game_identity: "game-key".into(),
        root: root.clone(),
        directories: vec![
            sub.clone(),
            sub.join("cheats"),
            sub.join("cheats").join("Core"),
        ],
        files: vec![
            RuntimeFile::new(
                config.clone(),
                b"config_save_on_exit = \"false\"\n".to_vec(),
                RuntimeFileKind::Config,
            ),
            RuntimeFile::new(
                cheat.clone(),
                b"cheats = 1\ncheat0_desc = \"Infinite Lives\"\n".to_vec(),
                RuntimeFileKind::CheatMaterial,
            ),
        ],
        extra_arguments: vec!["--config".into(), config.clone().into_os_string()],
        sources,
        expectations,
        cheats: vec![cheat_info()],
    })
    .unwrap();
    Built {
        plan,
        config,
        cheat,
    }
}

fn build(env: &Env, id: &str) -> Built {
    build_with(env, id, Vec::new(), Vec::new())
}

fn binding() -> LiveLaunchBinding {
    LiveLaunchBinding {
        game_identity: "game-key".into(),
        adapter_id: "test-emulator".into(),
    }
}

/// A fake emulator process whose exit the test controls.
#[derive(Clone)]
struct Fake {
    pid: u32,
    exit: Arc<Mutex<Option<ExitSummary>>>,
}

impl Fake {
    fn new() -> Self {
        Self {
            pid: 4242,
            exit: Arc::new(Mutex::new(None)),
        }
    }

    fn exit_with(&self, success: bool) {
        *self.exit.lock().unwrap() = Some(ExitSummary {
            success,
            code: Some(i32::from(!success)),
        });
    }
}

impl RuntimeProcess for Fake {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn poll_exit(&mut self) -> Option<ExitSummary> {
        self.exit.lock().unwrap().clone()
    }
}

type Args = Vec<OsString>;

/// Runs the executor with a spawn that records the argv it was handed and, at
/// spawn time, what the prepared files contain.
fn run(
    env: &Env,
    built: &Built,
    binding: &LiveLaunchBinding,
    fake: &Fake,
) -> (
    CheatRuntimeSession<Fake>,
    Rc<Cell<bool>>,
    Rc<Mutex<Option<(Args, String, String)>>>,
) {
    let spawned = Rc::new(Cell::new(false));
    let seen: Rc<Mutex<Option<(Args, String, String)>>> = Rc::new(Mutex::new(None));
    let (flag, record) = (spawned.clone(), seen.clone());
    let config = built.config.clone();
    let cheat = built.cheat.clone();
    let fake = fake.clone();
    let session = execute_cheat_runtime(
        &built.plan,
        binding,
        &env.roots,
        vec![
            OsString::from("-L"),
            OsString::from("core"),
            OsString::from("game"),
        ],
        |mut command: Args, extra| {
            command.extend(extra.iter().cloned());
            command
        },
        move |command: Args| {
            flag.set(true);
            *record.lock().unwrap() = Some((
                command,
                fs::read_to_string(&config).unwrap_or_default(),
                fs::read_to_string(&cheat).unwrap_or_default(),
            ));
            Ok(fake)
        },
    );
    (session, spawned, seen)
}

fn tree_names(path: &Path) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(path: &Path, base: &Path, out: &mut Vec<String>) {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let p = entry.path();
                out.push(p.strip_prefix(base).unwrap().display().to_string());
                if p.is_dir() {
                    walk(&p, base, out);
                }
            }
        }
    }
    walk(path, path, &mut out);
    out.sort();
    out
}

// 1 ---------------------------------------------------------------------

#[test]
fn the_workspace_is_created_only_under_the_approved_root() {
    let env = Env::new("owned-root");
    let built = build(&env, "one");
    let fake = Fake::new();
    let (session, spawned, _) = run(&env, &built, &binding(), &fake);
    assert!(spawned.get());
    let root = session.receipt().workspace_root.clone().unwrap();
    assert_eq!(root, env.root_for("one"));
    assert_eq!(root.parent().unwrap(), env.roots.approved_root);
    assert!(root.join(WORKSPACE_MARKER_NAME).is_file());

    // A plan rooted anywhere else is refused before anything is created.
    let outside = env.base.join("elsewhere").join(workspace_name("two"));
    let plan = CheatRuntimePlan::new(CheatRuntimePlanParts {
        root: outside.clone(),
        directories: vec![],
        files: vec![RuntimeFile::new(
            outside.join("c.cfg"),
            b"x".to_vec(),
            RuntimeFileKind::Config,
        )],
        ..parts_for(&env, "two")
    })
    .unwrap();
    assert_eq!(
        CheatRuntimeWorkspace::materialise(&plan, &binding(), &env.roots).unwrap_err(),
        MaterialiseError::Refused(RuntimeRefusal::WorkspaceOutsideApprovedRoot)
    );
    assert!(!outside.exists() && !env.base.join("elsewhere").exists());
}

fn parts_for(env: &Env, id: &str) -> CheatRuntimePlanParts {
    let root = env.root_for(id);
    CheatRuntimePlanParts {
        launch_id: id.into(),
        adapter_id: "test-emulator".into(),
        game_identity: "game-key".into(),
        root: root.clone(),
        directories: vec![],
        files: vec![RuntimeFile::new(
            root.join("c.cfg"),
            b"x".to_vec(),
            RuntimeFileKind::Config,
        )],
        extra_arguments: vec![],
        sources: vec![],
        expectations: vec![],
        cheats: vec![cheat_info()],
    }
}

// 2, 3, 4 ---------------------------------------------------------------

#[test]
fn a_game_mismatch_refuses_and_creates_nothing() {
    let env = Env::new("game");
    let built = build(&env, "g");
    let wrong = LiveLaunchBinding {
        game_identity: "another-game".into(),
        adapter_id: "test-emulator".into(),
    };
    let (session, spawned, _) = run(&env, &built, &wrong, &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::GameMismatch
        }
    );
    assert!(!env.root_for("g").exists());
}

#[test]
fn an_emulator_mismatch_refuses_and_creates_nothing() {
    let env = Env::new("emu");
    let built = build(&env, "e");
    let wrong = LiveLaunchBinding {
        game_identity: "game-key".into(),
        adapter_id: "pcsx2".into(),
    };
    let (session, spawned, _) = run(&env, &built, &wrong, &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::EmulatorMismatch
        }
    );
    assert!(!env.root_for("e").exists());
}

#[test]
fn a_changed_plan_or_changed_cheat_evidence_refuses() {
    let env = Env::new("stale");
    // The plan was altered after its digest was computed.
    let mut built = build(&env, "s1");
    built.plan.extra_arguments.push("--extra".into());
    let (session, spawned, _) = run(&env, &built, &binding(), &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::StalePlan
        }
    );

    // The source cheat file changed between planning and launch.
    let source = env.user_file("lives.cht", b"original cheat file");
    let sha = sha256_hex(b"original cheat file");
    let bound = build_with(
        &env,
        "s2",
        vec![],
        vec![SourceBinding {
            path: source.clone(),
            expected_sha256: sha.clone(),
        }],
    );
    fs::write(&source, b"edited cheat file").unwrap();
    let (session, spawned, _) = run(&env, &bound, &binding(), &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::CheatEvidenceChanged {
                source: "lives.cht".into()
            }
        }
    );
    assert!(!env.root_for("s2").exists());

    // And a missing source is a different, equally closed answer.
    fs::remove_file(&source).unwrap();
    let missing = build_with(
        &env,
        "s3",
        vec![],
        vec![SourceBinding {
            path: source,
            expected_sha256: sha,
        }],
    );
    let (session, spawned, _) = run(&env, &missing, &binding(), &Fake::new());
    assert!(!spawned.get());
    assert!(matches!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::CheatMaterialMissing { .. }
        }
    ));
}

// 5, 6 ------------------------------------------------------------------

#[test]
fn traversal_is_refused_at_plan_construction() {
    let env = Env::new("traversal");
    let mut parts = parts_for(&env, "t");
    parts.files[0].path = env.root_for("t").join("..").join("escape.cfg");
    assert!(matches!(
        CheatRuntimePlan::new(parts),
        Err(RuntimeRefusal::PathEscapesWorkspace { .. })
    ));

    let mut parts = parts_for(&env, "t");
    parts.directories = vec![env.base.join("user")];
    assert!(matches!(
        CheatRuntimePlan::new(parts),
        Err(RuntimeRefusal::PathEscapesWorkspace { .. })
    ));

    // A root that is not a normal absolute path is not a workspace at all.
    let mut parts = parts_for(&env, "t");
    parts.root = env
        .roots
        .approved_root
        .join("x")
        .join("..")
        .join(workspace_name("t"));
    parts.files[0].path = parts.root.join("c.cfg");
    assert_eq!(
        CheatRuntimePlan::new(parts).unwrap_err(),
        RuntimeRefusal::WorkspaceOutsideApprovedRoot
    );

    // A launch id cannot smuggle a path.
    let mut parts = parts_for(&env, "t");
    parts.launch_id = "../x".into();
    assert_eq!(
        CheatRuntimePlan::new(parts).unwrap_err(),
        RuntimeRefusal::InvalidLaunchId
    );
}

#[test]
fn a_symlink_cannot_stand_in_for_the_workspace_or_the_approved_root() {
    let env = Env::new("symlink");
    let outside = env.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("precious.txt"), b"user data").unwrap();
    fs::create_dir_all(&env.roots.approved_root).unwrap();

    // The workspace path is already a symlink to a user directory.
    let built = build(&env, "link");
    symlink(&outside, env.root_for("link")).unwrap();
    let (session, spawned, _) = run(&env, &built, &binding(), &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::WorkspaceExists
        }
    );
    assert_eq!(tree_names(&outside), vec!["precious.txt".to_string()]);

    // The approved root itself is a symlink.
    let other = Env::new("symlink-root");
    let link = other.base.join("approved");
    symlink(&outside, &link).unwrap();
    let built = build(&other, "x");
    let (session, spawned, _) = run(&other, &built, &binding(), &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        session.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::ApprovedRootUnsafe
        }
    );
    assert_eq!(tree_names(&outside), vec!["precious.txt".to_string()]);
}

#[test]
fn an_existing_workspace_is_never_reused() {
    let env = Env::new("exists");
    let built = build(&env, "dup");
    let (first, _, _) = run(&env, &built, &binding(), &Fake::new());
    let before = tree_names(&env.root_for("dup"));
    let (second, spawned, _) = run(&env, &built, &binding(), &Fake::new());
    assert!(!spawned.get());
    assert_eq!(
        second.receipt().materialisation,
        MaterialisationOutcome::Refused {
            reason: RuntimeRefusal::WorkspaceExists
        }
    );
    assert_eq!(
        tree_names(&env.root_for("dup")),
        before,
        "first launch untouched"
    );
    drop(first);
}

// 7 ---------------------------------------------------------------------

#[test]
fn materialisation_is_deterministic() {
    let env = Env::new("deterministic");
    let a = build(&env, "da");
    let b = build(&env, "db");
    let (sa, _, seen_a) = run(&env, &a, &binding(), &Fake::new());
    let (sb, _, seen_b) = run(&env, &b, &binding(), &Fake::new());
    let names = |s: &CheatRuntimeSession<Fake>| match &s.receipt().materialisation {
        MaterialisationOutcome::Materialised { created } => created.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(names(&sa), names(&sb));
    let (_, config_a, cheat_a) = seen_a.lock().unwrap().clone().unwrap();
    let (_, config_b, cheat_b) = seen_b.lock().unwrap().clone().unwrap();
    assert_eq!((config_a, cheat_a), (config_b, cheat_b));
    assert_eq!(
        tree_names(&env.root_for("da")),
        tree_names(&env.root_for("db"))
    );
}

// 8, 9, 10, 22-like -------------------------------------------------------

#[test]
fn real_config_and_source_media_are_fingerprinted_and_stay_unchanged() {
    let env = Env::new("unchanged");
    let real_config = env.user_file("retroarch.cfg", b"video_driver = \"gl\"\n");
    let rom = env.user_file("Game.sfc", b"synthetic rom bytes");
    let cfg_before = fs::metadata(&real_config).unwrap().modified().unwrap();
    let rom_before = fs::metadata(&rom).unwrap().modified().unwrap();
    let expectations = vec![
        LaunchStateExpectation {
            path: real_config.clone(),
            class: LaunchStateClass::ProtectedConfig,
            expectation: StateExpectation::MustRemainUnchanged,
            fingerprint: FingerprintKind::Sha256,
            severity: ViolationSeverity::Warning,
        },
        LaunchStateExpectation {
            path: rom.clone(),
            class: LaunchStateClass::ReadOnlySource,
            expectation: StateExpectation::MustRemainUnchanged,
            fingerprint: FingerprintKind::FileIdentity,
            severity: ViolationSeverity::Corruption,
        },
    ];
    let built = build_with(&env, "keep", expectations, vec![]);
    let fake = Fake::new();
    let (mut session, _, seen) = run(&env, &built, &binding(), &fake);

    // The prepared config and cheat data existed, with the right content, at
    // the moment of handoff (10).
    let (args, config_text, cheat_text) = seen.lock().unwrap().clone().unwrap();
    assert!(config_text.contains("config_save_on_exit = \"false\""));
    assert!(cheat_text.contains("Infinite Lives"));
    assert_eq!(args.last().unwrap(), &built.config.clone().into_os_string());

    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert!(!receipt.has_violation());
    assert!(
        receipt
            .state_checks
            .iter()
            .all(|c| c.outcome == StateCheckOutcome::Unchanged)
    );
    assert_eq!(fs::read(&real_config).unwrap(), b"video_driver = \"gl\"\n");
    assert_eq!(fs::read(&rom).unwrap(), b"synthetic rom bytes");
    assert_eq!(
        fs::metadata(&real_config).unwrap().modified().unwrap(),
        cfg_before
    );
    assert_eq!(fs::metadata(&rom).unwrap().modified().unwrap(), rom_before);
}

#[test]
fn a_change_to_protected_state_is_reported_as_a_violation() {
    let env = Env::new("violation");
    let real_config = env.user_file("retroarch.cfg", b"original\n");
    let expectations = vec![LaunchStateExpectation {
        path: real_config.clone(),
        class: LaunchStateClass::ProtectedConfig,
        expectation: StateExpectation::MustRemainUnchanged,
        fingerprint: FingerprintKind::Sha256,
        severity: ViolationSeverity::LaunchAffecting,
    }];
    let built = build_with(&env, "viol", expectations, vec![]);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    fs::write(&real_config, b"rewritten by the emulator\n").unwrap();
    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert!(receipt.has_violation());
    assert!(receipt.errors.iter().any(|e| e.contains("retroarch.cfg")));
}

// 11, 12, 13 ------------------------------------------------------------

#[test]
fn the_receipt_records_each_stage_truthfully() {
    let env = Env::new("receipt");
    let built = build(&env, "rec");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    {
        let receipt = session.receipt();
        assert!(matches!(
            receipt.materialisation,
            MaterialisationOutcome::Materialised { .. }
        ));
        assert_eq!(receipt.handoff, HandoffOutcome::PassedToEmulator);
        assert_eq!(
            receipt.stages,
            vec![
                CheatRuntimeStage::Planned,
                CheatRuntimeStage::Materialised,
                CheatRuntimeStage::PassedToEmulator,
                CheatRuntimeStage::ProcessStarted,
                CheatRuntimeStage::RuntimeEffectUnknown,
            ]
        );
        assert_eq!(receipt.process.as_ref().unwrap().pid, 4242);
        // 13: nothing here can know whether a cheat took effect.
        assert_eq!(receipt.runtime_effect, RuntimeEffect::Unknown);
        assert_eq!(
            receipt.highest_stage(),
            CheatRuntimeStage::RuntimeEffectUnknown
        );
        assert_eq!(receipt.cleanup, CleanupOutcome::NotAttempted);
    }
    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert_eq!(
        receipt.runtime_effect,
        RuntimeEffect::Unknown,
        "exit is not proof"
    );
    assert_eq!(receipt.highest_stage(), CheatRuntimeStage::CleanedUp);
    assert_eq!(receipt.process.unwrap().exit.unwrap().success, true);
}

#[test]
fn the_receipt_keeps_no_rom_or_source_paths_and_round_trips() {
    let env = Env::new("redaction");
    let rom = env.user_file("Secret Game Title.sfc", b"rom");
    let source = env.user_file("private cheats.cht", b"cheat file");
    let expectations = vec![LaunchStateExpectation {
        path: rom.clone(),
        class: LaunchStateClass::ReadOnlySource,
        expectation: StateExpectation::MustRemainUnchanged,
        fingerprint: FingerprintKind::FileIdentity,
        severity: ViolationSeverity::Corruption,
    }];
    let built = build_with(
        &env,
        "red",
        expectations,
        vec![SourceBinding {
            path: source,
            expected_sha256: sha256_hex(b"cheat file"),
        }],
    );
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    fake.exit_with(true);
    let receipt = session.poll().clone();
    let json = serde_json::to_string(&receipt).unwrap();
    assert!(!json.contains("user/"), "{json}");
    assert!(
        json.contains("Secret Game Title.sfc"),
        "only the file name is kept"
    );
    let back: CheatRuntimeReceipt = serde_json::from_str(&json).unwrap();
    assert_eq!(back, receipt);
}

// 14, 15, 16 ------------------------------------------------------------

#[test]
fn cleanup_removes_the_owned_workspace_after_the_emulator_exits() {
    let env = Env::new("cleanup");
    let built = build(&env, "clean");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    assert!(env.root_for("clean").exists());
    // While the emulator runs, nothing is deleted.
    assert_eq!(
        session.cleanup_now(),
        CleanupOutcome::DeferredEmulatorRunning
    );
    assert!(env.root_for("clean").exists());
    assert!(!session.is_finished());
    fake.exit_with(true);
    assert_eq!(session.poll().cleanup, CleanupOutcome::Completed);
    assert!(!env.root_for("clean").exists());
    assert!(session.is_finished());
    assert!(
        session
            .receipt()
            .stages
            .contains(&CheatRuntimeStage::CleanedUp)
    );
}

#[test]
fn cleanup_never_removes_a_sibling_or_a_user_path() {
    let env = Env::new("siblings");
    let user_dir = env.base.join("user-docs");
    fs::create_dir_all(&user_dir).unwrap();
    fs::write(user_dir.join("keep.txt"), b"mine").unwrap();
    fs::create_dir_all(env.roots.approved_root.join("not-a-workspace")).unwrap();
    fs::write(
        env.roots
            .approved_root
            .join("not-a-workspace")
            .join("keep.txt"),
        b"bios projection",
    )
    .unwrap();
    let built = build(&env, "mine");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    // A symlink inside the workspace pointing at user data: removing the tree
    // removes the link, never what it points to.
    symlink(
        &user_dir,
        env.root_for("mine").join("retroarch").join("escape"),
    )
    .unwrap();
    fake.exit_with(true);
    session.poll();
    assert!(!env.root_for("mine").exists());
    assert_eq!(fs::read(user_dir.join("keep.txt")).unwrap(), b"mine");
    assert!(
        env.roots
            .approved_root
            .join("not-a-workspace")
            .join("keep.txt")
            .exists()
    );
}

#[test]
fn a_cleanup_that_cannot_prove_ownership_fails_visibly_and_deletes_nothing() {
    let env = Env::new("cleanup-fails");
    let built = build(&env, "cf");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    // The marker is replaced by something that names another launch.
    let marker = env.root_for("cf").join(WORKSPACE_MARKER_NAME);
    let mut tampered: WorkspaceMarker =
        serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
    tampered.launch_id = "someone-else".into();
    fs::write(&marker, serde_json::to_vec(&tampered).unwrap()).unwrap();
    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert!(matches!(receipt.cleanup, CleanupOutcome::Failed { .. }));
    assert!(receipt.errors.iter().any(|e| e.contains("cleanup failed")));
    assert!(
        env.root_for("cf").exists(),
        "nothing is deleted when ownership is unproven"
    );
    assert!(!receipt.stages.contains(&CheatRuntimeStage::CleanedUp));
}

// 26, 27 (generic) --------------------------------------------------------

#[test]
fn a_failed_materialisation_prevents_the_spawn_and_rolls_back() {
    let env = Env::new("rollback");
    let root = env.root_for("rb");
    // A file whose parent directory is not part of the plan cannot be created.
    let mut parts = parts_for(&env, "rb");
    parts.files.push(RuntimeFile::new(
        root.join("missing-dir").join("late.cfg"),
        b"x".to_vec(),
        RuntimeFileKind::Config,
    ));
    let plan = CheatRuntimePlan::new(parts).unwrap();
    let built = Built {
        config: root.join("c.cfg"),
        cheat: root.join("none"),
        plan,
    };
    let (session, spawned, _) = run(&env, &built, &binding(), &Fake::new());
    assert!(
        !spawned.get(),
        "no process may start after a failed materialisation"
    );
    assert!(matches!(
        session.receipt().materialisation,
        MaterialisationOutcome::Failed {
            rolled_back: true,
            ..
        }
    ));
    assert_eq!(session.receipt().handoff, HandoffOutcome::NotReached);
    assert!(!root.exists(), "everything created was rolled back");
    assert!(session.is_finished());
}

#[test]
fn a_spawn_failure_cleans_up_and_is_reported_truthfully() {
    let env = Env::new("spawn-fail");
    let built = build(&env, "sf");
    let session: CheatRuntimeSession<Fake> = execute_cheat_runtime(
        &built.plan,
        &binding(),
        &env.roots,
        Vec::<OsString>::new(),
        |c: Args, _| c,
        |_| Err("exec failed: not found".to_string()),
    );
    let receipt = session.receipt();
    assert!(matches!(
        receipt.handoff,
        HandoffOutcome::SpawnFailed { .. }
    ));
    assert!(
        !receipt
            .stages
            .contains(&CheatRuntimeStage::PassedToEmulator)
    );
    assert!(!receipt.stages.contains(&CheatRuntimeStage::ProcessStarted));
    assert!(receipt.process.is_none());
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!env.root_for("sf").exists());
    assert!(session.is_finished());
}

#[test]
fn a_spawn_failure_whose_cleanup_fails_keeps_recovery_state() {
    let env = Env::new("spawn-fail-keep");
    let built = build(&env, "sk");
    let marker = env.root_for("sk").join(WORKSPACE_MARKER_NAME);
    let session: CheatRuntimeSession<Fake> = execute_cheat_runtime(
        &built.plan,
        &binding(),
        &env.roots,
        Vec::<OsString>::new(),
        |c: Args, _| c,
        |_| {
            // Break ownership proof just before cleanup runs.
            let mut tampered: WorkspaceMarker =
                serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
            assert_eq!(tampered.state, MarkerState::LaunchAttempted);
            tampered.created_by = "someone".into();
            fs::write(&marker, serde_json::to_vec(&tampered).unwrap()).unwrap();
            Err("exec failed".to_string())
        },
    );
    assert!(matches!(
        session.receipt().cleanup,
        CleanupOutcome::Failed { .. }
    ));
    assert!(env.root_for("sk").exists(), "left for explicit recovery");
}

#[test]
fn the_marker_tells_the_truth_before_and_after_the_launch() {
    let env = Env::new("marker");
    let built = build(&env, "mk");
    let fake = Fake::new();
    let (session, _, _) = run(&env, &built, &binding(), &fake);
    let marker: WorkspaceMarker =
        serde_json::from_slice(&fs::read(env.root_for("mk").join(WORKSPACE_MARKER_NAME)).unwrap())
            .unwrap();
    assert_eq!(marker.created_by, "emuwiz");
    assert_eq!(marker.launch_id, "mk");
    assert_eq!(marker.game_identity, "game-key");
    assert_eq!(marker.adapter_id, "test-emulator");
    assert_eq!(marker.cheat_ids, vec!["lives:v1".to_string()]);
    assert_eq!(marker.plan_digest, built.plan.digest());
    assert_eq!(marker.state, MarkerState::EmulatorStarted);
    assert_eq!(marker.emulator_pid, Some(4242));
    assert_eq!(marker.owner_pid, std::process::id());
    drop(session);
}

#[test]
fn files_are_private_to_the_owner() {
    let env = Env::new("modes");
    let built = build(&env, "md");
    let (_session, _, _) = run(&env, &built, &binding(), &Fake::new());
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&env.root_for("md")), 0o700);
    assert_eq!(mode(&built.config), 0o600);
    assert_eq!(mode(&built.cheat), 0o600);
    assert_eq!(mode(built.config.parent().unwrap()), 0o700);
}

// 17, 18: stale detection ---------------------------------------------

/// Creates a real workspace and rewrites its marker as if an earlier EmuWiz
/// process (now gone) had made it.
fn orphan(
    env: &Env,
    id: &str,
    age_secs: u64,
    owner_pid: u32,
    emulator_pid: Option<u32>,
) -> PathBuf {
    let built = build(env, id);
    let (workspace, _) =
        CheatRuntimeWorkspace::materialise(&built.plan, &binding(), &env.roots).unwrap();
    let mut marker = workspace.marker().clone();
    marker.created_unix = now_unix().saturating_sub(age_secs);
    marker.owner_pid = owner_pid;
    marker.owner_start_ticks = None;
    marker.emulator_pid = emulator_pid;
    update_marker(workspace.root(), &marker).unwrap();
    workspace.root().to_path_buf()
}

/// A number no process has. Linux never gives one out above 4,194,304; that of
/// a process that ended could be given to another one during the test.
fn dead_pid() -> u32 {
    i32::MAX as u32
}

#[test]
fn a_stale_owned_workspace_is_recognised_and_only_then_cleaned_explicitly() {
    let env = Env::new("stale");
    let dead = dead_pid();
    let stale = orphan(&env, "old", 3600, dead, Some(dead));
    let young = orphan(&env, "new", 1, dead, None);
    let live_owner = orphan(&env, "live", 3600, std::process::id(), None);
    let live_emulator = orphan(&env, "emu", 3600, dead, Some(std::process::id()));

    let scan = scan_cheat_runtime_workspaces(&env.roots, now_unix(), DEFAULT_STALE_GRACE_SECS);
    let disposition = |p: &Path| scan.iter().find(|e| e.path == p).unwrap().disposition;
    assert_eq!(disposition(&stale), WorkspaceDisposition::OwnedStale);
    assert_eq!(disposition(&young), WorkspaceDisposition::OwnedYoung);
    assert_eq!(disposition(&live_owner), WorkspaceDisposition::OwnedActive);
    assert_eq!(
        disposition(&live_emulator),
        WorkspaceDisposition::OwnedActive
    );
    // Scanning is read-only.
    assert!(stale.exists() && young.exists() && live_owner.exists() && live_emulator.exists());

    // Only the stale one can be cleaned, and only explicitly.
    for kept in [&young, &live_owner, &live_emulator] {
        assert!(
            cleanup_stale_workspace(&env.roots, kept, now_unix(), DEFAULT_STALE_GRACE_SECS)
                .is_err()
        );
        assert!(kept.exists());
    }
    cleanup_stale_workspace(&env.roots, &stale, now_unix(), DEFAULT_STALE_GRACE_SECS).unwrap();
    assert!(!stale.exists());
    assert!(young.exists() && live_owner.exists() && live_emulator.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn pcsx2_launcher_death_without_sandbox_lifetime_proof_never_authorizes_cleanup() {
    let env = Env::new("pcsx2-orphan");
    let dead = dead_pid();
    let root = orphan(&env, "pcsx2", 3600, dead, Some(dead));
    let mut marker = verify_owned(&env.roots.approved_root, &root).unwrap();
    marker.adapter_id = "pcsx2".into();
    marker.state = MarkerState::EmulatorStarted;
    update_marker(&root, &marker).unwrap();
    fs::write(root.join("pcsx2-flatpak.instance"), b"unrecorded\n").unwrap();
    let scan = scan_with_env(&env.roots, now_unix(), 0, Some(1), true);
    assert_eq!(
        scan.iter().find(|e| e.path == root).unwrap().disposition,
        WorkspaceDisposition::OwnedAmbiguous
    );
    assert!(cleanup_with_env(&env.roots, &root, now_unix(), 0, Some(1), true).is_err());
    assert!(root.exists());
}

#[test]
fn verified_resources_keep_config_limits_require_sources_and_materialize_read_only() {
    let env = Env::new("verified-resource");
    let bytes = vec![0x5a; 2 * 1024 * 1024];
    let source = env.user_file("bios.bin", &bytes);
    let root = env.root_for("resource");
    let resource = RuntimeFile::new(
        root.join("bios/image.bin"),
        bytes.clone(),
        RuntimeFileKind::VerifiedResource,
    );
    let mut parts = CheatRuntimePlanParts {
        launch_id: "resource".into(),
        adapter_id: "test-emulator".into(),
        game_identity: "game-key".into(),
        root: root.clone(),
        directories: vec![root.join("bios")],
        files: vec![resource],
        extra_arguments: vec![],
        sources: vec![],
        expectations: vec![],
        cheats: vec![],
    };
    assert!(CheatRuntimePlan::new(parts.clone()).is_err());
    parts.sources.push(SourceBinding {
        path: source.clone(),
        expected_sha256: sha256_hex(&bytes),
    });
    parts.files[0].kind = RuntimeFileKind::Config;
    assert!(CheatRuntimePlan::new(parts.clone()).is_err());
    parts.files[0].kind = RuntimeFileKind::VerifiedResource;
    let plan = CheatRuntimePlan::new(parts.clone()).unwrap();
    let (workspace, _) = CheatRuntimeWorkspace::materialise(&plan, &binding(), &env.roots).unwrap();
    assert_eq!(fs::read(root.join("bios/image.bin")).unwrap(), bytes);
    assert_eq!(
        fs::metadata(root.join("bios/image.bin"))
            .unwrap()
            .permissions()
            .mode()
            & 0o222,
        0
    );
    assert_eq!(fs::read(&source).unwrap(), bytes);
    workspace.cleanup().unwrap();
    let oversized = RuntimeFile::new(
        root.join("bios/image.bin"),
        vec![0; MAX_VERIFIED_RESOURCE_BYTES + 1],
        RuntimeFileKind::VerifiedResource,
    );
    parts.sources[0].expected_sha256 = oversized.sha256.clone();
    parts.files = vec![oversized];
    assert!(CheatRuntimePlan::new(parts).is_err());
    assert!(!root.exists());
}

#[test]
fn failure_after_a_verified_resource_rolls_back_only_owned_material() {
    let env = Env::new("resource-rollback");
    let root = env.root_for("resource");
    let bytes = b"synthetic BIOS".to_vec();
    let source = env.user_file("bios.bin", &bytes);
    let plan = CheatRuntimePlan::new(CheatRuntimePlanParts {
        launch_id: "resource".into(),
        adapter_id: "test-emulator".into(),
        game_identity: "game-key".into(),
        root: root.clone(),
        directories: vec![root.join("bios")],
        files: vec![
            RuntimeFile::new(
                root.join("bios/image.bin"),
                bytes.clone(),
                RuntimeFileKind::VerifiedResource,
            ),
            RuntimeFile::new(
                root.join("missing/after.ini"),
                vec![],
                RuntimeFileKind::Config,
            ),
        ],
        extra_arguments: vec![],
        sources: vec![SourceBinding {
            path: source.clone(),
            expected_sha256: sha256_hex(&bytes),
        }],
        expectations: vec![],
        cheats: vec![],
    })
    .unwrap();
    assert!(matches!(
        CheatRuntimeWorkspace::materialise(&plan, &binding(), &env.roots),
        Err(MaterialiseError::Failed {
            rolled_back: true,
            ..
        })
    ));
    assert!(!root.exists());
    assert_eq!(fs::read(source).unwrap(), bytes);
}

#[test]
fn a_foreign_directory_is_never_deleted_by_the_scan_or_the_cleanup() {
    let env = Env::new("foreign");
    let approved = &env.roots.approved_root;
    fs::create_dir_all(approved).unwrap();
    let no_marker = approved.join("cheats-nomarker");
    fs::create_dir_all(&no_marker).unwrap();
    fs::write(no_marker.join("data.txt"), b"not ours").unwrap();

    let bad_marker = approved.join("cheats-badmarker");
    fs::create_dir_all(&bad_marker).unwrap();
    fs::write(bad_marker.join(WORKSPACE_MARKER_NAME), b"{not json").unwrap();

    let other_owner = approved.join("cheats-other");
    fs::create_dir_all(&other_owner).unwrap();
    let marker = WorkspaceMarker {
        schema_version: MARKER_SCHEMA_VERSION,
        created_by: "some-other-tool".into(),
        launch_id: "other".into(),
        game_identity: String::new(),
        adapter_id: String::new(),
        plan_digest: String::new(),
        cheat_ids: vec![],
        created_unix: 0,
        owner_pid: dead_pid(),
        owner_start_ticks: None,
        state: MarkerState::Materialised,
        emulator_pid: None,
        settings_waiting: None,
    };
    fs::write(
        other_owner.join(WORKSPACE_MARKER_NAME),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();

    let wrong_id = approved.join("cheats-mismatch");
    fs::create_dir_all(&wrong_id).unwrap();
    let mut mismatched = marker.clone();
    mismatched.created_by = "emuwiz".into();
    mismatched.launch_id = "not-the-dir-name".into();
    fs::write(
        wrong_id.join(WORKSPACE_MARKER_NAME),
        serde_json::to_vec(&mismatched).unwrap(),
    )
    .unwrap();

    let target = env.base.join("user-docs");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep.txt"), b"mine").unwrap();
    let linked = approved.join("cheats-linked");
    symlink(&target, &linked).unwrap();

    let unrelated = approved.join("projection-1");
    fs::create_dir_all(&unrelated).unwrap();

    let scan = scan_cheat_runtime_workspaces(&env.roots, now_unix(), 0);
    assert_eq!(
        scan.len(),
        5,
        "only cheat-workspace-shaped names are listed"
    );
    assert!(
        scan.iter()
            .all(|e| e.disposition == WorkspaceDisposition::Foreign)
    );
    for path in [&no_marker, &bad_marker, &other_owner, &wrong_id, &linked] {
        assert!(cleanup_stale_workspace(&env.roots, path, now_unix(), 0).is_err());
        assert!(path.exists());
    }
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"mine");
    assert!(no_marker.join("data.txt").exists() && unrelated.exists());

    // Paths outside the approved root are refused outright.
    assert!(cleanup_stale_workspace(&env.roots, &target, now_unix(), 0).is_err());
    assert!(cleanup_stale_workspace(&env.roots, &env.roots.approved_root, now_unix(), 0).is_err());
    assert!(target.join("keep.txt").exists());
}

#[test]
fn the_plan_digest_changes_when_anything_that_matters_changes() {
    let env = Env::new("digest");
    let a = build(&env, "dg");
    let b = build(&env, "dg");
    assert_eq!(a.plan.digest(), b.plan.digest(), "same inputs, same digest");
    let mut other = parts_for(&env, "dg");
    other.files[0] = RuntimeFile::new(
        env.root_for("dg").join("c.cfg"),
        b"different".to_vec(),
        RuntimeFileKind::Config,
    );
    assert_ne!(
        CheatRuntimePlan::new(other).unwrap().digest(),
        CheatRuntimePlan::new(parts_for(&env, "dg"))
            .unwrap()
            .digest()
    );
}

// ---- Abandoned-workspace recovery rules ----------------------------------

fn orphan_in_state(
    env: &Env,
    id: &str,
    state: MarkerState,
    owner_pid: u32,
    emulator_pid: Option<u32>,
) -> PathBuf {
    let root = orphan(env, id, 3600, owner_pid, emulator_pid);
    let mut marker = read_marker(&root).unwrap();
    marker.state = state;
    update_marker(&root, &marker).unwrap();
    root
}

fn disposition_of(env: &Env, path: &Path, boot: Option<u64>) -> WorkspaceDisposition {
    scan_with_boot(&env.roots, now_unix(), DEFAULT_STALE_GRACE_SECS, boot)
        .into_iter()
        .find(|e| e.path == path)
        .unwrap()
        .disposition
}

#[test]
fn a_launch_that_may_have_started_an_unrecorded_emulator_is_ambiguous_not_stale() {
    let env = Env::new("ambiguous");
    let dead = dead_pid();
    let attempted = orphan_in_state(&env, "att", MarkerState::LaunchAttempted, dead, None);
    let started_no_pid = orphan_in_state(&env, "stp", MarkerState::EmulatorStarted, dead, None);
    for path in [&attempted, &started_no_pid] {
        assert_eq!(
            disposition_of(&env, path, None),
            WorkspaceDisposition::OwnedAmbiguous
        );
        let refused =
            cleanup_with_boot(&env.roots, path, now_unix(), DEFAULT_STALE_GRACE_SECS, None);
        assert!(refused.is_err());
        assert!(path.exists(), "an ambiguous workspace is never removed");
    }
    // The computer has restarted since the workspace was made: no emulator
    // from before can still be running, so it is now provably abandoned.
    let rebooted = Some(now_unix());
    assert_eq!(
        disposition_of(&env, &attempted, rebooted),
        WorkspaceDisposition::OwnedStale
    );
    cleanup_with_boot(
        &env.roots,
        &attempted,
        now_unix(),
        DEFAULT_STALE_GRACE_SECS,
        rebooted,
    )
    .unwrap();
    assert!(!attempted.exists() && started_no_pid.exists());
}

#[test]
fn states_where_no_emulator_can_be_running_are_stale_and_recorded_pids_decide() {
    let env = Env::new("states");
    let dead = dead_pid();
    for (id, state) in [
        ("mat", MarkerState::Materialised),
        ("fail", MarkerState::SpawnFailed),
        ("clean", MarkerState::CleanupStarted),
    ] {
        let path = orphan_in_state(&env, id, state, dead, None);
        assert_eq!(
            disposition_of(&env, &path, None),
            WorkspaceDisposition::OwnedStale,
            "{id}"
        );
    }
    let exited = orphan_in_state(&env, "gone", MarkerState::EmulatorStarted, dead, Some(dead));
    assert_eq!(
        disposition_of(&env, &exited, None),
        WorkspaceDisposition::OwnedStale
    );
    let running = orphan_in_state(
        &env,
        "run",
        MarkerState::EmulatorStarted,
        dead,
        Some(std::process::id()),
    );
    assert_eq!(
        disposition_of(&env, &running, None),
        WorkspaceDisposition::OwnedActive
    );
    assert!(cleanup_with_boot(&env.roots, &running, now_unix(), 0, None).is_err());
    assert!(running.exists());
}

#[test]
fn a_reused_owner_pid_is_recognised_by_its_start_time() {
    let env = Env::new("pidreuse");
    let me = std::process::id();
    let reused = orphan(&env, "reused", 3600, me, None);
    let mut marker = read_marker(&reused).unwrap();
    // The recorded owner had this pid but a different start time: a later
    // process reusing the id is not the owner.
    marker.owner_start_ticks = start_ticks(me).map(|t| t + 1);
    update_marker(&reused, &marker).unwrap();
    assert_eq!(
        disposition_of(&env, &reused, None),
        WorkspaceDisposition::OwnedStale
    );
    // The genuine owner (same start time) is active; unknown is also active.
    marker.owner_start_ticks = start_ticks(me);
    update_marker(&reused, &marker).unwrap();
    assert_eq!(
        disposition_of(&env, &reused, None),
        WorkspaceDisposition::OwnedActive
    );
    marker.owner_start_ticks = None;
    update_marker(&reused, &marker).unwrap();
    assert_eq!(
        disposition_of(&env, &reused, None),
        WorkspaceDisposition::OwnedActive
    );
}

#[test]
fn a_linked_approved_root_is_neither_listed_nor_cleaned() {
    let env = Env::new("linkedroot");
    let dead = dead_pid();
    let real_root = env.base.join("elsewhere");
    fs::create_dir_all(&real_root).unwrap();
    let victim = real_root.join("cheats-victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), b"mine").unwrap();
    // A genuine-looking marker would make it ours if the root were trusted.
    let stale = orphan(&env, "real", 3600, dead, Some(dead));
    let marker = fs::read(stale.join(WORKSPACE_MARKER_NAME)).unwrap();
    fs::remove_dir_all(&env.roots.approved_root).unwrap();
    symlink(&real_root, &env.roots.approved_root).unwrap();
    let mut forged = serde_json::from_slice::<WorkspaceMarker>(&marker).unwrap();
    forged.launch_id = "victim".into();
    fs::write(
        victim.join(WORKSPACE_MARKER_NAME),
        serde_json::to_vec(&forged).unwrap(),
    )
    .unwrap();
    assert!(scan_with_boot(&env.roots, now_unix(), 0, None).is_empty());
    let path = env.roots.approved_root.join("cheats-victim");
    assert!(cleanup_with_boot(&env.roots, &path, now_unix(), 0, None).is_err());
    assert_eq!(fs::read(victim.join("keep.txt")).unwrap(), b"mine");
}

#[test]
fn a_workspace_swapped_for_a_link_is_refused_and_its_target_untouched() {
    let env = Env::new("swap");
    let dead = dead_pid();
    let stale = orphan(&env, "swapme", 3600, dead, Some(dead));
    let target = env.base.join("user-docs");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep.txt"), b"mine").unwrap();
    fs::remove_dir_all(&stale).unwrap();
    symlink(&target, &stale).unwrap();
    assert!(cleanup_with_boot(&env.roots, &stale, now_unix(), 0, None).is_err());
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"mine");
    let scan = scan_with_boot(&env.roots, now_unix(), 0, None);
    assert!(
        scan.iter()
            .all(|e| e.disposition == WorkspaceDisposition::Foreign)
    );
}

#[test]
fn a_partly_removed_workspace_can_be_finished_and_repeating_cleanup_is_harmless() {
    let env = Env::new("partial");
    let dead = dead_pid();
    let path = orphan_in_state(&env, "part", MarkerState::CleanupStarted, dead, Some(dead));
    // A previous cleanup got part-way: some contents are already gone.
    for entry in fs::read_dir(&path).unwrap().flatten() {
        if entry.file_name() != WORKSPACE_MARKER_NAME {
            let p = entry.path();
            if p.is_dir() {
                fs::remove_dir_all(p).unwrap();
            } else {
                fs::remove_file(p).unwrap();
            }
        }
    }
    cleanup_with_boot(&env.roots, &path, now_unix(), 0, None).unwrap();
    assert!(!path.exists());
    let again = cleanup_with_boot(&env.roots, &path, now_unix(), 0, None);
    assert_eq!(again, Err(CleanupError::RootMissing));
}

#[test]
fn a_launch_whose_marker_cannot_be_written_never_starts_the_emulator() {
    use std::cell::Cell;
    let env = Env::new("nomarkerwrite");
    let id = "nomark";
    let root = env.root_for(id);
    // A directory squatting on the marker's temporary name makes the
    // LaunchAttempted rewrite fail without affecting materialisation.
    let blocker = root.join(".emuwiz-cheat-runtime.json.tmp");
    let plan = CheatRuntimePlan::new(CheatRuntimePlanParts {
        launch_id: id.into(),
        adapter_id: "test-emulator".into(),
        game_identity: "game-key".into(),
        root: root.clone(),
        directories: vec![blocker],
        files: vec![RuntimeFile::new(
            root.join("a.cfg"),
            b"x = 1\n".to_vec(),
            RuntimeFileKind::Config,
        )],
        extra_arguments: vec![],
        sources: vec![],
        expectations: vec![],
        cheats: vec![cheat_info()],
    })
    .unwrap();
    let spawned = Cell::new(false);
    let session = execute_cheat_runtime(
        &plan,
        &binding(),
        &env.roots,
        (),
        |c, _| c,
        |_| -> Result<Fake, String> {
            spawned.set(true);
            Err("must not be called".into())
        },
    );
    assert!(!spawned.get(), "the emulator must not be started");
    let receipt = session.receipt();
    assert!(
        receipt
            .errors
            .iter()
            .any(|e| e.contains("could not record the launch")),
        "{:?}",
        receipt.errors
    );
    assert_ne!(receipt.handoff, HandoffOutcome::PassedToEmulator);
    assert!(
        !root.exists(),
        "the workspace is cleaned up, not left behind"
    );
}

#[test]
fn an_unreadable_process_list_makes_nothing_stale() {
    let env = Env::new("noproc");
    let dead = dead_pid();
    let path = orphan_in_state(&env, "np", MarkerState::EmulatorStarted, dead, Some(dead));
    let blind = scan_with_env(
        &env.roots,
        now_unix(),
        DEFAULT_STALE_GRACE_SECS,
        None,
        false,
    );
    assert_eq!(
        blind.iter().find(|e| e.path == path).unwrap().disposition,
        WorkspaceDisposition::OwnedAmbiguous
    );
    assert!(
        cleanup_with_env(
            &env.roots,
            &path,
            now_unix(),
            DEFAULT_STALE_GRACE_SECS,
            None,
            false
        )
        .is_err()
    );
    assert!(path.exists());
    // With a visible process list the same workspace is abandoned.
    assert_eq!(
        disposition_of(&env, &path, None),
        WorkspaceDisposition::OwnedStale
    );
}

#[test]
fn a_restart_must_clearly_follow_the_workspace_before_it_counts() {
    let env = Env::new("margin");
    let dead = dead_pid();
    let path = orphan_in_state(&env, "mg", MarkerState::LaunchAttempted, dead, None);
    let created = read_marker(&path).unwrap().created_unix;
    for (boot, expected) in [
        (
            created.saturating_sub(10),
            WorkspaceDisposition::OwnedAmbiguous,
        ),
        (created + 30, WorkspaceDisposition::OwnedAmbiguous),
        (
            created + REBOOT_MARGIN_SECS + 1,
            WorkspaceDisposition::OwnedStale,
        ),
    ] {
        assert_eq!(
            disposition_of(&env, &path, Some(boot)),
            expected,
            "boot {boot}"
        );
    }
}

#[test]
fn a_world_writable_root_or_workspace_is_never_listed_as_ours_or_cleaned() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new("perms");
    let dead = dead_pid();
    let path = orphan(&env, "wr", 3600, dead, Some(dead));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o772)).unwrap();
    let scan = scan_with_boot(&env.roots, now_unix(), 0, None);
    assert_eq!(scan[0].disposition, WorkspaceDisposition::Foreign);
    assert!(cleanup_with_boot(&env.roots, &path, now_unix(), 0, None).is_err());
    assert!(path.exists());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&env.roots.approved_root, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(scan_with_boot(&env.roots, now_unix(), 0, None).is_empty());
    assert_eq!(
        cleanup_with_boot(&env.roots, &path, now_unix(), 0, None),
        Err(CleanupError::UnsafePermissions)
    );
    assert!(path.exists());
}

#[test]
fn launch_boundary_rechecks_added_pin_game_and_core_bindings_after_materialisation() {
    for label in ["trainer-pin", "snapshot", "fuse-core", "retroarch-frontend"] {
        let env = Env::new(label);
        let evidence = env.user_file(label, b"original");
        let built = build(&env, "late-evidence");
        let original_digest = built.plan.digest().to_string();
        let plan = built.plan.with_source_bindings(&[SourceBinding {
            path: evidence.clone(),
            expected_sha256: sha256_hex(b"original"),
        }]);
        assert_ne!(plan.digest(), original_digest);
        let spawned = Cell::new(false);
        let session = execute_cheat_runtime::<_, Fake>(
            &plan,
            &binding(),
            &env.roots,
            (),
            |(), _| {
                fs::write(&evidence, b"changed after materialisation").unwrap();
            },
            |()| {
                spawned.set(true);
                unreachable!("stale evidence must not reach the emulator")
            },
        );
        assert!(!spawned.get());
        assert_eq!(session.receipt().handoff, HandoffOutcome::NotReached);
        assert_eq!(session.receipt().cleanup, CleanupOutcome::Completed);
        assert!(!plan.root().exists());
        assert!(
            session
                .receipt()
                .errors
                .iter()
                .any(|e| e.contains("before handoff"))
        );
    }
}

#[test]
fn a_source_replaced_by_a_fifo_before_handoff_is_refused_without_blocking() {
    let env = Env::new("late-fifo");
    let source = env.user_file("pin", b"original");
    let built = build_with(
        &env,
        "late-fifo",
        vec![],
        vec![SourceBinding {
            path: source.clone(),
            expected_sha256: sha256_hex(b"original"),
        }],
    );
    let before = std::time::Instant::now();
    let session = execute_cheat_runtime::<_, Fake>(
        &built.plan,
        &binding(),
        &env.roots,
        (),
        |(), _| {
            fs::remove_file(&source).unwrap();
            let name = std::ffi::CString::new(source.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: name is a live NUL-terminated path in this disposable fixture.
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        },
        |()| unreachable!("a FIFO is not launch evidence"),
    );
    assert!(before.elapsed() < std::time::Duration::from_secs(2));
    assert_eq!(session.receipt().handoff, HandoffOutcome::NotReached);
    assert_eq!(session.receipt().cleanup, CleanupOutcome::Completed);
}

// Scratch system folder: what the game stores there is kept, never deleted.

/// A plan with the RetroArch scratch system folder, optionally holding one
/// file EmuWiz placed there itself.
fn build_with_system(env: &Env, id: &str, placed: Option<&[u8]>) -> (Built, PathBuf) {
    let root = env.root_for(id);
    let system = root.join("retroarch").join("profile").join("system");
    let mut parts = parts_for(env, id);
    parts.directories = vec![
        root.join("retroarch"),
        root.join("retroarch").join("profile"),
        system.clone(),
    ];
    if let Some(bytes) = placed {
        parts.files.push(RuntimeFile::new(
            system.join("emuwiz-placed.dat"),
            bytes.to_vec(),
            RuntimeFileKind::Config,
        ));
    }
    let built = Built {
        config: root.join("c.cfg"),
        cheat: root.join("none"),
        plan: CheatRuntimePlan::new(parts).unwrap(),
    };
    (built, system)
}

fn kept_path(env: &Env, id: &str) -> PathBuf {
    env.roots
        .approved_root
        .join(format!("{KEPT_FOLDER_PREFIX}{}-system", workspace_name(id)))
}

fn kept_notes(receipt: &CheatRuntimeReceipt) -> Vec<String> {
    receipt
        .notes
        .iter()
        .filter(|n| n.starts_with(KEPT_FOLDER_NOTE_START))
        .cloned()
        .collect()
}

/// Runs one launch to its end while `arrives` writes into its folder at the
/// last moment of every removal.
fn end_with_late_files(
    env: &Env,
    id: &str,
    arrives: impl FnMut(&Path) + 'static,
) -> CheatRuntimeReceipt {
    let (built, _) = build_with_system(env, id, None);
    let fake = Fake::new();
    let (mut session, _, _) = run(env, &built, &binding(), &fake);
    BEFORE_OWN_FILES_GO.with(|hook| *hook.borrow_mut() = Some(Box::new(arrives)));
    fake.exit_with(true);
    let receipt = session.poll().clone();
    BEFORE_OWN_FILES_GO.with(|hook| *hook.borrow_mut() = None);
    receipt
}

/// A file that appears in the folder while it is removed does not make the end
/// of a launch fail, and one the game stored is kept, not deleted.
#[test]
fn a_file_arriving_during_the_removal_does_not_fail_the_end_of_a_launch() {
    let env = Env::new("late-file");
    let mut once = true;
    let receipt = end_with_late_files(&env, "lf", move |root| {
        if std::mem::take(&mut once) {
            fs::write(root.join("late.log"), b"late").unwrap();
            let system = root.join("retroarch/profile/system");
            fs::create_dir_all(&system).unwrap();
            fs::write(system.join("memcard.srm"), b"progress").unwrap();
        }
    });
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!env.root_for("lf").exists());
    let kept = kept_path(&env, "lf");
    assert_eq!(fs::read(kept.join("memcard.srm")).unwrap(), b"progress");
    assert_eq!(kept_notes(&receipt).len(), 1);
}

/// While files keep arriving the folder stays, still known as EmuWiz's, so a
/// later clean-up can remove it.
#[test]
fn a_folder_that_never_empties_keeps_its_label() {
    let env = Env::new("late-files");
    let receipt = end_with_late_files(&env, "ls", |root| {
        fs::write(root.join("late.log"), b"late").unwrap();
    });
    assert!(
        matches!(receipt.cleanup, CleanupOutcome::Failed { .. }),
        "{:?}",
        receipt.cleanup
    );
    assert!(verify_owned(&env.roots.approved_root, &env.root_for("ls")).is_ok());
}

#[test]
fn a_file_the_game_stores_in_the_scratch_system_folder_survives_a_normal_end() {
    let env = Env::new("keep-normal");
    let (built, system) = build_with_system(&env, "kn", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    fs::create_dir(system.join("core")).unwrap();
    fs::write(system.join("core").join("memcard.srm"), b"progress").unwrap();
    fake.exit_with(true);
    let receipt = session.poll().clone();

    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(
        !env.root_for("kn").exists(),
        "the rest of the workspace goes"
    );
    let kept = kept_path(&env, "kn");
    assert_eq!(
        fs::read(kept.join("core").join("memcard.srm")).unwrap(),
        b"progress"
    );
    // Said once, in plain words, with the path.
    // With no data folder set it stays in the temporary area, and says so.
    assert_eq!(
        kept_notes(&receipt),
        vec![format!(
            "This game stored files in a temporary folder. EmuWiz kept them here: {}. \
             That folder is emptied when the computer restarts; copy them somewhere safe.",
            kept.display()
        )]
    );
    // Asking again neither repeats the note nor touches the kept folder.
    session.cleanup_now();
    assert_eq!(kept_notes(session.receipt()).len(), 1);
    assert!(kept.join("core").join("memcard.srm").exists());
    // A later stale scan never lists or removes it.
    let scan = scan_cheat_runtime_workspaces(&env.roots, now_unix() + 7200, 0);
    assert!(scan.iter().all(|e| e.path != kept));
    assert!(cleanup_stale_workspace(&env.roots, &kept, now_unix() + 7200, 0).is_err());
    assert!(kept.join("core").join("memcard.srm").exists());
}

#[test]
fn a_file_in_the_scratch_system_folder_survives_an_early_end_and_a_failed_start() {
    // Early end: the emulator stopped and clean-up is asked for at once.
    let env = Env::new("keep-early");
    let (built, system) = build_with_system(&env, "ke", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    fs::write(system.join("settings.bin"), b"mine").unwrap();
    fake.exit_with(false);
    assert_eq!(session.cleanup_now(), CleanupOutcome::Completed);
    assert_eq!(
        fs::read(kept_path(&env, "ke").join("settings.bin")).unwrap(),
        b"mine"
    );
    assert_eq!(kept_notes(session.receipt()).len(), 1);
    assert!(!env.root_for("ke").exists());

    // Failure: the start fails after something was written there.
    let (built, system) = build_with_system(&env, "kf", None);
    let session: CheatRuntimeSession<Fake> = execute_cheat_runtime(
        &built.plan,
        &binding(),
        &env.roots,
        Vec::<OsString>::new(),
        |c: Args, _| c,
        |_| {
            fs::write(system.join("half.sav"), b"partial").unwrap();
            Err("exec failed".to_string())
        },
    );
    assert_eq!(session.receipt().cleanup, CleanupOutcome::Completed);
    assert_eq!(
        fs::read(kept_path(&env, "kf").join("half.sav")).unwrap(),
        b"partial"
    );
    assert_eq!(kept_notes(session.receipt()).len(), 1);
    assert!(!env.root_for("kf").exists());
}

#[test]
fn a_file_in_the_scratch_system_folder_survives_the_stale_clean_up_at_a_later_start() {
    let env = Env::new("keep-stale");
    let (built, system) = build_with_system(&env, "ks", None);
    let (workspace, _) =
        CheatRuntimeWorkspace::materialise(&built.plan, &binding(), &env.roots).unwrap();
    fs::write(system.join("game.srm"), b"saved").unwrap();
    let dead = dead_pid();
    let mut marker = workspace.marker().clone();
    marker.created_unix = now_unix().saturating_sub(3600);
    marker.owner_pid = dead;
    marker.owner_start_ticks = None;
    marker.emulator_pid = Some(dead);
    update_marker(workspace.root(), &marker).unwrap();
    let root = workspace.root().to_path_buf();
    drop(workspace);

    let kept = cleanup_stale_workspace(&env.roots, &root, now_unix(), DEFAULT_STALE_GRACE_SECS)
        .unwrap()
        .expect("the game's folder is kept");
    assert_eq!(kept, kept_path(&env, "ks"));
    assert!(kept_folder_note(&kept).contains(&kept.display().to_string()));
    assert!(!root.exists());
    assert_eq!(fs::read(kept.join("game.srm")).unwrap(), b"saved");
    // The next start's scan and clean-up leave it alone.
    let scan = scan_cheat_runtime_workspaces(&env.roots, now_unix(), 0);
    assert!(scan.iter().all(|e| e.path != kept));
    assert!(cleanup_stale_workspace(&env.roots, &kept, now_unix(), 0).is_err());
    assert_eq!(fs::read(kept.join("game.srm")).unwrap(), b"saved");
}

#[test]
fn an_untouched_scratch_system_folder_is_removed_as_before() {
    let env = Env::new("keep-none");
    // Empty (an empty sub-folder does not count).
    let (built, system) = build_with_system(&env, "ka", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    fs::create_dir(system.join("empty")).unwrap();
    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!env.root_for("ka").exists());
    assert!(!kept_path(&env, "ka").exists());
    assert!(kept_notes(&receipt).is_empty());

    // Only EmuWiz's own file, unchanged.
    let (built, system) = build_with_system(&env, "kb", Some(b"emuwiz data"));
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    assert_eq!(
        fs::read(system.join("emuwiz-placed.dat")).unwrap(),
        b"emuwiz data"
    );
    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!env.root_for("kb").exists());
    assert!(!kept_path(&env, "kb").exists());
    assert!(kept_notes(&receipt).is_empty());
    // Nothing else was left under the approved root.
    assert_eq!(
        fs::read_dir(&env.roots.approved_root).unwrap().count(),
        0,
        "no folder is left behind for an ordinary game"
    );
}

#[test]
fn a_file_emuwiz_placed_that_the_core_changed_is_kept() {
    let env = Env::new("keep-changed");
    let (built, system) = build_with_system(&env, "kc", Some(b"emuwiz data"));
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    fs::write(system.join("emuwiz-placed.dat"), b"emuwiz DATA").unwrap();
    fake.exit_with(true);
    let receipt = session.poll().clone();
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    let kept = kept_path(&env, "kc");
    assert_eq!(
        fs::read(kept.join("emuwiz-placed.dat")).unwrap(),
        b"emuwiz DATA"
    );
    assert_eq!(kept_notes(&receipt).len(), 1);
}

#[test]
fn a_link_in_the_scratch_system_folder_is_kept_as_a_link_and_never_followed() {
    let env = Env::new("keep-link");
    let outside = env.user_file("outside.txt", b"user data");
    let (built, system) = build_with_system(&env, "kl", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    symlink(&outside, system.join("link")).unwrap();
    fake.exit_with(true);
    session.poll();
    let kept = kept_path(&env, "kl");
    assert!(
        fs::symlink_metadata(kept.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&outside).unwrap(), b"user data");
}

// Durable copy into the EmuWiz data folder.

/// Polls until the background copy has reported, for at most ten seconds.
fn finish(session: &mut CheatRuntimeSession<Fake>) -> CheatRuntimeReceipt {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !session.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the copy never reported"
        );
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    session.receipt().clone()
}

fn restart_wording(path: &Path) -> String {
    format!(
        "This game stored files in a temporary folder. EmuWiz kept them here: {}. \
         That folder is emptied when the computer restarts; copy them somewhere safe.",
        path.display()
    )
}

#[test]
fn a_kept_folder_is_copied_to_the_data_folder_and_the_temporary_one_removed() {
    let env = Env::new("durable-ok");
    let data = env.base.join("data");
    let (built, system) = build_with_system(&env, "dok", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    session.keep_durably_in(data.clone());
    fs::create_dir(system.join("core")).unwrap();
    fs::write(system.join("core").join("game.srm"), b"progress").unwrap();
    fs::write(system.join("top.cfg"), b"setting").unwrap();
    fake.exit_with(true);
    let receipt = finish(&mut session);

    let durable = data.join(DURABLE_KEPT_DIR).join("dok-system");
    assert_eq!(
        fs::read(durable.join("core").join("game.srm")).unwrap(),
        b"progress"
    );
    assert_eq!(fs::read(durable.join("top.cfg")).unwrap(), b"setting");
    assert!(!kept_path(&env, "dok").exists(), "the temporary copy goes");
    assert!(!env.root_for("dok").exists());
    assert_eq!(kept_notes(&receipt), vec![kept_folder_note(&durable)]);
    assert!(!kept_notes(&receipt)[0].contains("restarts"));
    // No staging folder is left behind.
    let names: Vec<_> = fs::read_dir(data.join(DURABLE_KEPT_DIR))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("dok-system")]);
}

#[test]
fn a_failed_copy_leaves_the_temporary_folder_and_says_a_restart_empties_it() {
    let env = Env::new("durable-fail");
    let data = env.base.join("data");
    let outside = env.user_file("outside.txt", b"user data");
    let (built, system) = build_with_system(&env, "dfl", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    session.keep_durably_in(data.clone());
    fs::write(system.join("game.srm"), b"progress").unwrap();
    // The verified copy refuses a link, so the copy cannot be whole.
    symlink(&outside, system.join("link")).unwrap();
    fake.exit_with(true);
    let receipt = finish(&mut session);

    let kept = kept_path(&env, "dfl");
    assert_eq!(fs::read(kept.join("game.srm")).unwrap(), b"progress");
    assert!(
        fs::symlink_metadata(kept.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(kept_notes(&receipt), vec![restart_wording(&kept)]);
    assert!(!data.join(DURABLE_KEPT_DIR).join("dfl-system").exists());
    // Nothing unfinished is left in the data folder.
    assert_eq!(
        fs::read_dir(data.join(DURABLE_KEPT_DIR)).unwrap().count(),
        0
    );
    assert_eq!(fs::read(&outside).unwrap(), b"user data");
}

#[test]
fn an_existing_destination_is_never_overwritten_and_the_temporary_folder_stays() {
    let env = Env::new("durable-exists");
    let data = env.base.join("data");
    let existing = data.join(DURABLE_KEPT_DIR).join("dex-system");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("game.srm"), b"older").unwrap();
    let (built, system) = build_with_system(&env, "dex", None);
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    session.keep_durably_in(data.clone());
    fs::write(system.join("game.srm"), b"newer").unwrap();
    fake.exit_with(true);
    let receipt = finish(&mut session);

    assert_eq!(fs::read(existing.join("game.srm")).unwrap(), b"older");
    let kept = kept_path(&env, "dex");
    assert_eq!(fs::read(kept.join("game.srm")).unwrap(), b"newer");
    assert_eq!(kept_notes(&receipt), vec![restart_wording(&kept)]);
}

// Kept folders an earlier launch left behind (EmuWiz closed during the copy).

fn leftover_notes(receipt: &CheatRuntimeReceipt) -> Vec<String> {
    receipt
        .notes
        .iter()
        .filter(|n| n.starts_with(LEFTOVER_KEPT_NOTE_START))
        .cloned()
        .collect()
}

fn kept_dir(root: &Path, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let dir = root.join(format!("{KEPT_FOLDER_PREFIX}{WORKSPACE_DIR_PREFIX}{name}"));
    fs::create_dir_all(&dir).unwrap();
    for (file, bytes) in files {
        fs::write(dir.join(file), bytes).unwrap();
    }
    dir
}

#[test]
fn a_leftover_kept_folder_is_copied_and_named_at_the_next_launch() {
    let td = tempfile::TempDir::new().unwrap();
    let env = Env {
        base: td.path().join("w"),
        roots: CheatRuntimeRoots {
            approved_root: td.path().join("w").join("approved"),
        },
    };
    fs::create_dir_all(&env.base).unwrap();
    let data = td.path().join("data");
    let built = build(&env, "next");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    // What an earlier launch left when EmuWiz closed during its copy.
    let leftover = kept_dir(
        &env.roots.approved_root,
        "old-system",
        &[("game.srm", b"progress")],
    );
    session.keep_durably_in(data.clone());
    session.recover_earlier_kept_folders(vec![env.roots.approved_root.clone()]);
    fake.exit_with(true);
    let receipt = finish(&mut session);

    let durable = data.join(DURABLE_KEPT_DIR).join("old-system");
    assert_eq!(fs::read(durable.join("game.srm")).unwrap(), b"progress");
    assert!(!leftover.exists(), "removed from temp only after the copy");
    // Said once, with the path, by the note Game Details shows.
    let notes = leftover_notes(&receipt);
    assert_eq!(
        notes,
        vec![format!(
            "{LEFTOVER_KEPT_NOTE_START} EmuWiz kept them here: {}",
            durable.display()
        )]
    );
    assert!(is_kept_folder_note(&notes[0]));
    assert!(!notes[0].contains("restarts"));
    // Nothing left for the next launch to find.
    let again = recover_kept_folders(std::slice::from_ref(&env.roots.approved_root), &data);
    assert_eq!(again, KeptRecovery::default());
}

#[test]
fn an_interrupted_copy_is_redone_and_never_shown_as_finished() {
    let td = tempfile::TempDir::new().unwrap();
    let approved = td.path().join("approved");
    let data = td.path().join("data");
    let durable = data.join(DURABLE_KEPT_DIR);
    fs::create_dir_all(&durable).unwrap();
    let dead = dead_pid();
    // Interrupted, its kept folder still there: EmuWiz's own, incomplete.
    let source = kept_dir(&approved, "old-system", &[("game.srm", b"whole")]);
    let half = durable.join(format!(".staging-old-system-{dead}-123"));
    fs::create_dir_all(&half).unwrap();
    fs::write(half.join("game.srm"), b"wh").unwrap();
    // Interrupted, its kept folder gone: left exactly as it is and named.
    let orphan = durable.join(format!(".staging-gone-system-{dead}-9"));
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("game.srm"), b"part").unwrap();
    // A copy this process is making: never touched.
    let busy_source = kept_dir(&approved, "busy-system", &[("a.srm", b"a")]);
    let busy = durable.join(format!(".staging-busy-system-{}-1", std::process::id()));
    fs::create_dir_all(&busy).unwrap();

    let found = recover_kept_folders(std::slice::from_ref(&approved), &data);

    assert!(!half.exists());
    assert_eq!(
        fs::read(durable.join("old-system").join("game.srm")).unwrap(),
        b"whole"
    );
    assert!(!source.exists());
    assert_eq!(fs::read(orphan.join("game.srm")).unwrap(), b"part");
    assert!(!durable.join("gone-system").exists());
    assert!(busy.exists() && busy_source.join("a.srm").exists());
    assert!(!durable.join("busy-system").exists());
    assert!(found.failures.is_empty(), "{:?}", found.failures);
    assert_eq!(found.notes.len(), 2, "{:?}", found.notes);
    assert!(found.notes.iter().all(|n| is_kept_folder_note(n)));
    let orphan_note = found
        .notes
        .iter()
        .find(|n| n.contains(&orphan.display().to_string()))
        .expect("the incomplete copy is named");
    assert!(orphan_note.contains("interrupted") && orphan_note.contains("incomplete"));
    assert!(!orphan_note.contains("EmuWiz kept them here"));
    assert!(
        found
            .notes
            .iter()
            .all(|n| !n.contains(&half.display().to_string()))
    );
}

#[test]
fn under_a_data_folder_root_there_is_no_restart_sentence() {
    let td = tempfile::TempDir::new().unwrap();
    let data = td.path().join("data");
    let outside = td.path().join("outside.txt");
    fs::write(&outside, b"user data").unwrap();
    // Flatpak: the launch root is in the data folder. The copy fails (a
    // link), so the folder stays where it is: no restart sentence.
    let flatpak_root = data.join("retroarch-launches");
    let kept = kept_dir(&flatpak_root, "fp-system", &[("game.srm", b"x")]);
    symlink(&outside, kept.join("link")).unwrap();
    let found = recover_kept_folders(&[flatpak_root], &data);
    assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
    assert!(found.notes[0].contains(&kept.display().to_string()));
    assert!(!found.notes[0].contains("restarts"), "{}", found.notes[0]);
    assert!(kept.join("game.srm").exists());
    assert_eq!(kept_note_for(&kept, Some(&data)), kept_folder_note(&kept));

    // The temporary root: the sentence is said.
    let temp_root = td.path().join("tmp-root");
    let kept = kept_dir(&temp_root, "tp-system", &[("game.srm", b"x")]);
    symlink(&outside, kept.join("link")).unwrap();
    let found = recover_kept_folders(&[temp_root], &data);
    assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
    assert!(found.notes[0].contains("emptied when the computer restarts"));
    assert_eq!(kept_note_for(&kept, Some(&data)), restart_wording(&kept));
    assert_eq!(fs::read(&outside).unwrap(), b"user data");
}

#[test]
fn a_failed_leftover_copy_logs_its_reason_and_keeps_the_folder() {
    let td = tempfile::TempDir::new().unwrap();
    let approved = td.path().join("approved");
    let data = td.path().join("data");
    // The destination is taken: never overwritten, and why is logged.
    let taken = data.join(DURABLE_KEPT_DIR).join("dup-system");
    fs::create_dir_all(&taken).unwrap();
    fs::write(taken.join("game.srm"), b"older").unwrap();
    let source = kept_dir(&approved, "dup-system", &[("game.srm", b"newer")]);

    let found = recover_kept_folders(&[approved], &data);

    assert_eq!(found.failures.len(), 1, "{:?}", found.failures);
    let why = &found.failures[0];
    assert!(
        why.contains(&source.display().to_string())
            && why.contains("could not be copied")
            && why.contains("already exists"),
        "{why}"
    );
    assert_eq!(fs::read(taken.join("game.srm")).unwrap(), b"older");
    assert_eq!(fs::read(source.join("game.srm")).unwrap(), b"newer");
    assert_eq!(found.notes.len(), 1);
    assert!(found.notes[0].contains(&source.display().to_string()));
}

// The settings write-back and clean-up wait for RetroArch itself.

/// A process list holding `processes` (pid, name, command line).
fn fake_proc(root: &Path, processes: &[(&str, &str, &str)]) {
    for (pid, comm, cmdline) in processes {
        let dir = root.join(pid);
        fs::create_dir_all(dir.join("fd")).unwrap();
        fs::write(dir.join("comm"), comm).unwrap();
        fs::write(dir.join("cmdline"), cmdline.replace(' ', "\0")).unwrap();
        fs::write(dir.join("cgroup"), "0::/user.slice/user-1000.slice\n").unwrap();
    }
}

#[test]
fn the_write_back_and_clean_up_wait_while_retroarch_still_runs() {
    use crate::launch::cheat_runtime_retroarch::{RETROARCH_STILL_RUNNING, retroarch_closed_check};
    use std::sync::atomic::AtomicBool;
    let td = tempfile::TempDir::new().unwrap();
    let env = Env {
        base: td.path().join("w"),
        roots: CheatRuntimeRoots {
            approved_root: td.path().join("w").join("approved"),
        },
    };
    fs::create_dir_all(&env.base).unwrap();
    let workspace = env.root_for("wait");
    let proc_root = td.path().join("proc");
    let config = workspace.join("retroarch").join("profile.cfg");
    fake_proc(
        &proc_root,
        &[
            ("900100", "bash", "/bin/bash"),
            // This launch's RetroArch: its --config is in the workspace.
            (
                "900101",
                "retroarch",
                &format!("/usr/bin/retroarch --config {}", config.display()),
            ),
            // One the player opened separately: never waited for.
            ("900102", "retroarch", "/usr/bin/retroarch"),
        ],
    );
    let built = build(&env, "wait");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    let written = Arc::new(AtomicBool::new(false));
    let flag = written.clone();
    session.after_exit(move || {
        flag.store(true, Ordering::SeqCst);
        "written back".into()
    });
    let scanned = proc_root.clone();
    let watched = workspace.clone();
    session.wait_until_emulator_closed(move || {
        retroarch_closed_check(
            crate::cheat_finder::running_guard::launch_retroarch_running_in(
                &scanned, &watched, None, None,
            ),
        )
    });
    session.closed_check.as_mut().unwrap().every = std::time::Duration::ZERO;

    // The launcher (the watched child) ended; RetroArch itself still runs.
    fake.exit_with(true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut polls = 0;
    while polls < 3 {
        assert!(std::time::Instant::now() < deadline, "no answer");
        session.poll();
        if session
            .receipt()
            .notes
            .iter()
            .any(|n| n == RETROARCH_STILL_RUNNING)
        {
            polls += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !written.load(Ordering::SeqCst),
        "never written while it runs"
    );
    assert!(env.root_for("wait").exists(), "its files are left in place");
    assert_eq!(
        session.receipt().cleanup,
        CleanupOutcome::DeferredEmulatorRunning
    );
    assert!(!session.is_finished());

    // This launch's RetroArch closed (the separate one still runs): written
    // back, then cleaned up.
    fs::remove_dir_all(proc_root.join("900101")).unwrap();
    let receipt = finish(&mut session);
    assert!(written.load(Ordering::SeqCst));
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!env.root_for("wait").exists());
    // The waiting sentence was said once.
    assert_eq!(
        receipt
            .notes
            .iter()
            .filter(|n| *n == RETROARCH_STILL_RUNNING)
            .count(),
        1
    );
    assert!(receipt.notes.iter().any(|n| n == "written back"));
}

/// The window thread polls the session to its end; the process scan and the
/// settings step run on the "has it closed" worker, never on that thread
/// (the scan refuses there, and a refusal would leave the launch uncleaned).
#[test]
fn an_ordinary_launch_ends_cleanly_when_polled_on_the_window_thread() {
    use crate::launch::cheat_runtime_retroarch::retroarch_closed_check;
    use std::sync::atomic::AtomicBool;
    let td = tempfile::TempDir::new().unwrap();
    let env = Env {
        base: td.path().join("w"),
        roots: CheatRuntimeRoots {
            approved_root: td.path().join("w").join("approved"),
        },
    };
    fs::create_dir_all(&env.base).unwrap();
    let proc_root = td.path().join("proc");
    fake_proc(&proc_root, &[("900100", "bash", "/bin/bash")]);
    let built = build(&env, "window");
    let workspace = env.root_for("window");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    let worker_ran = Arc::new(AtomicBool::new(false));
    let ran = worker_ran.clone();
    let scanned = proc_root.clone();
    let watched = workspace.clone();
    // The step runs on its own worker: the process scan is allowed there,
    // and refuses on the window thread.
    session.after_exit_in_background(move || {
        let state = crate::cheat_finder::running_guard::launch_retroarch_running_in(
            &scanned, &watched, None, None,
        )
        .state;
        ran.store(true, Ordering::SeqCst);
        if matches!(
            retroarch_closed_check(
                crate::cheat_finder::running_guard::launch_retroarch_running_in(
                    &scanned, &watched, None, None
                )
            ),
            EmulatorClosedCheck::Closed
        ) {
            format!("settings saved ({state:?})")
        } else {
            "the scan refused".into()
        }
    });
    session.wait_until_emulator_closed(|| EmulatorClosedCheck::Closed);
    session.closed_check.as_mut().unwrap().every = std::time::Duration::ZERO;
    // This thread is the window thread from here on.
    crate::memory_card_inventory::restore_guard::mark_window_thread();
    fake.exit_with(true);
    let receipt = finish(&mut session);
    assert!(worker_ran.load(Ordering::SeqCst));
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(
        receipt
            .notes
            .iter()
            .any(|n| n.starts_with("settings saved")),
        "{:?}",
        receipt.notes
    );
    assert!(!env.root_for("window").exists(), "nothing left behind");
}

#[test]
fn only_a_retroarch_using_this_launchs_folder_is_waited_for() {
    use crate::cheat_finder::running_guard::launch_retroarch_running_in;
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    let td = tempfile::TempDir::new().unwrap();
    let workspace = td.path().join("approved").join("cheats-scope");
    fs::create_dir_all(&workspace).unwrap();
    let state =
        |proc_root: &Path| launch_retroarch_running_in(proc_root, &workspace, None, None).state;

    // A RetroArch the player opened separately, and another launch's.
    let separate = td.path().join("proc-separate");
    fake_proc(
        &separate,
        &[
            ("900200", "retroarch", "/usr/bin/retroarch"),
            (
                "900201",
                "retroarch",
                &format!(
                    "/usr/bin/retroarch --config {}",
                    td.path().join("approved/cheats-other/r.cfg").display()
                ),
            ),
        ],
    );
    assert_eq!(state(&separate), EmulatorQuiescence::Closed);

    // Named on its command line (either form).
    let named = td.path().join("proc-named");
    fake_proc(
        &named,
        &[(
            "900210",
            "retroarch",
            &format!("/usr/bin/retroarch --config={}/r.cfg", workspace.display()),
        )],
    );
    assert_eq!(state(&named), EmulatorQuiescence::Running);

    // Only an open file in the workspace (an AppImage started without it on
    // the command line it shows).
    let open = td.path().join("proc-open");
    fake_proc(&open, &[("900220", "retroarch", "/usr/bin/retroarch")]);
    symlink(workspace.join("r.cfg"), open.join("900220/fd/3")).unwrap();
    assert_eq!(state(&open), EmulatorQuiescence::Running);
}

/// A process's start in `/proc/<pid>/stat` (field 22, clock ticks after
/// boot) and the boot time in `/proc/stat`, for the fake process list.
fn fake_start(root: &Path, pid: &str, seconds_after_boot: u64, boot: u64) {
    // SAFETY: sysconf has no preconditions.
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).unwrap();
    // pid (comm) state, then fields 4..21 as zeros, then field 22.
    let zeros = vec!["0"; 18].join(" ");
    fs::write(
        root.join(pid).join("stat"),
        format!(
            "{pid} (retro arch) S {zeros} {} 0 0\n",
            seconds_after_boot * per_second
        ),
    )
    .unwrap();
    fs::write(root.join("stat"), format!("cpu 0 0 0 0\nbtime {boot}\n")).unwrap();
}

/// A RetroArch that cannot be read is never taken for closed; only one
/// proven not to be this launch's is left out (B1).
#[test]
fn a_retroarch_that_cannot_be_read_still_counts_unless_it_started_before_the_launch() {
    use crate::cheat_finder::running_guard::launch_retroarch_running_in;
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    let td = tempfile::TempDir::new().unwrap();
    let workspace = td.path().join("approved").join("cheats-scope");
    fs::create_dir_all(&workspace).unwrap();
    let boot = 1_700_000_000;
    // Counted from the computer's start, as process start times are.
    let launched = crate::cheat_finder::running_guard::LaunchMoment::after_boot(
        std::time::Duration::from_secs(1000),
    );

    // Its command line cannot be read (an empty one says nothing either).
    let hidden = td.path().join("proc-hidden");
    fake_proc(&hidden, &[("900300", "retroarch", "/usr/bin/retroarch")]);
    fs::write(hidden.join("900300/cmdline"), b"").unwrap();
    fake_start(&hidden, "900300", 1000, boot);
    let state = launch_retroarch_running_in(&hidden, &workspace, None, Some(launched)).state;
    assert_ne!(state, EmulatorQuiescence::Closed, "unreadable command line");

    // Its command line names nothing here, but its open files cannot be read.
    let no_fds = td.path().join("proc-no-fds");
    fake_proc(&no_fds, &[("900310", "retroarch", "/usr/bin/retroarch")]);
    fs::remove_dir(no_fds.join("900310/fd")).unwrap();
    fake_start(&no_fds, "900310", 1000, boot);
    let state = launch_retroarch_running_in(&no_fds, &workspace, None, Some(launched)).state;
    assert_ne!(state, EmulatorQuiescence::Closed, "unreadable open files");
    // Without a launch time it is just as uncertain.
    let state = launch_retroarch_running_in(&no_fds, &workspace, None, None).state;
    assert_ne!(state, EmulatorQuiescence::Closed, "no launch time");

    // The same RetroArch started well before this launch is not this one.
    fake_start(&no_fds, "900310", 100, boot);
    let state = launch_retroarch_running_in(&no_fds, &workspace, None, Some(launched)).state;
    assert_eq!(
        state,
        EmulatorQuiescence::Closed,
        "started before the launch"
    );
    // Its start time unreadable: it cannot be told, so it counts.
    fs::remove_file(no_fds.join("900310/stat")).unwrap();
    let state = launch_retroarch_running_in(&no_fds, &workspace, None, Some(launched)).state;
    assert_ne!(state, EmulatorQuiescence::Closed, "start time unreadable");

    // An older one whose command line cannot be read is not this one either.
    fake_start(&hidden, "900300", 100, boot);
    let state = launch_retroarch_running_in(&hidden, &workspace, None, Some(launched)).state;
    assert_eq!(state, EmulatorQuiescence::Closed, "older and unreadable");

    // One that names this launch's folder always counts, even with a start
    // time that looks older (the clock was set back, or the times are off):
    // otherwise the settings would be written and the folder removed while
    // it is still playing.
    let naming = td.path().join("proc-naming");
    let config = workspace.join("retroarch").join("profile.cfg");
    fake_proc(
        &naming,
        &[(
            "900320",
            "retroarch",
            &format!("/usr/bin/retroarch --config {}", config.display()),
        )],
    );
    fake_start(&naming, "900320", 100, boot);
    let state = launch_retroarch_running_in(&naming, &workspace, None, Some(launched)).state;
    assert_ne!(
        state,
        EmulatorQuiescence::Closed,
        "names the folder, older start"
    );
}

/// The "cannot tell yet" words fit a note whole, and a note that names
/// the launch's folder keeps the folder however long the words are: it is
/// what the player needs to find their files.
#[test]
fn the_cannot_tell_note_is_whole_and_always_names_the_folder() {
    use crate::launch::cheat_runtime_retroarch::RETROARCH_CLOSED_UNKNOWN;
    assert!(
        RETROARCH_CLOSED_UNKNOWN.chars().count() <= super::MAX_FOLDER_NOTE_WORDS,
        "{} characters",
        RETROARCH_CLOSED_UNKNOWN.chars().count()
    );
    let folder = std::path::Path::new("/tmp/emuwiz-cheats/a-launch-folder-with-a-long-name");
    let td = tempfile::TempDir::new().unwrap();
    let env = Env {
        base: td.path().join("w"),
        roots: CheatRuntimeRoots {
            approved_root: td.path().join("w").join("approved"),
        },
    };
    fs::create_dir_all(&env.base).unwrap();
    let mut receipt = CheatRuntimeReceipt::new(&build(&env, "long").plan);
    assert!(receipt.note_with_folder(&"word ".repeat(400), folder));
    assert!(receipt.notes[0].ends_with(&folder.display().to_string()));
    // Full: nothing is said, and the caller is told so.
    while receipt.notes.len() < super::MAX_RECEIPT_ERRORS {
        receipt.note("another");
    }
    assert!(!receipt.note_with_folder("words", folder));
}

/// A kept-folder note is said whole: a long folder and the restart warning
/// after it are never cut off (M1).
#[test]
fn a_kept_folder_note_keeps_a_long_folder_and_the_restart_warning() {
    let td = tempfile::TempDir::new().unwrap();
    let env = Env {
        base: td.path().join("w"),
        roots: CheatRuntimeRoots {
            approved_root: td.path().join("w").join("approved"),
        },
    };
    fs::create_dir_all(&env.base).unwrap();
    let built = build(&env, "long-note");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    let folder = PathBuf::from(format!("/tmp/{}/kept", "a-long-folder-name".repeat(12)));
    let note = super::kept_note_for(&folder, None);
    assert!(note.chars().count() > super::MAX_ERROR_CHARS);
    session.push_kept_note(note.clone());
    assert_eq!(session.receipt().notes.last(), Some(&note));
}

/// It could not be told whether RetroArch closed: nothing is written or
/// removed, the player is told once where the launch's files are, and
/// EmuWiz keeps asking; once closed is proven both steps run (B2).
#[test]
fn when_it_cannot_be_told_nothing_is_written_until_closed_is_proven() {
    use crate::launch::cheat_runtime_retroarch::RETROARCH_CLOSED_UNKNOWN;
    use std::sync::atomic::AtomicBool;
    let td = tempfile::TempDir::new().unwrap();
    let env = Env {
        base: td.path().join("w"),
        roots: CheatRuntimeRoots {
            approved_root: td.path().join("w").join("approved"),
        },
    };
    fs::create_dir_all(&env.base).unwrap();
    let built = build(&env, "unknown");
    let fake = Fake::new();
    let (mut session, _, _) = run(&env, &built, &binding(), &fake);
    let written = Arc::new(AtomicBool::new(false));
    let flag = written.clone();
    session.after_exit(move || {
        flag.store(true, Ordering::SeqCst);
        "written back".into()
    });
    let closed = Arc::new(AtomicBool::new(false));
    let answer = closed.clone();
    session.wait_until_emulator_closed(move || {
        if answer.load(Ordering::SeqCst) {
            EmulatorClosedCheck::Closed
        } else {
            EmulatorClosedCheck::Unknown(RETROARCH_CLOSED_UNKNOWN.into())
        }
    });
    session.closed_check.as_mut().unwrap().every = std::time::Duration::ZERO;
    fake.exit_with(true);
    let root = env.root_for("unknown");
    let said = |session: &CheatRuntimeSession<Fake>| {
        session
            .receipt()
            .notes
            .iter()
            .filter(|n| n.starts_with(RETROARCH_CLOSED_UNKNOWN))
            .cloned()
            .collect::<Vec<_>>()
    };
    // Many unknown answers: said once, with the launch's folder; never given up.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while session.closed_check.as_ref().unwrap().unknown < 10 {
        assert!(std::time::Instant::now() < deadline, "no answers");
        session.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let notes = said(&session);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains(&root.display().to_string()), "{notes:?}");
    assert!(!written.load(Ordering::SeqCst), "never written blind");
    assert!(!session.is_finished());
    assert_eq!(
        session.receipt().cleanup,
        CleanupOutcome::DeferredEmulatorRunning
    );
    assert!(root.exists());
    assert!(verify_owned(&env.roots.approved_root, &root).is_ok());
    assert_eq!(
        session.cleanup_now(),
        CleanupOutcome::DeferredEmulatorRunning
    );
    assert!(root.exists());

    // Closed is proven later: written back, then cleaned up.
    closed.store(true, Ordering::SeqCst);
    let receipt = finish(&mut session);
    assert!(written.load(Ordering::SeqCst));
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!root.exists());
    assert_eq!(said(&session).len(), 1, "said once");
}

/// For this test the only program running is a shell.
fn no_retroarch_runs(env: &Env) {
    let list = env.base.join("processes");
    fake_proc(&list, &[("900100", "bash", "/bin/bash")]);
    crate::cheat_finder::running_guard::TEST_PROCESS_LIST.set(Some(list));
}

/// A RetroArch launch EmuWiz stopped waiting for: at the next start, once
/// no RetroArch using its folder runs, the game's files are kept and copied
/// like any kept folder; one whose EmuWiz still runs is left alone (B2).
#[test]
fn the_next_start_keeps_the_files_of_an_abandoned_retroarch_launch() {
    let env = Env::new("abandoned");
    let data = env.base.join("data");
    no_retroarch_runs(&env);
    let dead = dead_pid();
    let mark = |root: &Path, owner: u32| {
        let marker_path = root.to_path_buf();
        let mut marker = verify_owned(&env.roots.approved_root, &marker_path).unwrap();
        marker.adapter_id = "retroarch".into();
        marker.owner_pid = owner;
        marker.owner_start_ticks = None;
        update_marker(&marker_path, &marker).unwrap();
        let system = root.join("retroarch/profile/system");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("game.srm"), b"progress").unwrap();
    };
    let abandoned = orphan(&env, "gone", 3600, dead, Some(dead));
    mark(&abandoned, dead);
    let live = orphan(&env, "live", 3600, std::process::id(), None);
    mark(&live, std::process::id());

    let found = recover_kept_folders(std::slice::from_ref(&env.roots.approved_root), &data);

    // The abandoned launch's save reached the data folder, said once.
    let copied: Vec<PathBuf> = fs::read_dir(data.join(DURABLE_KEPT_DIR))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(copied.len(), 1, "{copied:?}");
    assert_eq!(fs::read(copied[0].join("game.srm")).unwrap(), b"progress");
    assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
    assert!(!abandoned.join("retroarch/profile/system").exists());
    // The workspace itself stays for the stale clean-up.
    assert!(abandoned.exists());
    // One whose EmuWiz is still running is not touched.
    assert_eq!(
        fs::read(live.join("retroarch/profile/system/game.srm")).unwrap(),
        b"progress"
    );
}

/// After the computer restarted, the dead EmuWiz's recorded start (counted
/// from the earlier start of the computer) can be far larger than any start
/// now: it is still only a threshold, never a failure, so the abandoned
/// launch's files are kept, and its RetroArch, gone with the restart, is
/// never waited for.
#[test]
fn the_next_start_after_a_restart_still_keeps_an_abandoned_launchs_files() {
    let env = Env::new("rebooted");
    let data = env.base.join("data");
    no_retroarch_runs(&env);
    let dead = dead_pid();
    let abandoned = orphan(&env, "before-restart", 3600, dead, Some(dead));
    let mut marker = verify_owned(&env.roots.approved_root, &abandoned).unwrap();
    marker.adapter_id = "retroarch".into();
    marker.owner_pid = dead;
    // About 300 days after the earlier start, at 100 ticks a second.
    marker.owner_start_ticks = Some(2_600_000_000);
    update_marker(&abandoned, &marker).unwrap();
    let system = abandoned.join("retroarch/profile/system");
    fs::create_dir_all(&system).unwrap();
    fs::write(system.join("game.srm"), b"progress").unwrap();

    let found = recover_kept_folders(std::slice::from_ref(&env.roots.approved_root), &data);

    let copied: Vec<PathBuf> = fs::read_dir(data.join(DURABLE_KEPT_DIR))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(copied.len(), 1, "{copied:?} {:?}", found.notes);
    assert_eq!(fs::read(copied[0].join("game.srm")).unwrap(), b"progress");
}

/// Another check reading the list of running programs at that moment is
/// waited for a little; one that does not end leaves everything as it is,
/// and the start after that keeps the files.
#[test]
fn an_abandoned_launchs_files_are_kept_although_another_check_was_running() {
    use crate::memory_card_inventory::restore_guard::scan_in_progress;
    let env = Env::new("busy-check");
    let data = env.base.join("data");
    no_retroarch_runs(&env);
    let list = env.base.join("processes");
    let abandon = |id: &str| {
        let dead = dead_pid();
        let root = orphan(&env, id, 3600, dead, Some(dead));
        let mut marker = verify_owned(&env.roots.approved_root, &root).unwrap();
        marker.adapter_id = "retroarch".into();
        marker.owner_pid = dead;
        update_marker(&root, &marker).unwrap();
        let system = root.join("retroarch/profile/system");
        fs::create_dir_all(&system).unwrap();
        fs::write(system.join("game.srm"), b"progress").unwrap();
        system.join("game.srm")
    };
    let recover = || recover_kept_folders(std::slice::from_ref(&env.roots.approved_root), &data);
    let kept = || {
        fs::read_dir(data.join(DURABLE_KEPT_DIR))
            .into_iter()
            .flatten()
            .count()
    };

    let first = abandon("first");
    let other = scan_in_progress(&list);
    let ends = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(other);
    });
    recover();
    ends.join().unwrap();
    assert_eq!(kept(), 1);
    assert!(!first.exists());

    let second = abandon("second");
    let other = scan_in_progress(&list);
    recover();
    assert_eq!(kept(), 1, "never kept without an answer");
    assert_eq!(fs::read(&second).unwrap(), b"progress");
    drop(other);
    recover();
    assert_eq!(kept(), 2);
    assert!(!second.exists());
}

/// The player's settings are saved after a game although another check was
/// running at that moment; while no answer comes, nothing says "closed".
#[test]
fn whether_the_players_settings_are_free_is_asked_again_while_another_check_runs() {
    use crate::cheat_finder::running_guard::{ask_until, own_settings_in};
    use crate::memory_card_inventory::restore_guard::scan_in_progress;
    let td = tempfile::TempDir::new().unwrap();
    let list = td.path().join("processes");
    fake_proc(&list, &[("900100", "bash", "/bin/bash")]);
    let other = scan_in_progress(&list);
    let ends = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        drop(other);
    });
    assert_eq!(own_settings_in(ask_until(), &list, &[]), Ok(()));
    ends.join().unwrap();
    let _other = scan_in_progress(&list);
    assert!(own_settings_in(ask_until(), &list, &[]).is_err());
}

/// EmuWiz stopped after a copy finished but before the temporary folder was
/// removed: the identical copy counts as done and the temporary folder
/// goes; a different one at that name is never replaced (B3).
#[test]
fn a_copy_already_made_counts_as_done_and_a_different_one_is_kept_apart() {
    let td = tempfile::TempDir::new().unwrap();
    let approved = td.path().join("approved");
    let data = td.path().join("data");
    let durable = data.join(DURABLE_KEPT_DIR);
    let source = kept_dir(&approved, "same-system", &[("game.srm", b"progress")]);
    fs::create_dir_all(durable.join("same-system")).unwrap();
    fs::write(durable.join("same-system/game.srm"), b"progress").unwrap();
    assert_eq!(
        make_kept_folder_durable(&source, &data).unwrap(),
        durable.join("same-system")
    );
    assert!(!source.exists());

    let other = kept_dir(&approved, "diff-system", &[("game.srm", b"newer")]);
    fs::create_dir_all(durable.join("diff-system")).unwrap();
    fs::write(durable.join("diff-system/game.srm"), b"older").unwrap();
    assert!(make_kept_folder_durable(&other, &data).is_err());
    assert_eq!(fs::read(other.join("game.srm")).unwrap(), b"newer");
    assert_eq!(
        fs::read(durable.join("diff-system/game.srm")).unwrap(),
        b"older"
    );
}

/// An interrupted copy whose kept folder is gone is named once, not at
/// every start (B3).
#[test]
fn an_interrupted_copy_left_as_it_is_is_named_only_once() {
    let td = tempfile::TempDir::new().unwrap();
    let approved = td.path().join("approved");
    fs::create_dir_all(&approved).unwrap();
    let data = td.path().join("data");
    let durable = data.join(DURABLE_KEPT_DIR);
    let dead = dead_pid();
    let orphan = durable.join(format!(".staging-gone-system-{dead}-9"));
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("game.srm"), b"part").unwrap();

    let first = recover_kept_folders(std::slice::from_ref(&approved), &data);
    assert_eq!(first.notes.len(), 1, "{:?}", first.notes);
    assert!(first.notes[0].contains(&orphan.display().to_string()));
    let again = recover_kept_folders(std::slice::from_ref(&approved), &data);
    assert!(again.notes.is_empty(), "{:?}", again.notes);
    // Still exactly as it was.
    assert_eq!(fs::read(orphan.join("game.srm")).unwrap(), b"part");
}
