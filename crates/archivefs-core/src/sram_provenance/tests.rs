use super::*;
#[test]
fn exact_object_change_and_links_are_refused() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("save.srm");
    fs::write(&path, b"one").unwrap();
    let first = object(&path).unwrap().0;
    current(&first).unwrap();
    fs::write(&path, b"two").unwrap();
    assert!(current(&first).is_err());
    let link = t.path().join("alias");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(object(&link).is_err());
}
#[test]
fn sealed_origin_store_survives_restart_and_refuses_tampering() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("origins");
    let store = store::Store::open(&path, true).unwrap();
    assert!(store.receipts().unwrap().is_empty());
    drop(store);
    let store = store::Store::open(&path, false).unwrap();
    assert!(store.receipts().unwrap().is_empty());
    fs::write(path.join("forged.json"), b"{}").unwrap();
    assert!(store.receipts().is_err());
}

fn context(t: &Path) -> Context {
    fs::write(t.join("rom.gb"), b"ROM!").unwrap();
    fs::write(t.join("retroarch.cfg"), b"test=true\n").unwrap();
    let saves = t.join("saves");
    fs::create_dir_all(&saves).unwrap();
    let m = fs::metadata(&saves).unwrap();
    let s = Stamp::from_metadata(&m);
    Context {
        cartridge: object(&t.join("rom.gb")).unwrap().0,
        container: None,
        cartridge_identity: crate::game_identity::IdentityEvidence {
            kind: crate::game_identity::IdentityKind::LooseRomSha256,
            status: crate::game_identity::IdentityStatus::Verified,
            value: Some(object(&t.join("rom.gb")).unwrap().0.sha256),
            confidence: crate::game_identity::IdentityConfidence::StructuredMetadata,
            provenance: crate::game_identity::IdentityProvenance {
                archive_path: t.join("rom.gb"),
                member_path: None,
                member_index: None,
                method: "synthetic boundary fixture".into(),
            },
            diagnostic: "synthetic verified bytes".into(),
        },
        executable: object(&t.join("host")).unwrap().0,
        core: object(&t.join("core.so")).unwrap().0,
        scope: Scope {
            selected_executable: t.join("host"),
            selected_core: t.join("core.so"),
            configuration: object(&t.join("retroarch.cfg")).unwrap().0,
            saves,
            saves_identity: DirectoryIdentity {
                device: s.device,
                inode: s.inode,
            },
            profile: "Native/User".into(),
            effective_settings: None,
            also_installed: Vec::new(),
        },
    }
}
fn build_host(t: &Path) {
    use std::process::Command;
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sram_provenance");
    assert!(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(t.join("core.so"))
            .arg(source.join("test_core.c"))
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("cc")
            .arg("-o")
            .arg(t.join("host"))
            .arg(source.join("test_host.c"))
            .args(["-ldl", "-pthread"])
            .status()
            .unwrap()
            .success()
    );
}
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn observe(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
) -> protocol::Transcript {
    observe_named(t, ctx, mode, eligible, "arbitrary-name.srm")
}
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn observe_named(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
    name: &str,
) -> protocol::Transcript {
    let config = ctx.scope.configuration.clone();
    observe_config(t, ctx, mode, eligible, name, &config, &config.stamp)
}
/// The host opens `opened`; the observer watches it, and the reader expects
/// `expected` (the stamp proved at launch).
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn observe_config(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
    name: &str,
    opened: &Object,
    expected: &Stamp,
) -> protocol::Transcript {
    observe_through(
        t,
        ctx,
        mode,
        eligible,
        name,
        opened,
        expected,
        false,
        protocol::Launcher::Direct,
    )
}
/// [`observe_config`], with the host started either directly or (`shell`)
/// as a child of `/bin/sh`, which is then the process started, as `flatpak`
/// is for a sandboxed RetroArch; the reader holds the sender to `launcher`.
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
#[allow(clippy::too_many_arguments)]
fn observe_through(
    t: &Path,
    ctx: Context,
    mode: &str,
    eligible: std::collections::BTreeMap<PathBuf, SramOrigin>,
    name: &str,
    opened: &Object,
    expected: &Stamp,
    shell: bool,
    launcher: protocol::Launcher,
) -> protocol::Transcript {
    let config_stamp = expected.clone();
    use std::{
        os::{fd::AsRawFd, unix::process::CommandExt},
        process::Command,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU32},
        },
        time::{Duration, Instant},
    };
    let lib = t.join("observer.so");
    fs::write(
        &lib,
        include_bytes!(concat!(env!("OUT_DIR"), "/sram-observer.so")),
    )
    .unwrap();
    let (parent, child) = protocol::observer_pair().unwrap();
    let fd = child.as_raw_fd();
    let mut cookie = 0u64;
    let mut len = 8;
    assert_eq!(
        unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_COOKIE,
                (&mut cookie as *mut u64).cast(),
                &mut len,
            )
        },
        0
    );
    let pid = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (reader_pid, reader_stop) = (pid.clone(), stop.clone());
    let read_ctx = ctx.clone();
    let reader = std::thread::spawn(move || {
        protocol::read(
            parent,
            read_ctx,
            &config_stamp,
            eligible,
            reader_pid,
            reader_stop,
            launcher,
        )
    });
    let save = ctx.scope.saves.join(name);
    let host_arguments = [
        ctx.core.path.as_os_str(),
        ctx.cartridge.path.as_os_str(),
        save.as_os_str(),
        opened.path.as_os_str(),
        std::ffi::OsStr::new(mode),
    ];
    let mut command = if shell {
        // The shell is started without the observer and starts the host
        // with it, as a child (not by exec: a command follows it).
        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("LD_PRELOAD=\"$1\" \"$0\" \"$2\" \"$3\" \"$4\" \"$5\" \"$6\"; exit $?")
            .arg(&ctx.executable.path)
            .arg(&lib)
            .args(host_arguments);
        command
    } else {
        let mut command = Command::new(&ctx.executable.path);
        command.args(host_arguments).env("LD_PRELOAD", &lib);
        command
    };
    command
        .env("EMUWIZ_SRAM_OBSERVER_FD", fd.to_string())
        .env("EMUWIZ_SRAM_COOKIE", cookie.to_string())
        .env("EMUWIZ_SRAM_CORE", &ctx.core.path)
        .env("EMUWIZ_SRAM_CONFIG", &opened.path)
        .env("EMUWIZ_SRAM_ROOT", &ctx.scope.saves);
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut process = command.spawn().unwrap();
    pid.store(process.id(), Ordering::Release);
    drop(child);
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        if let Some(status) = process.try_wait().unwrap() {
            assert!(status.success(), "host exit {status}, mode {mode}");
            break;
        }
        if Instant::now() > deadline {
            process.kill().unwrap();
            process.wait().unwrap();
            stop.store(true, Ordering::Release);
            panic!("Observer blocked native host in {mode}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    reader.join().unwrap()
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn actual_native_witness_and_refusals() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    for mode in ["normal", "blocking", "errno"] {
        let transcript = observe(t.path(), ctx.clone(), mode, Default::default());
        assert!(transcript.complete(), "{mode}: {:?}", transcript.reason);
        assert_eq!(transcript.artifacts.len(), 1);
        let artifact = transcript.artifacts.into_values().next().unwrap();
        current(&artifact).unwrap();
    }
    for mode in [
        "shadow",
        "partial",
        "state",
        "mixed",
        "interrupted",
        "historical",
    ] {
        let transcript = observe(t.path(), ctx.clone(), mode, Default::default());
        assert!(
            !transcript.complete() || transcript.artifacts.is_empty(),
            "incorrect provenance in {mode}"
        );
    }
}
/// S1 in a real session: RetroArch reads a save no origin names and writes
/// it back. The session's end must leave it "made before tracking" (so the
/// save is offered for confirmation), never complete and never a failure.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_save_made_before_tracking_is_still_offered_when_the_session_ends() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let name = "made-before-tracking.srm";
    std::fs::write(ctx.scope.saves.join(name), [7u8; 8192]).unwrap();
    let transcript = observe_named(t.path(), ctx, "historical", Default::default(), name);
    assert!(!transcript.complete());
    assert!(
        transcript.complete_but_unrecorded(),
        "{:?}",
        transcript.reason
    );
    assert!(capture::made_before_tracking(
        &transcript,
        &Default::default()
    ));
}
/// Flatpak RetroArch 1.22 on a new profile opens the core, reads from it and
/// closes it before opening it again to play. That session is witnessed;
/// a core closed after its game-loading function was handed out is not.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_core_closed_before_its_game_loads_may_be_opened_again() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let transcript = observe(t.path(), ctx.clone(), "reopened", Default::default());
    assert!(transcript.complete(), "{:?}", transcript.reason);
    assert_eq!(transcript.artifacts.len(), 1);
    let transcript = observe(t.path(), ctx, "reloaded", Default::default());
    assert!(
        !transcript.complete() || transcript.artifacts.is_empty(),
        "a core reopened after its game loader was resolved gave provenance"
    );
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn two_native_witnesses_survive_sealed_refresh_and_one_stale_artifact_is_refused() {
    use crate::persistent_state_inventory::*;
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let mut receipts = Vec::new();
    for (session, filename) in [("first", "first.srm"), ("second", "second.srm")] {
        let transcript = observe_named(
            t.path(),
            ctx.clone(),
            "normal",
            Default::default(),
            filename,
        );
        assert!(transcript.complete(), "{:?}", transcript.reason);
        let artifact = transcript.artifacts.into_values().next().unwrap();
        receipts.push(Receipt {
            version: 1,
            session: session.into(),
            context: ctx.clone(),
            origins: vec![SramOrigin {
                state: OriginState::Associated,
                session: session.into(),
                context: ctx.clone(),
                artifact,
                explanation: "isolated native witness".into(),
                made_with_cheats: false,
                adopted: None,
                continues_adopted: None,
            }],
            reason: None,
        });
    }
    let store = store::Store::open(&t.path().join("origins"), true).unwrap();
    for receipt in &receipts {
        store
            .publish(&format!("{}.json", receipt.session), receipt)
            .unwrap();
    }
    drop(store);
    let store = store::Store::open(&t.path().join("origins"), false).unwrap();
    let roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )];
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(&mut inventory, store.receipts().unwrap(), Some(&ctx.scope));
    assert_eq!(inventory.records.len(), 2);
    assert!(inventory.records.iter().all(|r| {
        r.sram_origin.as_ref().is_some_and(|origin| {
            origin.state == OriginState::Associated
                && origin.context == ctx
                && origin.artifact.path == r.path
                && Some(&origin.artifact.sha256) == r.sha256.as_ref()
        })
    }));

    // The recorded bytes back as a new file (new inode and times), as
    // Restore and Undo write it (C2 acceptance 2026-12-05: after a restore
    // the save dropped out of tracking). Owner 2026-12-05: identical bytes
    // alone are not the recorded save; an EmuWiz restore record naming that
    // path and those bytes is.
    let second = ctx.scope.saves.join("second.srm");
    let recorded = fs::read(&second).unwrap();
    let replacement = ctx.scope.saves.join(".second.srm.restoring");
    fs::write(&replacement, &recorded).unwrap();
    fs::rename(&replacement, &second).unwrap();
    let origin_of = |put_back: &PutBack| {
        let mut listed = inventory_persistent_state(&roots);
        inventory::project_with(
            &mut listed,
            store.receipts().unwrap(),
            Some(&ctx.scope),
            put_back,
        );
        listed
            .records
            .into_iter()
            .find(|r| r.path == second)
            .and_then(|r| r.sram_origin)
            .unwrap()
    };
    let alone = origin_of(&PutBack::default());
    assert_eq!(
        alone.state,
        OriginState::NeedsReview,
        "identical bytes alone"
    );
    let sha = sha(&recorded);
    let elsewhere = origin_of(&PutBack::of(&ctx.scope.saves.join("first.srm"), &sha));
    assert_eq!(
        elsewhere.state,
        OriginState::NeedsReview,
        "a record of another path"
    );
    let restored = origin_of(&PutBack::of(&second, &sha));
    assert_eq!(
        restored.state,
        OriginState::Associated,
        "{}",
        restored.explanation
    );
    assert_eq!(
        super::as_now(&restored.artifact, &PutBack::default()).unwrap(),
        restored.artifact
    );

    fs::write(ctx.scope.saves.join("second.srm"), b"changed save bytes").unwrap();
    let mut stale = inventory_persistent_state(&roots);
    inventory::project(&mut stale, store.receipts().unwrap(), Some(&ctx.scope));
    assert_eq!(
        stale
            .records
            .iter()
            .find(|r| r.path.ends_with("first.srm"))
            .unwrap()
            .sram_origin
            .as_ref()
            .unwrap()
            .state,
        OriginState::Associated
    );
    assert_eq!(
        stale
            .records
            .iter()
            .find(|r| r.path.ends_with("second.srm"))
            .unwrap()
            .sram_origin
            .as_ref()
            .unwrap()
            .state,
        OriginState::NeedsReview
    );
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn association_persists_and_changed_or_conflicting_evidence_needs_review() {
    use crate::persistent_state_inventory::*;
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let transcript = observe(t.path(), ctx.clone(), "normal", Default::default());
    assert!(transcript.complete(), "{:?}", transcript.reason);
    let artifact = transcript.artifacts.into_values().next().unwrap();
    let origin = SramOrigin {
        state: OriginState::Associated,
        session: "first".into(),
        context: ctx.clone(),
        artifact: artifact.clone(),
        explanation: "witness".into(),
        made_with_cheats: false,
        adopted: None,
        continues_adopted: None,
    };
    let receipt = Receipt {
        version: 1,
        session: "first".into(),
        context: ctx.clone(),
        origins: vec![origin.clone()],
        reason: None,
    };
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    store.publish("first.json", &receipt).unwrap();
    drop(store);
    let store = store::Store::open(&store_path, false).unwrap();
    let roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )];
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(&mut inventory, store.receipts().unwrap(), Some(&ctx.scope));
    assert_eq!(
        inventory.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::Associated
    );
    assert!(inventory.records[0].game_identity.is_empty());
    let second = observe_named(
        t.path(),
        ctx.clone(),
        "normal",
        Default::default(),
        "save-witness.srm",
    );
    assert!(second.complete());
    let second_artifact = second.artifacts.into_values().next().unwrap();
    let mut second_receipt = receipt.clone();
    second_receipt.session = "second".into();
    second_receipt.origins[0].session = "second".into();
    second_receipt.origins[0].artifact = second_artifact.clone();
    store.publish("second.json", &second_receipt).unwrap();
    protocol::check_probe_refusals(&ctx, &origin);
    protocol::check_unrecorded_reads(&ctx, &origin);
    let mut probed = std::collections::BTreeMap::new();
    probed.insert(artifact.path.clone(), origin.clone());
    let probe = observe(t.path(), ctx.clone(), "probe", probed);
    assert!(probe.complete(), "{:?}", probe.reason);
    // That write refreshed file stamps; only its exact new artifact may be read.
    let mut probe_origin = origin.clone();
    probe_origin.artifact = probe.artifacts.into_values().next().unwrap();
    let mut partial = std::collections::BTreeMap::new();
    partial.insert(probe_origin.artifact.path.clone(), probe_origin.clone());
    assert!(!observe(t.path(), ctx.clone(), "probe-only", partial).complete());
    // The two read-gate exercises intentionally changed artifact stamps; use
    // a fresh complete write for subsequent persistence/projection assertions.
    let fresh = observe(t.path(), ctx.clone(), "normal", Default::default());
    assert!(fresh.complete());
    let artifact = fresh.artifacts.into_values().next().unwrap();
    let mut origin = origin.clone();
    origin.artifact = artifact.clone();
    let mut receipt = receipt.clone();
    receipt.origins = vec![origin.clone()];
    let sibling = ctx.scope.saves.join("save-history.srm");
    fs::write(&sibling, fs::read(&artifact.path).unwrap()).unwrap();
    let generic_roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        None,
    )];
    let mut generic = inventory_persistent_state(&generic_roots);
    assert!(
        generic
            .records
            .iter()
            .all(|r| r.state_type == PersistentStateType::Unknown)
    );
    let old_portability = generic
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap()
        .portability_class;
    assert!(generic.records.iter().all(|r| r.path != artifact.path));
    inventory::project(
        &mut generic,
        vec![receipt.clone(), second_receipt.clone()],
        Some(&ctx.scope),
    );
    let attested = generic
        .records
        .iter()
        .find(|r| r.path == artifact.path)
        .unwrap();
    assert_eq!(attested.state_type, PersistentStateType::NativeSave);
    assert_eq!(attested.portability_class, PortabilityClass::DoNotTouch);
    let classified = generic
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap();
    assert_eq!(classified.state_type, PersistentStateType::NativeSave);
    assert_eq!(classified.portability_class, old_portability);
    assert!(classified.game_identity.is_empty());
    assert!(attested.game_identity.is_empty());
    assert_eq!(
        attested.sram_origin.as_ref().unwrap().state,
        OriginState::Associated
    );
    let historical = generic.records.iter().find(|r| r.path == sibling).unwrap();
    assert_eq!(historical.state_type, PersistentStateType::Unknown);
    assert!(historical.sram_origin.is_none());
    let known_state_roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::SaveState),
    )];
    let mut states = inventory_persistent_state(&known_state_roots);
    inventory::project(&mut states, vec![receipt.clone()], Some(&ctx.scope));
    assert!(
        states
            .records
            .iter()
            .all(|r| r.state_type == PersistentStateType::SaveState && r.sram_origin.is_none())
    );
    let overlap_roots = [generic_roots[0].clone(), known_state_roots[0].clone()];
    let mut overlap = inventory_persistent_state(&overlap_roots);
    inventory::project(
        &mut overlap,
        vec![receipt.clone(), second_receipt.clone()],
        Some(&ctx.scope),
    );
    assert!(overlap.records.iter().all(|r| {
        r.sram_origin
            .as_ref()
            .is_none_or(|o| o.state == OriginState::NeedsReview)
    }));
    assert!(
        overlap
            .records
            .iter()
            .filter(|r| r.path == second_artifact.path)
            .all(|r| r.state_type != PersistentStateType::NativeSave)
    );
    let mut identity_root = roots[0].clone();
    let mut foreign = ctx.cartridge_identity.clone();
    foreign.value = Some("different cartridge identity".into());
    identity_root.identity_evidence = vec![foreign];
    let mut ownership = inventory_persistent_state(&[identity_root]);
    inventory::project(
        &mut ownership,
        vec![receipt.clone(), second_receipt.clone()],
        Some(&ctx.scope),
    );
    assert!(ownership.records.iter().all(|r| {
        r.sram_origin
            .as_ref()
            .is_none_or(|o| o.state == OriginState::NeedsReview)
    }));
    let mut conflicting = second_receipt.clone();
    conflicting.context.cartridge.sha256 = "conflicting cartridge".into();
    conflicting.origins[0].context = conflicting.context.clone();
    let mut uncertain = inventory_persistent_state(&generic_roots);
    inventory::project(
        &mut uncertain,
        vec![second_receipt.clone(), conflicting],
        Some(&ctx.scope),
    );
    let uncertain = uncertain
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap();
    assert_eq!(uncertain.state_type, PersistentStateType::Unknown);
    assert_eq!(
        uncertain.sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let mut eligible = std::collections::BTreeMap::new();
    eligible.insert(artifact.path.clone(), origin.clone());
    assert!(observe(t.path(), ctx.clone(), "historical", eligible).complete());
    let mut conflict = receipt.clone();
    conflict.context.cartridge.sha256 = "another cartridge".into();
    conflict.origins[0].context = conflict.context.clone();
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(
        &mut inventory,
        vec![receipt.clone(), conflict],
        Some(&ctx.scope),
    );
    assert_eq!(
        inventory.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let mut changed_scope = ctx.scope.clone();
    changed_scope.selected_executable = t.path().join("another installation");
    let mut selected = inventory_persistent_state(&roots);
    inventory::project(&mut selected, vec![receipt.clone()], Some(&changed_scope));
    assert_eq!(
        selected.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let moved = ctx.scope.saves.join("same bytes elsewhere.srm");
    fs::rename(&artifact.path, &moved).unwrap();
    let mut missing = inventory_persistent_state(&roots);
    inventory::project(&mut missing, vec![receipt.clone()], Some(&ctx.scope));
    assert!(missing.records.iter().all(|r| r.sram_origin.is_none()));
    assert!(
        missing
            .warnings
            .iter()
            .any(|w| w.contains("missing, moved, unreadable"))
    );
    fs::rename(&moved, &artifact.path).unwrap();
    fs::write(&artifact.path, b"edited save").unwrap();
    fs::write(&second_artifact.path, b"changed witnessed save").unwrap();
    let mut stale = inventory_persistent_state(&generic_roots);
    inventory::project(&mut stale, vec![second_receipt.clone()], Some(&ctx.scope));
    let stale = stale
        .records
        .iter()
        .find(|r| r.path == second_artifact.path)
        .unwrap();
    assert_eq!(stale.state_type, PersistentStateType::Unknown);
    assert_eq!(
        stale.sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    let mut inventory = inventory_persistent_state(&roots);
    inventory::project(&mut inventory, vec![receipt], Some(&ctx.scope));
    assert_eq!(
        inventory.records[0].sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn loaded_mapping_and_cartridge_bytes_cannot_be_substituted() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let mut wrong = ctx.clone();
    wrong.core.stamp.inode += 1;
    assert!(!observe(t.path(), wrong, "normal", Default::default()).complete());
    let mut wrong = ctx;
    wrong.cartridge.sha256 = "different verified cartridge bytes".into();
    assert!(!observe(t.path(), wrong, "normal", Default::default()).complete());
}
#[test]
fn receipt_store_never_follows_replaced_metadata_parents() {
    let t = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), t.path().join("linked")).unwrap();
    assert!(store::Store::open(&t.path().join("linked/origins"), true).is_err());
    assert!(!outside.path().join("origins").exists());
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn caller_relative_loader_lookup_is_unchanged_with_observer() {
    use std::process::Command;
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    fs::write(
        root.join("a.c"),
        r#"#define _GNU_SOURCE
#include <dlfcn.h>
int probe_symbol(void){return 11;}
int next_probe(void){int(*p)(void)=dlsym(RTLD_NEXT,"probe_symbol");return p?p():-1;}
"#,
    )
    .unwrap();
    fs::write(root.join("b.c"), "int probe_symbol(void){return 22;}\n").unwrap();
    fs::write(
        root.join("scope.c"),
        r#"#define _GNU_SOURCE
#include <dlfcn.h>
int local_only(void){return 42;}
int default_probe(void){int(*p)(void)=dlsym(RTLD_DEFAULT,"local_only");return p?p():-1;}
"#,
    )
    .unwrap();
    fs::write(root.join("main.c"),r#"#define _GNU_SOURCE
#include <dlfcn.h>
int next_probe(void);
int main(int argc,char**argv){void*h=dlopen(argv[1],RTLD_NOW|RTLD_LOCAL);if(!h)return 3;int(*p)(void)=dlsym(h,"default_probe");return next_probe()==22&&p&&p()==42?0:4;}
"#).unwrap();
    for name in ["a", "b", "scope"] {
        assert!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .arg(root.join(format!("lib{name}.so")))
                .arg(root.join(format!("{name}.c")))
                .arg("-ldl")
                .status()
                .unwrap()
                .success()
        );
    }
    assert!(
        Command::new("cc")
            .arg(root.join("main.c"))
            .arg("-o")
            .arg(root.join("loader"))
            .arg(format!("-L{}", root.display()))
            .args([
                "-Wl,--no-as-needed",
                "-la",
                "-lb",
                "-ldl",
                "-Wl,-rpath,$ORIGIN"
            ])
            .status()
            .unwrap()
            .success()
    );
    let observer = root.join("observer.so");
    fs::write(
        &observer,
        include_bytes!(concat!(env!("OUT_DIR"), "/sram-observer.so")),
    )
    .unwrap();
    for preload in [false, true] {
        let mut command = Command::new(root.join("loader"));
        command.arg(root.join("libscope.so"));
        if preload {
            command.env("LD_PRELOAD", &observer);
        }
        assert!(
            command.status().unwrap().success(),
            "caller scope changed with preload={preload}"
        );
    }
}

/// A Play with cheats launch folder and its composed settings, built the way
/// the cheat runtime composes them.
fn cheat_launch(t: &Path, real: &str, generated_saves: &Path) -> (Scope, CheatRunAttestation) {
    fs::write(t.join("retroarch.cfg"), real).unwrap();
    let saves = t.join("saves");
    fs::create_dir_all(&saves).unwrap();
    let s = Stamp::from_metadata(&fs::metadata(&saves).unwrap());
    let scope = Scope {
        selected_executable: t.join("host"),
        selected_core: t.join("core.so"),
        configuration: object(&t.join("retroarch.cfg")).unwrap().0,
        saves: saves.clone(),
        saves_identity: DirectoryIdentity {
            device: s.device,
            inode: s.inode,
        },
        profile: "Native/User".into(),
        effective_settings: None,
        also_installed: Vec::new(),
    };
    let approved = crate::launch::retroarch_resource_projection::approved_retroarch_launch_root();
    fs::create_dir_all(&approved).unwrap();
    let launch_root = tempfile::Builder::new()
        .prefix("chronos-attest-test-")
        .tempdir_in(&approved)
        .unwrap()
        .keep();
    let config = launch_root.join("retroarch.cfg");
    let (text, _) = crate::launch::cheat_runtime_retroarch::compose_base_config(
        Some(real),
        &format!(
            "config_save_on_exit = \"false\"\nsavefile_directory = \"{}\"\n",
            generated_saves.display()
        ),
    );
    fs::write(&config, text).unwrap();
    let attestation = CheatRunAttestation {
        composed_config: config,
        launch_root,
        game_sha256: "abc".into(),
        pre_cheat_snapshots: Vec::new(),
        used: CheatsUsed::new(true),
    };
    (scope, attestation)
}

#[test]
fn only_emuwiz_composed_cheat_settings_saving_to_the_real_folder_are_attested() {
    let t = tempfile::tempdir().unwrap();
    let real = "video_driver = \"gl\"\nsavefile_directory = \"/elsewhere\"\n";
    let saves = t.path().join("saves");
    let (scope, a) = cheat_launch(t.path(), real, &saves);
    let held = |p: &Path| object(p).unwrap().0;
    let attested = |a: &CheatRunAttestation| {
        capture::attested_config(
            &a.composed_config.clone(),
            &held(&a.composed_config),
            &scope,
            a,
        )
    };
    attested(&a).unwrap();
    // Another file than the attested one.
    let other = a.launch_root.join("other.cfg");
    fs::copy(&a.composed_config, &other).unwrap();
    assert!(capture::attested_config(&other, &held(&other), &scope, &a).is_err());
    // Saves somewhere else than the real save folder.
    let (scope2, b) = cheat_launch(t.path(), real, &t.path().join("scratch-saves"));
    assert!(
        capture::attested_config(
            &b.composed_config.clone(),
            &held(&b.composed_config),
            &scope2,
            &b
        )
        .is_err()
    );
    // A copied setting that is not in the real settings.
    let mut text = fs::read_to_string(&a.composed_config).unwrap();
    text.insert_str(0, "input_driver = \"forged\"\n");
    fs::write(&a.composed_config, &text).unwrap();
    assert!(attested(&a).is_err());
    // Not composed by EmuWiz, or pulling in another file.
    fs::write(&a.composed_config, "video_driver = \"gl\"\n").unwrap();
    assert!(attested(&a).is_err());
    let (_, c) = cheat_launch(t.path(), real, &saves);
    let mut text = fs::read_to_string(&c.composed_config).unwrap();
    text.push_str("#include \"/tmp/x.cfg\"\n");
    fs::write(&c.composed_config, &text).unwrap();
    assert!(
        capture::attested_config(
            &c.composed_config.clone(),
            &held(&c.composed_config),
            &scope,
            &c
        )
        .is_err()
    );
    // Keeping saves beside the game.
    let (_, d) = cheat_launch(t.path(), real, &saves);
    let mut text = fs::read_to_string(&d.composed_config).unwrap();
    text.push_str("savefiles_in_content_dir = \"true\"\n");
    fs::write(&d.composed_config, &text).unwrap();
    assert!(
        capture::attested_config(
            &d.composed_config.clone(),
            &held(&d.composed_config),
            &scope,
            &d
        )
        .is_err()
    );
    // A launch folder outside EmuWiz's launch roots.
    let mut e = a.clone();
    e.launch_root = t.path().to_path_buf();
    e.composed_config = t.path().join("retroarch.cfg");
    assert!(
        capture::attested_config(
            &e.composed_config.clone(),
            &held(&e.composed_config),
            &scope,
            &e
        )
        .is_err()
    );
    for x in [a, b, c, d] {
        let _ = fs::remove_dir_all(x.launch_root);
    }
}

#[test]
fn a_cheat_run_is_recorded_only_while_its_named_backups_verify() {
    use crate::save_snapshots::*;
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("snapshots");
    let save = t.path().join("game.srm");
    fs::write(&save, b"before cheats").unwrap();
    let sorted = t.path().join("Gambatte").join("game.srm");
    fs::create_dir_all(sorted.parent().unwrap()).unwrap();
    fs::write(&sorted, b"before cheats, per-core folder").unwrap();
    let make_from = |path: &Path, id: &str, game: &str| {
        create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path: path.to_path_buf(),
                emulator: Some("RetroArch".into()),
                profile: None,
                artifact_type: SaveArtifactType::Sram,
                provenance: SaveProvenance::EmulatorProfile,
            },
            game_identity: Some(format!("LooseRomSha256:{game}")),
            platform: None,
            storage_root: root.clone(),
            available_space_bytes: None,
            snapshot_id: Some(id.into()),
            now_unix_seconds: Some(1),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap()
    };
    let make = |id: &str, game: &str| make_from(&save, id, game);
    let kept = make("pre-cheat-1-0", "abc");
    make_from(&sorted, "pre-cheat-4-0", "abc");
    make("pre-cheat-2-0", "def");
    make("ordinary-3", "abc");
    let attest = |ids: &[&str]| CheatRunAttestation {
        composed_config: PathBuf::new(),
        launch_root: PathBuf::new(),
        game_sha256: "ABC".into(),
        pre_cheat_snapshots: ids.iter().map(|s| s.to_string()).collect(),
        used: CheatsUsed::new(true),
    };
    capture::pre_cheat_backups_hold(&root, &attest(&[]), t.path()).unwrap();
    capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-1-0"]), t.path()).unwrap();
    // Kept from another folder than the one this run saves to.
    assert!(
        capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-1-0"]), &t.path().join("x"))
            .is_err()
    );
    // RetroArch's sorted per-core folder (saves/Gambatte/game.srm) is inside
    // the folder this run saves to, as play_protect finds and capture
    // observes it; a folder beside or beneath it is not.
    capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-4-0"]), t.path()).unwrap();
    capture::pre_cheat_backups_hold(
        &root,
        &attest(&["pre-cheat-1-0", "pre-cheat-4-0"]),
        t.path(),
    )
    .unwrap();
    assert!(
        capture::pre_cheat_backups_hold(
            &root,
            &attest(&["pre-cheat-4-0"]),
            &t.path().join("Gambatte").join("deeper")
        )
        .is_err()
    );
    let saves = Path::new("/run/saves");
    assert!(capture::kept_inside(
        Path::new("/run/saves/Gambatte/a.srm"),
        saves
    ));
    for outside in [
        "/run/saves",
        "/run/savesX/a.srm",
        "/run/saves/../a.srm",
        "run/saves/a.srm",
    ] {
        assert!(
            !capture::kept_inside(Path::new(outside), saves),
            "{outside}"
        );
    }
    // Another game's backup, a plain snapshot, or one that does not exist.
    for id in ["pre-cheat-2-0", "ordinary-3", "pre-cheat-9-9"] {
        assert!(
            capture::pre_cheat_backups_hold(&root, &attest(&[id]), t.path()).is_err(),
            "{id}"
        );
    }
    // A named backup that no longer verifies.
    let file = kept
        .storage_path
        .join("files")
        .join(&kept.manifest.artifacts[0].relative_path);
    fs::write(&file, b"tampered").unwrap();
    assert!(capture::pre_cheat_backups_hold(&root, &attest(&["pre-cheat-1-0"]), t.path()).is_err());
}

#[test]
fn the_configured_save_folder_is_found_without_a_gambatte_core() {
    // Codex on #626 (2026-12-03): on a RetroArch with no Gambatte core the
    // save folder went unlisted, so pre-cheat protection refused every
    // existing save as NOT_LISTED and Play with cheats could not start.
    // Listing needs only the profile's explicit save folder; SRAM
    // observation keeps its own exactly-one-Gambatte requirement.
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, ProfileKind, ProfileRef, ProfileScope,
    };
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    for dir in ["saves", "cores", "bin", ".config/retroarch"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(
        root.join(".config/retroarch/retroarch.cfg"),
        format!(
            "savefile_directory = \"{}\"\nlibretro_directory = \"{}\"\n",
            root.join("saves").display(),
            root.join("cores").display()
        ),
    )
    .unwrap();
    fs::write(root.join("cores/snes9x_libretro.so"), b"stub").unwrap();
    let exe = root.join("bin/retroarch");
    fs::write(&exe, b"\x7fELFstub").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    let env = DiscoveryEnvironment {
        home: Some(root.into()),
        xdg_config_home: None,
        path: Some(root.join("bin").into()),
        explicit_executables: Vec::new(),
        user_flatpak_root: root.join("flatpak-user"),
        system_flatpak_root: root.join("flatpak-system"),
        app_image_search_roots: vec![root.join("Applications")],
        desktop_file_roots: vec![root.join("desktop")],
    };
    let profile = ProfileRef {
        profile_kind: ProfileKind::Native,
        scope: ProfileScope::User,
    };
    let saves = fs::canonicalize(root.join("saves")).unwrap();
    assert_eq!(discover_save_root_in(&env, profile).unwrap(), saves);
    assert!(
        discover_scope_in(&env, profile, Some("gambatte"), |_, _| None)
            .unwrap_err()
            .contains("core is unavailable")
    );
    // The Saves page's own scope needs no core, and names none.
    let page = discover_scope_in(&env, profile, None, |_, _| None).unwrap();
    assert!(page.selected_core.as_os_str().is_empty());
    assert!(
        !page
            .also_installed
            .iter()
            .any(|core| core.ends_with("gambatte_libretro.so"))
    );
    // With exactly one Gambatte core, observation agrees on the same folder,
    // and the Saves page's scope is the same scope as that launch's (S6).
    fs::write(root.join("cores/gambatte_libretro.so"), b"stub").unwrap();
    let launch = discover_scope_in(&env, profile, Some("gambatte"), |_, _| None).unwrap();
    assert_eq!(launch.saves, saves);
    let page = discover_scope_in(&env, profile, None, |_, _| None).unwrap();
    assert!(page.also_installed.contains(&launch.selected_core));
    assert_eq!(page, launch);
    // A core that is not tracked is never part of the page's scope.
    fs::write(root.join("cores/untracked_libretro.so"), b"stub").unwrap();
    let other = discover_scope_in(&env, profile, Some("untracked"), |_, _| None).unwrap();
    assert_ne!(
        discover_scope_in(&env, profile, None, |_, _| None).unwrap(),
        other
    );
    assert_ne!(launch, other);
    // No explicit save folder: nothing is guessed.
    fs::write(
        root.join(".config/retroarch/retroarch.cfg"),
        format!(
            "libretro_directory = \"{}\"\n",
            root.join("cores").display()
        ),
    )
    .unwrap();
    assert!(discover_save_root_in(&env, profile).is_err());
}

#[test]
fn a_cheat_session_that_is_not_observed_says_tracking_could_not_be_verified() {
    // Plain Play reports nothing about cheats.
    assert_eq!(capture::cheat_tracking(false, None, true), None);
    assert_eq!(capture::cheat_tracking(false, None, false), None);
    // Play with cheats: Verified only when observed; otherwise the refusal.
    assert_eq!(
        capture::cheat_tracking(true, None, true),
        Some(CheatTracking::Verified)
    );
    let refused =
        CheatTracking::Failed(format!("{CHEAT_TRACKING_UNVERIFIED}Launch config differs"));
    let unsupported = CheatTracking::Unsupported(CHEAT_TRACKING_UNSUPPORTED.into());
    for observed in [true, false] {
        for refusal in [&refused, &unsupported] {
            assert_eq!(
                capture::cheat_tracking(true, Some(refusal), observed),
                Some(refusal.clone())
            );
        }
    }
    let Some(CheatTracking::Failed(detached)) = capture::cheat_tracking(true, None, false) else {
        panic!("an observer that did not attach is a failure");
    };
    assert!(
        detached.starts_with(CHEAT_TRACKING_UNVERIFIED),
        "{detached}"
    );
    assert!(CHEAT_TRACKING_UNVERIFIED.contains("could not be verified"));
    assert!(CHEAT_TRACKING_UNVERIFIED.contains("not recorded as made with cheats"));
}

/// Owner 2026-12-03: a system without cheat-save tracking is neutral
/// information; a supported one that cannot be verified is a failure. Neither
/// ever claims a save was made with or without cheats.
#[test]
fn unsupported_cheat_tracking_is_information_and_supported_failure_is_a_warning() {
    use crate::emulator_environment::retroarch::{ProfileKind, ProfileScope};
    let applies = |kind, scope, core: &str, platform: &str| {
        capture::observation_applies(kind, scope, core, platform)
    };
    assert!(applies(
        ProfileKind::Native,
        ProfileScope::User,
        "gambatte",
        "Game Boy"
    ));
    assert!(applies(
        ProfileKind::Native,
        ProfileScope::User,
        "gambatte",
        "Game Boy Color"
    ));
    // Phantasy Star on Master System, another Game Boy core, a system-wide
    // profile: no tracking exists.
    assert!(!applies(
        ProfileKind::Native,
        ProfileScope::User,
        "genesis_plus_gx",
        "MasterSystem"
    ));
    assert!(!applies(
        ProfileKind::Native,
        ProfileScope::User,
        "sameboy",
        "Game Boy"
    ));
    for (core, platform) in [
        ("nestopia", "NES"),
        ("mesen", "NES"),
        ("snes9x", "SNES"),
        ("mgba", "Game Boy Advance"),
        ("genesis_plus_gx", "MegaDrive"),
    ] {
        assert!(applies(
            ProfileKind::Native,
            ProfileScope::User,
            core,
            platform
        ));
    }
    // Since 2026-12-05 the user's own Flatpak RetroArch is observed too,
    // with the same cores; a system-wide Flatpak still is not.
    assert!(applies(
        ProfileKind::Flatpak,
        ProfileScope::User,
        "gambatte",
        "Game Boy"
    ));
    assert!(!applies(
        ProfileKind::Flatpak,
        ProfileScope::System,
        "gambatte",
        "Game Boy"
    ));
    assert!(!applies(
        ProfileKind::Native,
        ProfileScope::System,
        "gambatte",
        "Game Boy"
    ));
    assert_eq!(
        not_observed(
            false,
            "Automatic SRAM observation is not supported for this launch"
        ),
        CheatTracking::Unsupported(CHEAT_TRACKING_UNSUPPORTED.into())
    );
    let CheatTracking::Failed(why) = not_observed(true, "Launch config differs") else {
        panic!("supported but unverified is a failure");
    };
    assert_eq!(
        why,
        format!("{CHEAT_TRACKING_UNVERIFIED}Launch config differs")
    );
    assert!(!CHEAT_TRACKING_UNSUPPORTED.contains("could not"));
    assert!(
        CHEAT_TRACKING_UNSUPPORTED
            .contains("not marked as made with cheats, nor as made without them")
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_cheat_session_that_fails_its_closing_check_stays_visible_and_unlabelled() {
    use crate::persistent_state_inventory::*;
    // The closing check (a named backup no longer verifies) keeps no origin
    // and says why; the Saves page lists that receipt as a warning for as
    // long as it exists, and no save is labelled made with cheats.
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let reason = capture::session_failure(
        true,
        "The backup pre-cheat-1-0 taken before cheats is missing or no longer verifies; no new provenance".into(),
    );
    assert!(reason.starts_with(CHEAT_TRACKING_UNVERIFIED), "{reason}");
    assert_eq!(capture::session_failure(false, "plain".into()), "plain");
    let receipt = Receipt {
        version: 1,
        session: "cheat-run".into(),
        context: ctx.clone(),
        origins: Vec::new(),
        reason: Some(reason.clone()),
    };
    let mut inventory = inventory_persistent_state(&[PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )]);
    inventory::project(&mut inventory, vec![receipt.clone()], Some(&ctx.scope));
    assert!(
        inventory
            .warnings
            .iter()
            .any(|w| w.contains("cheat-run") && w.contains(CHEAT_TRACKING_UNVERIFIED)),
        "{:?}",
        inventory.warnings
    );
    assert!(
        inventory
            .records
            .iter()
            .all(|r| r.sram_origin.as_ref().is_none_or(|o| !o.made_with_cheats))
    );
    // Persistent: a later refresh from the same receipts says it again.
    let mut later = inventory_persistent_state(&[]);
    inventory::project(&mut later, vec![receipt], Some(&ctx.scope));
    assert!(
        later
            .warnings
            .iter()
            .any(|w| w.contains(CHEAT_TRACKING_UNVERIFIED))
    );
}

/// Real-RetroArch regression (acceptance 2026-12-05): a save made before
/// tracking, read by the game and written back when it closes, ended the
/// observed session as "Historical SRAM lacked a complete verified read", so
/// it was never offered for confirmation. Through the real observer the
/// session is made before tracking: never complete, no failure, and what
/// the game wrote is kept as observed.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn an_older_save_read_and_written_back_is_made_before_tracking_not_a_failure() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let save = ctx.scope.saves.join("older.srm");
    fs::write(&save, b"progress from before EmuWiz tracked this game").unwrap();
    let transcript = observe_named(t.path(), ctx, "historical", Default::default(), "older.srm");
    assert!(!transcript.complete());
    assert_eq!(transcript.reason, None);
    assert!(transcript.unrecorded().contains(&save));
    assert!(super::capture::made_before_tracking(
        &transcript,
        &Default::default()
    ));
    current(&transcript.artifacts[&save]).unwrap();
}
/// Real-RetroArch regression (stock `~/.config/retroarch`, 2026-12-05): on a
/// first run RetroArch 1.21.0 fills its settings file in as it starts and
/// reads it again as it closes. That second read was refused as "differs
/// from selected scope", so an ordinary Play, save and exit was never
/// tracked. The selected file rewritten in place is still the selected file;
/// another file put in its place is not.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn retroarch_rewriting_its_own_settings_and_reading_them_again_stays_tracked() {
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let settings = ctx.scope.configuration.clone();
    let rewritten = observe_config(
        t.path(),
        ctx.clone(),
        "settings-rewritten",
        Default::default(),
        "first-run.srm",
        &settings,
        &settings.stamp,
    );
    assert!(rewritten.complete(), "{:?}", rewritten.reason);
    assert_eq!(rewritten.artifacts.len(), 1);
    let settings = object(&settings.path).unwrap().0;
    let replaced = observe_config(
        t.path(),
        ctx,
        "settings-replaced",
        Default::default(),
        "replaced.srm",
        &settings,
        &settings.stamp,
    );
    assert!(!replaced.complete());
    assert!(
        replaced
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("differs from selected scope")),
        "{:?}",
        replaced.reason
    );
}
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_cheat_run_started_with_its_attested_settings_completes_its_observed_lifecycle() {
    // Real-game regression (Gambatte demo on b7c2404d): Play with cheats
    // starts RetroArch with its composed settings, but the observer watched
    // only the real settings file, so every cheat session ended
    // "Incomplete observed cartridge lifecycle" and nothing could ever be
    // recorded as made with cheats. The observer now watches the settings
    // file the launch proved, as it was when proved.
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let composed_path = t.path().join("launch/retroarch.cfg");
    fs::create_dir_all(composed_path.parent().unwrap()).unwrap();
    fs::write(&composed_path, b"test=true\ncheats=on\n").unwrap();
    let composed = object(&composed_path).unwrap().0;
    let transcript = observe_config(
        t.path(),
        ctx.clone(),
        "normal",
        Default::default(),
        "cheat-run.srm",
        &composed,
        &composed.stamp,
    );
    assert!(transcript.complete(), "{:?}", transcript.reason);
    assert_eq!(transcript.artifacts.len(), 1);
    // Watching the composed file but expecting the real settings' stamp (or
    // a composed file changed after it was proved) is refused, never
    // completed.
    let wrong = observe_config(
        t.path(),
        ctx.clone(),
        "normal",
        Default::default(),
        "cheat-run-2.srm",
        &composed,
        &ctx.scope.configuration.stamp,
    );
    assert!(!wrong.complete());
    assert!(
        wrong
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("differs from selected scope")),
        "{:?}",
        wrong.reason
    );
    fs::write(&composed_path, b"test=true\ncheats=on\nchanged=1\n").unwrap();
    let changed = observe_config(
        t.path(),
        ctx,
        "normal",
        Default::default(),
        "cheat-run-3.srm",
        &composed,
        &composed.stamp,
    );
    assert!(!changed.complete());
    assert!(
        changed
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("differs from selected scope")),
        "{:?}",
        changed.reason
    );
}

