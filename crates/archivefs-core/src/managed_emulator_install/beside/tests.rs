use super::*;
use crate::emulator_download::{
    EmulatorDownloadCancellation, EmulatorHttpResponse, EmulatorTransferContext,
    ReleaseSelectionPolicy, sha256_hex,
};
use crate::save_snapshots::emulator_backup::list_emulator_backups;

fn program() -> Vec<u8> {
    let mut bytes = vec![7u8; crate::emulator_download::MIN_APPIMAGE_BYTES + 16];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes
}

struct Feed(Vec<u8>);
impl EmulatorDownloadTransport for Feed {
    fn get(
        &self,
        _url: &str,
        _max: u64,
        destination: &mut dyn Write,
        context: EmulatorTransferContext<'_>,
    ) -> Result<EmulatorHttpResponse, crate::emulator_download::DownloadError> {
        if context
            .cancellation
            .is_some_and(EmulatorDownloadCancellation::is_cancelled)
        {
            return Err(crate::emulator_download::DownloadError::Cancelled);
        }
        destination.write_all(&self.0).unwrap();
        Ok(EmulatorHttpResponse {
            status: 200,
            content_length: Some(self.0.len() as u64),
            location: None,
            bytes_received: self.0.len() as u64,
        })
    }
}

fn plan_for(emulator: &str, bytes: &[u8]) -> EmulatorDownloadPlan {
    let mut plan = plan(bytes);
    // The official addresses of THAT emulator (the allowlist is not touched).
    let spec = emulator_download_spec(emulator).unwrap();
    let asset = format!(
        "{}0.99.0-appimage-x64.appimage",
        spec.asset_prefix.unwrap_or("")
    );
    plan.emulator_id = emulator.into();
    plan.display_name = spec.display_name.into();
    plan.official_project = spec.official_project.into();
    plan.project_url = spec.project_url.into();
    plan.asset_url = format!("{}/releases/download/0.99.0/{asset}", spec.project_url);
    plan.asset_name = asset;
    plan
}

fn plan(bytes: &[u8]) -> EmulatorDownloadPlan {
    let spec = emulator_download_spec("mgba").unwrap();
    EmulatorDownloadPlan {
        asset_size: None,
        emulator_id: "mgba".into(),
        display_name: "mGBA".into(),
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "mGBA".into(),
        project_url: spec.project_url.into(),
        release_tag: "0.99.0".into(),
        release_name: None,
        asset_name: "mGBA-0.99.0-appimage-x64.appimage".into(),
        asset_url: "https://github.com/mgba-emu/mgba/releases/download/0.99.0/mGBA-0.99.0-appimage-x64.appimage".into(),
        expected_sha256: Some(sha256_hex(bytes)),
        upstream_digest: None,
        destination_path: PathBuf::new(),
        selection_policy: ReleaseSelectionPolicy::default(),
        replaces_existing_managed: false,
    }
}

fn data_root() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("data");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    (dir, root)
}

fn installs(root: &Path) -> PathBuf {
    root.join("emulators/mgba/installs")
}

