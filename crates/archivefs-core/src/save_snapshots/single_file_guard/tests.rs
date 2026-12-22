use super::*;
use crate::memory_card_inventory::restore_guard::ProcScanQuiescence;
use crate::save_snapshots::history::restore_quiescence;
use crate::save_snapshots::tree_restore::safety::DirectorySaveBinding;
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshotRequest,
    SaveTargetBinding, StateCompatibility, StateRestoreGate, create_snapshot,
    list_single_file_restore_receipts, undo_single_file_restore_gated,
    undo_single_file_restore_keeping_newer,
};
use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use tempfile::tempdir;

struct Fixture {
    dir: tempfile::TempDir,
    save: PathBuf,
    snapshot: SaveSnapshot,
    confirmed: SaveRestorePreflight,
}

fn fixture() -> Fixture {
    let dir = tempdir().unwrap();
    let save = dir.path().join("saves").join("game.srm");
    fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save, b"good progress").unwrap();
    let snapshot = create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: save.clone(),
            emulator: Some("RetroArch".into()),
            profile: Some("profile".into()),
            artifact_type: SaveArtifactType::Sram,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some("LooseRomSha256:abc".into()),
        platform: Some("Game Boy".into()),
        storage_root: dir.path().join("snapshots"),
        available_space_bytes: Some(1 << 20),
        snapshot_id: Some("snap".into()),
        now_unix_seconds: Some(100),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    fs::write(&save, b"newer progress").unwrap();
    let confirmed = build_single_file_restore_preflight(
        &snapshot,
        &SaveTargetBinding::from_snapshot(&snapshot),
        SaveQuiescenceRequirement::ConfirmedClosed,
    );
    assert!(confirmed.ready());
    Fixture {
        dir,
        save,
        snapshot,
        confirmed,
    }
}

fn options(f: &Fixture) -> SaveRestoreApplyOptions {
    SaveRestoreApplyOptions {
        backup_root: f.dir.path().join("backups"),
        receipt_root: f.dir.path().join("receipts"),
        now_unix_seconds: 200,
    }
}

fn proc(dir: &Path, name: &str, processes: &[(&str, &str, &[u8])]) -> ProcScanQuiescence {
    let root = dir.join(name);
    fs::create_dir_all(&root).unwrap();
    for (pid, comm, cmdline) in processes {
        let base = root.join(pid);
        fs::create_dir_all(base.join("fd")).unwrap();
        fs::write(base.join("comm"), format!("{comm}\n")).unwrap();
        fs::write(base.join("cmdline"), cmdline).unwrap();
        fs::write(base.join("status"), "State:\tS (sleeping)\n").unwrap();
    }
    ProcScanQuiescence::with_root(root)
}

fn restore(
    f: &Fixture,
    observer: &dyn QuiescenceProvider,
) -> Result<GuardedRestore, SaveRestoreError> {
    restore_single_file_guarded(
        &f.snapshot,
        &f.confirmed,
        StateEmulator::RetroArch,
        observer,
        &options(f),
    )
}