#[test]
fn only_the_proved_composed_settings_are_watched_and_rechecked() {
    // Review of #704 (cb4ad212): the launch's settings choice, the bytes
    // proved, and the end-of-session recheck, tested where they are made.
    let t = tempfile::tempdir().unwrap();
    let saves = t.path().join("saves");
    let (scope, a) = cheat_launch(t.path(), "video_driver = \"gl\"\n", &saves);
    let args = |v: &[&str]| v.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let composed = a.composed_config.to_str().unwrap().to_string();
    let real = scope.configuration.path.to_str().unwrap().to_string();
    let reason = |r: Result<Option<(Object, File)>, String>| r.err().unwrap_or_default();
    // Plain Play: the real settings, nothing held besides them.
    assert!(
        capture::launch_settings(&args(&["core", "rom"]), &scope, None)
            .unwrap()
            .is_none()
    );
    assert!(
        capture::launch_settings(&args(&["--config", &real]), &scope, None)
            .unwrap()
            .is_none()
    );
    // Another settings file without a cheat attestation.
    assert!(
        reason(capture::launch_settings(
            &args(&["--config", &composed]),
            &scope,
            None
        ))
        .contains("differs from discovered scope")
    );
    // The attested composed settings, held with exactly their bytes.
    let (held, file) = capture::launch_settings(&args(&["--config", &composed]), &scope, Some(&a))
        .unwrap()
        .unwrap();
    assert_eq!(held.path, a.composed_config);
    assert_eq!(held.sha256, object(&a.composed_config).unwrap().0.sha256);
    // Two composed settings files, or extended configuration.
    assert!(
        reason(capture::launch_settings(
            &args(&["--config", &composed, "--config", &composed]),
            &scope,
            Some(&a)
        ))
        .contains("More than one launch settings file")
    );
    for extended in [
        "--appendconfig",
        "--appendconfig=/tmp/x.cfg",
        "--subsystem=x",
    ] {
        assert!(
            reason(capture::launch_settings(
                &args(&["--config", &composed, extended]),
                &scope,
                Some(&a)
            ))
            .contains("Extended launch configuration"),
            "{extended}"
        );
    }
    // Bytes other than the held ones are never proved.
    let before = object(&a.composed_config).unwrap().0;
    let mut text = fs::read_to_string(&a.composed_config).unwrap();
    text.push_str("# later\n");
    fs::write(&a.composed_config, &text).unwrap();
    assert!(
        capture::attested_config(&a.composed_config, &before, &scope, &a)
            .unwrap_err()
            .contains("changed while it was checked")
    );
    // End of session: unchanged bytes pass even once the launch folder is
    // removed; bytes changed through the held file are refused.
    let (held, file2) = capture::launch_settings(&args(&["--config", &composed]), &scope, Some(&a))
        .unwrap()
        .unwrap();
    let launch = capture::read_held(&file2, &held).unwrap();
    fs::remove_dir_all(&a.launch_root).unwrap();
    capture::unchanged_since_launch(&file2, &held, &launch, None, None).unwrap();
    drop(file);
    let edited = t.path().join("edited.cfg");
    fs::write(&edited, b"one\n").unwrap();
    let (proved, f) = object(&edited).unwrap();
    capture::unchanged_since_launch(&f, &proved, b"one\n", None, None).unwrap();
    fs::write(&edited, b"two\n").unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, b"one\n", None, None)
            .unwrap_err()
            .contains("changed during the session")
    );
    fs::write(&edited, b"one\nmore\n").unwrap();
    assert!(capture::unchanged_since_launch(&f, &proved, b"one\n", None, None).is_err());
    // RetroArch's own save-on-exit rewrite of a proved file: sorted, marker
    // dropped, paths under HOME as "~/", other settings changed. It passes
    // through the held descriptor; a changed save folder does not.
    let home = t.path().join("home");
    let launch = format!(
        "video_scale = \"3\"\n# --- generated by EmuWiz for this launch only ---\n\
         config_save_on_exit = \"true\"\nsavefile_directory = \"{h}/ra/saves\"\n",
        h = home.display()
    );
    fs::write(&edited, &launch).unwrap();
    let (proved, f) = object(&edited).unwrap();
    fs::write(
        &edited,
        "config_save_on_exit = \"true\"\nsavefile_directory = \"~/ra/saves\"\nvideo_scale = \"4\"\n",
    )
    .unwrap();
    capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home), None).unwrap();
    fs::write(
        &edited,
        "config_save_on_exit = \"true\"\nsavefile_directory = \"~/elsewhere\"\n",
    )
    .unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home), None)
            .unwrap_err()
            .contains("savefile_directory changed")
    );
    // Review (ed687aba): the end read is not cut at the proved length. A
    // longer, equivalent rewrite passes; anything past the old length is
    // still read, so a duplicate or changed critical setting there is
    // refused, and a file past the size limit is refused.
    let padding = "x_setting = \"0\"\n".repeat(400);
    let grown =
        format!("config_save_on_exit = \"true\"\n{padding}savefile_directory = \"~/ra/saves\"\n");
    assert!(grown.len() > launch.len() * 10);
    fs::write(&edited, &grown).unwrap();
    capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home), None).unwrap();
    for late in [
        "savefile_directory = \"~/ra/saves\"\n",
        "savefile_directory = \"/elsewhere\"\n",
    ] {
        fs::write(&edited, format!("{grown}{late}")).unwrap();
        assert!(
            capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home), None)
                .unwrap_err()
                .contains("savefile_directory is given more than once")
        );
    }
    let changed_late =
        format!("config_save_on_exit = \"true\"\n{padding}savefile_directory = \"~/elsewhere\"\n");
    fs::write(&edited, changed_late).unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home), None)
            .unwrap_err()
            .contains("savefile_directory changed")
    );
    let oversize = fs::File::create(&edited).unwrap();
    oversize.set_len(MAX_FILE + 1).unwrap();
    assert!(
        capture::unchanged_since_launch(&f, &proved, launch.as_bytes(), Some(&home), None)
            .unwrap_err()
            .contains("size limit")
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn failed_cheat_sessions_name_their_game_core_and_time_newest_first() {
    // Owner 2026-12-03: cheat-tracking warnings are scoped to the affected
    // game and say which emulator and when. Only Play with cheats sessions
    // whose tracking failed are listed; plain-Play refusals and successful
    // sessions are not.
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let receipt = |session: &str, reason: Option<String>| Receipt {
        version: 1,
        session: session.into(),
        context: ctx.clone(),
        origins: Vec::new(),
        reason,
    };
    let failed = |why: &str| Some(capture::session_failure(true, why.into()));
    let listed = failures_from(vec![
        (
            receipt("older", failed("Incomplete observed cartridge lifecycle")),
            100,
        ),
        (
            receipt(
                "plain",
                Some(capture::session_failure(false, "plain refusal".into())),
            ),
            300,
        ),
        (receipt("fine", None), 400),
        (
            receipt(
                "newer",
                failed("Launch settings changed during the session"),
            ),
            200,
        ),
        (
            receipt(
                "before",
                Some(capture::session_failure(
                    true,
                    SAVE_MADE_BEFORE_TRACKING.into(),
                )),
            ),
            150,
        ),
        (
            receipt(
                "plain-before",
                Some(capture::session_failure(
                    false,
                    SAVE_MADE_BEFORE_TRACKING.into(),
                )),
            ),
            160,
        ),
    ]);
    let sessions: Vec<_> = listed.iter().map(|f| f.session.as_str()).collect();
    assert_eq!(sessions, ["newer", "before", "older"]);
    // A save made before tracking is its own kind of note, not a failure;
    // a plain Play session with the same cause is not listed.
    assert_eq!(listed[1].kind, CheatTrackingNotice::MadeBeforeTracking);
    assert_eq!(listed[1].reason, CHEAT_TRACKING_BEFORE_TRACKING);
    assert!(!listed[1].reason.starts_with(CHEAT_TRACKING_UNVERIFIED));
    assert_eq!(listed[0].kind, CheatTrackingNotice::Failed);
    assert!(CheatTracking::Failed(CHEAT_TRACKING_BEFORE_TRACKING.into()).is_made_before_tracking());
    assert!(
        !CheatTracking::Failed(format!("{CHEAT_TRACKING_UNVERIFIED}x")).is_made_before_tracking()
    );
    assert!(
        !CheatTracking::Unsupported(CHEAT_TRACKING_BEFORE_TRACKING.into())
            .is_made_before_tracking()
    );
    let newest = &listed[0];
    assert_eq!(newest.game_sha256, ctx.cartridge.sha256);
    assert_eq!(newest.cartridge_path, ctx.cartridge.path);
    assert_eq!(newest.core, ctx.core.path);
    assert_eq!(newest.when, 200);
    assert_eq!(newest.reason, "Launch settings changed during the session");
}

/// S4 (owner 2026-12-04): tracking depends on what the settings file says
/// about save provenance, not on the whole file.
#[test]
fn an_unrelated_settings_change_keeps_the_same_scope_and_a_relevant_one_does_not() {
    let home = Path::new("/home/p");
    let base = "video_scale = \"3\"\nconfig_save_on_exit = \"true\"\nsavefile_directory = \"/home/p/ra/saves\"\nsort_savefiles_enable = \"false\"\n";
    let defaults = settings_check::measured(settings_check::MEASURED_NATIVE_1_21_0);
    let effective =
        |text: &str| settings_check::effective(text.as_bytes(), Some(home), Some(&defaults));
    let same = effective(base).unwrap();
    // Unrelated settings, order, comments, `~/` paths and whether RetroArch
    // saves its settings on exit do not change it.
    for other in [
        "savefile_directory = \"~/ra/saves\"\nvideo_scale = \"2\"\naudio_volume = \"1.0\"\nsort_savefiles_enable = \"false\"\nconfig_save_on_exit = \"true\"\n",
        "# mine\nsort_savefiles_enable = false\nsavefile_directory = \"/home/p/ra/saves/\"\nconfig_save_on_exit = \"false\"\n",
        // A left-out setting written out with RetroArch's own value for it
        // (owner 2026-12-04: RetroArch's first save on exit).
        "video_scale = \"3\"\nconfig_save_on_exit = \"true\"\nsavefile_directory = \"/home/p/ra/saves\"\nsort_savefiles_enable = \"false\"\nsavestate_auto_load = \"false\"\nblock_sram_overwrite = \"false\"\n",
    ] {
        assert_eq!(effective(other).as_ref(), Some(&same), "{other}");
    }
    // Where saves go, how they are named, or a critical setting appearing or
    // going: another value.
    for other in [
        "savefile_directory = \"/home/p/elsewhere\"\nsort_savefiles_enable = \"false\"\n",
        "savefile_directory = \"/home/p/ra/saves\"\nsort_savefiles_enable = \"true\"\n",
        "savefile_directory = \"/home/p/ra/saves\"\n",
        "savefile_directory = \"/home/p/ra/saves\"\nsort_savefiles_enable = \"false\"\nsavefiles_in_content_dir = \"true\"\n",
    ] {
        assert!(effective(other).is_some_and(|v| v != same), "{other}");
    }
    // A file that cannot be read with certainty has no value at all.
    for unreadable in [
        "#include \"other.cfg\"\nsavefile_directory = \"/a\"\n",
        "savefile_directory = \"/a\"\nsavefile_directory = \"/b\"\n",
        "savefile_directory = \"relative\"\n",
    ] {
        assert!(effective(unreadable).is_none(), "{unreadable}");
    }
    assert!(settings_check::effective(b"savefile_directory = \"~/s\"\n", None, None).is_none());

    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let recorded = context(t.path());
    fs::write(t.path().join("retroarch.cfg"), b"test=true\nvideo=2\n").unwrap();
    let rewritten = object(&t.path().join("retroarch.cfg")).unwrap().0;
    assert_ne!(rewritten, recorded.scope.configuration);
    let with = |configuration: &Object, effective: Option<&str>| Scope {
        configuration: configuration.clone(),
        effective_settings: effective.map(str::to_string),
        ..recorded.scope.clone()
    };
    let before = &recorded.scope.configuration;
    // The same file saying the same: the same scope, whatever else changed.
    assert_eq!(with(before, Some("a")), with(&rewritten, Some("a")));
    // Saying something else, or one side without a value (an older record,
    // an unreadable file): only the exact same file counts.
    assert_ne!(with(before, Some("a")), with(&rewritten, Some("b")));
    assert_ne!(with(before, None), with(&rewritten, Some("a")));
    assert_ne!(with(before, None), with(&rewritten, None));
    assert_eq!(with(before, None), with(before, None));
    assert_eq!(with(before, None), with(before, Some("a")));
    // Another settings file, save folder, core or executable is another
    // scope even with the same value.
    let moved = Object {
        path: t.path().join("other.cfg"),
        ..rewritten.clone()
    };
    assert_ne!(with(before, Some("a")), with(&moved, Some("a")));
    for changed in [
        Scope {
            saves: t.path().join("elsewhere"),
            ..with(&rewritten, Some("a"))
        },
        Scope {
            selected_core: t.path().join("other.so"),
            ..with(&rewritten, Some("a"))
        },
        Scope {
            selected_executable: t.path().join("other"),
            ..with(&rewritten, Some("a"))
        },
    ] {
        assert_ne!(with(before, Some("a")), changed);
    }
}

/// S1: the person confirms a save an observed session read; it is never an
/// observation, needs a backup first, and can be taken back.
#[test]
fn an_existing_save_is_confirmed_only_as_sealed_backed_up_first_and_can_be_taken_back() {
    use crate::persistent_state_inventory::*;
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let ctx = context(t.path());
    let save = ctx.scope.saves.join("game.srm");
    fs::write(&save, b"made before tracking").unwrap();
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    let scope = Some(&ctx.scope);
    adopt::publish_candidate(&store, "seen", &ctx, vec![object(&save).unwrap().0]).unwrap();
    // The new kinds of record are not session receipts.
    assert!(store.receipts().unwrap().is_empty());
    let offers = adopt::offers_in(&store, scope).unwrap();
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].save, save);
    assert_eq!(offers[0].game_sha256, ctx.cartridge.sha256);
    let backed_up = std::cell::Cell::new(0);
    let backup = |path: &Path, game: &str| {
        assert_eq!(
            (path, game),
            (save.as_path(), ctx.cartridge.sha256.as_str())
        );
        backed_up.set(backed_up.get() + 1);
        Ok("backup-1".to_string())
    };
    // No backup, no record. A session that did not read it, or a save it
    // did not read: refused.
    let refused = adopt::adopt_in(&store, scope, "seen", &save, 7, &|_, _| {
        Err("closed?".into())
    });
    assert!(refused.unwrap_err().contains("not backed up first"));
    assert!(adopt::live(&store).unwrap().is_empty());
    assert!(adopt::adopt_in(&store, scope, "other", &save, 7, &backup).is_err());
    assert!(
        adopt::adopt_in(
            &store,
            scope,
            "seen",
            &ctx.scope.saves.join("x.srm"),
            7,
            &backup
        )
        .is_err()
    );
    assert_eq!(backed_up.get(), 0);
    // A backup that changes the save: nothing recorded.
    let spoiling = |path: &Path, _: &str| {
        fs::write(path, b"changed by the backup step").unwrap();
        Ok("backup-0".to_string())
    };
    assert!(adopt::adopt_in(&store, scope, "seen", &save, 7, &spoiling).is_err());
    assert!(adopt::live(&store).unwrap().is_empty());
    // A changed save is no longer offered until a session sees it again.
    assert!(adopt::offers_in(&store, scope).unwrap().is_empty());
    adopt::publish_candidate(&store, "seen-again", &ctx, vec![object(&save).unwrap().0]).unwrap();
    let done = adopt::adopt_in(&store, scope, "seen-again", &save, 7, &backup).unwrap();
    assert_eq!(backed_up.get(), 1);
    assert_eq!(
        (done.save.as_path(), done.confirmed_at),
        (save.as_path(), 7)
    );
    assert_eq!(done.backup_snapshot, "backup-1");
    // In force: not offered or confirmed twice; listed as the person's.
    assert!(adopt::offers_in(&store, scope).unwrap().is_empty());
    assert!(
        adopt::adopt_in(&store, scope, "seen-again", &save, 8, &backup)
            .unwrap_err()
            .contains("already tracked")
    );
    assert_eq!(adopt::adopted_in(&store).unwrap().len(), 1);
    // Shown as confirmed by the person: never Associated, never a warning.
    let roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )];
    let shown = |scope: Option<&Scope>| {
        let mut inventory = inventory_persistent_state(&roots);
        inventory::project(&mut inventory, store.receipts().unwrap(), scope);
        inventory::project_adopted(
            &mut inventory,
            adopt::live(&store).unwrap(),
            scope,
            &PutBack::default(),
        );
        inventory
            .records
            .into_iter()
            .find(|r| r.path == save)
            .unwrap()
    };
    let record = shown(scope);
    let origin = record.sram_origin.as_ref().unwrap();
    assert_eq!(origin.state, OriginState::NeedsReview);
    assert_eq!(origin.adopted.as_ref().unwrap().confirmed_at, 7);
    assert_eq!(origin.explanation, adopt::ADOPTED_EXPLANATION);
    assert!(origin.continues_adopted.is_none() && !origin.made_with_cheats);
    assert!(record.warnings.is_empty(), "{:?}", record.warnings);
    assert!(record.game_identity.is_empty());
    // An observed session may read it now, exactly as sealed.
    let live = adopt::live(&store).unwrap();
    assert!(live[0].context == ctx && current(&live[0].artifact).is_ok());
    // Taken back: a second sealed record, nothing deleted, not in force.
    let files = |ext: &str| {
        fs::read_dir(&store_path)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == ext)
            })
            .count()
    };
    assert!(adopt::withdraw_in(&store, "no-such", 9).is_err());
    adopt::withdraw_in(&store, &done.id, 9).unwrap();
    assert!(adopt::withdraw_in(&store, &done.id, 9).is_err());
    assert_eq!((files("adoption"), files("withdrawn")), (1, 1));
    assert!(adopt::live(&store).unwrap().is_empty());
    assert!(shown(scope).sram_origin.is_none());
    assert_eq!(fs::read(&save).unwrap(), b"changed by the backup step");
    // A forged record of any of the new kinds refuses them all.
    fs::write(store_path.join("forged.adoption"), b"{}").unwrap();
    assert!(adopt::live(&store).is_err());
    assert!(adopt::offers_in(&store, scope).is_err());
}

