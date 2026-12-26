use super::*;
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshotRequest,
    create_snapshot,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn h(c: char) -> String {
    c.to_string().repeat(64)
}

fn retroarch(build: Option<&str>, core: Option<&str>) -> StateOrigin {
    StateOrigin {
        emulator: StateEmulator::RetroArch,
        emulator_version: Some("1.21.0".into()),
        emulator_executable: None,
        emulator_build_sha256: build.map(Into::into),
        core_path: core.map(|_| PathBuf::from("/cores/core.so")),
        core_sha256: core.map(Into::into),
        core_library_name: core.map(|_| "Core".into()),
        core_version: None,
    }
}

fn unknown(c: &StateCompatibility) -> bool {
    matches!(c, StateCompatibility::Unknown(_))
}

#[test]
fn verified_needs_the_same_fingerprinted_build_and_core_and_nothing_else_is_certified() {
    let (a, c) = (h('a'), h('c'));
    let made = retroarch(Some(&a), Some(&c));
    assert_eq!(
        compatibility(&made, &made.clone()),
        StateCompatibility::Verified
    );
    // Case does not matter; versions never decide.
    let mut upper = retroarch(Some(&a.to_uppercase()), Some(&c.to_uppercase()));
    upper.emulator_version = Some("1.21.0-git".into());
    assert_eq!(compatibility(&made, &upper), StateCompatibility::Verified);
    // Another build of the same RetroArch or core: unknown, not incompatible.
    for now in [
        retroarch(Some(&h('b')), Some(&c)),
        retroarch(Some(&a), Some(&h('d'))),
        retroarch(None, Some(&c)),
        retroarch(Some(&a), None),
        retroarch(Some("aa"), Some(&c)),
    ] {
        assert!(unknown(&compatibility(&made, &now)), "{now:?}");
    }
    // A malformed or missing fingerprint on the record proves nothing, and
    // the version alone never makes a state Verified.
    for recorded in [
        retroarch(Some("aa"), Some(&c)),
        retroarch(Some(&a), None),
        retroarch(None, None),
    ] {
        assert!(
            unknown(&compatibility(&recorded, &recorded.clone())),
            "{recorded:?}"
        );
    }
    let fs_uae = |build: Option<String>| StateOrigin {
        emulator: StateEmulator::FsUae,
        ..retroarch(build.as_deref(), None)
    };
    assert!(unknown(&compatibility(&fs_uae(None), &fs_uae(None))));
    assert_eq!(
        compatibility(&fs_uae(Some(a.clone())), &fs_uae(Some(a.clone()))),
        StateCompatibility::Verified
    );
    // Another emulator, or another core: known incompatible.
    let mut other_core = made.clone();
    other_core.core_library_name = Some("Other".into());
    // Another core is refused even when the RetroArch build also changed or
    // is unknown (review #774): the build check must not hide it as Unknown.
    let mut other_core_and_build = retroarch(Some(&h('b')), Some(&h('d')));
    other_core_and_build.core_library_name = Some("Other".into());
    let mut other_core_no_build = retroarch(None, Some(&c));
    other_core_no_build.core_library_name = Some("Other".into());
    for now in [
        fs_uae(Some(a.clone())),
        other_core,
        other_core_and_build,
        other_core_no_build,
    ] {
        assert!(
            matches!(
                compatibility(&made, &now),
                StateCompatibility::Incompatible(_)
            ),
            "{now:?}"
        );
    }
}

#[test]
fn the_installed_build_is_hashed_again_and_a_missing_core_proves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("retroarch");
    let core = dir.path().join("core_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    let mut made = retroarch(None, None);
    made.emulator_executable = Some(exe.clone());
    made.core_path = Some(core.clone());
    let made = as_installed_now(&made).unwrap();
    assert!(made.fingerprinted());
    assert_eq!(
        compatibility(&made, &as_installed_now(&made).unwrap()),
        StateCompatibility::Verified
    );
    fs::write(&exe, b"retroarch build 2").unwrap();
    assert!(unknown(&compatibility(
        &made,
        &as_installed_now(&made).unwrap()
    )));
    fs::write(&exe, b"retroarch build 1").unwrap();
    // A core fingerprint with no core file, or a RetroArch state without a
    // core: nothing to look at, so no "now" at all.
    let mut no_core_path = made.clone();
    no_core_path.core_path = None;
    assert_eq!(as_installed_now(&no_core_path), None);
    no_core_path.core_sha256 = None;
    assert_eq!(as_installed_now(&no_core_path), None);
    fs::remove_file(&core).unwrap();
    assert_eq!(as_installed_now(&made), None);
    let mut bare = made.clone();
    bare.emulator_executable = None;
    assert_eq!(as_installed_now(&bare), None);
}

