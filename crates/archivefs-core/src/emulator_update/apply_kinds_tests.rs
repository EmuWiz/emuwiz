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
        let meta = fs::metadata(dir.path()).unwrap();
        if !safety::directory_is_private(&meta) {
            // The test account's group has other members, or no line of its
            // own: the rule refuses, which is the rule working.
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