/// S1 + S4: a save recorded for another game is never confirmable; one
/// recorded for this same game whose records are no longer current can be
/// confirmed again, and then shows as confirmed without the lapsed warning.
#[test]
fn a_lapsed_save_of_the_same_game_can_be_confirmed_again_but_never_another_games() {
    use crate::persistent_state_inventory::*;
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let mut ctx = context(t.path());
    ctx.scope.effective_settings = Some("now".into());
    let save = ctx.scope.saves.join("game.srm");
    fs::write(&save, b"tracked under the old settings").unwrap();
    let artifact = object(&save).unwrap().0;
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    let recorded = |session: &str, context: &Context| Receipt {
        version: 1,
        session: session.into(),
        context: context.clone(),
        origins: vec![SramOrigin {
            state: OriginState::Associated,
            session: session.into(),
            context: context.clone(),
            artifact: artifact.clone(),
            explanation: "witness".into(),
            made_with_cheats: false,
            adopted: None,
            continues_adopted: None,
        }],
        reason: None,
    };
    // Recorded when the settings said something else about saves.
    let mut old = ctx.clone();
    old.scope.effective_settings = Some("before".into());
    old.scope.configuration.sha256 = "0".repeat(64);
    assert_ne!(old, ctx);
    store.publish("old.json", &recorded("old", &old)).unwrap();
    let scope = Some(&ctx.scope);
    let roots = [PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        ctx.scope.saves.clone(),
        Some(PersistentStateType::NativeSave),
    )];
    let shown = || {
        let mut inventory = inventory_persistent_state(&roots);
        inventory::project(&mut inventory, store.receipts().unwrap(), scope);
        inventory::project_adopted(
            &mut inventory,
            adopt::live(&store).unwrap(),
            scope,
            &PutBack::default(),
        );
        inventory
            .records
            .into_iter()
            .find(|r| r.path == save)
            .unwrap()
    };
    let lapsed = shown();
    assert_eq!(
        lapsed.sram_origin.as_ref().unwrap().state,
        OriginState::NeedsReview
    );
    assert!(
        lapsed
            .warnings
            .iter()
            .any(|w| w.starts_with(inventory::NEEDS_REVIEW))
    );
    // An observed session under the settings as they are now read it.
    adopt::publish_candidate(&store, "seen", &ctx, vec![artifact.clone()]).unwrap();
    assert_eq!(adopt::offers_in(&store, scope).unwrap().len(), 1);
    adopt::adopt_in(&store, scope, "seen", &save, 5, &|_, _| Ok("b".into())).unwrap();
    let confirmed = shown();
    let origin = confirmed.sram_origin.as_ref().unwrap();
    assert!(origin.adopted.is_some() && origin.state == OriginState::NeedsReview);
    assert!(confirmed.warnings.is_empty(), "{:?}", confirmed.warnings);
    // The next observed write under the same settings is an observation,
    // selected over the lapsed record and the confirmation alike.
    store.publish("new.json", &recorded("new", &ctx)).unwrap();
    let observed = shown();
    assert_eq!(
        observed.sram_origin.as_ref().unwrap().state,
        OriginState::Associated
    );
    assert_eq!(observed.sram_origin.as_ref().unwrap().session, "new");

    // Another game's record for a save: never confirmable for this game.
    let other_save = ctx.scope.saves.join("other.srm");
    fs::write(&other_save, b"another game's").unwrap();
    let mut other_game = old.clone();
    other_game.cartridge.sha256 = "f".repeat(64);
    let mut receipt = recorded("other-game", &other_game);
    receipt.origins[0].artifact = object(&other_save).unwrap().0;
    store.publish("other-game.json", &receipt).unwrap();
    adopt::publish_candidate(
        &store,
        "seen-other",
        &ctx,
        vec![object(&other_save).unwrap().0],
    )
    .unwrap();
    assert!(adopt::offers_in(&store, scope).unwrap().is_empty());
    assert!(
        adopt::adopt_in(&store, scope, "seen-other", &other_save, 6, &|_, _| Ok(
            "b".into()
        ))
        .unwrap_err()
        .contains("another game")
    );
}