fn refused<T: std::fmt::Debug>(result: Result<T, SaveRestoreError>) -> SaveRestoreRefusal {
    match result {
        Err(SaveRestoreError::Refused(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn closed_retroarch_restores_and_undoes_under_the_guard() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let done = restore(&f, &observer).unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
    let receipts =
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root);
    assert_eq!(receipts.len(), 1);
    undo_single_file_guarded(&receipts[0], StateEmulator::RetroArch, &observer).unwrap();
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
}

#[test]
fn running_retroarch_refuses_and_leaves_the_save_untouched() {
    for (comm, cmdline) in [
        ("retroarch", &b"/usr/bin/retroarch\0-L\0core.so\0"[..]),
        ("RetroArch", b"/opt/RetroArch-Linux-x86_64.AppImage\0"),
    ] {
        let f = fixture();
        let observer = proc(f.dir.path(), "running", &[("11", comm, cmdline)]);
        assert_eq!(
            refused(restore(&f, &observer)),
            SaveRestoreRefusal::EmulatorRunning
        );
        assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
        assert!(!options(&f).backup_root.exists());
    }
}

#[test]
fn wrapper_launched_retroarch_is_seen_by_its_launch_route() {
    for cmdline in [
        &b"flatpak\0run\0org.libretro.RetroArch\0"[..],
        b"bwrap\0--args\x0042\0org.libretro.RetroArch\0",
    ] {
        let f = fixture();
        let launcher = if cmdline.starts_with(b"flatpak") {
            "flatpak"
        } else {
            "bwrap"
        };
        let observer = proc(f.dir.path(), "wrapped", &[("12", launcher, cmdline)]);
        assert_eq!(
            refused(restore(&f, &observer)),
            SaveRestoreRefusal::EmulatorRunning
        );
        assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    }
    // A renamed child inside the Flatpak scope is found by its cgroup.
    let f = fixture();
    let observer = proc(f.dir.path(), "scope", &[("13", "worker", b"/app/bin/x\0")]);
    fs::write(
        f.dir.path().join("scope/13/cgroup"),
        "0::/user.slice/app.slice/app-flatpak-org.libretro.RetroArch-4242.scope\n",
    )
    .unwrap();
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::EmulatorRunning
    );
}

#[test]
fn another_program_holding_the_exact_save_open_refuses() {
    let f = fixture();
    let observer = proc(
        f.dir.path(),
        "holder",
        &[("14", "tool", b"/usr/bin/tool\0")],
    );
    std::os::unix::fs::symlink(&f.save, f.dir.path().join("holder/14/fd/3")).unwrap();
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::SaveInUse
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
}

#[test]
fn an_uninspectable_process_is_unknown_and_refuses() {
    let f = fixture();
    let observer = proc(f.dir.path(), "ambiguous", &[("15", "bash", b"/bin/bash\0")]);
    fs::remove_file(f.dir.path().join("ambiguous/15/comm")).unwrap();
    fs::create_dir(f.dir.path().join("ambiguous/15/comm")).unwrap();
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
}

#[test]
fn a_missing_process_listing_is_unknown_not_closed() {
    let f = fixture();
    let observer = ProcScanQuiescence::with_root(f.dir.path().join("no-proc-here"));
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
}

/// The save as it is after `f.save` was removed: a restore that creates it.
fn missing(f: &Fixture) -> SaveRestorePreflight {
    fs::remove_file(&f.save).unwrap();
    build_single_file_restore_preflight(
        &f.snapshot,
        &SaveTargetBinding::from_snapshot(&f.snapshot),
        SaveQuiescenceRequirement::ConfirmedClosed,
    )
}

fn restore_missing(
    f: &Fixture,
    confirmed: &SaveRestorePreflight,
    observer: &dyn QuiescenceProvider,
) -> Result<GuardedRestore, SaveRestoreError> {
    restore_single_file_guarded(
        &f.snapshot,
        confirmed,
        StateEmulator::RetroArch,
        observer,
        &options(f),
    )
}

/// VULCAN spec 6.1 (#774): a save that does not exist yet, in a real folder,
/// with no emulator running, is restored; Undo removes exactly that file.
/// Refused as Unknown before the change.
#[test]
fn a_missing_target_in_a_real_folder_is_restored_and_undo_removes_it() {
    let f = fixture();
    let confirmed = missing(&f);
    assert!(confirmed.ready());
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let done = restore_missing(&f, &confirmed, &observer).expect("restored");
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
    let receipt = done.result.receipt;
    assert!(receipt.target_was_missing);
    assert!(receipt.post_restore_identity.is_some());
    undo_single_file_guarded(&receipt, StateEmulator::RetroArch, &observer).expect("undone");
    assert!(!f.save.exists());
    // Only the restore opts in: every other caller of the scan still says
    // Unknown for a save that is not there.
    let binding = restore_closure_binding(&f);
    assert_eq!(observer.report(&binding).state, EmulatorQuiescence::Unknown);
    assert_eq!(
        observer.report_for_missing_target(&binding).state,
        EmulatorQuiescence::Closed
    );
}

fn restore_closure_binding(f: &Fixture) -> DirectorySaveBinding {
    crate::save_snapshots::history::closure_binding(StateEmulator::RetroArch, &f.save)
}

/// A folder reached through a link is not a real folder: Unknown.
#[test]
fn a_missing_target_behind_a_linked_folder_is_unknown() {
    let f = fixture();
    let confirmed = missing(&f);
    let real = f.dir.path().join("real-saves");
    fs::rename(f.save.parent().unwrap(), &real).unwrap();
    std::os::unix::fs::symlink(&real, f.save.parent().unwrap()).unwrap();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    assert!(restore_missing(&f, &confirmed, &observer).is_err());
    assert_eq!(
        observer
            .report_for_missing_target(&restore_closure_binding(&f))
            .state,
        EmulatorQuiescence::Unknown
    );
    assert!(!real.join("game.srm").exists());
}

/// Undo leaves a file that is not the one the restore created, even with
/// the same bytes.
#[test]
fn undo_of_a_created_save_leaves_a_replacement_with_the_same_bytes() {
    let f = fixture();
    let confirmed = missing(&f);
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let receipt = restore_missing(&f, &confirmed, &observer)
        .unwrap()
        .result
        .receipt;
    let other = f.dir.path().join("other.srm");
    fs::write(&other, b"good progress").unwrap();
    fs::rename(&other, &f.save).unwrap();
    assert_eq!(
        refused(undo_single_file_guarded(
            &receipt,
            StateEmulator::RetroArch,
            &observer
        )),
        SaveRestoreRefusal::DestinationChanged
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
}

/// VULCAN spec 6.2: the emulator running refuses; nothing is created.
#[test]
fn a_missing_target_with_the_emulator_running_is_refused() {
    let f = fixture();
    let confirmed = missing(&f);
    let observer = proc(
        f.dir.path(),
        "running",
        &[("11", "retroarch", b"/usr/bin/retroarch\0")],
    );
    assert_eq!(
        refused(restore_missing(&f, &confirmed, &observer)),
        SaveRestoreRefusal::EmulatorRunning
    );
    assert!(!f.save.exists());
}

/// Owner approval 2026-12-06 / VULCAN (2): RetroArch started from the
/// executable the person chose, under a name that says nothing, is the
/// emulator by its path: refused.
#[test]
fn a_missing_target_with_a_custom_executable_running_is_refused() {
    let f = fixture();
    let confirmed = missing(&f);
    let chosen = PathBuf::from("/opt/games/MyEmulator-build.AppImage");
    let processes: &[(&str, &str, &[u8])] = &[(
        "12",
        "MyEmulator-bui",
        b"/opt/games/MyEmulator-build.AppImage\0--fullscreen\0",
    )];
    // By name alone it is not RetroArch: the scan would say Closed.
    let by_name = proc(f.dir.path(), "custom", processes);
    assert_eq!(
        by_name
            .report_for_missing_target(&restore_closure_binding(&f))
            .state,
        EmulatorQuiescence::Closed
    );
    let observer = proc(f.dir.path(), "custom", processes).with_executables([chosen]);
    assert_eq!(
        refused(restore_missing(&f, &confirmed, &observer)),
        SaveRestoreRefusal::EmulatorRunning
    );
    assert!(!f.save.exists());
}

/// VULCAN spec 6.3: a process that cannot be read keeps it Unknown.
#[test]
fn a_missing_target_with_an_unreadable_process_is_unknown() {
    let f = fixture();
    let confirmed = missing(&f);
    let observer = proc(f.dir.path(), "ambiguous", &[("15", "bash", b"/bin/bash\0")]);
    fs::remove_file(f.dir.path().join("ambiguous/15/comm")).unwrap();
    fs::create_dir(f.dir.path().join("ambiguous/15/comm")).unwrap();
    assert_eq!(
        refused(restore_missing(&f, &confirmed, &observer)),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
    assert!(!f.save.exists());
}

/// Says Closed; at the pre-publication check, another program creates the
/// save first.
struct Appears {
    target: PathBuf,
    calls: Cell<u32>,
}
impl QuiescenceProvider for Appears {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.calls.set(self.calls.get() + 1);
        if self.calls.get() == 2 {
            fs::write(&self.target, b"someone else's save").unwrap();
        }
        EmulatorQuiescence::Closed
    }
    fn observe_under_card_lease(
        &self,
        binding: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        self.observe(binding)
    }
    fn observe_missing_target(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.observe(binding)
    }
}

/// VULCAN spec 6.4: a file that appears between the check and the publish
/// is never replaced or removed; the restore is refused.
#[test]
fn a_save_appearing_before_publication_is_left_alone() {
    let f = fixture();
    let confirmed = missing(&f);
    let observer = Appears {
        target: f.save.clone(),
        calls: Cell::new(0),
    };
    assert_eq!(
        refused(restore_missing(&f, &confirmed, &observer)),
        SaveRestoreRefusal::DestinationChanged
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"someone else's save");
    assert!(
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root)
            .is_empty()
    );
    let leftovers: Vec<_> = fs::read_dir(f.save.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        leftovers,
        [std::ffi::OsString::from("game.srm")],
        "no staged file left"
    );
}

/// VULCAN spec 6.5: a missing folder is refused and not created.
#[test]
fn a_missing_target_whose_folder_is_gone_is_refused() {
    let f = fixture();
    let confirmed = missing(&f);
    fs::remove_dir(f.save.parent().unwrap()).unwrap();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    assert!(restore_missing(&f, &confirmed, &observer).is_err());
    assert!(!f.save.parent().unwrap().exists());
}

#[test]
fn unsupported_emulators_stay_unknown() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let result = restore_single_file_guarded(
        &f.snapshot,
        &f.confirmed,
        StateEmulator::Dolphin,
        &observer,
        &options(&f),
    );
    assert_eq!(refused(result), SaveRestoreRefusal::EmulatorStateUnknown);
}

