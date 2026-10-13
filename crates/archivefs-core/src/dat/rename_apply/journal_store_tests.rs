use super::*;
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;

fn pipe() -> (File, File) {
    let mut fds = [0; 2];
    // SAFETY: writable two-element output; each successful fd is owned below.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
}

#[test]
fn forked_child_cannot_extend_released_operation_or_checkpoint_locks() {
    let root = tempfile::tempdir().unwrap();
    let operation = lease(root.path(), "fork-test").unwrap();
    let directory = Directory::open(root.path()).unwrap();
    directory.lock().unwrap();
    let control_path = root.path().join("raw-flock-control");
    let control = File::create(&control_path).unwrap();
    // SAFETY: live fd; this control intentionally has no explicit unlock Drop.
    assert_eq!(
        unsafe { libc::flock(control.as_raw_fd(), libc::LOCK_EX) },
        0
    );
    let (mut ready_read, ready_write) = pipe();
    let (release_read, mut release_write) = pipe();
    let child = std::thread::spawn(move || {
        let mut command = std::process::Command::new("/bin/true");
        let ready = ready_write.as_raw_fd();
        let release = release_read.as_raw_fd();
        // SAFETY: pre_exec performs only async-signal-safe read/write syscalls
        // on inherited descriptors. No allocation, Rust locks or destructors.
        unsafe {
            command.pre_exec(move || {
                let byte = [1u8];
                if libc::write(ready, byte.as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                let mut release_byte = [0u8];
                if libc::read(release, release_byte.as_mut_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let status = command.status();
        drop(ready_write);
        drop(release_read);
        status
    });
    ready_read.read_exact(&mut [0u8]).unwrap();
    drop(operation);
    drop(directory);
    drop(control);
    let next_operation = lease(root.path(), "fork-test");
    let next_directory = Directory::open(root.path()).unwrap();
    let checkpoint_result = next_directory.lock();
    let control = File::open(control_path).unwrap();
    // A raw close-only flock remains locked by the pre-exec child. This
    // control proves the schedule would reproduce the original failure.
    let raw_result = unsafe { libc::flock(control.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    release_write.write_all(&[1]).unwrap();
    assert!(child.join().unwrap().unwrap().success());
    assert_ne!(
        raw_result, 0,
        "the inherited-fd control must still be locked"
    );
    assert!(next_operation.is_ok());
    assert!(checkpoint_result.is_ok());
}

#[test]
fn history_discovery_does_not_inspect_an_active_operations_checkpoint_store() {
    let root = tempfile::tempdir().unwrap();
    let _operation = lease(root.path(), "active-history").unwrap();
    fs::create_dir(root.path().join(".r2-journal-active-history")).unwrap();
    let path = root.path().to_owned();
    let problems = std::thread::spawn(move || {
        let mut transactions = Vec::new();
        let mut problems = Vec::new();
        recover(&path, &mut transactions, &mut problems);
        assert!(transactions.is_empty());
        problems
    })
    .join()
    .unwrap();
    assert_eq!(problems.len(), 1);
    assert!(
        problems[0].contains("transaction is active"),
        "{problems:?}"
    );
    // The incomplete store belongs to the live writer; discovery must refuse
    // before inspecting it or acquiring its checkpoint lock.
    assert!(!problems[0].contains("incomplete journal reservation"));
}