/// S4 migration (owner 2026-12-04): a record made before this change is
/// upgraded once EmuWiz has seen its exact settings file, without the game
/// being played and without rewriting the receipt; a record whose settings
/// file was never seen stays exact-file only.
#[test]
fn an_existing_record_is_upgraded_when_its_exact_settings_file_was_seen() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let old = context(t.path());
    assert!(old.scope.effective_settings.is_none());
    let save = old.scope.saves.join("game.srm");
    fs::write(&save, b"tracked before the upgrade").unwrap();
    let receipt = Receipt {
        version: 1,
        session: "old".into(),
        context: old.clone(),
        origins: vec![SramOrigin {
            state: OriginState::Associated,
            session: "old".into(),
            context: old.clone(),
            artifact: object(&save).unwrap().0,
            explanation: "witness".into(),
            made_with_cheats: false,
            adopted: None,
            continues_adopted: None,
        }],
        reason: None,
    };
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    store.publish("old.json", &receipt).unwrap();
    let stored = fs::read(store_path.join("old.json")).unwrap();
    // After the upgrade EmuWiz sees the same settings file (same bytes).
    let seen = Scope {
        effective_settings: Some("says-a".into()),
        ..old.scope.clone()
    };
    // Before it is sealed, a later unrelated change would have lapsed it.
    let later = |effective: &str| {
        fs::write(t.path().join("retroarch.cfg"), b"test=true\nvideo=2\n").unwrap();
        Scope {
            configuration: object(&t.path().join("retroarch.cfg")).unwrap().0,
            effective_settings: Some(effective.into()),
            ..old.scope.clone()
        }
    };
    let unrelated = later("says-a");
    assert_ne!(store.receipts().unwrap()[0].context.scope, unrelated);
    store.remember_settings(&seen).unwrap();
    store.remember_settings(&seen).unwrap();
    let upgraded = store.receipts().unwrap().remove(0);
    assert_eq!(
        upgraded.context.scope.effective_settings.as_deref(),
        Some("says-a")
    );
    assert_eq!(
        upgraded.origins[0]
            .context
            .scope
            .effective_settings
            .as_deref(),
        Some("says-a")
    );
    // The record now survives the unrelated change, and still lapses on a
    // relevant one.
    assert_eq!(upgraded.context.scope, unrelated);
    assert_eq!(upgraded.origins[0].context.scope, unrelated);
    assert_ne!(upgraded.context.scope, later("says-b"));
    // The receipt itself is untouched (history, and an older EmuWiz).
    assert_eq!(fs::read(store_path.join("old.json")).unwrap(), stored);
    // A record whose settings file content was never seen is not upgraded.
    let mut unseen = receipt.clone();
    unseen.session = "unseen".into();
    unseen.context.scope.configuration.sha256 = "1".repeat(64);
    unseen.origins.clear();
    store.publish("unseen.json", &unseen).unwrap();
    assert!(
        store
            .receipts()
            .unwrap()
            .into_iter()
            .find(|r| r.session == "unseen")
            .unwrap()
            .context
            .scope
            .effective_settings
            .is_none()
    );
    // A settings record that cannot be read upgrades nothing, and takes no
    // receipt away (review C6): those keep the exact-file comparison.
    fs::write(store_path.join("forged.settings"), b"{}").unwrap();
    let unfilled = store.receipts().unwrap();
    assert_eq!(unfilled.len(), 2);
    assert!(
        unfilled
            .iter()
            .all(|r| r.context.scope.effective_settings.is_none())
    );
}

