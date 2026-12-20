use super::*;

/// Owner 2026-12-18: the window froze reading files. A whole-file read on
/// the drawing thread is noticed; the same read on a worker is not.
#[test]
fn a_read_on_the_interface_thread_is_counted_and_a_worker_read_is_not() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("game.bin");
    std::fs::write(&path, b"bytes").unwrap();
    let roots = TrustedRoots::from_paths([temp.path()]);
    let before = interface_thread_reads();
    std::thread::scope(|scope| {
        scope.spawn(|| hash_file(&path, &roots, None).unwrap());
    });
    assert_eq!(interface_thread_reads(), before);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            mark_interface_thread();
            hash_file(&path, &roots, None).unwrap();
        });
    });
    assert_eq!(interface_thread_reads(), before + 1);
}
