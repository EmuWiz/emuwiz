//! The real-apt proof for the distribution-package update and Undo.
//!
//! `#[ignore]`d: it installs and removes real packages as root, so it runs
//! ONLY in a disposable container (a GitLab job). It refuses anywhere else:
//! it needs the marker variable the job sets, root, and a container marker
//! file. It builds its own small packages (a version-locked pair like
//! scummvm and scummvm-data: `emuwiztest` 2.0 needs `emuwiztest-data` = 2.0)
//! and serves them from a throwaway repository on 127.0.0.1, so no real
//! package of the system is touched and no network is needed.
//!
//! Cases: the update, the Undo of the whole pair, a refused removal, a
//! changed package list (refused before and by the root command itself).
//! Every case prints a `REAL-APT-PROOF:` line.

use super::*;
use std::process::Command;

const MARKER_VAR: &str = "EMUWIZ_REAL_APT_CONTAINER";
const MARKER_VALUE: &str = "disposable-gitlab-job";
const PORT: &str = "8099";

fn sh(program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .env("DEBIAN_FRONTEND", "noninteractive")
        .output()
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(
        out.status.success(),
        "{program} {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn refuse_unless_disposable() {
    assert_eq!(
        std::env::var(MARKER_VAR).as_deref(),
        Ok(MARKER_VALUE),
        "refusing to run: this test installs real packages and is for a disposable container only"
    );
    assert_eq!(sh("id", &["-u"]), "0", "refusing to run: not root");
    assert!(
        Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists(),
        "refusing to run: no container marker file"
    );
}

/// One `.deb` with the given control fields.
fn build_deb(repo: &Path, name: &str, version: &str, extra: &[(&str, &str)]) {
    let dir = repo.join(format!("build-{name}-{version}"));
    std::fs::create_dir_all(dir.join("DEBIAN")).unwrap();
    std::fs::create_dir_all(dir.join("usr/share/emuwiztest")).unwrap();
    std::fs::write(
        dir.join(format!("usr/share/emuwiztest/{name}")),
        format!("{name} {version}\n"),
    )
    .unwrap();
    let mut control = format!(
        "Package: {name}\nVersion: {version}\nArchitecture: all\nMaintainer: EmuWiz test <test@invalid>\nDescription: EmuWiz real-apt proof package\n"
    );
    for (field, value) in extra {
        control.push_str(&format!("{field}: {value}\n"));
    }
    std::fs::write(dir.join("DEBIAN/control"), control).unwrap();
    let deb = repo.join(format!("{name}_{version}_all.deb"));
    sh(
        "dpkg-deb",
        &[
            "--root-owner-group",
            "--build",
            dir.to_str().unwrap(),
            deb.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// (Re)writes the repository index in `repo` and tells apt.
fn publish(repo: &Path) {
    let index = |kind: &str, file: &str| {
        let out = Command::new("apt-ftparchive")
            .args([kind, "."])
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "apt-ftparchive {kind} failed");
        std::fs::write(repo.join(file), out.stdout).unwrap();
    };
    index("packages", "Packages");
    index("release", "Release");
    sh("apt-get", &["update", "-qq"]);
}

/// The pair, at both versions, plus the removal case's packages.
fn build_repo(repo: &Path, extra_dependency_on_2_0: Option<&str>) {
    for old in std::fs::read_dir(repo).unwrap().flatten() {
        if old.path().extension().is_some_and(|e| e == "deb") {
            std::fs::remove_file(old.path()).unwrap();
        }
    }
    for v in ["1.0", "2.0"] {
        build_deb(repo, "emuwiztest-data", v, &[]);
        let mut dep = format!("emuwiztest-data (= {v})");
        if v == "2.0"
            && let Some(extra) = extra_dependency_on_2_0
        {
            dep = format!("{dep}, {extra}");
        }
        build_deb(repo, "emuwiztest", v, &[("Depends", &dep)]);
    }
    build_deb(repo, "emuwiztest-new", "1.0", &[]);
    build_deb(repo, "emuwizrm-old", "1.0", &[]);
    build_deb(repo, "emuwizrm", "1.0", &[]);
    // 2.0 cannot be installed together with emuwizrm-old: apt would have to
    // remove it, which `--no-remove` and EmuWiz both refuse.
    build_deb(repo, "emuwizrm", "2.0", &[("Conflicts", "emuwizrm-old")]);
    publish(repo);
}

fn installed(package: &str) -> String {
    sh("dpkg-query", &["-W", "-f=${Version}", package])
}

#[test]
#[ignore = "installs real packages as root: disposable container only (GitLab job)"]
fn real_apt_update_undo_of_a_version_locked_pair_a_refused_removal_and_a_changed_list() {
    refuse_unless_disposable();
    let work = tempfile::tempdir().unwrap();
    let repo = work.path().join("repo");
    let records = work.path().join("records");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&records).unwrap();
    build_repo(&repo, None);
    // A throwaway repository on 127.0.0.1 (a http source, as apt's policy
    // must show a repository that still serves the old version).
    let mut server = Command::new("python3")
        .args(["-m", "http.server", PORT, "--bind", "127.0.0.1"])
        .current_dir(&repo)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    let source = Path::new("/etc/apt/sources.list.d/emuwiz-real-apt-proof.list");
    std::fs::write(
        source,
        format!("deb [trusted=yes] http://127.0.0.1:{PORT}/ ./\n"),
    )
    .unwrap();
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_proof(&repo, &records)));
    let _ = server.kill();
    let _ = server.wait();
    let _ = std::fs::remove_file(source);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

fn run_proof(repo: &Path, records: &Path) {
    sh("apt-get", &["update", "-qq"]);
    sh(
        "apt-get",
        &[
            "install",
            "-y",
            "-qq",
            "emuwiztest=1.0",
            "emuwiztest-data=1.0",
            "emuwizrm=1.0",
            "emuwizrm-old=1.0",
        ],
    );
    let route = Some("/usr/bin/env");

    // 1. The update, with the pair simulated and run together.
    let preview = apt_preview_with(&SystemRunner, "emuwiztest").unwrap();
    assert_eq!(
        preview.upgraded,
        vec!["emuwiztest".to_string(), "emuwiztest-data".to_string()]
    );
    assert!(preview.rollback_available, "{}", preview.rollback_note);
    assert_eq!(
        preview.previous_versions,
        vec![("emuwiztest-data".to_string(), "1.0".to_string())]
    );
    let record = distribution_update_with(
        &SystemRunner,
        route,
        Closed::Yes,
        "emuwiztest",
        "EmuWizTest",
        records,
        UpdateTrigger::User,
        &preview,
        false,
    )
    .unwrap();
    assert_eq!(
        (installed("emuwiztest"), installed("emuwiztest-data")),
        ("2.0".into(), "2.0".into())
    );
    println!(
        "REAL-APT-PROOF: update ok: emuwiztest and emuwiztest-data 1.0 -> 2.0, record keeps {:?}",
        record.also_changed
    );

    // 2. Undo of the whole pair: both named in the simulation and the real
    // command, so apt accepts it.
    let back = apt_rollback_preview_with(&SystemRunner, &record).unwrap();
    assert_eq!(
        back.put_back,
        vec![
            "emuwiztest=1.0".to_string(),
            "emuwiztest-data=1.0".to_string()
        ]
    );
    distribution_rollback_with(
        &SystemRunner,
        route,
        Closed::Yes,
        &record,
        &back,
        None,
        records,
    )
    .unwrap();
    assert_eq!(
        (installed("emuwiztest"), installed("emuwiztest-data")),
        ("1.0".into(), "1.0".into())
    );
    println!("REAL-APT-PROOF: undo ok: both packages back at 1.0");

    // 3. A refused removal: updating emuwizrm would remove emuwizrm-old.
    let refused = apt_preview_with(&SystemRunner, "emuwizrm");
    assert!(refused.is_err(), "a removal must be refused: {refused:?}");
    assert_eq!(
        (installed("emuwizrm"), installed("emuwizrm-old")),
        ("1.0".into(), "1.0".into())
    );
    println!(
        "REAL-APT-PROOF: removal refused, nothing changed: {}",
        refused.unwrap_err()
    );

    // 4. A changed list. The preview is taken, then the repository changes
    // (2.0 now also needs a new package), as if packages changed while the
    // password was being asked.
    let shown = apt_preview_with(&SystemRunner, "emuwiztest").unwrap();
    build_repo(repo, Some("emuwiztest-new"));
    let err = distribution_update_with(
        &SystemRunner,
        route,
        Closed::Yes,
        "emuwiztest",
        "EmuWizTest",
        records,
        UpdateTrigger::User,
        &shown,
        false,
    )
    .unwrap_err();
    assert!(err.contains("different from what you were shown"), "{err}");
    assert_eq!(installed("emuwiztest"), "1.0");
    println!("REAL-APT-PROOF: changed list refused before the root command: {err}");
    // And the root command itself, as if the change happened during the
    // password wait: the real guard script, real apt.
    let expected = change_fingerprint(
        &shown
            .upgraded
            .iter()
            .chain(&shown.newly_installed)
            .cloned()
            .collect::<Vec<_>>(),
        &[],
    );
    let stopped = SystemRunner
        .run_privileged(
            "/usr/bin/env",
            &guarded_apt_args(
                &expected,
                &[
                    "install",
                    "--only-upgrade",
                    "--no-remove",
                    "-y",
                    "emuwiztest=2.0",
                ],
            ),
            UPDATE_LIMIT,
        )
        .unwrap_err();
    assert!(stopped.contains("nothing was changed"), "{stopped}");
    assert_eq!(installed("emuwiztest"), "1.0");
    println!("REAL-APT-PROOF: the root guard stopped a changed list: {stopped}");
}