/// Review C6: a settings record is kept only for a receipt that needs it,
/// so they cannot pile up with every later settings change.
#[test]
fn a_settings_record_is_kept_only_for_a_receipt_recorded_without_the_value() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let mut ctx = context(t.path());
    ctx.scope.effective_settings = Some("says-a".into());
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    let count = || {
        fs::read_dir(&store_path)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .and_then(|x| x.to_str())
                    == Some("settings")
            })
            .count()
    };
    // No receipt at all, then one that already has the value: nothing kept.
    store.remember_settings(&ctx.scope).unwrap();
    assert_eq!(count(), 0);
    let receipt = Receipt {
        version: 1,
        session: "new".into(),
        context: ctx.clone(),
        origins: Vec::new(),
        reason: None,
    };
    store.publish("new.json", &receipt).unwrap();
    store.remember_settings(&ctx.scope).unwrap();
    assert_eq!(count(), 0);
}

/// Review B1 and C1: a receipt of the later kind is read like any other,
/// and an observed save that continues a confirmation stands only while
/// that confirmation does.
#[test]
fn a_later_receipt_is_read_and_a_save_continuing_a_withdrawn_confirmation_is_not_tracked() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let ctx = context(t.path());
    let save = ctx.scope.saves.join("game.srm");
    fs::write(&save, b"continued").unwrap();
    let store_path = t.path().join("origins");
    let store = store::Store::open(&store_path, true).unwrap();
    let receipt = Receipt {
        version: 1,
        session: "later".into(),
        context: ctx.clone(),
        origins: vec![SramOrigin {
            state: OriginState::Associated,
            session: "later".into(),
            context: ctx.clone(),
            artifact: object(&save).unwrap().0,
            explanation: "witness".into(),
            made_with_cheats: false,
            adopted: None,
            continues_adopted: Some("no-such-confirmation".into()),
        }],
        reason: None,
    };
    store
        .publish(&format!("later.{}", store::LATER), &receipt)
        .unwrap();
    // An EmuWiz from before S4 lists only `*.json`: it never sees this one.
    assert!(!store_path.join("later.json").exists());
    let read = store.receipts().unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].origins[0].state, OriginState::NeedsReview);
    assert_eq!(read[0].origins[0].explanation, CONFIRMATION_WITHDRAWN);
    let mut inventory = crate::persistent_state_inventory::inventory_persistent_state(&[
        crate::persistent_state_inventory::PersistentStateRoot::configured(
            crate::persistent_state_inventory::StateEmulator::RetroArch,
            ctx.scope.saves.clone(),
            Some(crate::persistent_state_inventory::PersistentStateType::NativeSave),
        ),
    ]);
    inventory::project(&mut inventory, read, Some(&ctx.scope));
    let shown = inventory.records[0].sram_origin.as_ref().unwrap();
    assert_eq!(shown.state, OriginState::NeedsReview);
    assert_eq!(shown.explanation, CONFIRMATION_WITHDRAWN);
}