/// The player's own managed copy that must never change.
fn existing_copy(root: &Path) -> (PathBuf, Vec<u8>) {
    let owned = root.join("emulators/mgba");
    let old = owned.join("installs/install-old");
    fs::create_dir_all(&old).unwrap();
    fs::set_permissions(root.join("emulators"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&owned, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(owned.join("installs"), fs::Permissions::from_mode(0o700)).unwrap();
    let bytes = b"the players own program".to_vec();
    fs::write(old.join("mgba.AppImage"), &bytes).unwrap();
    std::os::unix::fs::symlink("installs/install-old", owned.join("current")).unwrap();
    (old.join("mgba.AppImage"), bytes)
}

fn left_over(root: &Path) -> Vec<String> {
    fs::read_dir(installs(root))
        .map(|r| {
            r.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default()
}

fn stop_after(state: Option<BesideState>) {
    STOP_AFTER.with(|c| c.set(state));
}

/// The installer without the offer check (what these tests are about).
fn install_beside(
    data_root: &Path,
    plan: &EmulatorDownloadPlan,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
    version: Option<String>,
) -> Result<ManagedInstallManifest, ManagedInstallError> {
    install_beside_unchecked(
        data_root,
        plan,
        transport,
        options,
        version,
        BesideProfile::Shared,
    )
}

fn install(root: &Path, bytes: &[u8]) -> Result<ManagedInstallManifest, ManagedInstallError> {
    install_beside(
        root,
        &plan(bytes),
        &Feed(bytes.to_vec()),
        &EmulatorDownloadOptions::default(),
        None,
    )
}

#[test]
fn a_second_copy_is_installed_beside_and_everything_else_stays_byte_for_byte() {
    let (_d, root) = data_root();
    let (old_exe, old_bytes) = existing_copy(&root);
    let bytes = program();
    let manifest = install(&root, &bytes).unwrap();
    assert!(manifest.executable_path.is_file());
    assert_eq!(
        executable_hash(&manifest.executable_path).unwrap().1,
        sha256_hex(&bytes)
    );
    assert!(manifest_path(&manifest.install_root).is_file());
    assert_eq!(manifest.previous_managed_install, None);
    // The player's copy and what starts are untouched.
    assert_eq!(fs::read(&old_exe).unwrap(), old_bytes);
    assert_eq!(
        fs::read_link(root.join("emulators/mgba/current")).unwrap(),
        PathBuf::from("installs/install-old")
    );
    assert!(
        left_over(&root)
            .iter()
            .all(|n| n.starts_with(JOURNAL_PREFIX)),
        "{:?}",
        left_over(&root)
    );
    let journal = load(&journal_path(&installs(&root), &manifest.install_id.0)).unwrap();
    assert_eq!(journal.state, BesideState::Registered);
    // A release without a published checksum is refused before anything is made.
    let mut unsigned = plan(&bytes);
    unsigned.expected_sha256 = None;
    let before = left_over(&root);
    assert!(
        install_beside(
            &root,
            &unsigned,
            &Feed(bytes.clone()),
            &EmulatorDownloadOptions::default(),
            None
        )
        .is_err()
    );
    assert_eq!(left_over(&root), before);
}

#[test]
fn cancelling_or_a_wrong_download_leaves_nothing_behind() {
    let (_d, root) = data_root();
    existing_copy(&root);
    let bytes = program();
    let cancel = EmulatorDownloadCancellation::default();
    cancel.cancel();
    let options = EmulatorDownloadOptions {
        cancellation: Some(cancel),
        ..Default::default()
    };
    assert!(install_beside(&root, &plan(&bytes), &Feed(bytes.clone()), &options, None).is_err());
    assert!(left_over(&root).is_empty(), "{:?}", left_over(&root));
    // The feed gives other bytes than the published checksum names.
    let mut other = program();
    other[100] = 1;
    assert!(
        install_beside(
            &root,
            &plan(&bytes),
            &Feed(other),
            &EmulatorDownloadOptions::default(),
            None
        )
        .is_err()
    );
    assert!(left_over(&root).is_empty(), "{:?}", left_over(&root));
    let folders: Vec<_> = fs::read_dir(installs(&root))
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(folders.len(), 1, "only the player's own copy is there");
}

#[test]
fn a_crash_at_each_step_is_finished_or_rolled_back_at_the_next_start() {
    for (state, finished) in [
        (BesideState::Planned, false),
        (BesideState::Staged, false),
        (BesideState::Published, true),
    ] {
        let (_d, root) = data_root();
        existing_copy(&root);
        let bytes = program();
        stop_after(Some(state));
        let result = install(&root, &bytes);
        stop_after(None);
        assert!(result.is_err(), "{state:?}");
        let report = recover_beside(&root);
        assert_eq!(report.len(), 1, "{state:?}: {report:?}");
        if finished {
            assert_eq!(report[0].1, BesideRecovery::Finished, "{state:?}");
            let copies: Vec<_> = fs::read_dir(installs(&root))
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| {
                    e.file_name().to_string_lossy().starts_with("install-")
                        && e.file_name() != "install-old"
                })
                .collect();
            assert_eq!(copies.len(), 1);
            assert!(copies[0].path().join("manifest.json").is_file());
        } else {
            assert_eq!(report[0].1, BesideRecovery::RolledBack, "{state:?}");
            assert!(
                left_over(&root).is_empty(),
                "{state:?}: {:?}",
                left_over(&root)
            );
        }
        // Nothing is left to do the next time.
        assert!(
            recover_beside(&root).is_empty()
                || recover_beside(&root)
                    .iter()
                    .all(|r| r.1 != BesideRecovery::RolledBack)
        );
        assert_eq!(
            fs::read_link(root.join("emulators/mgba/current")).unwrap(),
            PathBuf::from("installs/install-old")
        );
    }
}

#[test]
fn a_crash_right_after_the_rename_is_finished_not_thrown_away() {
    let (_d, root) = data_root();
    existing_copy(&root);
    let bytes = program();
    let manifest = install(&root, &bytes).unwrap();
    // As if the process died after the rename but before it saved "Published".
    let path = journal_path(&installs(&root), &manifest.install_id.0);
    let mut journal = load(&path).unwrap();
    journal.state = BesideState::Staged;
    save(&installs(&root), &journal).unwrap();
    fs::remove_file(manifest_path(&manifest.install_root)).unwrap();
    let report = recover_beside(&root);
    assert_eq!(report[0].1, BesideRecovery::Finished);
    assert!(manifest_path(&manifest.install_root).is_file());
    assert_eq!(
        executable_hash(&manifest.executable_path).unwrap().1,
        sha256_hex(&bytes)
    );
}

#[test]
fn undo_removes_exactly_what_was_made_and_refuses_when_it_is_in_use_or_changed() {
    let (_d, root) = data_root();
    let (old_exe, old_bytes) = existing_copy(&root);
    let bytes = program();
    let manifest = install(&root, &bytes).unwrap();
    let id = manifest.install_id.0.clone();
    let never = |_: &Path| None;
    let idle = || false;
    // Chosen in any way: refused, named.
    let chosen = |p: &Path| {
        p.ends_with("mgba.AppImage")
            .then(|| "your chosen emulator".to_string())
    };
    let error = undo_beside(&root, "mgba", &id, &chosen, &idle)
        .unwrap_err()
        .to_string();
    assert!(error.contains("your chosen emulator"), "{error}");
    // Running: refused.
    assert!(undo_beside(&root, "mgba", &id, &never, &|| true).is_err());
    // The one that starts: refused.
    let current = root.join("emulators/mgba/current");
    fs::remove_file(&current).unwrap();
    std::os::unix::fs::symlink(format!("installs/{id}"), &current).unwrap();
    assert!(undo_beside(&root, "mgba", &id, &never, &idle).is_err());
    fs::remove_file(&current).unwrap();
    std::os::unix::fs::symlink("installs/install-old", &current).unwrap();
    // Changed program or an extra file: refused, nothing removed.
    fs::write(manifest.install_root.join("extra.txt"), b"x").unwrap();
    assert!(undo_beside(&root, "mgba", &id, &never, &idle).is_err());
    assert!(manifest.executable_path.is_file());
    fs::remove_file(manifest.install_root.join("extra.txt")).unwrap();
    let mut changed = bytes.clone();
    changed[200] = 9;
    fs::write(&manifest.executable_path, &changed).unwrap();
    assert!(undo_beside(&root, "mgba", &id, &never, &idle).is_err());
    fs::write(&manifest.executable_path, &bytes).unwrap();
    // The real thing.
    undo_beside(&root, "mgba", &id, &never, &idle).unwrap();
    assert!(!manifest.install_root.exists());
    assert!(left_over(&root).is_empty(), "{:?}", left_over(&root));
    assert_eq!(fs::read(&old_exe).unwrap(), old_bytes);
    assert_eq!(
        fs::read_link(&current).unwrap(),
        PathBuf::from("installs/install-old")
    );
}

/// A program somebody deleted: Undo still removes the rest, also while a
/// process of that name is seen, and never answers "it is running".
#[test]
fn a_copy_whose_program_was_deleted_can_still_be_undone() {
    let (_d, root) = data_root();
    let (old_exe, old_bytes) = existing_copy(&root);
    let never = |_: &Path| None;
    for whole_folder in [false, true] {
        let manifest = install(&root, &program()).unwrap();
        let id = manifest.install_id.0.clone();
        fs::remove_file(&manifest.executable_path).unwrap();
        if whole_folder {
            fs::remove_dir_all(&manifest.install_root).unwrap();
        } else {
            // Something of the player's is still never removed.
            fs::write(manifest.install_root.join("extra.txt"), b"x").unwrap();
            assert!(undo_beside(&root, "mgba", &id, &never, &|| true).is_err());
            fs::remove_file(manifest.install_root.join("extra.txt")).unwrap();
        }
        undo_beside(&root, "mgba", &id, &never, &|| true).unwrap();
        assert!(!manifest.install_root.exists());
        assert!(left_over(&root).is_empty(), "{:?}", left_over(&root));
        assert_eq!(fs::read(&old_exe).unwrap(), old_bytes);
    }
}

#[test]
fn a_folder_that_is_not_private_is_never_written_into() {
    let (_d, root) = data_root();
    existing_copy(&root);
    fs::set_permissions(installs(&root), fs::Permissions::from_mode(0o777)).unwrap();
    let bytes = program();
    assert!(install(&root, &bytes).is_err());
    assert!(left_over(&root).is_empty());
}

#[test]
fn the_folder_check_accepts_my_folders_and_refuses_shared_or_linked_ones() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let installs = root.join("emulators").join("installs");
    std::fs::create_dir_all(&installs).unwrap();
    let mode = |path: &std::path::Path, bits: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    };
    for path in [&root, &root.join("emulators"), &installs] {
        mode(path, 0o755);
    }
    super::check_tree(&root, &installs).unwrap();
    // Any folder on the way that anyone can write refuses the whole path.
    for path in [&root, &root.join("emulators"), &installs] {
        mode(path, 0o777);
        let error = super::check_tree(&root, &installs).unwrap_err().to_string();
        assert!(error.contains("not private"), "{error}");
        mode(path, 0o755);
    }
    // The same rule as an ordinary update for the person's own group.
    mode(&root, 0o775);
    let private = crate::emulator_update::directory_is_private(&root);
    assert_eq!(super::check_tree(&root, &installs).is_ok(), private);
    mode(&root, 0o755);
    // A link in the path is refused even when it leads to a folder of mine.
    let real = root.join("elsewhere");
    std::fs::rename(root.join("emulators"), &real).unwrap();
    std::os::unix::fs::symlink(&real, root.join("emulators")).unwrap();
    let error = super::check_tree(&root, &installs).unwrap_err().to_string();
    assert!(error.contains("not a real folder"), "{error}");
}

/// "Mine" is the account EmuWiz runs as, not whoever owns the data folder.
#[test]
fn a_data_folder_of_another_account_is_refused() {
    let usr = std::path::Path::new("/usr");
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        println!("SKIPPED: running as root, which owns /usr");
        return;
    }
    let error = super::check_tree(usr, usr).unwrap_err().to_string();
    assert!(error.contains("not private"), "{error}");
}