#[test]
fn a_save_changed_after_confirmation_refuses() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    fs::write(&f.save, b"changed after the preview").unwrap();
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::DestinationChanged
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"changed after the preview");
}

/// Reports closed to the first `closed_for` observations, then Running: a
/// RetroArch that starts while the restore is in flight.
struct Starts {
    closed_for: Cell<u32>,
}
impl QuiescenceProvider for Starts {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        let left = self.closed_for.get();
        if left > 0 {
            self.closed_for.set(left - 1);
            EmulatorQuiescence::Closed
        } else {
            EmulatorQuiescence::Running
        }
    }
}

#[test]
fn an_emulator_starting_before_the_check_is_refused_and_after_it_is_reported() {
    // Starts before the first observation: refused, nothing written.
    let f = fixture();
    let observer = Starts {
        closed_for: Cell::new(0),
    };
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::EmulatorRunning
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");

    // Starts after the last pre-write check (open + gate = 2 observations),
    // during the write: the restore stands (receipt allows Undo) but is
    // reported as possibly opened, never as clean.
    let f = fixture();
    let observer = Starts {
        closed_for: Cell::new(2),
    };
    let done = restore(&f, &observer).unwrap();
    assert!(done.opened_during_restore);
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
    assert!(done.result.receipt.receipt_path.is_file());
}

#[test]
fn undo_refuses_while_the_emulator_runs_and_keeps_the_restored_bytes() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let done = restore(&f, &closed).unwrap();
    let running = proc(
        f.dir.path(),
        "running",
        &[("11", "retroarch", b"/usr/bin/retroarch\0")],
    );
    let undo = undo_single_file_guarded(&done.result.receipt, StateEmulator::RetroArch, &running);
    assert!(matches!(
        undo,
        Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::EmulatorRunning
        ))
    ));
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
}

#[test]
fn the_receipt_is_durable_before_the_save_changes() {
    // A crash after publication but before the final receipt rewrite leaves
    // the journalled receipt, which still undoes exactly the published bytes.
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let done = restore(&f, &closed).unwrap();
    let journalled =
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root);
    assert_eq!(journalled.len(), 1);
    assert_eq!(
        journalled[0].post_restore_actual_sha256,
        done.result.receipt.snapshot_sha256
    );
    // A refused restore leaves no receipt behind.
    let g = fixture();
    let running = proc(
        g.dir.path(),
        "running",
        &[("11", "retroarch", b"retroarch\0")],
    );
    let _ = restore(&g, &running);
    assert!(
        list_single_file_restore_receipts(&options(&g).receipt_root, &options(&g).backup_root)
            .is_empty()
    );
}

/// Closed for the first observation(s), then Running: lets the pre-publication
/// gate see a RetroArch that started after the first proof.
#[test]
fn an_emulator_starting_between_proof_and_publication_blocks_the_write() {
    let f = fixture();
    // observation 1 (open) Closed, observation 2 (pre-publish gate) Running.
    let observer = Starts {
        closed_for: Cell::new(1),
    };
    let result = restore(&f, &observer);
    // The gate (second observation) refuses before the rename.
    assert_eq!(refused(result), SaveRestoreRefusal::SaveInUse);
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    assert!(
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root)
            .is_empty()
    );
}

/// A process whose descriptors cannot be read (as for root services and
/// privilege-separated daemons) but whose name, command line and cgroup can.
fn uninspectable(
    f: &Fixture,
    name: &str,
    comm: &str,
    cmdline: &[u8],
    cgroup: &str,
) -> ProcScanQuiescence {
    let observer = proc(f.dir.path(), name, &[("16", comm, cmdline)]);
    let base = f.dir.path().join(name).join("16");
    fs::remove_dir(base.join("fd")).unwrap();
    fs::write(base.join("fd"), b"").unwrap();
    fs::write(base.join("cgroup"), cgroup).unwrap();
    observer
}

#[test]
fn an_unreadable_but_identified_service_is_covered_by_an_intact_lease() {
    let f = fixture();
    let observer = uninspectable(
        &f,
        "svc",
        "sshd",
        b"/usr/sbin/sshd\0",
        "0::/system.slice/ssh.service\n",
    );
    let done = restore(&f, &observer).unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
}

#[test]
fn an_unreadable_process_with_any_emulator_marker_is_running_not_waived() {
    for (comm, cmdline, cgroup) in [
        (
            "wrapper",
            &b"/opt/launch/retroarch-wrapper.sh\0"[..],
            "0::/user.slice\n",
        ),
        (
            "wrapper",
            b"/opt/x/start\0--core\0libretro_gambatte\0",
            "0::/user.slice\n",
        ),
        (
            "frontend",
            b"/app/bin/frontend\0",
            "0::/app.slice/app-flatpak-net.retrodeck.retrodeck-1.scope\n",
        ),
        (
            "frontend",
            b"/app/bin/frontend\0",
            "0::/app.slice/app-flatpak-org.libretro.RetroArch-9.scope\n",
        ),
    ] {
        let f = fixture();
        let observer = uninspectable(&f, "marked", comm, cmdline, cgroup);
        assert_eq!(
            refused(restore(&f, &observer)),
            SaveRestoreRefusal::EmulatorRunning
        );
        assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    }
}

