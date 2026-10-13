use super::*;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::process::Command;

const DRIVER: &str = "dat::rename_apply::ownership_registry::tests::privileged_driver";
fn private_json(path: &Path, value: &impl Serialize) -> File {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(&serde_json::to_vec(value).unwrap()).unwrap();
    file.sync_all().unwrap();
    File::open(path).unwrap()
}
fn fixture(name: &str) -> (PathBuf, Binding, File) {
    let root = PathBuf::from(std::env::var_os("EMUWIZ_OWNERSHIP_FIXTURES").unwrap()).join(name);
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(root.join("store")).unwrap();
    fs::set_permissions(root.join("store"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("source"), b"approved synthetic bytes").unwrap();
    let approval = Approval::provision(
        "a".repeat(32),
        "original transaction".into(),
        vec![ApprovedMove::observe(&root.join("source"), &root.join("destination")).unwrap()],
    )
    .unwrap();
    let binding = Registry::initialize(File::open(root.join("store")).unwrap(), [7; 32]).unwrap();
    private_json(&root.join("binding"), &binding);
    let file = private_json(&root.join("approval"), &approval);
    (root, binding, file)
}
fn reopen(root: &Path, binding: &Binding) -> io::Result<Registry> {
    Registry::open(File::open(root.join("store"))?, binding.clone())
}
fn child(root: &Path, role: &str) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", DRIVER, "--nocapture"])
        .env("EMUWIZ_OWNERSHIP_ROLE", role)
        .env("EMUWIZ_OWNERSHIP_CASE", root)
        .spawn()
        .unwrap()
}

#[test]
fn non_administrator_cannot_issue_ownership() {
    // A VALID synthetic approval context, so a refusal can only be the authority
    // check and not rejection of an empty or malformed approval.
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::write(&source, b"synthetic approved bytes").unwrap();
    let moved = ApprovedMove::observe(&source, &dir.path().join("destination")).unwrap();
    let valid = Approval {
        version: 1,
        registration: "a".repeat(32),
        original_transaction: "original transaction".into(),
        moves: vec![moved.clone()],
    };
    valid
        .validate()
        .expect("the synthetic context must itself be valid");
    if administrator().is_err() {
        let error = Approval::provision("a".repeat(32), "original transaction".into(), vec![moved])
            .unwrap_err();
        assert!(
            error.to_string().contains("trusted ownership requires"),
            "refused for the wrong reason: {error}"
        );
    }
}

#[test]
fn only_the_initial_user_namespace_map_is_host_authority() {
    assert!(initial_user_namespace("         0          0 4294967295\n"));
    assert!(initial_user_namespace("0 0 4294967295"));
    // `unshare -Ur` for uid 1000, a delegated range, partial range and malformed maps.
    for map in [
        "         0       1000          1\n",
        "         0     100000      65536\n",
        "         0          0          1\n",
        "         0          0 4294967295\n         0       1000          1\n",
        "         0          0 4294967295 extra\n",
        "         1          0 4294967295\n",
        "",
        "\n",
        "not a map",
    ] {
        assert!(!initial_user_namespace(map), "accepted {map:?}");
    }
}

#[test]
#[ignore = "explicit isolated administrator fixture process only"]
fn privileged_driver() {
    assert_eq!(unsafe { libc::geteuid() }, 0);
    let root = PathBuf::from(std::env::var_os("EMUWIZ_OWNERSHIP_CASE").unwrap());
    let binding = Binding::load(&File::open(root.join("binding")).unwrap()).unwrap();
    let mut registry = match reopen(&root, &binding) {
        Ok(registry) => registry,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => unsafe { libc::_exit(71) },
        Err(e) => panic!("{e}"),
    };
    let approval = File::open(root.join("approval")).unwrap();
    let role = std::env::var("EMUWIZ_OWNERSHIP_ROLE").unwrap();
    if let Some(cut) = role.strip_prefix("crash-") {
        let cut: u8 = cut.parse().unwrap();
        registry
            .register_inner(&approval, |stage| {
                if stage == cut {
                    unsafe { libc::_exit(70) }
                }
                Ok(())
            })
            .unwrap();
        panic!("crash boundary not reached");
    }
    if role == "register" {
        match registry.register(&approval) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => unsafe { libc::_exit(71) },
            Err(e) => panic!("{e}"),
        }
    } else {
        panic!("invalid fixture role");
    }
}

