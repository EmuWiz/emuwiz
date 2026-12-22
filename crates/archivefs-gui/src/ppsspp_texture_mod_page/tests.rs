use super::*;
use archivefs_core::game_identity::IdentityPlatform;
use archivefs_core::patch_manager::*;

#[test]
fn refused_texture_undo_preserves_receipt_and_reports_failure() {
    texture_undo(true);
}

#[test]
fn successful_texture_undo_clears_receipt_and_error() {
    texture_undo(false);
}

fn texture_undo(interfere: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("source");
    let destination = root.join("PSP/TEXTURES");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(source.join("new.png"), b"texture").unwrap();
    let identity = PpssppTextureIdentity {
        disc_id: "ULUS-12345".into(),
        platform: IdentityPlatform::Psp,
    };
    let build = build_ppsspp_texture_pack_manifest(&PpssppTexturePackBuildRequest {
        source_root: source.clone(),
        identity: identity.clone(),
        name: "Fixture".into(),
    })
    .unwrap();
    let plan = build_ppsspp_texture_pack_preview(&PpssppTexturePackPreviewRequest {
        selected_archive: root.join("game.iso"),
        identity,
        destination_root: destination.clone(),
        source_root: source.clone(),
        manifest: build.manifest,
    })
    .unwrap();
    let transaction = build_ppsspp_texture_pack_transaction_plan(&plan, "ppsspp", &source).unwrap();
    let history = root.join("history");
    let backups = root.join("backups");
    let applied = execute_ppsspp_texture_pack_apply(
        &transaction,
        &SharedApplyOptions {
            dry_run: false,
            confirmation: Some(SharedApplyConfirmation {
                plan_id: transaction.plan_id.clone(),
                general_approved: true,
                replacement_approved: true,
            }),
            operation_id: generate_shared_operation_id(),
            timestamp_unix_seconds: 1_700_000_000,
            current_context: transaction.context.clone(),
            history_root: history.clone(),
            backup_root: backups.clone(),
        },
    )
    .apply;
    assert_eq!(applied.journal.status, SharedApplyStatus::Success);
    let preview = preview_shared_rollback(
        applied.journal_path.as_ref().unwrap(),
        &destination,
        &backups,
    );
    assert!(preview.available);
    // A change after preview must not erase the installed receipt in the GUI.
    let output = destination.join("ULUS-12345/new.png");
    if interfere {
        std::fs::write(&output, b"foreign texture").unwrap();
    }
    let result = execute_shared_rollback(
        &preview,
        &SharedRollbackOptions {
            confirmation: SharedRollbackConfirmation {
                preview_id: preview.preview_id.clone(),
                approved: true,
            },
            rollback_operation_id: generate_shared_operation_id(),
            timestamp_unix_seconds: 1_700_000_001,
            history_root: history,
            backup_root: backups,
        },
    );
    assert_eq!(
        result.status,
        if interfere {
            SharedApplyStatus::Failed
        } else {
            SharedApplyStatus::Success
        }
    );
    let mut state = PpssppTextureModPageState {
        applied: Some(applied),
        error: Some("previous operation error".into()),
        ..Default::default()
    };
    state.finish_rollback(result);
    if interfere {
        assert!(
            state.applied.is_some(),
            "failed Undo must retain the installed receipt"
        );
        assert!(
            state
                .error
                .as_deref()
                .unwrap()
                .contains("Undo did not complete")
        );
        assert_eq!(std::fs::read(output).unwrap(), b"foreign texture");
    } else {
        assert!(state.applied.is_none());
        assert!(state.error.is_none());
        assert!(!output.exists());
    }
    assert_eq!(std::fs::read(source.join("new.png")).unwrap(), b"texture");
}