fn state_snapshot(dir: &Path, emulator: &str, name: &str, bytes: &[u8]) -> SaveSnapshot {
    let state = dir.join("states").join(name);
    fs::create_dir_all(state.parent().unwrap()).unwrap();
    fs::write(&state, bytes).unwrap();
    create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: state,
            emulator: Some(emulator.into()),
            profile: None,
            artifact_type: SaveArtifactType::SaveState,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some(format!("LooseRomSha256:{}", h('e'))),
        platform: None,
        storage_root: dir.join("snapshots"),
        available_space_bytes: None,
        snapshot_id: None,
        now_unix_seconds: Some(5),
        emulator_use: EmulatorUseStatus::NotDetected,
    })
    .unwrap()
}

fn installed(dir: &Path) -> StateOrigin {
    let exe = dir.join("retroarch");
    let core = dir.join("core_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    let mut origin = retroarch(None, None);
    origin.emulator_executable = Some(exe);
    origin.core_path = Some(core);
    origin.core_library_name = Some("Core".into());
    as_installed_now(&origin).unwrap()
}

fn seconds(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn now_s() -> u64 {
    seconds(SystemTime::now()) + 1
}

/// EmuWiz last started the game with key `key` with `origin`.
fn last_started(records: &Path, key: &str, origin: &StateOrigin) {
    record_last_launch(records, key, origin, 1).unwrap();
}

fn set_mtime(path: &Path, at: u64) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(at))
        .unwrap();
}

#[test]
fn only_states_written_during_an_emuwiz_run_are_recorded_and_only_for_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let states = dir.path().join("states");
    fs::create_dir_all(&states).unwrap();
    let old = states.join("game.state1");
    let new = states.join("game.state2");
    fs::write(&old, b"older state").unwrap();
    fs::write(&new, b"state from this run").unwrap();
    let launched = SystemTime::now() - Duration::from_secs(5);
    // The older state predates the launch.
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(launched - Duration::from_secs(600))
        .unwrap();
    let link = states.join("game.state3");
    std::os::unix::fs::symlink(&new, &link).unwrap();
    let all = [old.clone(), new.clone(), link, states.join("missing.state")];
    // Without fingerprints nothing is recorded.
    let bare = retroarch(None, None);
    assert!(
        record_after_run(
            &records,
            &all,
            &bare,
            None,
            false,
            seconds(launched),
            now_s()
        )
        .is_err()
    );
    assert_eq!(
        record_after_run(
            &records,
            &all,
            &origin,
            Some("aa11"),
            true,
            seconds(launched),
            now_s()
        )
        .unwrap(),
        1
    );
    assert_eq!(
        compatibility_of_path(&records, &new, Some(&origin)),
        StateCompatibility::Verified
    );
    assert!(unknown(&compatibility_of_path(
        &records,
        &old,
        Some(&origin)
    )));
    // The run had cheats on: recorded and shown, compatibility unchanged.
    let new_sha = state_sha256(&new).unwrap();
    assert!(record_for_sha(&records, &new_sha).unwrap().made_with_cheats);
    // Played on: other bytes, no record.
    fs::write(&new, b"played on").unwrap();
    assert!(unknown(&compatibility_of_path(
        &records,
        &new,
        Some(&origin)
    )));
    // A record for other bytes, or behind a link, is never read; nothing
    // partial is left behind.
    let entries: Vec<_> = fs::read_dir(&records).unwrap().flatten().collect();
    assert_eq!(entries.len(), 1);
    let path = entries[0].path();
    let mut record = load(&path).unwrap();
    let sha = record.state_sha256.clone();
    record.state_sha256 = h('0');
    save(&path, &record).unwrap();
    assert_eq!(recorded_for_sha(&records, &sha), None);
    record.state_sha256 = sha.clone();
    let elsewhere = dir.path().join("elsewhere.json");
    save(&elsewhere, &record).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert_eq!(recorded_for_sha(&records, &sha), None);
    assert!(
        !fs::read_dir(&records)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().contains("partial"))
    );
}