#[test]
#[ignore = "requires explicitly provisioned root-owned binary/configuration and synthetic fixture root"]
fn privileged_registry_acceptance() {
    administrator().unwrap();
    // 1: durable registration/restart; object lookup ignores mutable journal data.
    let (root, binding, approval) = fixture("normal");
    let mut registry = reopen(&root, &binding).unwrap();
    assert!(
        registry
            .owners_of(&File::open(root.join("source")).unwrap())
            .unwrap()
            .is_empty()
    );
    registry.register(&approval).unwrap();
    let before = fs::read(root.join("store").join(NAME)).unwrap();
    for _ in 0..20 {
        registry.register(&approval).unwrap();
    }
    assert_eq!(before, fs::read(root.join("store").join(NAME)).unwrap());
    drop(registry);
    let mut registry = reopen(&root, &binding).unwrap();
    fs::hard_link(root.join("source"), root.join("alias")).unwrap();
    fs::rename(root.join("source"), root.join("renamed")).unwrap();
    for name in ["alias", "renamed"] {
        assert_eq!(
            registry
                .owners_of(&File::open(root.join(name)).unwrap())
                .unwrap(),
            vec!["a".repeat(32)]
        );
    }
    fs::write(
        root.join("renamed-journal.json"),
        br#"{"transaction_id":"changed"}"#,
    )
    .unwrap();
    fs::copy(
        root.join("renamed-journal.json"),
        root.join("copied-evidence.json"),
    )
    .unwrap();
    assert_eq!(
        registry
            .owners_of_location(&root.join("destination"))
            .unwrap(),
        vec!["a".repeat(32)]
    );
    assert_eq!(
        fs::read(root.join("renamed")).unwrap(),
        b"approved synthetic bytes"
    );
    // Different IDs and a different transaction label cannot claim this object.
    let competing = Approval::provision(
        "b".repeat(32),
        "changed transaction".into(),
        vec![ApprovedMove::observe(&root.join("alias"), &root.join("other-destination")).unwrap()],
    )
    .unwrap();
    let competing = private_json(&root.join("competing-approval"), &competing);
    assert!(registry.register(&competing).is_err());
    assert_eq!(before, fs::read(root.join("store").join(NAME)).unwrap());
    println!("PASS durable/restart/idempotence/aliases/changed IDs/copied journal evidence");

    // 2: real unprivileged process cannot forge or overwrite protected records.
    let denied = Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import sys; open(sys.argv[1], 'wb').write(b'forged')",
            root.join("store").join(NAME).to_str().unwrap(),
        ])
        .uid(65534)
        .gid(65534)
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert_eq!(before, fs::read(root.join("store").join(NAME)).unwrap());
    let (r, b, approval) = fixture("forged");
    let mut reg = reopen(&r, &b).unwrap();
    assert_eq!(
        unsafe { libc::fchown(approval.as_raw_fd(), 65534, 65534) },
        0
    );
    assert!(reg.register(&approval).is_err());
    assert!(reg.records().unwrap().is_empty());
    println!("PASS unprivileged forgery and untrusted issuer refusal");

    // 3: changed source, missing config, symlink, replaced store and corruption.
    let (r, b, a) = fixture("altered");
    let mut reg = reopen(&r, &b).unwrap();
    fs::write(r.join("source"), b"altered").unwrap();
    assert!(reg.register(&a).is_err());
    assert!(reg.records().unwrap().is_empty());
    fs::rename(r.join("store").join(NAME), r.join("preserved-store")).unwrap();
    assert!(
        reg.owners_of(&File::open(r.join("source")).unwrap())
            .is_err()
    );
    std::os::unix::fs::symlink(r.join("preserved-store"), r.join("store").join(NAME)).unwrap();
    assert!(reopen(&r, &b).is_err());
    let (r, b, a) = fixture("corrupt");
    let mut reg = reopen(&r, &b).unwrap();
    reg.register(&a).unwrap();
    reg.file.write_all_at(&[42], HEADER as u64 + 20).unwrap();
    reg.file.sync_all().unwrap();
    assert!(reopen(&r, &b).is_err());
    let (r, b, _) = fixture("replaced");
    fs::rename(r.join("store").join(NAME), r.join("preserved-store")).unwrap();
    fs::copy(r.join("preserved-store"), r.join("store").join(NAME)).unwrap();
    assert!(reopen(&r, &b).is_err());
    println!("PASS stale source/missing store/symlink/replacement/corrupt record refusal");

    // 4: two independent processes; one logical record, no overwrite or growth.
    let (r, b, _) = fixture("concurrent");
    let mut one = child(&r, "register");
    let mut two = child(&r, "register");
    let a = one.wait().unwrap();
    let z = two.wait().unwrap();
    assert!(a.success() || a.code() == Some(71));
    assert!(z.success() || z.code() == Some(71));
    assert!(a.success() || z.success());
    assert_eq!(reopen(&r, &b).unwrap().records().unwrap().len(), 1);
    println!("PASS concurrent independent registration");

    // 5: death at every publication boundary; incomplete evidence stays blocked.
    for cut in 0..=4 {
        let (r, b, a) = fixture(&format!("crash-{cut}"));
        assert_eq!(
            child(&r, &format!("crash-{cut}")).wait().unwrap().code(),
            Some(70)
        );
        if cut == 1 || cut == 2 {
            assert!(reopen(&r, &b).is_err());
        } else {
            let mut reg = reopen(&r, &b).unwrap();
            reg.register(&a).unwrap();
            assert_eq!(reg.records().unwrap().len(), 1);
        }
        assert_eq!(
            fs::read(r.join("source")).unwrap(),
            b"approved synthetic bytes"
        );
        assert!(!r.join("destination").exists());
    }
    println!("PASS five crash/restart publication boundaries");

    // 6: injected ENOSPC before write and after partial publication.
    for cut in [0, 1] {
        let (r, b, a) = fixture(&format!("enospc-{cut}"));
        let mut reg = reopen(&r, &b).unwrap();
        let before = fs::read(r.join("store").join(NAME)).unwrap();
        let mut hits = 0;
        assert!(
            reg.register_inner(&a, |stage| {
                if stage == cut {
                    hits += 1;
                    return Err(io::Error::from_raw_os_error(libc::ENOSPC));
                }
                Ok(())
            })
            .is_err()
        );
        assert_eq!(hits, 1);
        if cut == 0 {
            assert_eq!(before, fs::read(r.join("store").join(NAME)).unwrap());
            reg.register(&a).unwrap();
        } else {
            assert!(reopen(&r, &b).is_err());
        }
    }
    println!("PASS ENOSPC refusal and retained interrupted evidence");

    // 7: inherited handles do not grant authority or unlock a live parent lock.
    let (r, b, _) = fixture("fork");
    let mut reg = reopen(&r, &b).unwrap();
    let held = lock(&reg.file).unwrap();
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        let refused = reg.verify().is_err();
        drop(held);
        unsafe { libc::_exit(if refused { 0 } else { 1 }) }
    }
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 0);
    assert!(reopen(&r, &b).is_err());
    drop(held);
    assert!(
        reg.owners_of(&File::open(r.join("source")).unwrap())
            .unwrap()
            .is_empty()
    );
    println!("PASS fork authority and inherited-lock protection");

    // 8: bounded lifetime allocation and refusal without modifying existing slots.
    let (r, b, a) = fixture("capacity");
    let mut reg = reopen(&r, &b).unwrap();
    reg.register(&a).unwrap();
    for index in 1..COUNT {
        let src = r.join(format!("source-{index}"));
        fs::write(&src, b"capacity fixture").unwrap();
        let approved = Approval::provision(
            format!("{index:032x}"),
            format!("tx-{index}"),
            vec![ApprovedMove::observe(&src, &r.join(format!("dest-{index}"))).unwrap()],
        )
        .unwrap();
        reg.register(&private_json(
            &r.join(format!("approval-{index}")),
            &approved,
        ))
        .unwrap();
    }
    let before = fs::read(r.join("store").join(NAME)).unwrap();
    let src = r.join("excess-source");
    fs::write(&src, b"excess").unwrap();
    let extra = Approval::provision(
        "f".repeat(32),
        "excess".into(),
        vec![ApprovedMove::observe(&src, &r.join("excess-dest")).unwrap()],
    )
    .unwrap();
    assert!(
        reg.register(&private_json(&r.join("excess-approval"), &extra))
            .is_err()
    );
    assert_eq!(before, fs::read(r.join("store").join(NAME)).unwrap());
    let metadata = reg.file.metadata().unwrap();
    assert_eq!(metadata.len(), ALLOCATION as u64);
    println!(
        "PASS capacity: {} records; logical={} allocated={} bytes",
        COUNT,
        metadata.len(),
        metadata.blocks() * 512
    );
}