#[test]
fn the_page_lists_finished_copies_and_where_their_program_is() {
    let (_d, root) = data_root();
    existing_copy(&root);
    assert!(registered_beside(&root).is_empty());
    let manifest = install(&root, &program()).unwrap();
    let listed = registered_beside(&root);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].install_id, manifest.install_id.0);
    assert_eq!(beside_program(&root, &listed[0]), manifest.executable_path);
    // An interrupted one is not a finished copy: it is not listed.
    stop_after(Some(BesideState::Staged));
    let _ = install(&root, &program());
    stop_after(None);
    assert_eq!(registered_beside(&root).len(), 1);
}

#[test]
fn a_record_that_names_another_place_is_never_believed_or_acted_on() {
    let (_d, root) = data_root();
    let manifest = install(&root, &program()).unwrap();
    let id = manifest.install_id.0.clone();
    // Something outside the copy that a bad record would point at.
    let outside = root.join("emulators/mgba/outside.txt");
    fs::write(&outside, b"mine").unwrap();
    let path = journal_path(&installs(&root), &id);
    let good = fs::read_to_string(&path).unwrap();
    for (from, to) in [
        (
            "\"binary_name\": \"mgba.AppImage\"",
            "\"binary_name\": \"../../outside.txt\"",
        ),
        (
            "\"binary_name\": \"mgba.AppImage\"",
            "\"binary_name\": \"other-name\"",
        ),
        ("\"emulator_id\": \"mgba\"", "\"emulator_id\": \"../x\""),
    ] {
        assert!(good.contains(from), "{from}");
        fs::write(&path, good.replace(from, to)).unwrap();
        assert!(load(&path).is_err(), "{to}");
        assert!(registered_beside(&root).is_empty(), "{to}");
        assert!(undo_beside(&root, "mgba", &id, &|_| None, &|| false).is_err());
        let _ = recover_beside(&root);
        assert_eq!(fs::read(&outside).unwrap(), b"mine", "{to}");
    }
    fs::write(&path, good).unwrap();
    assert!(manifest.executable_path.is_file());
}

#[test]
fn a_refused_undo_leaves_the_copy_an_ordinary_finished_one() {
    let (_d, root) = data_root();
    let manifest = install(&root, &program()).unwrap();
    let id = manifest.install_id.0.clone();
    fs::write(manifest.install_root.join("mine.txt"), b"x").unwrap();
    assert!(undo_beside(&root, "mgba", &id, &|_| None, &|| false).is_err());
    let journal = load(&journal_path(&installs(&root), &id)).unwrap();
    assert_eq!(journal.state, BesideState::Registered);
    assert_eq!(registered_beside(&root).len(), 1);
    assert!(
        recover_beside(&root)
            .iter()
            .all(|(_, r)| !matches!(r, BesideRecovery::NeedsAttention(_)))
    );
    fs::remove_file(manifest.install_root.join("mine.txt")).unwrap();
    undo_beside(&root, "mgba", &id, &|_| None, &|| false).unwrap();
}

#[test]
fn a_separate_copy_gets_its_own_folder_outside_the_copy_and_undo_keeps_it() {
    let (_d, root) = data_root();
    let bytes = program();
    let manifest = install_beside_unchecked(
        &root,
        &plan(&bytes),
        &Feed(bytes.clone()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Separate,
    )
    .unwrap();
    let id = manifest.install_id.0.clone();
    let own = profile_dir(&root, "mgba", &id);
    assert!(own.join(".config").is_dir() && own.join(".local/share").is_dir());
    assert!(!own.starts_with(&manifest.install_root));
    let journal = registered_beside(&root).pop().unwrap();
    assert_eq!(journal.profile, BesideProfile::Separate);
    // Something the copy saved there stays when the copy is undone.
    fs::write(own.join(".local/share/save.dat"), b"progress").unwrap();
    undo_beside(&root, "mgba", &id, &|_| None, &|| false).unwrap();
    assert!(!manifest.install_root.exists());
    assert_eq!(
        fs::read(own.join(".local/share/save.dat")).unwrap(),
        b"progress"
    );
}

#[test]
fn a_shared_copy_makes_no_folder_of_its_own_and_an_old_record_reads_as_shared() {
    let (_d, root) = data_root();
    let manifest = install(&root, &program()).unwrap();
    assert!(!profile_dir(&root, "mgba", &manifest.install_id.0).exists());
    assert_eq!(registered_beside(&root)[0].profile, BesideProfile::Shared);
    // A record written before the kind existed has no such field.
    let path = journal_path(&installs(&root), &manifest.install_id.0);
    let text = fs::read_to_string(&path).unwrap();
    let old: String = text
        .lines()
        .filter(|l| !l.contains("\"profile\""))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, old).unwrap();
    assert_eq!(load(&path).unwrap().profile, BesideProfile::Shared);
}