#[test]
fn a_kept_state_is_gated_by_its_record_and_try_restore_is_only_what_was_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let snapshot = state_snapshot(dir.path(), "RetroArch", "game.state", b"state");
    let gate = gate_now(&records, &snapshot, false);
    assert!(unknown(&gate.compatibility) && !gate.try_unknown);
    assert!(gate_now(&records, &snapshot, true).try_unknown);
    let launched = seconds(SystemTime::now()) - 5;
    let key = h('e');
    record_after_run(
        &records,
        std::slice::from_ref(&snapshot.manifest.original_save_path),
        &origin,
        Some(&key),
        false,
        launched,
        now_s(),
    )
    .unwrap();
    // Recorded, but EmuWiz has no record of how it last started the game.
    assert!(unknown(&gate_now(&records, &snapshot, false).compatibility));
    last_started(&records, &key, &origin);
    assert_eq!(
        gate_now(&records, &snapshot, false).compatibility,
        StateCompatibility::Verified
    );
    // Without an absolute record folder nothing is looked up.
    assert!(unknown(
        &gate_now(Path::new(""), &snapshot, false).compatibility
    ));
    // The game is now started with another core: never loads.
    let mut other_core = origin.clone();
    other_core.core_library_name = Some("Other".into());
    last_started(&records, &key, &other_core);
    assert!(matches!(
        gate_now(&records, &snapshot, true).compatibility,
        StateCompatibility::Incompatible(_)
    ));
    last_started(&records, &key, &origin);
    // Kept for another game than the one its record names: at most Unknown.
    let mut elsewhere = snapshot.clone();
    elsewhere.manifest.game_identity = Some(format!("LooseRomSha256:{}", h('f')));
    last_started(&records, &h('f'), &origin);
    assert!(unknown(
        &gate_now(&records, &elsewhere, false).compatibility
    ));
    assert!(!made_with_cheats(&records, &snapshot));
    // RetroArch updated in place since: unknown again, never certified.
    fs::write(origin.emulator_executable.as_ref().unwrap(), b"build 2").unwrap();
    assert!(unknown(&gate_now(&records, &snapshot, false).compatibility));
}

#[test]
fn an_fs_uae_state_beside_disk_overlays_is_never_put_back_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let snapshot = state_snapshot(dir.path(), "fs-uae", "Saved State 1.uss", b"uss");
    let folder = snapshot.manifest.original_save_path.parent().unwrap();
    fs::write(folder.join("Saved State 2.uss"), b"other slot").unwrap();
    assert!(unknown(&gate_now(&records, &snapshot, true).compatibility));
    fs::write(folder.join("Turrican II.sdf"), b"overlay").unwrap();
    assert!(matches!(
        gate_now(&records, &snapshot, true).compatibility,
        StateCompatibility::Incompatible(_)
    ));
}