/// Codex P2 on #780: a save continuing a confirmation the player has since
/// taken back is still recorded for its game, but is not tracked, so it can
/// be confirmed again. Before, "already tracked" refused it for good.
#[test]
fn a_save_continuing_a_withdrawn_confirmation_can_be_confirmed_again() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let ctx = context(t.path());
    let save = ctx.scope.saves.join("game.srm");
    fs::write(&save, b"continued").unwrap();
    let store = store::Store::open(&t.path().join("origins"), true).unwrap();
    let receipt = |continues: Option<&str>| Receipt {
        version: 1,
        session: "later".into(),
        context: ctx.clone(),
        origins: vec![SramOrigin {
            state: OriginState::Associated,
            session: "later".into(),
            context: ctx.clone(),
            artifact: object(&save).unwrap().0,
            explanation: "witness".into(),
            made_with_cheats: false,
            adopted: None,
            continues_adopted: continues.map(Into::into),
        }],
        reason: None,
    };
    let sha = ctx.cartridge.sha256.clone();
    // Control: a standing record of the same bytes does track it.
    store
        .publish(&format!("plain.{}", store::LATER), &receipt(None))
        .unwrap();
    let claims = adopt::Claims::read(&store, Some(&ctx.scope)).unwrap();
    assert_eq!(
        claims.refuses(&save, &sha),
        Some("This save is already tracked")
    );
    // The only record continues a confirmation that no longer stands.
    let t2 = tempfile::tempdir().unwrap();
    let store = store::Store::open(&t2.path().join("origins"), true).unwrap();
    store
        .publish(
            &format!("later.{}", store::LATER),
            &receipt(Some("withdrawn-confirmation")),
        )
        .unwrap();
    let claims = adopt::Claims::read(&store, Some(&ctx.scope)).unwrap();
    assert_eq!(
        claims.refuses(&save, &sha),
        None,
        "not tracked: confirmable again"
    );
    assert_eq!(
        claims.refuses(&save, "another-game"),
        Some("This save is recorded for another game"),
        "still recorded for its own game"
    );
}

/// S6: a game kept as the one ROM inside a ZIP is recorded by the ROM's own
/// verified bytes, and stays current only while that ZIP is unchanged.
#[test]
fn a_zipped_games_record_is_current_only_while_the_zip_is_unchanged() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let mut ctx = context(t.path());
    let zip = ctx.cartridge.clone();
    let rom = sha(b"the rom inside the zip");
    ctx.cartridge.sha256 = rom.clone();
    ctx.cartridge_identity.value = Some(rom);
    // Without the ZIP on record the file's own bytes are not the game's.
    assert!(inventory::context_current(&ctx, Some(&ctx.scope)).is_err());
    ctx.container = Some(zip.clone());
    inventory::context_current(&ctx, Some(&ctx.scope)).unwrap();
    // An older record has no such field and reads back without one.
    let stored = serde_json::to_string(&context(t.path())).unwrap();
    assert!(!stored.contains("container"));
    assert!(
        serde_json::from_str::<Context>(&stored)
            .unwrap()
            .container
            .is_none()
    );
    fs::write(&zip.path, b"another zip").unwrap();
    assert!(
        inventory::context_current(&ctx, Some(&ctx.scope))
            .unwrap_err()
            .contains("Evidence changed")
    );
}

/// Owner 2026-12-04 (to AUTODAT, save tracking through valid links): a game
/// whose library row is a file link is proved by the bytes it leads to and
/// recorded under the link's own path. Folders on the way, and every other
/// kind of evidence, still refuse links; a link that now leads elsewhere,
/// nowhere, or round in a circle is a changed or missing game.
#[test]
fn a_game_reached_through_a_file_link_is_proved_by_its_bytes_under_the_link_path() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let elsewhere = t.path().join("elsewhere");
    let source = t.path().join("source").join("Game Boy");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(&source).unwrap();
    let target = elsewhere.join("Game.gb");
    fs::write(&target, b"cartridge").unwrap();
    let link = source.join("Game.gb");
    symlink(&target, &link).unwrap();

    let (game, _) = game_object(&link).unwrap();
    assert_eq!(game.path, link, "the link's own path, never the target");
    assert_eq!(game.sha256, sha(b"cartridge"));
    current_game(&game).unwrap();
    // Two hops lead to the same bytes.
    let hop = source.join("Hop.gb");
    symlink(&link, &hop).unwrap();
    assert_eq!(game_object(&hop).unwrap().0.sha256, game.sha256);
    // Cores, settings and saves are never followed through a link.
    assert!(object(&link).is_err());
    // Nor is a folder on the way to the game.
    let linked_folder = t.path().join("linked");
    symlink(&source, &linked_folder).unwrap();
    assert!(game_object(&linked_folder.join("Game.gb")).is_err());

    // The link now leads to other bytes: the game changed.
    let other = elsewhere.join("Other.gb");
    fs::write(&other, b"another cartridge").unwrap();
    fs::remove_file(&link).unwrap();
    symlink(&other, &link).unwrap();
    assert!(current_game(&game).is_err());
    // It leads nowhere: the game is missing.
    fs::remove_file(&other).unwrap();
    assert!(current_game(&game).is_err());
    assert!(game_object(&link).is_err());
    // Round in a circle: refused.
    let (a, b) = (source.join("a.gb"), source.join("b.gb"));
    symlink(&b, &a).unwrap();
    symlink(&a, &b).unwrap();
    assert!(game_object(&a).is_err());
}

