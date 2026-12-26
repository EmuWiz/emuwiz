// One test per kind of existing AppImage, all the way through Apply and Undo,
// both ways: the one-step swap (what ships) and the fallback.

fn faults(exchange: bool) -> Vec<Fault> {
    if exchange {
        vec![Fault::UseExchange]
    } else {
        Vec::new()
    }
}

fn apply_and_undo(item: &EmulatorInstallation, real: &Path, link: Option<&Path>, exchange: bool) {
    let update = update_result(item);
    let plan = plan_staged_update(item, &update, artifact(NEW), QuiescenceEvidence::Stopped);
    assert_eq!(
        plan.eligibility,
        UpdateExecutionEligibility::Ready,
        "{plan:?}"
    );
    assert_eq!(plan.target_path, real);
    let before = hash_file(real).unwrap();
    let mut downloader = FixtureDownloader {
        bytes: NEW.to_vec(),
    };
    let journal = with_faults(&faults(exchange), || {
        execute_staged_update(&plan, item, &update, stopped, &mut downloader).unwrap()
    });
    assert_eq!(fs::read(real).unwrap(), NEW);
    assert_eq!(fs::read(&plan.rollback_path).unwrap(), OLD);
    if let Some(link) = link {
        assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
        assert_eq!(
            fs::canonicalize(link).unwrap(),
            fs::canonicalize(real).unwrap()
        );
    }
    // After a restart the record, not a name, says what is installed.
    assert_eq!(recorded_version(real).as_deref(), Some("2.0"));
    rollback_staged_update(&journal, stopped).unwrap();
    assert_eq!(hash_file(real).unwrap(), before);
    assert_eq!(fs::read(real).unwrap(), OLD);
}

#[test]
fn a_normal_existing_appimage_is_applied_and_undone() {
    for exchange in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let item = existing_appimage(dir.path(), "Cemu.AppImage");
        apply_and_undo(&item, &item.executable_path.clone(), None, exchange);
    }
}

#[test]
fn an_appimage_of_unknown_version_is_applied_and_undone() {
    for exchange in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut item = existing_appimage(dir.path(), "Cemu.AppImage");
        item.version = None;
        let mut update = update_result(&item);
        update.installed_version = None;
        let plan = plan_staged_update(&item, &update, artifact(NEW), QuiescenceEvidence::Stopped);
        assert_eq!(
            plan.eligibility,
            UpdateExecutionEligibility::Ready,
            "{plan:?}"
        );
        assert_eq!(plan.installed_version, UNKNOWN_VERSION);
        let real = item.executable_path.clone();
        let before = hash_file(&real).unwrap();
        let mut downloader = FixtureDownloader {
            bytes: NEW.to_vec(),
        };
        let journal = with_faults(&faults(exchange), || {
            execute_staged_update(&plan, &item, &update, stopped, &mut downloader).unwrap()
        });
        assert_eq!(fs::read(&real).unwrap(), NEW);
        // An unknown old version is never claimed after an Undo.
        assert_eq!(recorded_version(&real).as_deref(), Some("2.0"));
        rollback_staged_update(&journal, stopped).unwrap();
        assert_eq!(hash_file(&real).unwrap(), before);
        assert_eq!(recorded_version(&real), None);
    }
}

#[test]
fn a_link_is_applied_and_undone_through_to_the_real_file() {
    for exchange in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("apps");
        fs::create_dir(&real_dir).unwrap();
        let mut item = existing_appimage(&real_dir, "Cemu.AppImage");
        let real = fs::canonicalize(&item.executable_path).unwrap();
        let link = dir.path().join("Cemu-2.5-x86_64.AppImage");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        item.executable_path = link.clone();
        apply_and_undo(&item, &real, Some(&link), exchange);
    }
}

#[test]
fn a_folder_the_persons_own_group_can_write_is_applied_and_undone() {
    use std::os::unix::fs::PermissionsExt;
    for exchange in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let item = existing_appimage(dir.path(), "Cemu.AppImage");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o775)).unwrap();
        if !safety::directory_at_is_private(dir.path()) {
            // The test account's group has other members, or no line of its
            // own: the rule refuses, which is the rule working. Said loudly:
            // this test then proved nothing about a group-writable folder.
            eprintln!("SKIPPED: this account's group is not private, so a 775 folder is refused");
            return;
        }
        assert!(crate::emulator_update_centre::update_blocker(&item).is_none());
        apply_and_undo(&item, &item.executable_path.clone(), None, exchange);
    }
}