#[test]
fn a_retroarch_run_records_its_build_core_and_game_for_the_states_it_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let exe = dir.path().join("retroarch");
    let core = dir.path().join("gambatte_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    // Installed before the run (a change at or after the launch second, or
    // a later ctime, means nothing is recorded).
    std::thread::sleep(Duration::from_millis(1100));
    let launched = seconds(SystemTime::now());
    let folder = dir.path().join("states");
    fs::create_dir_all(folder.join("Gambatte")).unwrap();
    let flat = folder.join("Tetris.state");
    let written = [
        folder.join("Gambatte/Tetris.state3"),
        folder.join("Gambatte/Tetris.state.auto"),
    ];
    for path in written.iter().chain([&flat]) {
        fs::write(path, path.to_string_lossy().as_bytes()).unwrap();
    }
    // Not this game's, or not a state.
    fs::write(folder.join("Tetris 2.state"), b"x").unwrap();
    fs::write(folder.join("Gambatte/Tetris.state1.png"), b"x").unwrap();
    let mut all = written.to_vec();
    all.push(flat.clone());
    all.sort();
    assert_eq!(
        retroarch_states(&folder, Path::new("/roms/Game Boy/Tetris.gb")),
        all
    );
    let key = h('e');
    let run = RetroArchRun {
        executable: exe.clone(),
        arguments: vec!["-L".into(), core.clone().into(), "/roms/Tetris.gb".into()],
        content: PathBuf::from("/roms/Game Boy/Tetris.gb"),
        game_key: Some(key.clone()),
        made_with_cheats: false,
        launched_unix_seconds: launched,
    };
    // Written in two folders during the run: not all this run's, none kept.
    assert!(record_retroarch_run(&records, &run, &folder, now_s()).is_err());
    assert!(!records.exists());
    // The flat one predates the launch; one is dated in the future.
    set_mtime(&flat, launched - 10);
    let future = folder.join("Gambatte/Tetris.state7");
    fs::write(&future, b"future").unwrap();
    set_mtime(&future, now_s() + 3600);
    assert_eq!(
        record_retroarch_run(&records, &run, &folder, now_s()).unwrap(),
        2
    );
    let sha = state_sha256(&written[0]).unwrap();
    let record = record_for_snapshot_sha(&records, &sha);
    assert_eq!(record.game_key.as_deref(), Some(key.as_str()));
    assert!(!record.made_with_cheats);
    assert_eq!(record.origin.core_path.as_deref(), Some(core.as_path()));
    assert_eq!(
        record.origin.core_library_name.as_deref(),
        Some("gambatte_libretro")
    );
    assert!(record_for_sha(&records, &state_sha256(&flat).unwrap()).is_none());
    assert!(record_for_sha(&records, &state_sha256(&future).unwrap()).is_none());
    // How EmuWiz last started the game is kept too.
    assert_eq!(last_launch(&records, &key).unwrap().origin, record.origin);
    // No core named: nothing recorded.
    let mut coreless = run.clone();
    coreless.arguments = vec!["/roms/Tetris.gb".into()];
    assert!(record_retroarch_run(&dir.path().join("other"), &coreless, &folder, now_s()).is_err());
    assert!(!dir.path().join("other").exists());
    // RetroArch reached through a link re-pointed during the run, to a build
    // installed earlier: the link itself changed, so nothing is recorded.
    let older = dir.path().join("retroarch-older");
    fs::copy(&exe, &older).unwrap();
    let linked = dir.path().join("retroarch-link");
    std::os::unix::fs::symlink(&exe, &linked).unwrap();
    let mut through_link = run.clone();
    through_link.executable = linked.clone();
    through_link.launched_unix_seconds = seconds(SystemTime::now()) + 1;
    std::thread::sleep(Duration::from_millis(1100));
    fs::remove_file(&linked).unwrap();
    std::os::unix::fs::symlink(&older, &linked).unwrap();
    assert!(
        record_retroarch_run(
            &dir.path().join("fourth"),
            &through_link,
            &folder,
            now_s() + 1
        )
        .unwrap_err()
        .contains("changed during the run")
    );
    assert!(!dir.path().join("fourth").exists());
    // RetroArch replaced during the run: its hash at the end proves nothing
    // about the launch, so nothing is recorded.
    fs::write(&exe, b"retroarch build 2").unwrap();
    assert!(
        record_retroarch_run(&dir.path().join("third"), &run, &folder, now_s())
            .unwrap_err()
            .contains("changed during the run")
    );
    assert!(!dir.path().join("third").exists());
}

fn record_for_snapshot_sha(root: &Path, sha: &str) -> StateOriginRecord {
    record_for_sha(root, sha).expect("recorded")
}

#[test]
fn only_a_state_emuwiz_saw_written_for_a_game_is_tied_to_it() {
    use crate::persistent_state_inventory::{
        PersistentStateInventory, PersistentStateRoot, PersistentStateType,
        inventory_persistent_state,
    };
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let folder = dir.path().join("states");
    fs::create_dir_all(&folder).unwrap();
    let seen = folder.join("Tetris.state1");
    let unseen = folder.join("Tetris.state2");
    fs::write(&seen, b"seen").unwrap();
    fs::write(&unseen, b"unseen").unwrap();
    let key = h('e');
    record_after_run(
        &records,
        std::slice::from_ref(&seen),
        &origin,
        Some(&key),
        false,
        seconds(SystemTime::now()) - 60,
        now_s(),
    )
    .unwrap();
    let mut inventory: PersistentStateInventory =
        inventory_persistent_state(&[PersistentStateRoot::configured(
            StateEmulator::RetroArch,
            &folder,
            Some(PersistentStateType::SaveState),
        )]);
    attach_recorded_games(&records, &mut inventory);
    let identity = |path: &Path| {
        inventory
            .records
            .iter()
            .find(|r| r.path == path)
            .map(|r| r.game_identity.clone())
            .unwrap()
    };
    let tied = identity(&seen);
    assert_eq!(tied.len(), 1);
    assert_eq!(tied[0].value.as_deref(), Some(key.as_str()));
    // Review of #780: named and timed like the game's state is a candidate.
    // It never reads as verified, so it never joins a game as its own and
    // its key never reaches a backup.
    assert_eq!(
        tied[0].status,
        crate::game_identity::IdentityStatus::Candidate
    );
    let listed = inventory.records.iter().find(|r| r.path == seen).unwrap();
    assert_eq!(run_candidate_key(listed), Some(key.as_str()));
    assert!(!crate::save_state_compatibility::same_game(&tied, &tied));
    assert!(
        identity(&unseen).is_empty(),
        "a file name is never evidence"
    );
}

fn sha256_hex_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(bytes))
}