/// Waits (bounded) for the worker's answer, polling as frames would.
fn answer_at(
    state: &mut PpssppTextureModPageState,
    at: Instant,
    probes: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> Option<PlayCopy<PpssppProfile>> {
    let started = Instant::now();
    loop {
        let counter = probes.clone();
        let answer = state.play_copy(at, move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            PlayCopy::ChooseOne { copies: 2 }
        });
        if answer.is_some() || started.elapsed() > Duration::from_secs(10) {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn which_ppsspp_play_uses_is_found_on_a_worker_and_reused_within_the_ttl() {
    use std::sync::atomic::Ordering;
    let mut state = PpssppTextureModPageState::default();
    let start = Instant::now();
    let probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // The first frame never waits: it starts the worker and shows nothing yet.
    let counter = probes.clone();
    assert!(
        state
            .play_copy(start, move || {
                std::thread::sleep(Duration::from_millis(50));
                counter.fetch_add(1, Ordering::SeqCst);
                PlayCopy::ChooseOne { copies: 2 }
            })
            .is_none()
    );
    let answer = answer_at(&mut state, start, &probes);
    assert_eq!(answer, Some(PlayCopy::ChooseOne { copies: 2 }));
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    // Inside the TTL: the answer is reused, nothing is probed again.
    let again = answer_at(&mut state, start + Duration::from_secs(1), &probes);
    assert_eq!(again, Some(PlayCopy::ChooseOne { copies: 2 }));
    assert_eq!(
        probes.load(Ordering::SeqCst),
        1,
        "a frame inside the TTL must not re-probe"
    );
    // After it: a fresh probe starts on a worker.
    let later = start + PROFILE_DISCOVERY_TTL + Duration::from_secs(1);
    let waited = Instant::now();
    while probes.load(Ordering::SeqCst) < 2 && waited.elapsed() < Duration::from_secs(10) {
        let _ = answer_at(&mut state, later, &probes);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        probes.load(Ordering::SeqCst),
        2,
        "the TTL expiring forces a fresh probe"
    );
}

fn ppsspp_profile_at(folder: &str) -> PpssppProfile {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let portable = temp.path().join("portable");
    std::fs::create_dir_all(portable.join("memstick/PSP")).unwrap();
    std::fs::create_dir_all(portable.join("PSP")).unwrap();
    let roots = archivefs_core::patch_manager::PpssppProfileDiscoveryRoots {
        xdg_config_home: home.join(".config"),
        xdg_data_home: home.join(".local/share"),
        home,
        explicit_configuration_roots: vec![portable.clone()],
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: std::collections::BTreeMap::new(),
        appimage_directory: None,
        path_override: Some(Vec::new()),
    };
    let mut profile = archivefs_core::emulator_install_choice::without_choice(|| {
        archivefs_core::patch_manager::discover_ppsspp_profiles(&roots)
            .profiles
            .into_iter()
            .next()
    })
    .expect("the explicit PPSSPP settings folder is listed");
    profile.configuration_path = PathBuf::from(folder);
    profile
}

#[test]
fn an_install_refuses_when_play_s_ppsspp_changed_since_the_plan() {
    let copy_at = |folder: &str| crate::emulator_setup::play_copy::SameCopy {
        folder: PathBuf::from(folder),
        program: PathBuf::from("/usr/bin/ppsspp"),
        launch: archivefs_core::launch::installation::LaunchInstallation::Native,
        data: None,
    };
    let exact_at = |folder: &str| PlayCopy::Exact(ppsspp_profile_at(folder), copy_at(folder));
    let planned = &copy_at("/native/ppsspp");
    assert_eq!(
        install_target_unchanged(planned, &exact_at("/native/ppsspp")),
        Ok(())
    );
    let refused = Err(
        "The PPSSPP Play uses changed since this page was opened. Nothing was changed. Look again."
            .to_string(),
    );
    assert_eq!(
        install_target_unchanged(planned, &exact_at("/flatpak/ppsspp")),
        refused
    );
    assert_eq!(
        install_target_unchanged(planned, &PlayCopy::ChooseOne { copies: 2 }),
        refused
    );
}

#[test]
fn apply_result_shows_shared_transaction_warnings() {
    use crate::shared_apply_warnings::test_support::{assert_shows_warning, render, warned_result};
    let result = warned_result();
    assert_shows_warning(&render(|ui| show_applied_summary(ui, &result)));
}

mod rollback_warnings {
    use super::*;
    use crate::shared_apply_warnings::test_support::*;

    fn message(rollback: Option<SharedRollbackResult>) -> String {
        incomplete_install_message(&PpssppTexturePackApplyResult {
            apply: partly_failed_result(),
            rollback,
        })
    }

    #[test]
    fn warning_text_follows_a_successful_rollback() {
        assert_rollback_succeeded(&message(Some(succeeded_rollback())));
    }

    #[test]
    fn warning_text_follows_a_failed_rollback() {
        assert_rollback_failed(&message(Some(failed_rollback())));
    }

    #[test]
    fn warning_text_says_when_no_rollback_ran() {
        assert_rollback_did_not_run(&message(None));
    }
}

fn inject(state: &mut PpssppTextureModPageState, work: Work) {
    let (sender, receiver) = mpsc::channel();
    sender.send(work).unwrap();
    state.worker = Some(receiver);
}

#[test]
fn polling_an_empty_worker_stays_busy_and_keeps_the_receipt() {
    let mut state = PpssppTextureModPageState::default();
    let (_sender, receiver) = mpsc::channel::<Work>();
    state.worker = Some(receiver);
    assert!(state.is_busy());
    assert!(!state.poll());
    assert!(state.is_busy());
    // A running job is never dropped by a context reset.
    state.reset();
    assert!(state.is_busy());
}

#[test]
fn a_cancelled_picker_changes_nothing_and_a_chosen_one_clears_stale_state() {
    let mut state = PpssppTextureModPageState {
        source_root: Some("/old".into()),
        error: Some("old".into()),
        ..Default::default()
    };
    inject(&mut state, Work::Picked(None));
    assert!(state.poll());
    assert_eq!(state.source_root.as_deref(), Some(Path::new("/old")));
    inject(&mut state, Work::Picked(Some("/new".into())));
    assert!(state.poll());
    assert_eq!(state.source_root.as_deref(), Some(Path::new("/new")));
    assert!(state.error.is_none() && state.plan.is_none());
}

#[test]
fn install_is_reported_only_after_the_worker_returns_success() {
    let mut state = PpssppTextureModPageState::default();
    inject(&mut state, Work::Installed(Err("no history root".into())));
    assert!(state.poll());
    assert!(state.applied.is_none());
    assert!(state.error.as_deref().unwrap().contains("did not start"));
    // A vanished worker is an unknown outcome, never "Installed".
    let (sender, receiver) = mpsc::channel::<Work>();
    drop(sender);
    state.worker = Some(receiver);
    assert!(state.poll());
    assert!(state.applied.is_none());
    assert!(
        state
            .error
            .as_deref()
            .unwrap()
            .contains("stopped unexpectedly")
    );
    assert!(!state.is_busy());
}

#[test]
fn a_failed_undo_start_retains_the_installed_receipt() {
    let mut state = PpssppTextureModPageState::default();
    inject(&mut state, Work::RolledBack(Err("no backup root".into())));
    assert!(state.poll());
    assert!(
        state
            .error
            .as_deref()
            .unwrap()
            .contains("receipt was retained")
    );
}

#[test]
fn journal_timestamps_are_real_not_the_2023_placeholder() {
    assert!(now() > 1_700_000_001, "{}", now());
}

#[test]
fn another_games_pack_plan_and_receipt_never_carry_over() {
    let mut state = PpssppTextureModPageState {
        source_root: Some("/pack".into()),
        error: Some("old".into()),
        ..Default::default()
    };
    state.sync(Path::new("/games/a.iso"), "p", "D1");
    state.source_root = Some("/pack".into());
    state.sync(Path::new("/games/a.iso"), "p", "D1");
    assert!(state.source_root.is_some(), "same game keeps its pack");
    state.sync(Path::new("/games/b.iso"), "p", "D2");
    assert!(state.source_root.is_none() && state.error.is_none());
    // A running job pins the state until it finishes.
    let (_sender, receiver) = mpsc::channel::<Work>();
    state.worker = Some(receiver);
    state.source_root = Some("/pack".into());
    state.sync(Path::new("/games/c.iso"), "p", "D3");
    assert!(!state.belongs_to(Path::new("/games/c.iso"), "p", "D3"));
    assert!(state.source_root.is_some());
}