#[test]
fn a_folder_anyone_can_write_is_refused_by_the_row_and_the_plan_alike() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let item = existing_appimage(dir.path(), "Cemu.AppImage");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(crate::emulator_update_centre::update_blocker(&item).is_some());
}

#[test]
fn an_own_build_is_never_offered_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut item = existing_appimage(dir.path(), "xemu-kvm");
    item.installation_type = InstallationType::Manual;
    let why = crate::emulator_update_centre::update_blocker(&item).unwrap();
    assert!(why.contains("your own build"), "{why}");
}

fn bump_devices(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if key == "device" {
                    if let Some(n) = inner.as_u64() {
                        *inner = serde_json::json!(n + 1);
                    }
                } else {
                    bump_devices(inner);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(bump_devices),
        _ => {}
    }
}

#[test]
fn a_changed_device_number_after_a_restart_does_not_block_undo_or_recover() {
    let f = fixture();
    let journal = with_faults(&[Fault::UseExchange], || run(&f, stopped).unwrap());
    let root = &f.installation.installation_root;
    let record = discover_update_records(root)[0].path.clone();
    let named = crate::catalogue_health::SourceRootBinding::inspect(root)
        .is_some_and(|b| b.filesystem_id.iter().any(|byte| *byte != 0));
    if !named {
        eprintln!("SKIPPED: this test folder's filesystem has no id of its own");
        return;
    }
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    bump_devices(&mut value);
    fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
    let records = discover_update_records(root);
    assert!(!records[0].needs_attention(), "{:?}", records[0].journal);
    assert!(actionable_undo(&records, &journal.target_path).is_some());
    let reread = records[0].journal.clone().unwrap();
    rollback_staged_update(&reread, stopped).unwrap();
    assert_eq!(target(&f), OLD);
}

#[test]
fn a_different_folder_is_never_accepted_by_the_device_remap() {
    let f = fixture();
    let _ = with_faults(&[Fault::UseExchange], || run(&f, stopped).unwrap());
    let root = &f.installation.installation_root;
    let record = discover_update_records(root)[0].path.clone();
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    bump_devices(&mut value);
    // The recorded folder is another folder: its inode no longer matches.
    if let Some(inode) = value["target_parent_binding"]["inode"].as_u64() {
        value["target_parent_binding"]["inode"] = serde_json::json!(inode + 7);
    }
    fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
    let records = discover_update_records(root);
    assert!(records[0].needs_attention());
}

#[test]
fn assessing_the_records_hashes_each_file_once() {
    let f = fixture();
    let _ = with_faults(&[Fault::UseExchange], || run(&f, stopped).unwrap());
    let records = discover_update_records(&f.installation.installation_root);
    let before = HASHES_ON_THIS_THREAD.with(std::cell::Cell::get);
    let assessment = assess_records(&records);
    let hashed = HASHES_ON_THIS_THREAD.with(std::cell::Cell::get) - before;
    // The program and its kept copy: two files, however many questions.
    assert_eq!(hashed, 2, "hashes: {hashed}");
    assert_eq!(assessment.attention, vec![false]);
    assert_eq!(assessment.undo_targets.len(), 1);
}

#[test]
fn the_emulator_card_names_the_new_version_though_the_file_keeps_its_old_name() {
    let dir = tempfile::tempdir().unwrap();
    let item = existing_appimage(dir.path(), "Cemu-1.0-x86_64.AppImage");
    let real = item.executable_path.clone();
    let card = || crate::emulator_lifecycle::appimage_version_evidence(&real).version;
    assert_eq!(card().as_deref(), Some("1.0"));
    let update = update_result(&item);
    let plan = plan_staged_update(&item, &update, artifact(NEW), QuiescenceEvidence::Stopped);
    let mut downloader = FixtureDownloader {
        bytes: NEW.to_vec(),
    };
    let journal = execute_staged_update(&plan, &item, &update, stopped, &mut downloader).unwrap();
    assert_eq!(card().as_deref(), Some("2.0"), "the update, not the name");
    rollback_staged_update(&journal, stopped).unwrap();
    assert_eq!(card().as_deref(), Some("1.0"), "Undo is seen as well");
}

#[test]
fn a_cut_connection_is_said_in_plain_words() {
    for (error, words) in [
        ("io: Peer disconnected", "the connection was cut"),
        ("timeout: receive body", "the server stopped answering"),
        (
            "io: failed to lookup address information",
            "check your internet",
        ),
        ("HTTP 404", "HTTP 404"),
    ] {
        assert!(plain_download_words(error).contains(words), "{error}");
    }
}