fn sha1_hex_of(bytes: &[u8]) -> String {
    use sha1::{Digest, Sha1};
    hex(&Sha1::digest(bytes))
}

fn retroarch_inventory(
    folder: &Path,
) -> crate::persistent_state_inventory::PersistentStateInventory {
    use crate::persistent_state_inventory::{
        PersistentStateRoot, PersistentStateType, inventory_persistent_state,
    };
    inventory_persistent_state(&[PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        folder,
        Some(PersistentStateType::SaveState),
    )])
}

/// A run of `content` with key `key`, launched now, plus its build and core.
fn zelda_run(dir: &Path, content: &Path, key: &str) -> RetroArchRun {
    let exe = dir.join("retroarch");
    let core = dir.join("gambatte_libretro.so");
    fs::write(&exe, b"retroarch build 1").unwrap();
    fs::write(&core, b"core build 1").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    let launched = seconds(SystemTime::now());
    // A file's time comes from the kernel's coarse clock, which can lag
    // SystemTime by a tick: a state written in the same instant as the
    // launch second began could be stamped just before it and not count as
    // written during the run (GitLab, once). A real state is saved seconds
    // after launch; wait until the next second has begun, as it has then.
    while seconds(SystemTime::now()) <= launched {
        std::thread::sleep(Duration::from_millis(50));
    }
    RetroArchRun {
        executable: exe,
        arguments: vec!["-L".into(), core.into(), content.as_os_str().to_owned()],
        content: content.to_path_buf(),
        game_key: Some(key.to_uppercase()),
        made_with_cheats: false,
        launched_unix_seconds: launched,
    }
}

fn wait_until_free(busy: &std::sync::atomic::AtomicBool) {
    for _ in 0..200 {
        if !busy.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("the SHA-1 read never finished");
}

/// ORACLE decision B, reordered by review (B1): a run's last launch and
/// state records are written without reading the game; the SHA-1 of the
/// same bytes whose SHA-256 is the key is added afterwards, and then reaches
/// the game's older states too, so a game known only by its SHA-1 lists
/// them after one Play.
#[test]
fn a_run_is_recorded_first_and_its_sha1_reaches_old_and_new_states_afterwards() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let rom = dir.path().join("Zelda.gb");
    let bytes = b"zelda rom bytes";
    fs::write(&rom, bytes).unwrap();
    let (key, sha1) = (sha256_hex_of(bytes), sha1_hex_of(bytes));
    let folder = dir.path().join("states");
    fs::create_dir_all(&folder).unwrap();
    // A state an earlier version recorded: the key only.
    let older = folder.join("Zelda.state1");
    fs::write(&older, b"older state").unwrap();
    record_after_run(
        &records,
        std::slice::from_ref(&older),
        &installed(dir.path()),
        Some(&key),
        false,
        seconds(SystemTime::now()) - 60,
        now_s(),
    )
    .unwrap();
    let run = zelda_run(dir.path(), &rom, &key);
    let newer = folder.join("Zelda.state2");
    fs::write(&newer, b"newer state").unwrap();
    assert_eq!(
        record_retroarch_run(&records, &run, &folder, now_s()).unwrap(),
        1
    );
    assert_eq!(
        last_launch(&records, &key).unwrap().game_sha1,
        None,
        "recording reads no game"
    );
    assert!(link_game_sha1_in_background(records.clone(), &run, &BUSY));
    wait_until_free(&BUSY);
    assert_eq!(
        last_launch(&records, &key).unwrap().game_sha1.as_deref(),
        Some(sha1.as_str())
    );
    let mut inventory = retroarch_inventory(&folder);
    attach_recorded_games(&records, &mut inventory);
    for state in [&older, &newer] {
        let listed = inventory.records.iter().find(|r| &r.path == state).unwrap();
        assert_eq!(run_candidate_key(listed), Some(key.as_str()));
        assert_eq!(
            run_candidate_sha1(listed).as_deref(),
            Some(sha1.as_str()),
            "{}",
            state.display()
        );
    }
}