#[test]
fn an_unreadable_process_with_unreadable_identity_stays_unknown() {
    let f = fixture();
    let observer = uninspectable(&f, "hidden", "sshd", b"/usr/sbin/sshd\0", "");
    fs::remove_file(f.dir.path().join("hidden/16/cgroup")).unwrap();
    fs::create_dir(f.dir.path().join("hidden/16/cgroup")).unwrap();
    assert_eq!(
        refused(restore(&f, &observer)),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
}

#[test]
fn renamed_retroarch_binaries_are_refused_not_cleared() {
    for name in ["retroarch32", "retroarch_vulkan", "RetroArch.bin"] {
        let f = fixture();
        let cmdline = format!("/opt/{name}\0");
        let observer = proc(f.dir.path(), "renamed", &[("17", name, cmdline.as_bytes())]);
        assert_eq!(
            refused(restore(&f, &observer)),
            SaveRestoreRefusal::EmulatorRunning,
            "{name}"
        );
    }
}

/// Live acceptance probe (run by hand with `--ignored --nocapture`): the
/// production observer against this machine's real /proc, as the current
/// user. `PROBE_FILE` names a disposable synthetic file (default: a fresh
/// temp file). Reads only; writes nothing.
#[test]
#[ignore = "reads the live /proc; run manually"]
fn live_proc_probe() {
    let dir = tempdir().unwrap();
    let save = match std::env::var_os("PROBE_FILE") {
        Some(path) => PathBuf::from(path),
        None => {
            let save = dir.path().join("probe.srm");
            fs::write(&save, b"synthetic").unwrap();
            save
        }
    };
    let observer = ProcScanQuiescence::new();
    let binding = closure_binding(StateEmulator::RetroArch, &save);
    let report = observer.report(&binding);
    println!(
        "STRICT state={:?} emulators={:?} holders={:?} unreadable={} listing_unavailable={}",
        report.state,
        report.emulator_processes,
        report.card_holders,
        report.unreadable_processes.len(),
        report.listing_unavailable
    );
    println!(
        "PRODUCTION restore_quiescence = {:?}",
        restore_quiescence(StateEmulator::RetroArch, &save, &observer)
    );
}

#[test]
fn readable_wrappers_non_utf8_paths_and_flatpak_branches_are_refused() {
    for (comm, cmdline) in [
        // A non-UTF-8 byte in the path must not hide the name.
        ("retroarch", &b"/home/Jos\xe9/bin/retroarch\0-L\0core\0"[..]),
        // Inspectable wrapper / AppRun carrying only a libretro core path.
        ("emu", b"/opt/emu\0-L\0/cores/x_libretro.so\0game.gb\0"),
        // Launcher forms with a branch suffix.
        ("flatpak", b"flatpak\0run\0org.libretro.RetroArch//stable\0"),
        (
            "flatpak",
            b"flatpak\0run\0--branch=stable\0org.libretro.RetroArch\0",
        ),
    ] {
        let f = fixture();
        let observer = proc(f.dir.path(), "readable", &[("18", comm, cmdline)]);
        assert_eq!(
            refused(restore(&f, &observer)),
            SaveRestoreRefusal::EmulatorRunning,
            "{comm} {:?}",
            String::from_utf8_lossy(cmdline)
        );
        assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    }
}

/// Closed to the first `closed_for` observations, then reports `CardInUse`
/// (a new reader, not recognisably the emulator): the gate must refuse it,
/// not wave it through as "not Running".
struct Reader {
    closed_for: Cell<u32>,
}
impl QuiescenceProvider for Reader {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        let left = self.closed_for.get();
        if left > 0 {
            self.closed_for.set(left - 1);
            EmulatorQuiescence::Closed
        } else {
            EmulatorQuiescence::CardInUse
        }
    }
}

#[test]
fn a_reader_appearing_before_publication_blocks_and_one_after_is_reported() {
    let f = fixture();
    assert_eq!(
        refused(restore(
            &f,
            &Reader {
                closed_for: Cell::new(1)
            }
        )),
        SaveRestoreRefusal::SaveInUse
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    let f = fixture();
    let done = restore(
        &f,
        &Reader {
            closed_for: Cell::new(2),
        },
    )
    .unwrap();
    assert!(done.opened_during_restore);
}

/// Live end-to-end cycle (run by hand with `--ignored --nocapture`): the
/// production observer on the real /proc, as the current user, over a
/// disposable synthetic SRAM and its snapshot, on the filesystem named by
/// `PROBE_DIR` (default: a temp dir). Restore -> verify -> Undo -> verify.
#[test]
#[ignore = "uses the live /proc; run manually"]
fn live_restore_undo_cycle() {
    let base = std::env::var_os("PROBE_DIR").map(PathBuf::from);
    let dir = match &base {
        Some(base) => tempfile::tempdir_in(base).unwrap(),
        None => tempdir().unwrap(),
    };
    let save = dir.path().join("saves/Synthetic.srm");
    fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save, b"ORIGINAL-CHECKPOINT").unwrap();
    let snapshot = create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: save.clone(),
            emulator: Some("RetroArch".into()),
            profile: Some("live".into()),
            artifact_type: SaveArtifactType::Sram,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some("LooseRomSha256:live".into()),
        platform: Some("Game Boy".into()),
        storage_root: dir.path().join("snapshots"),
        available_space_bytes: Some(1 << 20),
        snapshot_id: Some("live".into()),
        now_unix_seconds: Some(100),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    fs::write(&save, b"PLAYED-ON-LATER-CHECKPOINT").unwrap();
    let observer = ProcScanQuiescence::new();
    let quiescence = restore_quiescence(StateEmulator::RetroArch, &save, &observer);
    println!("closure before restore: {quiescence:?}");
    let confirmed = build_single_file_restore_preflight(
        &snapshot,
        &SaveTargetBinding::from_snapshot(&snapshot),
        quiescence,
    );
    let options = SaveRestoreApplyOptions {
        backup_root: dir.path().join("backups"),
        receipt_root: dir.path().join("receipts"),
        now_unix_seconds: 200,
    };
    let done = restore_single_file_guarded(
        &snapshot,
        &confirmed,
        StateEmulator::RetroArch,
        &observer,
        &options,
    );
    match done {
        Ok(done) => {
            println!("RESTORE ok, opened_during={}", done.opened_during_restore);
            println!(
                "contents after restore: {:?}",
                String::from_utf8_lossy(&fs::read(&save).unwrap())
            );
            assert_eq!(fs::read(&save).unwrap(), b"ORIGINAL-CHECKPOINT");
            let undo =
                undo_single_file_guarded(&done.result.receipt, StateEmulator::RetroArch, &observer)
                    .unwrap();
            println!("UNDO ok, opened_during={}", undo.opened_during_undo);
            println!(
                "contents after undo: {:?}",
                String::from_utf8_lossy(&fs::read(&save).unwrap())
            );
            assert_eq!(fs::read(&save).unwrap(), b"PLAYED-ON-LATER-CHECKPOINT");
        }
        Err(error) => {
            println!("RESTORE refused: {error}");
            assert_eq!(fs::read(&save).unwrap(), b"PLAYED-ON-LATER-CHECKPOINT");
        }
    }
}