/// Who sent each observer message is what the kernel says, not what the
/// message claims (Flatpak tracking, 2026-12-05). A genuine native session is
/// accepted exactly as before; a message written by another process that
/// claims to be the launched one is refused at once, as is any message from
/// a process that does not descend from a sandbox launcher.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_native_session_is_accepted_and_a_forged_sender_is_refused() {
    use std::{
        io::Write,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU32},
        },
    };
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let genuine = observe(t.path(), ctx.clone(), "normal", Default::default());
    assert!(genuine.complete(), "{:?}", genuine.reason);
    assert_eq!(genuine.artifacts.len(), 1);
    for launcher in [protocol::Launcher::Direct, protocol::Launcher::Sandboxed] {
        let (parent, mut child) = protocol::observer_pair().unwrap();
        // The launched process: started, and never sending anything.
        let mut started = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = Arc::new(AtomicU32::new(started.id()));
        let stop = Arc::new(AtomicBool::new(false));
        let config = ctx.scope.configuration.stamp.clone();
        let reader_ctx = ctx.clone();
        let reader = std::thread::spawn(move || {
            protocol::read(
                parent,
                reader_ctx,
                &config,
                Default::default(),
                pid,
                stop,
                launcher,
            )
        });
        // This test process writes the observer's first message, claiming
        // in it to be the launched process.
        let mut forged = Vec::new();
        forged.extend(1u32.to_le_bytes());
        forged.extend(0u32.to_le_bytes());
        forged.extend(started.id().to_le_bytes());
        forged.extend(0u32.to_le_bytes());
        child.write_all(&forged).unwrap();
        drop(child);
        let transcript = reader.join().unwrap();
        assert!(started.wait().unwrap().success());
        assert_eq!(
            transcript.reason.as_deref(),
            Some(protocol::FOREIGN_SENDER),
            "{launcher:?}"
        );
        assert!(!transcript.complete());
    }
}

/// A sandboxed RetroArch (Flatpak) runs as a descendant of the started
/// `flatpak`, in its own process namespace: its messages are accepted from
/// that descendant, and only from the one seen first. A native launch still
/// accepts only the started process itself.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
fn a_sandboxed_session_is_accepted_from_one_descendant_only() {
    use protocol::{CHANGED_SENDER, FOREIGN_SENDER, Launcher, accept_sender, descends_from};
    let t = tempfile::tempdir().unwrap();
    build_host(t.path());
    let ctx = context(t.path());
    let config = ctx.scope.configuration.clone();
    let through = |launcher| {
        observe_through(
            t.path(),
            ctx.clone(),
            "normal",
            Default::default(),
            "arbitrary-name.srm",
            &config,
            &config.stamp,
            true,
            launcher,
        )
    };
    // The whole lifecycle, sent by the host the shell started.
    let sandboxed = through(Launcher::Sandboxed);
    assert!(sandboxed.complete(), "{:?}", sandboxed.reason);
    assert_eq!(sandboxed.artifacts.len(), 1);
    // The same session is not accepted as a native launch.
    let direct = through(Launcher::Direct);
    assert_eq!(direct.reason.as_deref(), Some(FOREIGN_SENDER));
    // Descendants of this process, and the pinning of the first sender.
    let spawn = || {
        std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (mut first, mut second) = (spawn(), spawn());
    let me = std::process::id();
    assert!(descends_from(first.id(), me));
    assert!(!descends_from(me, first.id()));
    let mut pinned = None;
    accept_sender(Launcher::Sandboxed, &mut pinned, first.id(), me, 2).unwrap();
    assert_eq!(pinned, Some(first.id()));
    accept_sender(Launcher::Sandboxed, &mut pinned, first.id(), me, 7).unwrap();
    assert_eq!(
        accept_sender(Launcher::Sandboxed, &mut pinned, second.id(), me, 2).unwrap_err(),
        CHANGED_SENDER
    );
    // Not a descendant (the started process's parent), or the started
    // process itself (the sandbox launcher must never carry the observer).
    assert_eq!(
        accept_sender(Launcher::Sandboxed, &mut None, me, first.id(), 2).unwrap_err(),
        FOREIGN_SENDER
    );
    assert_eq!(
        accept_sender(Launcher::Sandboxed, &mut None, me, me, 2).unwrap_err(),
        FOREIGN_SENDER
    );
    // Native: only the started process, claiming its own id.
    accept_sender(
        Launcher::Direct,
        &mut None,
        first.id(),
        first.id(),
        first.id(),
    )
    .unwrap();
    assert_eq!(
        accept_sender(Launcher::Direct, &mut None, first.id(), first.id(), 2).unwrap_err(),
        FOREIGN_SENDER
    );
    assert_eq!(
        accept_sender(Launcher::Direct, &mut None, first.id(), me, first.id()).unwrap_err(),
        FOREIGN_SENDER
    );
    for child in [&mut first, &mut second] {
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }
}

/// The Flatpak command EmuWiz plans gets the observer through `flatpak run`
/// options only: its folder read-only and its variables as `--env=`, before
/// the application id, with nothing planned changed. RetroArch's own
/// arguments are read after the application id, and the paths the observer
/// compares must be the same inside the sandbox.
#[test]
fn a_flatpak_launch_carries_the_observer_in_its_options_and_is_read_past_its_prefix() {
    use crate::emulator_environment::retroarch::{
        FLATPAK_APP_ID, ProfileKind, ProfileRef, ProfileScope,
    };
    use std::ffi::OsString;
    let os = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
    let planned = os(&[
        "run",
        "--filesystem=/games/Game Boy:ro",
        FLATPAK_APP_ID,
        "-L",
        "/home/p/.var/app/org.libretro.RetroArch/config/retroarch/cores/gambatte_libretro.so",
        "/games/Game Boy/zelda.gb",
    ]);
    let environment = vec![
        (
            OsString::from("LD_PRELOAD"),
            OsString::from("/tmp/emuwiz-sram-observer-x/observer.so"),
        ),
        (
            OsString::from("EMUWIZ_SRAM_OBSERVER_FD"),
            OsString::from("7"),
        ),
    ];
    let observed = crate::launch::retroarch_command::flatpak_arguments_with_observer(
        &planned,
        Path::new("/tmp/emuwiz-sram-observer-x"),
        &environment,
    )
    .unwrap();
    assert_eq!(
        observed,
        os(&[
            "run",
            "--filesystem=/games/Game Boy:ro",
            "--filesystem=/tmp/emuwiz-sram-observer-x:ro",
            "--env=LD_PRELOAD=/tmp/emuwiz-sram-observer-x/observer.so",
            "--env=EMUWIZ_SRAM_OBSERVER_FD=7",
            FLATPAK_APP_ID,
            "-L",
            "/home/p/.var/app/org.libretro.RetroArch/config/retroarch/cores/gambatte_libretro.so",
            "/games/Game Boy/zelda.gb",
        ])
    );
    // Not the planned shape, a broad folder, or a variable Flatpak would
    // misread: refused.
    let mut unplanned = planned.clone();
    unplanned.insert(1, OsString::from("--filesystem=host"));
    unplanned.insert(1, OsString::from("--talk-name=x"));
    for refused in [
        crate::launch::retroarch_command::flatpak_arguments_with_observer(
            &unplanned,
            Path::new("/tmp/emuwiz-sram-observer-x"),
            &environment,
        ),
        crate::launch::retroarch_command::flatpak_arguments_with_observer(
            &planned,
            Path::new("/tmp"),
            &environment,
        ),
        crate::launch::retroarch_command::flatpak_arguments_with_observer(
            &planned,
            Path::new("/tmp/emuwiz-sram-observer-x"),
            &[(OsString::from("A=B"), OsString::from("c"))],
        ),
        crate::launch::retroarch_command::flatpak_arguments_with_observer(
            &planned,
            Path::new("/tmp/emuwiz-sram-observer-x"),
            &[(OsString::from("A"), OsString::from("c\nd"))],
        ),
    ] {
        assert!(refused.is_err(), "{refused:?}");
    }
    // RetroArch's arguments begin after the application id: a settings
    // file named there is seen, and the Flatpak options are not read as
    // RetroArch's.
    let flatpak = ProfileRef {
        profile_kind: ProfileKind::Flatpak,
        scope: ProfileScope::User,
    };
    let native = ProfileRef {
        profile_kind: ProfileKind::Native,
        scope: ProfileScope::User,
    };
    assert_eq!(
        capture::retroarch_arguments(flatpak, &planned).unwrap(),
        &planned[3..]
    );
    assert_eq!(
        capture::retroarch_arguments(native, &planned).unwrap(),
        &planned[..]
    );
    assert!(capture::retroarch_arguments(flatpak, &unplanned).is_err());
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let ctx = context(t.path());
    let mut with_config = planned.clone();
    with_config.extend(os(&["--config", "/elsewhere/retroarch.cfg"]));
    let refused = capture::launch_settings(
        capture::retroarch_arguments(flatpak, &with_config).unwrap(),
        &ctx.scope,
        None,
    )
    .unwrap_err();
    assert!(refused.contains("differs"), "{refused}");
    let mut appended = planned.clone();
    appended.push(OsString::from("--appendconfig=/x.cfg"));
    assert!(
        capture::launch_settings(
            capture::retroarch_arguments(flatpak, &appended).unwrap(),
            &ctx.scope,
            None
        )
        .is_err()
    );
    assert!(
        capture::launch_settings(
            capture::retroarch_arguments(flatpak, &planned).unwrap(),
            &ctx.scope,
            None
        )
        .unwrap()
        .is_none()
    );
    // Same paths inside the sandbox: settings and saves in the data folder,
    // the core there or in a granted folder, saves elsewhere only when
    // granted read-write.
    let data = Path::new("/home/p/.var/app").join(FLATPAK_APP_ID);
    let scope = |saves: &Path, core: &Path| Scope {
        configuration: Object {
            path: data.join("config/retroarch/retroarch.cfg"),
            ..ctx.scope.configuration.clone()
        },
        saves: saves.to_path_buf(),
        selected_core: core.to_path_buf(),
        ..ctx.scope.clone()
    };
    let in_data = data.join("config/retroarch/saves");
    let core = data.join("config/retroarch/cores/gambatte_libretro.so");
    capture::sandbox_sees_the_same_paths(&scope(&in_data, &core), None, &planned).unwrap();
    let elsewhere = Path::new("/data/saves");
    assert!(
        capture::sandbox_sees_the_same_paths(&scope(elsewhere, &core), None, &planned).is_err()
    );
    let mut granted = planned.clone();
    granted.insert(1, OsString::from("--filesystem=/data/saves"));
    capture::sandbox_sees_the_same_paths(&scope(elsewhere, &core), None, &granted).unwrap();
    // A launch with cheats: its own settings must be shown to it, writable.
    let own = Some(Path::new("/launches/one/retroarch.cfg"));
    let sees = |option: &str| {
        let mut shown = granted.clone();
        shown.insert(1, format!("--filesystem={option}").into());
        capture::sandbox_sees_the_same_paths(&scope(elsewhere, &core), own, &shown).is_ok()
    };
    assert!(sees("/launches/one") && !sees("/launches/one:ro") && !sees("/launches/two"));
    let mut read_only = planned.clone();
    read_only.insert(1, OsString::from("--filesystem=/data/saves:ro"));
    assert!(
        capture::sandbox_sees_the_same_paths(&scope(elsewhere, &core), None, &read_only).is_err()
    );
    let app_core = Path::new("/home/p/.local/share/flatpak/app/x/files/lib/core.so");
    assert!(
        capture::sandbox_sees_the_same_paths(&scope(&in_data, app_core), None, &planned).is_err()
    );
    let native_settings = Scope {
        configuration: Object {
            path: PathBuf::from("/home/p/.config/retroarch/retroarch.cfg"),
            ..ctx.scope.configuration.clone()
        },
        ..scope(&in_data, &core)
    };
    assert!(capture::sandbox_sees_the_same_paths(&native_settings, None, &planned).is_err());
}

/// An installed Flatpak program has more than one name (Flatpak's own store
/// shares the file); it is proved, and later checked unchanged, as such.
/// Every other observed file must still have exactly one name.
#[test]
fn a_flatpak_program_may_have_store_links_and_nothing_else_may() {
    let t = tempfile::tempdir().unwrap();
    let program = t.path().join("retroarch");
    fs::write(&program, b"program").unwrap();
    fs::hard_link(&program, t.path().join("store-copy")).unwrap();
    assert!(object(&program).is_err());
    let proved = program_object(&program).unwrap().0;
    assert_eq!(proved.stamp.links, 2);
    current(&proved).unwrap();
    let single = t.path().join("save.srm");
    fs::write(&single, b"save").unwrap();
    let recorded = object(&single).unwrap().0;
    fs::hard_link(&single, t.path().join("alias.srm")).unwrap();
    assert!(current(&recorded).is_err());
    fs::write(&program, b"changed").unwrap();
    assert!(current(&proved).is_err());
}

/// Owner 2026-12-06: a core installed under another core's name as a link
/// (`nestopia_libretro.so` -> `mesen_libretro.so` on the test machine) is
/// known by the file it points to, and that file is what is recorded.
#[test]
fn a_core_linked_under_another_name_is_known_by_its_real_file() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("mesen_libretro.so");
    fs::write(&real, b"core bytes").unwrap();
    let link = dir.path().join("nestopia_libretro.so");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let real = fs::canonicalize(&real).unwrap();
    assert_eq!(super::real_core(&link).unwrap(), real);
    assert_eq!(super::core_identity(&link, "nestopia"), "mesen");
    assert_eq!(super::core_identity(&real, "mesen"), "mesen");
    // A real file not named like a core keeps its own name: it never
    // borrows the launch's (tracked) name.
    let odd = dir.path().join("odd.so");
    fs::write(&odd, b"x").unwrap();
    assert_eq!(super::core_identity(&odd, "snes9x"), "odd.so");
    let dangling = dir.path().join("gone_libretro.so");
    std::os::unix::fs::symlink(dir.path().join("missing"), &dangling).unwrap();
    assert!(super::real_core(&dangling).is_err());
    assert_eq!(super::core_identity(&dangling, "gone"), "gone");
    let folder = dir.path().join("folder_libretro.so");
    fs::create_dir(&folder).unwrap();
    assert!(super::real_core(&folder).is_err());
}

