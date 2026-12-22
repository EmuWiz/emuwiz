use super::*;
use std::os::unix::fs::PermissionsExt;

/// A copy of a system program (never an emulator), pinned like a real one.
fn system_copy(dir: &Path, which: &str, name: &str) -> PathBuf {
    let source = ["/usr/bin", "/bin"]
        .iter()
        .map(|d| Path::new(d).join(which))
        .find(|p| p.exists())
        .expect("system program");
    let path = dir.join(name);
    let _ = fs::remove_file(&path);
    // Copied by another process: a test starting a program at that moment
    // would otherwise hold the copy open for writing (ETXTBSY).
    let copied = Command::new("cp").arg(source).arg(&path).status();
    assert!(copied.unwrap().success());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    fs::canonicalize(path).unwrap()
}

fn sh(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(script);
    command
}

fn whole(output: &str) -> Option<String> {
    Some(output.to_owned())
}

#[test]
fn the_environment_is_cleared_and_stdin_is_closed() {
    let output = run_version_command(
        sh("echo \"HOME=${HOME:-unset} DISPLAY=${DISPLAY:-unset} XDG=${XDG_CONFIG_HOME:-unset}\"; read line && echo got-input || echo no-input"),
        whole,
    )
    .unwrap();
    assert!(output.contains("HOME=unset"), "{output}");
    assert!(output.contains("DISPLAY=unset"), "{output}");
    assert!(output.contains("XDG=unset"), "{output}");
    assert!(output.contains("no-input"), "{output}");
}

#[test]
fn output_is_capped_per_stream_and_a_slow_program_times_out() {
    let started = Instant::now();
    let flood = run_version_command(
        sh("head -c 5000000 /dev/zero | tr '\\0' 'a'; head -c 5000000 /dev/zero | tr '\\0' 'b' >&2"),
        whole,
    )
    .unwrap();
    assert!(flood.len() <= 2 * MAX_VERSION_BYTES, "{}", flood.len());
    assert!(started.elapsed() < Duration::from_secs(6));
    let started = Instant::now();
    assert_eq!(run_version_command(sh("sleep 30"), whole), None);
    assert!(started.elapsed() < VERSION_TIMEOUT + Duration::from_secs(3));
}

#[test]
fn the_pinned_descriptor_runs_with_the_real_path_as_argv0() {
    let t = tempfile::tempdir().unwrap();
    let shell = system_copy(t.path(), "sh", "fake-emulator");
    let pinned = PinnedExecutable::open(&shell).unwrap();
    // Replace the path: the pin, not the pathname, must run.
    let decoy = system_copy(t.path(), "false", "decoy");
    fs::rename(&decoy, &shell).unwrap();
    let mut command = pinned.command();
    command
        .arg("-c")
        .arg("tr '\\0' ' ' < /proc/$$/cmdline; echo; echo ran");
    let output = run_version_command(command, whole).unwrap();
    assert!(output.contains("ran"), "the pinned shell ran: {output}");
    assert!(
        output.starts_with(&format!("{} -c", shell.display())),
        "argv[0] is the real path, not /proc/self/fd: {output}"
    );
}

#[test]
fn scripts_and_relative_paths_cannot_be_pinned() {
    let t = tempfile::tempdir().unwrap();
    let script = t.path().join("script");
    fs::write(&script, "#!/bin/sh\necho 5.0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(PinnedExecutable::open(&script).is_err());
    assert!(PinnedExecutable::open(Path::new("relative/atari800")).is_err());
}

#[test]
fn evidence_is_bound_to_the_checked_bytes_and_goes_stale_when_they_change() {
    let t = tempfile::tempdir().unwrap();
    let program = system_copy(t.path(), "true", "atari800");
    let pinned = PinnedExecutable::open(&program).unwrap();
    let evidence = probe_pinned_version(&pinned, &["-v"], |_| Some("5.0.0".into())).unwrap();
    assert_eq!(evidence.source, VersionSource::SelfReportedOutput);
    assert_eq!(evidence.major(), Some(5));
    assert!(evidence.stamp_matches(&program));
    assert!(evidence.bytes_match(&program));
    assert!(!evidence.stamp_matches(&t.path().join("elsewhere")));

    // Same size, same inode, modification time restored: only the hash sees it.
    let original = fs::metadata(&program).unwrap().modified().unwrap();
    let mut bytes = fs::read(&program).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = fs::OpenOptions::new().write(true).open(&program).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(&bytes).unwrap();
        file.set_modified(original).unwrap();
    }
    assert!(evidence.stamp_matches(&program), "metadata looks unchanged");
    assert!(
        !evidence.bytes_match(&program),
        "but the bytes are not the checked ones"
    );

    // A replaced file is stale by metadata alone.
    let replacement = system_copy(t.path(), "false", "replacement");
    fs::rename(replacement, &program).unwrap();
    assert!(!evidence.stamp_matches(&program));
    assert!(!evidence.bytes_match(&program));
}

#[test]
fn a_program_that_reports_nothing_gives_no_evidence() {
    let t = tempfile::tempdir().unwrap();
    let program = system_copy(t.path(), "true", "atari800");
    let pinned = PinnedExecutable::open(&program).unwrap();
    assert!(probe_pinned_version(&pinned, &["-v"], |_| None).is_err());
}

#[test]
fn version_sources_never_claim_authenticity() {
    for source in [
        VersionSource::SelfReportedOutput,
        VersionSource::SelfReportedEmbeddedMetadata,
    ] {
        assert!(source.label().contains("not proof"));
    }
}