/// Review of B (B1): a game file that cannot be read, or whose read never
/// returns (a hung network drive), still leaves the run's records, and a
/// hung read never holds up the recording of a later run.
#[test]
fn records_exist_when_the_game_cannot_be_read_or_its_read_never_returns() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let folder = dir.path().join("states");
    fs::create_dir_all(&folder).unwrap();
    let key = h('e');

    // Unreadable: the file is gone when the run ends.
    let gone = dir.path().join("Gone.gb");
    let run = zelda_run(dir.path(), &gone, &key);
    fs::write(folder.join("Gone.state1"), b"state").unwrap();
    assert_eq!(
        record_retroarch_run(&records, &run, &folder, now_s()).unwrap(),
        1
    );
    assert!(last_launch(&records, &key).is_some());
    assert!(link_game_sha1_in_background(records.clone(), &run, &BUSY));
    wait_until_free(&BUSY);
    assert_eq!(last_launch(&records, &key).unwrap().game_sha1, None);

    // Never returns: opening a FIFO with no writer blocks, like a hung drive.
    let hung = dir.path().join("Hung.gb");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&hung)
            .status()
            .unwrap()
            .success()
    );
    let hung_key = h('f');
    let run = zelda_run(dir.path(), &hung, &hung_key);
    fs::write(folder.join("Hung.state1"), b"hung state").unwrap();
    assert_eq!(
        record_retroarch_run(&records, &run, &folder, now_s()).unwrap(),
        1
    );
    assert!(last_launch(&records, &hung_key).is_some());
    assert!(link_game_sha1_in_background(records.clone(), &run, &BUSY));
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        BUSY.load(std::sync::atomic::Ordering::SeqCst),
        "the read is stuck"
    );

    // A later run is recorded at once; its SHA-1 read is skipped, not queued.
    let local = dir.path().join("Local.gb");
    fs::write(&local, b"local").unwrap();
    let local_key = sha256_hex_of(b"local");
    let later = zelda_run(dir.path(), &local, &local_key);
    fs::write(folder.join("Local.state1"), b"local state").unwrap();
    assert_eq!(
        record_retroarch_run(&records, &later, &folder, now_s()).unwrap(),
        1
    );
    assert!(last_launch(&records, &local_key).is_some());
    assert!(!link_game_sha1_in_background(
        records.clone(),
        &later,
        &BUSY
    ));

    // Release the stuck read: it ends with no SHA-1 (a FIFO is no file).
    drop(fs::OpenOptions::new().write(true).open(&hung).unwrap());
    wait_until_free(&BUSY);
    assert_eq!(last_launch(&records, &hung_key).unwrap().game_sha1, None);
}

/// Review of B (F1, F4): a later run that reads no SHA-1 (from a ZIP, whose
/// key is its ROM's) keeps the one an earlier run read for the same key, and
/// a different SHA-1 never replaces it.
#[test]
fn a_later_run_without_a_sha1_keeps_the_known_one_and_a_zip_gives_none() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let rom_bytes = b"zelda rom bytes";
    let key = sha256_hex_of(rom_bytes);
    let sha1 = sha1_hex_of(rom_bytes);
    record_last_launch(&records, &key, &origin, now_s()).unwrap();
    link_game_sha1(&records, &key, &sha1).unwrap();

    // The same game played from a ZIP: the file's SHA-256 is not the key.
    let zip = dir.path().join("Zelda.zip");
    fs::write(&zip, b"PK\x03\x04 zip around the rom").unwrap();
    let run = zelda_run(dir.path(), &zip, &key);
    assert_eq!(game_sha1_of(&zip, &key, run.launched_unix_seconds), None);
    let folder = dir.path().join("states");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("Zelda.state1"), b"zip state").unwrap();
    assert_eq!(
        record_retroarch_run(&records, &run, &folder, now_s()).unwrap(),
        1
    );
    assert_eq!(
        last_launch(&records, &key).unwrap().game_sha1.as_deref(),
        Some(sha1.as_str())
    );

    link_game_sha1(&records, &key, &"9".repeat(40)).unwrap();
    assert_eq!(
        last_launch(&records, &key).unwrap().game_sha1.as_deref(),
        Some(sha1.as_str()),
        "a known SHA-1 is never replaced"
    );
    assert!(link_game_sha1(&records, &key, "not a sha1").is_err());
}

/// A file that changed during the run, or one larger than a loose ROM can
/// be, is never read for a SHA-1.
#[test]
fn a_changed_game_file_gives_no_sha1() {
    let dir = tempfile::tempdir().unwrap();
    let rom = dir.path().join("Zelda.gb");
    fs::write(&rom, b"zelda").unwrap();
    let key = sha256_hex_of(b"zelda");
    std::thread::sleep(Duration::from_millis(1100));
    let launched = seconds(SystemTime::now());
    assert_eq!(
        game_sha1_of(&rom, &key, launched),
        Some(sha1_hex_of(b"zelda"))
    );
    assert_eq!(game_sha1_of(&rom, "not a key", launched), None);
    fs::write(&rom, b"zelda").unwrap();
    assert_eq!(
        game_sha1_of(&rom, &key, launched),
        None,
        "rewritten during the run"
    );
    assert_eq!(
        game_sha1_of(&dir.path().join("missing.gb"), &key, launched),
        None
    );
}