#[test]
fn the_offer_is_one_answer_and_the_installer_obeys_it() {
    // A separate profile is offered for the measured emulators only; every
    // other answer says why, in words.
    assert!(beside_offer("ppsspp", BesideProfile::Separate).is_ok());
    // Cemu is measured too, but Play refuses its official download: no offer.
    let why = beside_offer("cemu", BesideProfile::Separate).unwrap_err();
    assert!(
        why.contains("cannot start games with the official"),
        "{why}"
    );
    // PCSX2 and RPCS3 are measured but EmuWiz's own tools cannot tell two
    // versions apart yet: their own reason, and no other emulator gets it.
    for id in ["pcsx2", "rpcs3"] {
        let why = beside_offer(id, BesideProfile::Separate).unwrap_err();
        assert!(
            why.contains("cannot yet tell two versions apart"),
            "{id}: {why}"
        );
    }
    assert!(
        !beside_offer("mgba", BesideProfile::Separate)
            .unwrap_err()
            .contains("cannot yet tell two versions apart")
    );
    for (id, kind) in [
        ("mgba", BesideProfile::Shared),
        ("duckstation", BesideProfile::Separate),
        ("mgba", BesideProfile::Separate),
    ] {
        let why = beside_offer(id, kind).unwrap_err();
        assert!(why.len() > 30 && !why.contains("SEPARATE_"), "{id}: {why}");
    }
    assert!(
        beside_offer("duckstation", BesideProfile::Separate)
            .unwrap_err()
            .contains("does not download DuckStation itself")
    );
    assert!(beside_offer("nonsense", BesideProfile::Shared).is_err());
    // The installer refuses what the offer refuses, before anything is made.
    let (_d, root) = data_root();
    let bytes = program();
    let before = left_over(&root);
    let refused = install_beside_with(
        &root,
        &plan(&bytes),
        &Feed(bytes.clone()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Shared,
    );
    assert!(matches!(refused, Err(ManagedInstallError::Unsupported(_))));
    assert_eq!(left_over(&root), before);
}

#[test]
fn choosing_a_copy_keeps_the_earlier_choice_and_undo_goes_back_to_it() {
    use crate::emulator_install_choice::{Choice, get, set_in_memory_for_test};
    let (_d, root) = data_root();
    let (old_exe, _) = existing_copy(&root);
    set_in_memory_for_test(
        "mgba",
        Some(Choice::Path {
            path: old_exe.clone(),
        }),
    );
    let manifest = install(&root, &program()).unwrap();
    let id = manifest.install_id.0.clone();
    // Installing changes no choice.
    assert_eq!(
        get("mgba"),
        Some(Choice::Path {
            path: old_exe.clone()
        })
    );
    let journal = registered_beside(&root).pop().unwrap();
    assert_eq!(
        undo_preview(&journal, &root),
        format!("Play keeps using what it uses now. {SHARED_UNDO_NOTE}")
    );
    choose_beside(&root, "mgba", &id).unwrap();
    assert_eq!(
        get("mgba"),
        Some(Choice::Path {
            path: manifest.executable_path.clone()
        })
    );
    let journal = registered_beside(&root).pop().unwrap();
    assert_eq!(
        journal.earlier_choice,
        Some(Choice::Path {
            path: old_exe.clone()
        })
    );
    let said = undo_preview(&journal, &root);
    assert!(
        said.contains("goes back to") && said.contains("mgba"),
        "{said}"
    );
    // Undo, then the choice goes back; nothing automatic.
    undo_beside(&root, "mgba", &id, &|_| None, &|| false).unwrap();
    assert_eq!(get("mgba"), Some(Choice::Path { path: old_exe }));
}

#[test]
fn when_the_earlier_choice_is_away_undo_keeps_it_and_says_so() {
    use crate::emulator_install_choice::{Choice, get, set_in_memory_for_test};
    let (_d, root) = data_root();
    let (old_exe, _) = existing_copy(&root);
    set_in_memory_for_test(
        "mgba",
        Some(Choice::Path {
            path: old_exe.clone(),
        }),
    );
    let manifest = install(&root, &program()).unwrap();
    let id = manifest.install_id.0.clone();
    choose_beside(&root, "mgba", &id).unwrap();
    let journal = registered_beside(&root).pop().unwrap();
    fs::remove_file(&old_exe).unwrap();
    assert!(
        undo_preview(&journal, &root).contains("which can't be found now. Your choice is kept")
    );
    undo_beside(&root, "mgba", &id, &|_| None, &|| false).unwrap();
    assert_eq!(
        crate::emulator_install_choice::old_layer_choice("mgba"),
        Some(Choice::Path { path: old_exe }),
        "kept as it was: a choice is never cleared because its program is away"
    );
    assert_ne!(get("mgba"), None);
}

#[test]
fn nothing_chosen_before_is_said_apart_and_an_interrupted_undo_still_restores_the_choice() {
    use crate::emulator_install_choice::{Choice, get, set_in_memory_for_test};
    let (_d, root) = data_root();
    let (old_exe, _) = existing_copy(&root);
    // Nothing was chosen before: Play works as it did, said so.
    let manifest = install(&root, &program()).unwrap();
    let id = manifest.install_id.0.clone();
    choose_beside(&root, "mgba", &id).unwrap();
    let journal = registered_beside(&root).pop().unwrap();
    assert!(journal.choice_recorded && journal.earlier_choice.is_none());
    let said = undo_preview(&journal, &root);
    assert!(said.contains("works again as it did before"), "{said}");
    undo_beside(&root, "mgba", &id, &|_| None, &|| false).unwrap();
    assert_eq!(get("mgba"), None);
    // A choice made before, and an Undo cut off after it started: the next
    // start finishes it AND puts the choice back.
    set_in_memory_for_test(
        "mgba",
        Some(Choice::Path {
            path: old_exe.clone(),
        }),
    );
    let manifest = install(&root, &program()).unwrap();
    let id = manifest.install_id.0.clone();
    choose_beside(&root, "mgba", &id).unwrap();
    let path = journal_path(&installs(&root), &id);
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("\"Registered\""));
    fs::write(&path, text.replace("\"Registered\"", "\"Removing\"")).unwrap();
    let report = recover_beside(&root);
    assert!(
        report
            .iter()
            .any(|(_, r)| *r == BesideRecovery::UndoFinished),
        "{report:?}"
    );
    assert!(!manifest.install_root.exists());
    assert_eq!(get("mgba"), Some(Choice::Path { path: old_exe }));
}

#[test]
fn the_shared_question_is_yes_only_for_a_chosen_copy_with_its_own_settings() {
    use crate::emulator_install_choice::{Choice, set_in_memory_for_test, set_unreadable_for_test};
    let (_d, root) = data_root();
    let (old_exe, _) = existing_copy(&root);
    let bytes = program();
    // Nobody installed a copy: silent no, whatever the choices say.
    assert!(!separate_copy_chosen_in(&root, "mgba"));
    // A shared copy never stops a feature (it uses the ordinary folder).
    let shared = install(&root, &bytes).unwrap();
    set_in_memory_for_test(
        "mgba",
        Some(Choice::Path {
            path: shared.executable_path.clone(),
        }),
    );
    assert!(!separate_copy_chosen_in(&root, "mgba"));
    // A separate copy: yes while it is the one Play uses, no after going back.
    let own = install_beside_unchecked(
        &root,
        &plan(&bytes),
        &Feed(bytes.clone()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Separate,
    )
    .unwrap();
    assert!(!separate_copy_chosen_in(&root, "mgba"));
    set_in_memory_for_test(
        "mgba",
        Some(Choice::Path {
            path: own.executable_path.clone(),
        }),
    );
    assert!(separate_copy_chosen_in(&root, "mgba"));
    assert!(separate_copy_chosen_in(&root, "MGBA"));
    set_in_memory_for_test("mgba", Some(Choice::Path { path: old_exe }));
    assert!(!separate_copy_chosen_in(&root, "mgba"));
    // Choices that cannot be read: with such a copy present, fail closed.
    set_unreadable_for_test(Some(root.join("kept-copy")));
    assert!(separate_copy_chosen_in(&root, "mgba"));
    set_unreadable_for_test(None);
}

#[test]
fn a_separate_copy_starts_in_its_own_folder_only_and_never_falls_back() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, root) = data_root();
    let bytes = program();
    let (other, _) = existing_copy(&root);
    // Any other program: nothing is added to its environment.
    assert!(
        separate_start_environment_in(&root, &other)
            .unwrap()
            .is_empty()
    );
    let own = install_beside_unchecked(
        &root,
        &plan(&bytes),
        &Feed(bytes.clone()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Separate,
    )
    .unwrap();
    let dir = profile_dir(&root, "mgba", &own.install_id.0);
    let env = separate_start_environment_in(&root, &own.executable_path).unwrap();
    let get = |k: &str| {
        env.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| PathBuf::from(v))
    };
    assert_eq!(get("HOME"), Some(dir.clone()));
    assert_eq!(get("XDG_CONFIG_HOME"), Some(dir.join(".config")));
    assert_eq!(get("XDG_DATA_HOME"), Some(dir.join(".local/share")));
    assert_eq!(get("XDG_CACHE_HOME"), Some(dir.join(".cache")));
    assert_eq!(get("XDG_STATE_HOME"), Some(dir.join(".local/state")));
    // Unsafe (writable by others): no start.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(separate_start_environment_in(&root, &own.executable_path).is_err());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    // Missing: no start, and it does not fall back to anything else.
    fs::remove_dir_all(dir.join(".config")).unwrap();
    assert!(separate_start_environment_in(&root, &own.executable_path).is_err());
}