// ---- Night Watch II regression (uncommitted; FAILS on 571d4afb while NW2-D-03 exists) ----

/// NW2-D-03: an Undo interrupted mid-copy (process killed, ENOSPC, EIO)
/// leaves its stage file. The stage name is the same on every attempt, so a
/// later Undo must still succeed once the cause has gone away.
#[test]
fn nw2_d03_undo_succeeds_after_an_interrupted_undo_left_its_stage_file() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &observer).unwrap();
    let receipts =
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root);
    let receipt = &receipts[0];
    // Exactly what a killed Undo leaves behind: a partial copy at the
    // deterministic stage path next to the save.
    let stage = f.save.parent().unwrap().join(format!(
        ".{}.emuwiz-undo-stage-{}",
        f.save.file_name().unwrap().to_str().unwrap(),
        crate::save_snapshots::short_path_token(&receipt.receipt_path)
    ));
    fs::write(&stage, b"newer pro").unwrap();
    let retry = undo_single_file_guarded(receipt, StateEmulator::RetroArch, &observer);
    assert!(
        retry.is_ok(),
        "Undo stays blocked by its own leftover stage file {stage:?}: {retry:?}"
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
}

/// Stage files of an Undo for `receipt` present next to the save right now.
fn undo_stages(f: &Fixture, receipt: &SaveRestoreReceipt) -> Vec<String> {
    let prefix = format!(
        ".game.srm.emuwiz-undo-stage-{}",
        crate::save_snapshots::short_path_token(&receipt.receipt_path)
    );
    let mut names: Vec<String> = fs::read_dir(f.save.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    names.sort();
    names
}

fn first_receipt(f: &Fixture) -> SaveRestoreReceipt {
    list_single_file_restore_receipts(&options(f).receipt_root, &options(f).backup_root)
        .into_iter()
        .next()
        .unwrap()
}

/// NW2-D-03: every Undo attempt stages under its own name (receipt token,
/// then process id and attempt counter), and a stage that is not published
/// (here: the pre-publication gate says no) is removed, not left behind.
#[test]
fn nw2_d03_undo_stage_is_unique_per_attempt_and_removed_when_the_gate_refuses() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &observer).unwrap();
    let receipt = first_receipt(&f);
    let seen = std::cell::RefCell::new(Vec::new());

    let refused_at_gate = undo_single_file_restore_gated(
        &receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &|| {
            seen.borrow_mut().push(undo_stages(&f, &receipt));
            false
        },
    );
    assert_eq!(refused(refused_at_gate), SaveRestoreRefusal::SaveInUse);
    assert_eq!(
        fs::read(&f.save).unwrap(),
        b"good progress",
        "restored bytes stay"
    );
    assert!(
        undo_stages(&f, &receipt).is_empty(),
        "refused stage was removed"
    );

    let done = undo_single_file_restore_gated(
        &receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &|| {
            seen.borrow_mut().push(undo_stages(&f, &receipt));
            true
        },
    );
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    assert!(
        undo_stages(&f, &receipt).is_empty(),
        "published stage is gone"
    );

    let seen = seen.into_inner();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[0].len(),
        1,
        "exactly one stage during attempt 1: {seen:?}"
    );
    assert_eq!(
        seen[1].len(),
        1,
        "exactly one stage during attempt 2: {seen:?}"
    );
    assert_ne!(
        seen[0][0], seen[1][0],
        "each attempt stages under its own name"
    );
    let pid = format!("-{}-", std::process::id());
    assert!(seen.iter().all(|names| names[0].contains(&pid)), "{seen:?}");
}

/// NW2-D-03: a failed publication (rename) removes the stage, so the next
/// Undo, once the cause is gone, succeeds instead of failing with EEXIST.
#[test]
fn nw2_d03_undo_removes_its_stage_when_publication_fails() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &observer).unwrap();
    let receipt = first_receipt(&f);
    let restored = fs::read(&f.save).unwrap();

    // Between the copy and the rename the target becomes a non-empty
    // directory, so the rename cannot succeed.
    let failed = undo_single_file_restore_gated(
        &receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &|| {
            fs::remove_file(&f.save).unwrap();
            fs::create_dir(&f.save).unwrap();
            fs::write(f.save.join("occupant"), b"x").unwrap();
            true
        },
    );
    assert!(
        matches!(failed, Err(SaveRestoreError::Io { .. })),
        "{failed:?}"
    );
    assert!(
        undo_stages(&f, &receipt).is_empty(),
        "stage left behind after a failed publication"
    );

    // The cause goes away: Undo now succeeds.
    fs::remove_dir_all(&f.save).unwrap();
    fs::write(&f.save, &restored).unwrap();
    let retry = undo_single_file_guarded(&receipt, StateEmulator::RetroArch, &observer);
    assert!(retry.is_ok(), "{retry:?}");
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
}