/// dev.10.4 (8874c8e7) and dev.10.5 (f858b014) define the last launch the
/// same way, with no `deny_unknown_fields`: they read what this version
/// writes, and this version reads theirs.
#[test]
fn a_last_launch_with_a_sha1_stays_readable_by_dev_10_4_and_10_5_and_theirs_here() {
    #[derive(serde::Deserialize)]
    #[allow(dead_code)]
    struct Dev104Launch {
        format_version: u32,
        game_key: String,
        ended_unix_seconds: u64,
        origin: StateOrigin,
    }
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let key = h('e');
    record_last_launch(&records, &key, &origin, now_s()).unwrap();
    link_game_sha1(&records, &key, &"a".repeat(40)).unwrap();
    let written = fs::read(launch_path(&records, &key).unwrap()).unwrap();
    assert!(String::from_utf8_lossy(&written).contains("game_sha1"));
    let old: Dev104Launch = serde_json::from_slice(&written).unwrap();
    assert_eq!(old.game_key, key);

    // A launch in the old shape (no SHA-1) loads here, and a run keeps it so.
    let mut theirs: serde_json::Value = serde_json::from_slice(&written).unwrap();
    theirs.as_object_mut().unwrap().remove("game_sha1");
    fs::write(
        launch_path(&records, &key).unwrap(),
        serde_json::to_vec(&theirs).unwrap(),
    )
    .unwrap();
    assert_eq!(last_launch(&records, &key).unwrap().game_sha1, None);
    record_last_launch(&records, &key, &origin, now_s()).unwrap();
    assert_eq!(last_launch(&records, &key).unwrap().game_sha1, None);
}

/// Review of B (M1): a kept value that is not a valid SHA-1 (cut off, say)
/// counts as none, so a later read can still add the right one.
#[test]
fn a_kept_value_that_is_not_a_sha1_counts_as_none() {
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let key = h('e');
    record_last_launch(&records, &key, &origin, now_s()).unwrap();
    let path = launch_path(&records, &key).unwrap();
    let mut damaged: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    damaged["game_sha1"] = serde_json::Value::String("a1b2c3".into());
    fs::write(&path, serde_json::to_vec(&damaged).unwrap()).unwrap();
    record_last_launch(&records, &key, &origin, now_s()).unwrap();
    assert_eq!(last_launch(&records, &key).unwrap().game_sha1, None);

    fs::write(&path, serde_json::to_vec(&damaged).unwrap()).unwrap();
    link_game_sha1(&records, &key, &"a".repeat(40)).unwrap();
    assert_eq!(
        last_launch(&records, &key).unwrap().game_sha1,
        Some("a".repeat(40))
    );
}

/// Review of B (M3): once a valid SHA-1 is kept for the key, a later run
/// reads nothing of the game. The second run's file would give a different
/// SHA-1 if it were read; it is not, and the kept one stays.
#[test]
fn a_known_sha1_means_the_game_is_not_read_again() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let folder = dir.path().join("states");
    fs::create_dir_all(&folder).unwrap();
    let rom = dir.path().join("Zelda.gb");
    fs::write(&rom, b"zelda rom bytes").unwrap();
    let key = sha256_hex_of(b"zelda rom bytes");
    let run = zelda_run(dir.path(), &rom, &key);
    fs::write(folder.join("Zelda.state1"), b"state").unwrap();
    record_retroarch_run(&records, &run, &folder, now_s()).unwrap();
    assert!(link_game_sha1_in_background(records.clone(), &run, &BUSY));
    wait_until_free(&BUSY);
    let known = last_launch(&records, &key).unwrap().game_sha1.unwrap();

    // A second run: the path is now a FIFO, so any read would hang.
    fs::remove_file(&rom).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&rom)
            .status()
            .unwrap()
            .success()
    );
    let again = zelda_run(dir.path(), &rom, &key);
    record_retroarch_run(&records, &again, &folder, now_s()).unwrap();
    assert!(
        !link_game_sha1_in_background(records.clone(), &again, &BUSY),
        "no read is started"
    );
    assert!(!BUSY.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(last_launch(&records, &key).unwrap().game_sha1, Some(known));
}