/// C2 acceptance 2026-12-06: a zipped game is launched from EmuWiz's
/// per-launch copy of its ROM; tracking identifies it by the library's ZIP,
/// and only for a copy inside EmuWiz's own staging folder.
#[test]
fn a_zipped_game_played_from_a_launch_copy_is_identified_by_its_zip() {
    use crate::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    let staged = std::env::temp_dir()
        .join(format!("{}test", crate::zip_cartridge_stage::STAGE_PREFIX))
        .join("Game.nes");
    let zip = PathBuf::from("/library/nes/Game.zip");
    let selection =
        |content: PathBuf, from: Option<PathBuf>| crate::launch::RetroArchCommandSelection {
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "mesen".into(),
            platform_id: "NES".into(),
            core_library: PathBuf::from("/cores/mesen_libretro.so"),
            content_path: content,
            staged_from: from,
        };
    let from_copy = selection(staged.clone(), Some(zip.clone()));
    assert_eq!(capture::game_source(&from_copy), zip.as_path());
    // Not EmuWiz's staging folder: the file RetroArch is given.
    let elsewhere = selection(PathBuf::from("/tmp/other/Game.nes"), Some(zip.clone()));
    assert_eq!(
        capture::game_source(&elsewhere),
        Path::new("/tmp/other/Game.nes")
    );
    let loose = selection(PathBuf::from("/library/nes/Game.nes"), None);
    assert_eq!(
        capture::game_source(&loose),
        Path::new("/library/nes/Game.nes")
    );
}

/// C2 acceptance 2026-12-06 (owner's NES library: ZIPs of headerless .unh
/// dumps, played from EmuWiz's per-launch copy): two launches from two
/// different copies of the same ZIP record the same game, bound to the ZIP,
/// and that record stays current after the copies are gone. Before the fix
/// each launch was bound to its own temporary copy, so the next session was
/// refused and the Saves page showed the save as unassigned.
#[test]
fn two_launches_from_fresh_copies_of_one_zip_record_the_same_game() {
    use crate::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    use crate::game_identity::{
        GameIdentityReport, IdentityConfidence, IdentityEvidence, IdentityImageFormat,
        IdentityKind, IdentityPlatform, IdentityProvenance, IdentityStatus,
    };
    let library = tempfile::tempdir().unwrap();
    let zip = library
        .path()
        .join("Legend of Zelda, The (USA) (Rev 1).zip");
    fs::write(&zip, b"the library zip, never changed").unwrap();
    let rom = b"headerless NES program bytes".to_vec();
    let rom_sha = sha(&rom);
    // The catalogue: a ZIP's one ROM is verified as the member; a loose
    // copy is verified as its own bytes (what the old binding recorded).
    let inspect = |path: &Path, _: Option<&str>| {
        let in_zip = path == zip.as_path();
        GameIdentityReport {
            archive_path: path.to_path_buf(),
            platform: IdentityPlatform::from_catalogue(Some("NES")),
            format: if in_zip {
                IdentityImageFormat::ZipContainingCartridgeRom
            } else {
                IdentityImageFormat::LooseCartridgeRom
            },
            evidence: vec![IdentityEvidence {
                kind: IdentityKind::LooseRomSha256,
                status: IdentityStatus::Verified,
                value: Some(rom_sha.clone()),
                confidence: IdentityConfidence::ExactBytes,
                provenance: IdentityProvenance {
                    archive_path: path.to_path_buf(),
                    member_path: in_zip.then(|| b"Legend of Zelda, The (USA) (Rev 1).unh".to_vec()),
                    member_index: in_zip.then_some(0),
                    method: "test".into(),
                },
                diagnostic: String::new(),
            }],
            warnings: Vec::new(),
            bytes_read: 0,
            archive_members_inspected: 1,
            metadata_paths_inspected: 0,
            nested_container_depth: 0,
            complete: true,
        }
    };
    let launch = |bytes: &[u8]| {
        let stage = tempfile::Builder::new()
            .prefix(crate::zip_cartridge_stage::STAGE_PREFIX)
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        let copy = stage.path().join("Legend of Zelda, The (USA) (Rev 1).nes");
        fs::write(&copy, bytes).unwrap();
        let selection = crate::launch::RetroArchCommandSelection {
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "nestopia".into(),
            platform_id: "NES".into(),
            core_library: PathBuf::from("/cores/nestopia_libretro.so"),
            content_path: copy,
            staged_from: Some(zip.clone()),
        };
        capture::cartridge_of(&selection, inspect)
            .map(|(cartridge, container, _, _)| (cartridge, container))
    };
    let first = launch(&rom).unwrap();
    let second = launch(&rom).unwrap();
    // A copy whose bytes are not the verified ROM (the ZIP was replaced after
    // staging) is never recorded against the ZIP's game.
    assert_eq!(
        launch(b"another game's bytes").unwrap_err(),
        "The game copy RetroArch plays is not the verified game"
    );
    assert_eq!(first, second, "both sessions record the same game");
    // Play with cheats is given the ZIP itself (no per-launch copy): it
    // records exactly the same game as plain Play.
    let with_cheats = crate::launch::RetroArchCommandSelection {
        profile: ProfileRef {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
        },
        core_stem: "nestopia".into(),
        platform_id: "NES".into(),
        core_library: PathBuf::from("/cores/nestopia_libretro.so"),
        content_path: zip.clone(),
        staged_from: None,
    };
    let (cartridge, container, _, _) = capture::cartridge_of(&with_cheats, inspect).unwrap();
    assert_eq!((cartridge, container), first, "cheats and plain Play agree");
    let (cartridge, container) = first;
    assert_eq!(cartridge.path, zip);
    assert_eq!(cartridge.sha256, rom_sha);
    let container = container.expect("bound to the ZIP");
    assert_eq!(container.path, zip);
    // The copies are gone (their folders were removed); the record is still
    // current because it names the unchanged ZIP.
    super::current_game(&container).unwrap();
}

/// A record is current only against the scope of its own RetroArch: a Flatpak
/// record is not current under a native-only set of scopes and a native record
/// is not accepted against the Flatpak scope (a conflicting origin then needs
/// review, never reads as current).
#[test]
fn a_record_is_current_only_under_the_scope_of_its_own_retroarch() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("host"), b"host").unwrap();
    fs::write(t.path().join("core.so"), b"core").unwrap();
    let native = context(t.path());
    let mut flatpak = native.clone();
    flatpak.scope.profile = format!("flatpak-{}", native.scope.profile);
    assert_ne!(native.scope, flatpak.scope);
    let only_native: &[Scope] = std::slice::from_ref(&native.scope);
    let only_flatpak: &[Scope] = std::slice::from_ref(&flatpak.scope);
    let both: &[Scope] = &[native.scope.clone(), flatpak.scope.clone()];
    inventory::context_current(&native, only_native).unwrap();
    inventory::context_current(&flatpak, only_flatpak).unwrap();
    assert!(inventory::context_current(&flatpak, only_native).is_err());
    assert!(inventory::context_current(&native, only_flatpak).is_err());
    assert!(inventory::context_current(&native, Some(&flatpak.scope)).is_err());
    assert!(inventory::context_current(&flatpak, Some(&native.scope)).is_err());
    inventory::context_current(&native, both).unwrap();
    inventory::context_current(&flatpak, both).unwrap();
    // No scope found now (the RetroArch is gone): nothing is current.
    assert!(inventory::context_current(&flatpak, &[][..] as &[Scope]).is_err());
}

/// A made-up, empty process list: what else runs on the machine (GitHub run
/// 51683679512: a parallel test's live non-dumpable helper) never changes the
/// result.
fn no_processes(tmp: &tempfile::TempDir) -> PathBuf {
    let proc_root = tmp.path().join("made-up-proc");
    fs::create_dir_all(&proc_root).unwrap();
    proc_root
}

#[test]
fn a_stale_observer_folder_is_swept_and_nothing_else_is() {
    let tmp = tempfile::tempdir().unwrap();
    let stale = tmp.path().join("emuwiz-sram-observer-abc123");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("observer.so"), b"x").unwrap();
    let other = tmp.path().join("something-else");
    fs::create_dir(&other).unwrap();
    let target = tmp.path().join("real-target");
    fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(&target, tmp.path().join("emuwiz-sram-observer-link")).unwrap();
    // Too young: kept.
    assert_eq!(
        capture::sweep_stale_observer_folders_with(
            tmp.path(),
            std::time::Duration::from_secs(3600),
            &no_processes(&tmp)
        ),
        0
    );
    assert!(stale.exists());
    // Old enough and mapped by nobody: gone; a link and other names stay.
    assert_eq!(
        capture::sweep_stale_observer_folders_with(
            tmp.path(),
            std::time::Duration::ZERO,
            &no_processes(&tmp)
        ),
        1
    );
    assert!(!stale.exists());
    assert!(other.exists() && target.exists());
}

#[test]
fn an_observer_folder_with_anything_else_in_it_is_never_swept() {
    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join("emuwiz-sram-observer-xyz");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("observer.so"), b"x").unwrap();
    fs::write(folder.join("capture.srm"), b"players bytes").unwrap();
    assert_eq!(
        capture::sweep_stale_observer_folders_with(
            tmp.path(),
            std::time::Duration::ZERO,
            &no_processes(&tmp)
        ),
        0
    );
    assert!(folder.join("capture.srm").exists());
}

/// The process list decides, never the machine: a live process of this user
/// whose map cannot be read stops the sweep (nothing is removed); one that
/// has ended (a zombie, or gone) is passed over; a folder a running process
/// has mapped stays.
#[test]
fn the_sweep_waits_only_for_live_processes_it_cannot_read() {
    let tmp = tempfile::tempdir().unwrap();
    let stale = tmp.path().join("emuwiz-sram-observer-live");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("observer.so"), b"x").unwrap();
    let proc_root = tmp.path().join("made-up-proc");
    // A process whose map cannot be read (a folder where the file should
    // be reads as an error, as a non-dumpable process's map does).
    let process = |pid: &str, state: &str| {
        let folder = proc_root.join(pid);
        fs::create_dir_all(folder.join("maps")).unwrap();
        fs::write(folder.join("stat"), format!("{pid} (helper) {state} 1 1 1")).unwrap();
        folder
    };
    let sweep = || {
        capture::sweep_stale_observer_folders_with(
            tmp.path(),
            std::time::Duration::ZERO,
            &proc_root,
        )
    };
    // Live and unreadable: unknown, so nothing goes.
    let live = process("200", "S");
    assert_eq!(sweep(), 0);
    assert!(stale.exists());
    // It has ended (a zombie waiting to be reaped): passed over.
    fs::write(live.join("stat"), "200 (helper) Z 1 1 1").unwrap();
    // Another that is mid-way through ending (state X), and one whose name
    // holds a bracket and a space.
    process("201", "X");
    process("202", "Z");
    fs::write(proc_root.join("202/stat"), "202 (a) b) Z 1 1 1").unwrap();
    // A running emulator with another folder mapped does not hold this one.
    fs::create_dir_all(proc_root.join("300")).unwrap();
    fs::write(
        proc_root.join("300/maps"),
        "7f00-7f01 r-xp 0 00:00 1 /tmp/emuwiz-sram-observer-other/observer.so\n",
    )
    .unwrap();
    assert_eq!(sweep(), 1);
    assert!(!stale.exists());

    // A folder a running process has mapped stays.
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("observer.so"), b"x").unwrap();
    fs::write(
        proc_root.join("300/maps"),
        format!("7f00-7f01 r-xp 0 00:00 1 {}/observer.so\n", stale.display()),
    )
    .unwrap();
    assert_eq!(sweep(), 0);
    assert!(stale.exists());
}