/// NW2-D-03: the sweep of leftover stages touches only regular files that
/// carry this receipt's token. A symlink with a stage-like name and a stage
/// of another receipt are left exactly as they are.
#[test]
fn nw2_d03_stale_stage_sweep_skips_symlinks_and_other_receipts() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &observer).unwrap();
    let receipt = first_receipt(&f);
    let saves = f.save.parent().unwrap().to_path_buf();
    let token = crate::save_snapshots::short_path_token(&receipt.receipt_path);
    let link = saves.join(format!(".game.srm.emuwiz-undo-stage-{token}-link"));
    std::os::unix::fs::symlink(&f.save, &link).unwrap();
    let other = saves.join(".game.srm.emuwiz-undo-stage-0000deadbeef");
    fs::write(&other, b"someone else's partial").unwrap();
    let ours = saves.join(format!(".game.srm.emuwiz-undo-stage-{token}-1-7"));
    fs::write(&ours, b"our earlier partial").unwrap();

    let done = undo_single_file_guarded(&receipt, StateEmulator::RetroArch, &observer);
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "symlink was followed or removed"
    );
    assert_eq!(fs::read(&other).unwrap(), b"someone else's partial");
    assert!(!ours.exists(), "our own leftover stage was swept");
    assert!(
        undo_stages(&f, &receipt).len() == 1,
        "only the symlink remains: {:?}",
        undo_stages(&f, &receipt)
    );
}

/// Residual of S04-04: Undo re-proves closure immediately before publication,
/// as apply does. A RetroArch that starts after the first proof (observation
/// 1 at open) is seen by the gate (observation 2) and the restored bytes stay.
#[test]
fn nw2_d03_undo_re_proves_closure_before_publication() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &closed).unwrap();
    let receipt = first_receipt(&f);
    let observer = Starts {
        closed_for: Cell::new(1),
    };
    let result = undo_single_file_guarded(&receipt, StateEmulator::RetroArch, &observer);
    assert_eq!(refused(result), SaveRestoreRefusal::SaveInUse);
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
    assert!(undo_stages(&f, &receipt).is_empty());
}

/// NW2-D-02: directory fsync order during a restore. The backup's folders
/// are made durable innermost first, then backup_root (which lists the
/// backup), before the receipt that names the backup is persisted, and the
/// receipt before the live save is replaced. The folders a restore had to
/// create (and the existing parent that lists the first of them) are
/// fsynced too.
#[test]
fn nw2_d02_backup_folders_are_durable_before_the_receipt_and_the_receipt_before_the_save() {
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let _ = crate::save_snapshots::sync_log::take();
    let done = restore(&f, &observer).unwrap();
    let synced = crate::save_snapshots::sync_log::take();
    let backup = done
        .result
        .backup_snapshot
        .as_ref()
        .unwrap()
        .storage_path
        .clone();
    let opts = options(&f);
    let first = |dir: &Path| {
        synced
            .iter()
            .position(|path| path == dir)
            .unwrap_or_else(|| panic!("{dir:?} was never fsynced: {synced:?}"))
    };
    let after = |start: usize, dir: &Path| {
        synced
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, path)| *path == dir)
            .map(|(index, _)| index)
            .unwrap_or_else(|| panic!("{dir:?} was not fsynced after step {start}: {synced:?}"))
    };
    // Created ancestors: backups/ and receipts/ are new under the temp dir.
    assert!(synced.contains(&f.dir.path().to_path_buf()), "{synced:?}");
    let files = first(&backup.join("files"));
    let folder = first(&backup);
    let game_dir = first(backup.parent().unwrap());
    assert!(
        files < folder && folder < game_dir,
        "innermost first: {synced:?}"
    );
    let backup_root = after(game_dir, &opts.backup_root);
    let receipt = after(backup_root, &opts.receipt_root);
    let save = after(receipt, f.save.parent().unwrap());
    assert!(backup_root < receipt && receipt < save, "{synced:?}");
}

fn verified() -> StateRestoreGate {
    StateRestoreGate {
        compatibility: StateCompatibility::Verified,
        try_unknown: false,
    }
}

fn state_fixture(dir: &Path) -> (PathBuf, SaveSnapshot) {
    state_fixture_for(dir, "RetroArch", "game.state1")
}

fn state_fixture_for(dir: &Path, emulator: &str, name: &str) -> (PathBuf, SaveSnapshot) {
    let state = dir.join("states").join(name);
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    fs::write(&state, b"state before").unwrap();
    let snapshot = create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: state.clone(),
            emulator: Some(emulator.into()),
            profile: None,
            artifact_type: SaveArtifactType::SaveState,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some("LooseRomSha256:abc".into()),
        platform: None,
        storage_root: dir.join("snapshots"),
        available_space_bytes: None,
        snapshot_id: Some("state-snap".into()),
        now_unix_seconds: Some(100),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    fs::write(&state, b"state after").unwrap();
    (state, snapshot)
}

#[test]
fn the_generic_preflight_still_refuses_every_state() {
    let dir = tempdir().unwrap();
    let (_, snapshot) = state_fixture(dir.path());
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let generic = build_single_file_restore_preflight(
        &snapshot,
        &binding,
        SaveQuiescenceRequirement::ConfirmedClosed,
    );
    assert!(
        generic
            .refusals
            .contains(&SaveRestoreRefusal::SaveStateRestoreNotSupported)
    );
    // And a state preflight changes nothing for a save that is not a state.
    let f = fixture();
    let binding = SaveTargetBinding::from_snapshot(&f.snapshot);
    for quiescence in [
        SaveQuiescenceRequirement::ConfirmedClosed,
        SaveQuiescenceRequirement::Running,
    ] {
        let generic = build_single_file_restore_preflight(&f.snapshot, &binding, quiescence);
        for compatibility in [
            StateCompatibility::Verified,
            StateCompatibility::Unknown("x".into()),
            StateCompatibility::Incompatible("y".into()),
        ] {
            let gate = StateRestoreGate {
                compatibility,
                try_unknown: false,
            };
            let state = build_state_restore_preflight(&f.snapshot, &binding, quiescence, &gate);
            assert_eq!(state.refusals, generic.refusals);
        }
    }
}