/// Review of B (M5): the read slot is released when its thread ends without
/// linking (here the records folder is unusable), so a later game's SHA-1
/// is still read. The release is a drop guard, so an unwinding panic in the
/// thread releases it the same way.
#[test]
fn the_read_slot_is_released_when_its_thread_ends() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    // A records root that is a file: linking fails inside the thread.
    let records = dir.path().join("records");
    fs::write(&records, b"not a folder").unwrap();
    let rom = dir.path().join("Zelda.gb");
    fs::write(&rom, b"zelda").unwrap();
    let run = zelda_run(dir.path(), &rom, &sha256_hex_of(b"zelda"));
    assert!(link_game_sha1_in_background(records.clone(), &run, &BUSY));
    wait_until_free(&BUSY);
    assert!(link_game_sha1_in_background(records, &run, &BUSY));
    wait_until_free(&BUSY);
}

/// Follow-up to B: a drive without file locks (some network drives) still
/// records a run, with the thread lock only; any other lock error stays an
/// error.
#[test]
fn a_drive_without_file_locks_still_records_and_other_lock_errors_fail() {
    use std::io::{Error, ErrorKind};
    assert!(lock_or_carry_on(Ok(())).unwrap());
    for unsupported in [
        Error::from(ErrorKind::Unsupported),
        Error::from_raw_os_error(libc::ENOLCK),
        Error::from_raw_os_error(libc::EOPNOTSUPP),
        Error::from_raw_os_error(libc::ENOSYS),
    ] {
        assert!(!lock_or_carry_on(Err(unsupported)).unwrap());
    }
    for real in [
        Error::from(ErrorKind::PermissionDenied),
        Error::from_raw_os_error(libc::EIO),
    ] {
        assert!(lock_or_carry_on(Err(real)).is_err());
    }
}

/// Review of B (M5): a read thread that panics still frees the read slot,
/// so the next game's SHA-1 is read and linked.
#[test]
fn a_panicking_read_frees_the_slot_for_the_next_game() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let origin = installed(dir.path());
    let panicking = dir.path().join(PANIC_IN_READ);
    fs::write(&panicking, b"panics").unwrap();
    let key = sha256_hex_of(b"panics");
    record_last_launch(&records, &key, &origin, now_s()).unwrap();
    let run = zelda_run(dir.path(), &panicking, &key);
    assert!(link_game_sha1_in_background(records.clone(), &run, &BUSY));
    wait_until_free(&BUSY);
    assert_eq!(last_launch(&records, &key).unwrap().game_sha1, None);

    let rom = dir.path().join("Zelda.gb");
    fs::write(&rom, b"zelda").unwrap();
    let next_key = sha256_hex_of(b"zelda");
    record_last_launch(&records, &next_key, &origin, now_s()).unwrap();
    let next = zelda_run(dir.path(), &rom, &next_key);
    assert!(link_game_sha1_in_background(records.clone(), &next, &BUSY));
    wait_until_free(&BUSY);
    assert_eq!(
        last_launch(&records, &next_key).unwrap().game_sha1,
        Some(sha1_hex_of(b"zelda"))
    );
}

/// Review of B (M5): the recorder writes a run's records before the game is
/// read (a read that never returns still leaves them), and starts no read
/// when nothing could be recorded.
#[test]
fn the_recorder_writes_records_before_reading_and_reads_nothing_after_a_failure() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let records = dir.path().join("records");
    let folder = dir.path().join("states");
    fs::create_dir_all(&folder).unwrap();

    // Nothing recorded (the run names no core): no read is started.
    let rom = dir.path().join("Zelda.gb");
    fs::write(&rom, b"zelda").unwrap();
    let key = sha256_hex_of(b"zelda");
    let mut broken = zelda_run(dir.path(), &rom, &key);
    broken.arguments.clear();
    assert!(record_then_link(&records, &broken, &folder, now_s(), &BUSY).is_err());
    assert!(!BUSY.load(std::sync::atomic::Ordering::SeqCst));
    assert!(last_launch(&records, &key).is_none());

    // The game's read never returns: the records are there all the same.
    let hung = dir.path().join("Hung.gb");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&hung)
            .status()
            .unwrap()
            .success()
    );
    let hung_key = h('f');
    let run = zelda_run(dir.path(), &hung, &hung_key);
    fs::write(folder.join("Hung.state1"), b"state").unwrap();
    assert_eq!(
        record_then_link(&records, &run, &folder, now_s(), &BUSY).unwrap(),
        (1, true)
    );
    assert!(last_launch(&records, &hung_key).is_some());
    assert!(
        record_for_sha(
            &records,
            &state_sha256(&folder.join("Hung.state1")).unwrap()
        )
        .is_some()
    );
    drop(fs::OpenOptions::new().write(true).open(&hung).unwrap());
    wait_until_free(&BUSY);
}