#[test]
fn an_unknown_emulator_is_decided_by_the_folder_a_write_lands_in() {
    use crate::emulator_install_choice::{Choice, set_in_memory_for_test};
    let (_d, root) = data_root();
    let bytes = program();
    let own = install_beside_unchecked(
        &root,
        &plan_for("ppsspp", &bytes),
        &Feed(bytes.clone()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Separate,
    )
    .unwrap();
    let ordinary = Path::new("/home/p/.config/ppsspp/saves/a.sav");
    let elsewhere = Path::new("/home/p/Documents/a.sav");
    // Not chosen: never refuses.
    assert!(!separate_copy_chosen_among(
        &["ppsspp"],
        None,
        ordinary,
        Some(&root)
    ));
    set_in_memory_for_test(
        "ppsspp",
        Some(Choice::Path {
            path: own.executable_path.clone(),
        }),
    );
    // Chosen: the name in any case, a longer label, or (unknown) the folder.
    assert!(separate_copy_chosen_among(
        &["ppsspp"],
        Some("PPSSPP"),
        elsewhere,
        Some(&root)
    ));
    assert!(separate_copy_chosen_among(
        &["ppsspp"],
        Some("PpssppGraphic"),
        elsewhere,
        Some(&root)
    ));
    assert!(separate_copy_chosen_among(
        &["ppsspp"],
        None,
        ordinary,
        Some(&root)
    ));
    assert!(!separate_copy_chosen_among(
        &["ppsspp"],
        None,
        elsewhere,
        Some(&root)
    ));
    assert!(!separate_copy_chosen_among(
        &["ppsspp"],
        Some("retroarch"),
        ordinary,
        Some(&root)
    ));
    // Asked through the real list: mGBA is not a measured emulator, so even
    // with its folder named it is never treated as a separate copy.
    assert!(!separate_copy_chosen_for(Some("mgba"), ordinary));
    assert!(!separate_copy_chosen_for(
        Some("mgba"),
        Path::new("/home/p/.config/mgba/a.sav")
    ));
}

/// The emulators that can be offered a separate profile are the ones
/// measured to keep everything inside the copy's own folder (first start,
/// second start, nothing outside): PPSSPP and Cemu, in
/// 2026-12-25 `APOLLO-measure.md` of the side-by-side ledger. Changing it
/// means a new measurement first.
#[test]
fn the_list_of_measured_emulators_is_pinned_to_its_measurement() {
    assert_eq!(SEPARATE_MEASURED, ["ppsspp", "cemu"]);
}

fn separate_copy(root: &Path, bytes: &[u8]) -> ManagedInstallManifest {
    install_beside_unchecked(
        root,
        &plan(bytes),
        &Feed(bytes.to_vec()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Separate,
    )
    .unwrap()
}

#[test]
fn a_separate_choice_lives_in_its_own_layer_and_undo_puts_back_the_right_one() {
    use crate::emulator_install_choice::{
        Choice, old_layer_choice, separate_choice, set_in_memory_for_test,
    };
    let (_d, root) = data_root();
    let (old_exe, _) = existing_copy(&root);
    let bytes = program();
    set_in_memory_for_test(
        "mgba",
        Some(Choice::Path {
            path: old_exe.clone(),
        }),
    );
    let own = |m: &ManagedInstallManifest| Choice::Path {
        path: m.executable_path.clone(),
    };

    // Choosing a separate copy: the old layer is untouched, the new layer holds it.
    let t1 = separate_copy(&root, &bytes);
    choose_beside(&root, "mgba", &t1.install_id.0).unwrap();
    assert_eq!(
        old_layer_choice("mgba"),
        Some(Choice::Path {
            path: old_exe.clone()
        })
    );
    assert_eq!(separate_choice("mgba"), Some(own(&t1)));

    // An earlier choice that was itself separate goes back to the new layer.
    let t2 = separate_copy(&root, &bytes);
    choose_beside(&root, "mgba", &t2.install_id.0).unwrap();
    assert_eq!(separate_choice("mgba"), Some(own(&t2)));
    undo_beside(&root, "mgba", &t2.install_id.0, &|_| None, &|| false).unwrap();
    assert_eq!(separate_choice("mgba"), Some(own(&t1)));
    assert_eq!(
        old_layer_choice("mgba"),
        Some(Choice::Path {
            path: old_exe.clone()
        })
    );

    // Undo of the separate copy: its entry goes, the old layer is as it was.
    undo_beside(&root, "mgba", &t1.install_id.0, &|_| None, &|| false).unwrap();
    assert_eq!(separate_choice("mgba"), None);
    assert_eq!(
        old_layer_choice("mgba"),
        Some(Choice::Path {
            path: old_exe.clone()
        })
    );

    // An ordinary copy chosen in the old layer, then a separate one over it
    // (hidden): undoing the hidden ordinary copy corrects the OLD layer, so
    // dev.10.6 never points at a removed program, and the separate choice stays.
    let shared = install(&root, &bytes).unwrap();
    choose_beside(&root, "mgba", &shared.install_id.0).unwrap();
    assert_eq!(old_layer_choice("mgba"), Some(own(&shared)));
    let t3 = separate_copy(&root, &bytes);
    choose_beside(&root, "mgba", &t3.install_id.0).unwrap();
    assert_eq!(old_layer_choice("mgba"), Some(own(&shared)));
    undo_beside(&root, "mgba", &shared.install_id.0, &|_| None, &|| false).unwrap();
    assert_eq!(
        old_layer_choice("mgba"),
        Some(Choice::Path { path: old_exe })
    );
    assert_eq!(separate_choice("mgba"), Some(own(&t3)));
}

fn shared_copy(root: &Path, emulator: &str, bytes: &[u8]) -> ManagedInstallManifest {
    install_beside_unchecked(
        root,
        &plan_for(emulator, bytes),
        &Feed(bytes.to_vec()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Shared,
    )
    .unwrap()
}

#[test]
fn a_shared_copy_without_a_recorded_backup_is_refused_by_the_one_start() {
    let (_d, root) = data_root();
    let bytes = program();
    let own = shared_copy(&root, "ppsspp", &bytes);
    // Play's start: refused with the sentence; the person's own version is
    // another program and is not asked.
    assert_eq!(
        separate_start_environment_with(&root, &own.executable_path, true).unwrap_err(),
        SHARED_NO_BACKUP_SENTENCE
    );
    assert!(separate_start_environment_with(&root, Path::new("/usr/bin/other"), true).is_ok());
    // "Open this version once" has the same entry.
    // (While that kind is not ready it says so instead.)
    let refused = open_beside_once(&root, "ppsspp", &own.install_id.0).err();
    assert_eq!(refused.as_deref(), Some(SHARED_NOT_READY_START_SENTENCE));
    // Once the backup is recorded the start no longer refuses.
    let installs = install_base(&managed_install_root(&root, "ppsspp").unwrap());
    let path = journal_path(&installs, &own.install_id.0);
    let mut journal = load(&path).unwrap();
    journal.shared_backup_id = Some("b1".into());
    save(&installs, &journal).unwrap();
    assert!(
        separate_start_environment_with(&root, &own.executable_path, true)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_backup_of_a_shared_copy_is_made_once_recorded_and_changes_nothing_of_the_players() {
    use crate::save_snapshots::EmulatorUseStatus;
    let (_d, root) = data_root();
    let bytes = program();
    let own = shared_copy(&root, "ppsspp", &bytes);
    let tmp = tempfile::tempdir().unwrap();
    let profile = fs::canonicalize(tmp.path()).unwrap().join("ppsspp");
    let system = profile.join("PSP/SYSTEM");
    fs::create_dir_all(&system).unwrap();
    fs::write(system.join("ppsspp.ini"), "[General]\nFoo = 1\n").unwrap();
    let saves = profile.join("PSP/SAVEDATA/G1");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("DATA.BIN"), b"progress").unwrap();
    let storage = fs::canonicalize(tmp.path()).unwrap().join("backups");
    fs::create_dir(&storage).unwrap();
    // The offer says yes for a known layout and says what is and is not taken.
    assert!(beside_offer_at("ppsspp", BesideProfile::Shared, Some(&profile)).is_ok());
    assert!(
        shared_summary_in("ppsspp", &profile)
            .unwrap()
            .not_taken
            .starts_with("Not taken")
    );
    // Cancel before it starts: nothing is made or recorded.
    let cancelled = back_up_shared_copy(
        &root,
        "ppsspp",
        &own.install_id.0,
        &profile,
        &storage,
        EmulatorUseStatus::NotDetected,
        &|| true,
    );
    assert!(cancelled.unwrap_err().starts_with("Cancelled"));
    assert!(list_emulator_backups(&storage).is_empty());
    // An open emulator: refused in words, nothing recorded.
    let open = back_up_shared_copy(
        &root,
        "ppsspp",
        &own.install_id.0,
        &profile,
        &storage,
        EmulatorUseStatus::Running,
        &|| false,
    );
    assert!(open.unwrap_err().contains("open"));
    assert!(shared_backup_of(&registered_beside(&root)[0]).is_none());
    // Made once, recorded, and the same id comes back the second time.
    let first = back_up_shared_copy(
        &root,
        "ppsspp",
        &own.install_id.0,
        &profile,
        &storage,
        EmulatorUseStatus::NotDetected,
        &|| false,
    )
    .unwrap();
    let second = back_up_shared_copy(
        &root,
        "ppsspp",
        &own.install_id.0,
        &profile,
        &storage,
        EmulatorUseStatus::NotDetected,
        &|| false,
    )
    .unwrap();
    assert_eq!(first, second);
    assert_eq!(list_emulator_backups(&storage).len(), 1);
    assert_eq!(
        shared_backup_of(&registered_beside(&root)[0]),
        Some(first.as_str())
    );
    assert_eq!(fs::read(saves.join("DATA.BIN")).unwrap(), b"progress");
    // Now the copy may start.
    assert!(
        separate_start_environment_with(&root, &own.executable_path, true)
            .unwrap()
            .is_empty()
    );
    // Undo says it leaves the settings and saves alone.
    assert!(undo_preview(&registered_beside(&root)[0], &root).contains("left as they are"));
}

#[test]
fn a_damaged_record_or_an_unsafe_folder_means_no_start_never_the_ordinary_folder() {
    let (_d, root) = data_root();
    let bytes = program();
    let own = separate_copy(&root, &bytes);
    let installs = installs(&root);
    let record = journal_path(&installs, &own.install_id.0);
    // Healthy: the copy's own folder is used.
    assert!(
        !separate_start_environment_with(&root, &own.executable_path, true)
            .unwrap()
            .is_empty()
    );
    // Damaged record: no start (not "an ordinary program").
    let good = fs::read(&record).unwrap();
    fs::write(&record, b"{ not json").unwrap();
    let why = separate_start_environment_with(&root, &own.executable_path, true).unwrap_err();
    assert!(why.contains("cannot be started"), "{why}");
    fs::write(&record, &good).unwrap();
    // Unsafe folder (others may write there): no start.
    fs::set_permissions(&installs, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(separate_start_environment_with(&root, &own.executable_path, true).is_err());
    fs::set_permissions(&installs, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(separate_start_environment_with(&root, &own.executable_path, true).is_ok());
    // A program that is not under a copy's folder is not asked.
    assert!(separate_start_environment_with(&root, Path::new("/usr/bin/other"), true).is_ok());
}

#[test]
fn shared_is_offered_only_when_the_version_play_uses_keeps_the_ordinary_folder() {
    use crate::emulator_install_choice::Choice;
    let home = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(home.path()).unwrap();
    // Ordinary: nothing special, or a plain program.
    assert!(shared_version_check_in("ppsspp", &home, None).is_ok());
    let plain = home.join("bin/ppsspp");
    fs::create_dir_all(plain.parent().unwrap()).unwrap();
    fs::write(&plain, b"x").unwrap();
    let chose = |path: &Path| Choice::Path {
        path: path.to_path_buf(),
    };
    assert!(shared_version_check_in("ppsspp", &home, Some(&chose(&plain))).is_ok());
    // A Flatpak chosen: refused, saying why and what to do instead.
    let why = shared_version_check_in(
        "ppsspp",
        &home,
        Some(&Choice::Flatpak {
            app_id: "org.ppsspp.PPSSPP".into(),
        }),
    )
    .unwrap_err();
    assert!(why.contains("Flatpak") && why.contains("separate settings and saves"));
    // Portable beside the program: refused.
    fs::create_dir(home.join("bin/ppsspp.config")).unwrap();
    assert!(shared_version_check_in("ppsspp", &home, Some(&chose(&plain))).is_err());
    // Nothing chosen and a Flatpak of it installed: unclear, refused.
    let other = tempfile::tempdir().unwrap();
    let other = fs::canonicalize(other.path()).unwrap();
    fs::create_dir_all(other.join(".var/app/org.ppsspp.PPSSPP")).unwrap();
    let why = shared_version_check_in("ppsspp", &other, None).unwrap_err();
    assert!(why.contains("cannot tell which"));
}

#[test]
fn shared_judges_the_program_behind_a_path_and_the_old_layer_not_a_chosen_separate_copy() {
    use crate::emulator_install_choice::{Choice, set_in_memory_for_test};
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let home = dir.join("home");
    fs::create_dir_all(home.join(".config")).unwrap();
    let chose = |p: &Path| Choice::Path {
        path: p.to_path_buf(),
    };
    // A program lying directly in the home folder is ordinary even though
    // ~/.config exists there.
    let plain = home.join("PPSSPP.AppImage");
    fs::write(&plain, b"x").unwrap();
    assert!(shared_version_check_in("ppsspp", &home, Some(&chose(&plain))).is_ok());
    // An AppImage's portable folders are named after the file.
    fs::create_dir(home.join("PPSSPP.AppImage.config")).unwrap();
    assert!(shared_version_check_in("ppsspp", &home, Some(&chose(&plain))).is_err());
    // A launcher script that starts a Flatpak is a Flatpak.
    let script = dir.join("launch");
    fs::write(
        &script,
        "#!/bin/sh\nexec flatpak run org.ppsspp.PPSSPP \"$@\"\n",
    )
    .unwrap();
    let why = shared_version_check_in("ppsspp", &home, Some(&chose(&script))).unwrap_err();
    assert!(why.contains("Flatpak"));
    // ... and one that starts another program is judged by that program.
    let other = dir.join("launch2");
    fs::write(
        &other,
        format!("#!/bin/sh\nexec {} \"$@\"\n", plain.display()),
    )
    .unwrap();
    assert!(shared_version_check_in("ppsspp", &home, Some(&chose(&other))).is_err());
    // Flatpak's own exports link.
    let exported = dir.join("flatpak/exports/bin/org.ppsspp.PPSSPP");
    fs::create_dir_all(exported.parent().unwrap()).unwrap();
    fs::write(&exported, b"x").unwrap();
    assert!(shared_version_check_in("ppsspp", &home, Some(&chose(&exported))).is_err());
    // With a separate copy chosen, the version whose settings would be shared
    // is the one of the OLD layer: a plain program there is ordinary, and the
    // separate copy itself never makes it "portable" or "unclear".
    let (_d, root) = data_root();
    let own = separate_copy(&root, &program());
    set_in_memory_for_test("mgba", Some(chose(&plain)));
    choose_beside(&root, "mgba", &own.install_id.0).unwrap();
    assert_eq!(
        crate::emulator_install_choice::old_layer_choice("mgba"),
        Some(chose(&plain))
    );
}

#[test]
fn a_lost_record_of_a_separate_copy_means_no_start() {
    let (_d, root) = data_root();
    let own = separate_copy(&root, &program());
    let installs = installs(&root);
    let record = journal_path(&installs, &own.install_id.0);
    // The record is gone but the copy's own folder exists: it IS a separate
    // copy; no start into the ordinary folder.
    fs::remove_file(&record).unwrap();
    let why = separate_start_environment_in(&root, &own.executable_path).unwrap_err();
    assert!(why.contains("cannot be started"), "{why}");
    // An ordinary program with no record and no folder of its own starts.
    let ordinary = installs.join("plain-install/prog");
    fs::create_dir_all(ordinary.parent().unwrap()).unwrap();
    fs::write(&ordinary, b"x").unwrap();
    assert!(separate_start_environment_in(&root, &ordinary).is_ok());
    // Any other error than "not there" (here: the record is a folder) is no start.
    let odd = journal_path(&installs, "plain-install");
    fs::create_dir(&odd).unwrap();
    // A folder is "there": it cannot be read as a record.
    assert!(separate_start_environment_in(&root, &ordinary).is_err());
}

#[test]
fn the_refused_start_says_which_version_and_what_to_do() {
    let (_d, root) = data_root();
    let own = separate_copy(&root, &program());
    let record = journal_path(&installs(&root), &own.install_id.0);
    // Readable but not finished: name and version number.
    let mut journal = load(&record).unwrap();
    journal.state = BesideState::Planned;
    save(&installs(&root), &journal).unwrap();
    let why = separate_start_environment_in(&root, &own.executable_path).unwrap_err();
    assert!(
        why.contains("mGBA") && why.contains(&journal.version),
        "{why}"
    );
    assert!(
        why.contains("Nothing was started") && why.contains("Choose another version to play"),
        "{why}"
    );
    // Unreadable: the emulator's name and the copy's id.
    fs::write(&record, b"{ not json").unwrap();
    let why = separate_start_environment_in(&root, &own.executable_path).unwrap_err();
    assert!(
        why.contains("mGBA") && why.contains(&own.install_id.0),
        "{why}"
    );
}

#[test]
fn a_portable_cemu_is_refused_for_shared_and_a_marker_beside_a_separate_copy_stops_its_start() {
    use crate::emulator_install_choice::Choice;
    let tmp = tempfile::tempdir().unwrap();
    let dir = fs::canonicalize(tmp.path()).unwrap();
    let home = dir.join("home");
    fs::create_dir_all(&home).unwrap();
    // The real case: an AppImage with a folder named "portable" beside it.
    let cemu = dir.join("cemu/Cemu.AppImage");
    fs::create_dir_all(cemu.parent().unwrap().join("portable")).unwrap();
    fs::write(&cemu, b"x").unwrap();
    let why = shared_version_check_in("cemu", &home, Some(&Choice::Path { path: cemu.clone() }))
        .unwrap_err();
    assert!(why.contains("beside the program"), "{why}");
    // The wording is only true where separate is offered.
    let why = shared_version_check_in(
        "rpcs3",
        &home,
        Some(&Choice::Flatpak { app_id: "x".into() }),
    )
    .unwrap_err();
    assert!(
        why.contains("cannot install a second version of it yet"),
        "{why}"
    );
    // Nothing EmuWiz installs creates a marker, and one found stops the start.
    let (_d, root) = data_root();
    let own = separate_copy(&root, &program());
    let folder = own.executable_path.parent().unwrap().to_path_buf();
    let names: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert!(names.iter().all(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        !n.starts_with("portable") && !n.ends_with(".home") && !n.ends_with(".config")
    }));
    fs::create_dir(folder.join("portable")).unwrap();
    assert!(separate_start_environment_in(&root, &own.executable_path).is_err());
}

#[test]
fn shared_is_offered_for_no_emulator_while_it_is_not_ready() {
    for spec in crate::emulator_download::EMULATOR_DOWNLOAD_CATALOGUE {
        let why = beside_offer(spec.id, BesideProfile::Shared).expect_err(spec.id);
        assert!(!why.is_empty(), "{}", spec.id);
    }
    let why = beside_offer("ppsspp", BesideProfile::Shared).unwrap_err();
    assert!(why.contains("is not available yet"), "{why}");
}

#[test]
fn a_separate_copy_that_was_last_started_is_never_in_plays_list_without_a_choice() {
    use crate::emulator_install_choice::{Choice, all, prefer_chosen, set_in_memory_for_test};
    use crate::launch::installation_known::KnownInstallRoots;
    use crate::launch::installation_support::discover_known_programs;
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let home = base.join("home");
    let user_data = home.join(".local/share");
    // The app's data folder lies where the finders look (under the user's data).
    let root = user_data.join("emuwiz-data");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let bytes = program();
    let own = install_beside_unchecked(
        &root,
        &plan_for("ppsspp", &bytes),
        &Feed(bytes.clone()),
        &EmulatorDownloadOptions::default(),
        None,
        BesideProfile::Separate,
    )
    .unwrap();
    // Noted as last started, and NO saved choice.
    set_in_memory_for_test("ppsspp", None);
    crate::emulator_last_started::note_started(
        "ppsspp",
        Choice::Path {
            path: own.executable_path.clone(),
        },
    );
    assert!(all().is_empty(), "the choices hold nothing");
    // The real list building: the finders, and the chosen programs added to it.
    let known = KnownInstallRoots {
        home: home.clone(),
        user_data,
        system_data: base.join("var"),
        path_dirs: Vec::new(),
    };
    let found = discover_known_programs(&known);
    assert!(
        found.iter().all(|a| !a.path.starts_with(&root)),
        "no finder looks into the copy's folder"
    );
    // Play's pick with that list (plus two ordinary programs, so that the
    // automatic pick is asked): never the copy.
    let mut items: Vec<PathBuf> = found.iter().map(|a| a.path.clone()).collect();
    items.push(base.join("ordinary-one"));
    items.push(base.join("ordinary-two"));
    let picked = prefer_chosen("ppsspp", items, |p| p.as_path());
    assert!(!picked.contains(&own.executable_path));
    assert!(picked.iter().all(|p| !p.starts_with(&root)));
}

#[test]
fn the_way_back_to_the_original_uses_the_ordinary_folders_for_cemu_and_ppsspp() {
    for id in ["cemu", "ppsspp"] {
        let (_d, root) = data_root();
        let bytes = program();
        let manifest = install_beside_unchecked(
            &root,
            &plan_for(id, &bytes),
            &Feed(bytes.clone()),
            &EmulatorDownloadOptions::default(),
            None,
            BesideProfile::Separate,
        )
        .unwrap();
        let original = Path::new("/usr/bin/the-original");
        // The second version chosen: its own folders.
        let own = separate_profile_roots_in(&root, id, &manifest.executable_path)
            .unwrap_or_else(|| panic!("{id}: no own folders for the second version"));
        assert!(own.0.starts_with(&root), "{id}");
        // The original chosen again: the ordinary folders (none of ours).
        assert_eq!(separate_profile_roots_in(&root, id, original), None, "{id}");
    }
}

#[test]
fn a_record_without_a_profile_is_not_started_while_shared_is_not_ready() {
    let (_d, root) = data_root();
    let own = separate_copy(&root, &program());
    let record = journal_path(&installs(&root), &own.install_id.0);
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    value.as_object_mut().unwrap().remove("profile");
    fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
    assert_eq!(load(&record).unwrap().profile, BesideProfile::Shared);
    assert_eq!(
        separate_start_environment_in(&root, &own.executable_path).unwrap_err(),
        SHARED_NOT_READY_START_SENTENCE
    );
}

#[test]
fn without_a_data_folder_a_program_in_a_copys_folder_is_never_started_on_the_ordinary_one() {
    assert!(looks_like_a_copy_beside(Path::new(
        "/h/.local/share/emuwiz/emulators/cemu/installs/id1/Cemu.AppImage"
    )));
    assert!(!looks_like_a_copy_beside(Path::new("/usr/bin/cemu")));
}

/// "Use this version" when the choices file cannot be written: the copy is
/// used until EmuWiz closes, and that is what the page is told.
#[test]
fn a_choice_that_could_not_be_written_is_never_reported_as_saved() {
    use crate::emulator_install_choice::{choices_cannot_be_saved_for_test, set};
    let _guard = crate::emulator_install_choice::test_guard();
    let (_d, root) = data_root();
    let own = separate_copy(&root, &program());
    choices_cannot_be_saved_for_test(true);
    let told = choose_beside(&root, "mgba", &own.install_id.0);
    choices_cannot_be_saved_for_test(false);
    assert_eq!(told.unwrap(), BesideChosen::OnlyThisRun);
    assert_eq!(
        choose_beside(&root, "mgba", &own.install_id.0).unwrap(),
        BesideChosen::Saved
    );
    set("mgba", None);
}

/// An interrupted Undo is finished on a worker while the page is open: what
/// the person presses meanwhile is never overwritten by it.
#[test]
fn a_press_made_while_an_undo_is_finished_wins_over_it() {
    use crate::emulator_install_choice::{
        Choice, old_layer_choice, replace_layers_if_unchanged, separate_choice, set,
        set_separate_checked,
    };
    let _guard = crate::emulator_install_choice::test_guard();
    let chose = |name: &str| Some(Choice::Path { path: name.into() });
    set("mgba", chose("/copy/beside"));
    let seen = (old_layer_choice("mgba"), separate_choice("mgba"));
    // The press comes between looking and putting back.
    set("mgba", chose("/my/press"));
    assert!(!replace_layers_if_unchanged(
        "mgba",
        &seen,
        (chose("/before"), None)
    ));
    assert_eq!(old_layer_choice("mgba"), chose("/my/press"));
    assert_eq!(separate_choice("mgba"), None, "not half of the earlier one");
    // The same when only the SEPARATE choice was pressed: neither goes back.
    let seen = (old_layer_choice("mgba"), separate_choice("mgba"));
    set_separate_checked("mgba", chose("/my/second")).unwrap();
    assert!(!replace_layers_if_unchanged(
        "mgba",
        &seen,
        (chose("/before"), chose("/own"))
    ));
    assert_eq!(old_layer_choice("mgba"), chose("/my/press"));
    assert_eq!(separate_choice("mgba"), chose("/my/second"));
    // Nothing pressed: both layers change in one step.
    let seen = (old_layer_choice("mgba"), separate_choice("mgba"));
    assert!(replace_layers_if_unchanged(
        "mgba",
        &seen,
        (chose("/before"), chose("/own"))
    ));
    assert_eq!(old_layer_choice("mgba"), chose("/before"));
    assert_eq!(separate_choice("mgba"), chose("/own"));
    let seen = (old_layer_choice("mgba"), separate_choice("mgba"));
    assert!(replace_layers_if_unchanged("mgba", &seen, (None, None)));
}