#[test]
fn a_compatible_state_is_still_refused_while_retroarch_runs_or_the_state_changed() {
    let dir = tempdir().unwrap();
    let (state, snapshot) = state_fixture(dir.path());
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let confirmed = build_state_restore_preflight(
        &snapshot,
        &binding,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &verified(),
    );
    assert!(confirmed.ready(), "{:?}", confirmed.refusals);
    let options = SaveRestoreApplyOptions {
        backup_root: dir.path().join("backups"),
        receipt_root: dir.path().join("receipts"),
        now_unix_seconds: 200,
    };
    let running = proc(
        dir.path(),
        "running",
        &[("11", "retroarch", b"/usr/bin/retroarch\0")],
    );
    assert_eq!(
        refused(restore_state_guarded(
            &snapshot,
            &confirmed,
            &verified(),
            StateEmulator::RetroArch,
            &running,
            &options
        )),
        SaveRestoreRefusal::EmulatorRunning
    );
    let closed = proc(dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    fs::write(&state, b"played again").unwrap();
    assert_eq!(
        refused(restore_state_guarded(
            &snapshot,
            &confirmed,
            &verified(),
            StateEmulator::RetroArch,
            &closed,
            &options
        )),
        SaveRestoreRefusal::DestinationChanged
    );
    assert_eq!(fs::read(&state).unwrap(), b"played again");
    assert!(!options.backup_root.exists());
}

#[test]
fn fs_uae_states_are_restored_only_while_fs_uae_and_its_launcher_are_closed() {
    let dir = tempdir().unwrap();
    let (state, snapshot) = state_fixture_for(dir.path(), "FS-UAE", "Game_1.uss");
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let confirmed = build_state_restore_preflight(
        &snapshot,
        &binding,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &verified(),
    );
    let options = SaveRestoreApplyOptions {
        backup_root: dir.path().join("backups"),
        receipt_root: dir.path().join("receipts"),
        now_unix_seconds: 300,
    };
    let attempt = |observer: &ProcScanQuiescence| {
        restore_state_guarded(
            &snapshot,
            &confirmed,
            &verified(),
            StateEmulator::FsUae,
            observer,
            &options,
        )
    };
    for (n, (comm, cmdline)) in [
        ("fs-uae", &b"/usr/bin/fs-uae\0--config\0game.fs-uae\0"[..]),
        ("fs-uae-launcher", b"/usr/bin/fs-uae-launcher\0"),
        ("bwrap", b"bwrap\0--args\x0042\0net.fsuae.FS-UAE\0"),
    ]
    .into_iter()
    .enumerate()
    {
        let running = proc(dir.path(), &format!("running{n}"), &[("21", comm, cmdline)]);
        assert_eq!(
            refused(attempt(&running)),
            SaveRestoreRefusal::EmulatorRunning,
            "{comm}"
        );
        assert_eq!(fs::read(&state).unwrap(), b"state after");
    }
    assert!(!options.backup_root.exists());
    // RetroArch running does not hold an FS-UAE state.
    let closed = proc(
        dir.path(),
        "closed",
        &[("22", "retroarch", b"/usr/bin/retroarch\0")],
    );
    attempt(&closed).unwrap();
    assert_eq!(fs::read(&state).unwrap(), b"state before");
    let receipts = list_single_file_restore_receipts(&options.receipt_root, &options.backup_root);
    assert_eq!(receipts.len(), 1);
    undo_single_file_guarded(&receipts[0], StateEmulator::FsUae, &closed).unwrap();
    assert_eq!(fs::read(&state).unwrap(), b"state after");
}

#[test]
fn an_unknown_state_goes_back_only_with_try_restore_and_an_incompatible_one_never() {
    let dir = tempdir().unwrap();
    let (state, snapshot) = state_fixture(dir.path());
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let closed = proc(dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let options = SaveRestoreApplyOptions {
        backup_root: dir.path().join("backups"),
        receipt_root: dir.path().join("receipts"),
        now_unix_seconds: 400,
    };
    let gate = |compatibility: StateCompatibility, try_unknown| StateRestoreGate {
        compatibility,
        try_unknown,
    };
    let unknown = || StateCompatibility::Unknown("no record".into());
    let incompatible = || StateCompatibility::Incompatible("another core".into());
    let preflight = |g: &StateRestoreGate| {
        build_state_restore_preflight(
            &snapshot,
            &binding,
            SaveQuiescenceRequirement::ConfirmedClosed,
            g,
        )
    };
    // Unknown without Try restore, and incompatible even with it: refused
    // with the reason, nothing written, no backup made.
    for (g, expected) in [
        (
            gate(unknown(), false),
            SaveRestoreRefusal::SaveStateCompatibilityUnknown("no record".into()),
        ),
        (
            gate(incompatible(), true),
            SaveRestoreRefusal::SaveStateIncompatible("another core".into()),
        ),
    ] {
        assert_eq!(preflight(&g).refusals, vec![expected.clone()]);
        let confirmed = preflight(&gate(unknown(), true));
        assert_eq!(
            refused(restore_state_guarded(
                &snapshot,
                &confirmed,
                &g,
                StateEmulator::RetroArch,
                &closed,
                &options
            )),
            expected
        );
        assert_eq!(fs::read(&state).unwrap(), b"state after");
        assert!(!options.backup_root.exists());
    }
    assert!(
        SaveRestoreRefusal::SaveStateCompatibilityUnknown("no record".into())
            .to_string()
            .contains("Try restore")
    );
    // Try restore: the current state is backed up first, and Undo returns it.
    let tried = gate(unknown(), true);
    restore_state_guarded(
        &snapshot,
        &preflight(&tried),
        &tried,
        StateEmulator::RetroArch,
        &closed,
        &options,
    )
    .unwrap();
    assert_eq!(fs::read(&state).unwrap(), b"state before");
    let receipts = list_single_file_restore_receipts(&options.receipt_root, &options.backup_root);
    assert_eq!(receipts.len(), 1);
    undo_single_file_guarded(&receipts[0], StateEmulator::RetroArch, &closed).unwrap();
    assert_eq!(fs::read(&state).unwrap(), b"state after");
}

/// The restore's Undo after the game was played (owner decision 2026-12-06):
/// the plain Undo still refuses and changes nothing; the variant chosen by
/// name first keeps the save as it is now, verified, then puts back the save
/// from before the restore.
fn played_after_restore(f: &Fixture, observer: &dyn QuiescenceProvider) -> SaveRestoreReceipt {
    restore(f, observer).unwrap();
    let receipt = first_receipt(f);
    fs::write(&f.save, b"played further").unwrap();
    receipt
}

fn keep(f: &Fixture) -> NewerProgressKeep {
    NewerProgressKeep {
        backup_root: f.dir.path().join("newer-progress"),
        now_unix_seconds: 300,
    }
}

#[test]
fn undo_after_play_keeps_the_newer_progress_first_and_only_when_asked() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let receipt = played_after_restore(&f, &closed);

    // The plain Undo refuses and leaves everything as it was.
    let plain = undo_single_file_guarded(&receipt, StateEmulator::RetroArch, &closed);
    assert_eq!(refused(plain), SaveRestoreRefusal::DestinationChanged);
    assert_eq!(fs::read(&f.save).unwrap(), b"played further");
    assert!(!crate::save_snapshots::single_file_restore_undone(&receipt));
    assert!(!keep(&f).backup_root.exists());

    let done = undo_single_file_keeping_newer_guarded(
        &receipt,
        StateEmulator::RetroArch,
        &closed,
        &keep(&f),
    )
    .unwrap();
    assert!(!done.opened_during_undo);
    // The save from before the restore is back.
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    assert!(crate::save_snapshots::single_file_restore_undone(&receipt));
    // The progress made since the restore is kept, verified, byte for byte.
    let kept = done.newer_progress_kept.expect("newer progress kept");
    assert!(kept.starts_with(keep(&f).backup_root));
    assert_eq!(
        fs::read(kept.join("files").join("game.srm")).unwrap(),
        b"played further"
    );
}

#[test]
fn undo_after_play_changes_nothing_while_retroarch_runs() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let receipt = played_after_restore(&f, &closed);
    let running = proc(
        f.dir.path(),
        "running",
        &[("11", "retroarch", b"/usr/bin/retroarch\0")],
    );
    let result = undo_single_file_keeping_newer_guarded(
        &receipt,
        StateEmulator::RetroArch,
        &running,
        &keep(&f),
    );
    assert_eq!(refused(result), SaveRestoreRefusal::EmulatorRunning);
    assert_eq!(fs::read(&f.save).unwrap(), b"played further");
    assert!(!crate::save_snapshots::single_file_restore_undone(&receipt));
    assert!(!keep(&f).backup_root.exists());
}

#[test]
fn undo_after_play_changes_nothing_when_the_newer_progress_cannot_be_kept() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let receipt = played_after_restore(&f, &closed);
    // A file where the backup folder must be: nothing can be kept there.
    let blocked = f.dir.path().join("blocked");
    fs::write(&blocked, b"not a folder").unwrap();
    let keep = NewerProgressKeep {
        backup_root: blocked.join("inside"),
        now_unix_seconds: 300,
    };
    let result =
        undo_single_file_keeping_newer_guarded(&receipt, StateEmulator::RetroArch, &closed, &keep);
    assert_eq!(refused(result), SaveRestoreRefusal::BackupFailed);
    assert_eq!(fs::read(&f.save).unwrap(), b"played further");
    assert!(!crate::save_snapshots::single_file_restore_undone(&receipt));
}

/// Bytes that appear after the newer progress was kept were never kept, so
/// they are never overwritten.
#[test]
fn undo_after_play_never_overwrites_bytes_written_after_they_were_kept() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let receipt = played_after_restore(&f, &closed);
    let save = f.save.clone();
    let result = undo_single_file_restore_keeping_newer(
        &receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &|| {
            fs::write(&save, b"written just now").unwrap();
            true
        },
        &keep(&f),
    );
    assert_eq!(refused(result), SaveRestoreRefusal::DestinationChanged);
    assert_eq!(fs::read(&f.save).unwrap(), b"written just now");
    assert!(undo_stages(&f, &receipt).is_empty());
}

/// A restore whose save was not played since is undone exactly as before,
/// and nothing is kept (there is nothing newer).
#[test]
fn the_keeping_variant_is_the_plain_undo_when_the_save_was_not_played() {
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &closed).unwrap();
    let receipt = first_receipt(&f);
    let done = undo_single_file_keeping_newer_guarded(
        &receipt,
        StateEmulator::RetroArch,
        &closed,
        &keep(&f),
    )
    .unwrap();
    assert_eq!(done.newer_progress_kept, None);
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
    assert!(!keep(&f).backup_root.exists());
}

/// Kernel leases off for this thread while it lives (as on a network or
/// special drive), back on even when the test fails.
struct NoLeases;
impl NoLeases {
    fn new() -> Self {
        crate::memory_card_inventory::restore_guard::LEASES_DISABLED
            .with(|disabled| disabled.set(true));
        Self
    }
}
impl Drop for NoLeases {
    fn drop(&mut self) {
        crate::memory_card_inventory::restore_guard::LEASES_DISABLED
            .with(|disabled| disabled.set(false));
    }
}

#[test]
fn without_leases_a_complete_scan_restores_and_undoes() {
    // Owner 2026-12-22: on a drive without a trusted lease the strict scan is
    // all there is. A complete scan (root, a container) that sees RetroArch
    // closed and nothing holding the save must still restore, keep the
    // backup and Undo exactly.
    let _no_leases = NoLeases::new();
    let f = fixture();
    let observer = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    let done = restore(&f, &observer).unwrap();
    assert!(!done.opened_during_restore);
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
    let receipts =
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root);
    assert_eq!(receipts.len(), 1);
    undo_single_file_guarded(&receipts[0], StateEmulator::RetroArch, &observer).unwrap();
    assert_eq!(fs::read(&f.save).unwrap(), b"newer progress");
}

#[test]
fn without_leases_an_incomplete_scan_refuses_restore_and_undo() {
    // The ordinary desktop on such a drive: one process cannot be read, so
    // neither the restore nor an Undo writes anything.
    let f = fixture();
    let closed = proc(f.dir.path(), "closed", &[("10", "bash", b"/bin/bash\0")]);
    restore(&f, &closed).unwrap();
    let receipts =
        list_single_file_restore_receipts(&options(&f).receipt_root, &options(&f).backup_root);
    let _no_leases = NoLeases::new();
    let unreadable = proc(f.dir.path(), "ambiguous", &[("15", "bash", b"/bin/bash\0")]);
    fs::remove_file(f.dir.path().join("ambiguous/15/comm")).unwrap();
    fs::create_dir(f.dir.path().join("ambiguous/15/comm")).unwrap();
    assert_eq!(
        refused(undo_single_file_guarded(
            &receipts[0],
            StateEmulator::RetroArch,
            &unreadable
        )),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
    assert_eq!(fs::read(&f.save).unwrap(), b"good progress");
    let fresh = fixture();
    let unreadable = proc(
        fresh.dir.path(),
        "ambiguous",
        &[("15", "bash", b"/bin/bash\0")],
    );
    fs::remove_file(fresh.dir.path().join("ambiguous/15/comm")).unwrap();
    fs::create_dir(fresh.dir.path().join("ambiguous/15/comm")).unwrap();
    assert_eq!(
        refused(restore(&fresh, &unreadable)),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
    assert_eq!(fs::read(&fresh.save).unwrap(), b"newer progress");
}
