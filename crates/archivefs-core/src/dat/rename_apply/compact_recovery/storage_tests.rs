use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
const CAP: u64 = 64 * 1024 * 1024;
pub(super) fn base(n: usize, extra: usize) -> Authority {
    let entries:Vec<_>=(0..n).map(|i|serde_json::json!({"source_path":format!("/synthetic/{i}/{}","é".repeat(100)),"destination_path":format!("/synthetic/out/{i}"),"original_basename":"old","proposed_basename":"new","identity":{"size_bytes":1,"modified_unix":1,"kind":"regular_file","dev":1,"ino":i},"preflight_passed":true,"preflight_failures":[],"state":"applied","failure_reason":null,"applied_at_unix":null,"rolled_back_at_unix":null})).collect();
    let bytes=serde_json::to_vec(&serde_json::json!({"transaction_id":"synthetic","plan_generation":1,"classifier_version":null,"created_at_unix":1,"source_scan_root":"/synthetic","state":"applied","entries":entries,"created_directories":[],"recovery_resolution":null,"recovery_resolved_at_unix":null,"unknown_metadata":"x".repeat(extra)})).unwrap();
    Authority::decode_legacy(&bytes, 16 * 1024 * 1024).unwrap()
}
pub(super) fn root() -> PathBuf {
    tempfile::Builder::new()
        .prefix("emuwiz-v2-storage-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
        .keep()
}
fn ready(b: &Authority) -> Store {
    let s = Store::reserve(&root(), b, CAP, &mut Real).unwrap();
    s.publish_base(b, &mut Real).unwrap();
    s
}
fn undo(n: usize) -> Vec<(u64, Fact)> {
    let mut v = Vec::new();
    for i in 0..n {
        v.extend([(i as u64, Fact::UndoIntent), (i as u64, Fact::UndoComplete)]);
    }
    v.push((u64::MAX, Fact::RollbackSeal));
    v
}
struct Stop(Event);
impl Io for Stop {
    fn event(&mut self, e: Event) -> io::Result<()> {
        if e == self.0 {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        } else {
            Ok(())
        }
    }
}
struct Short(usize);
impl Io for Short {
    fn write(&mut self, f: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let n = self.0.min(bytes.len());
        f.write_all_at(&bytes[..n], offset)?;
        f.sync_all()?;
        Err(io::Error::from_raw_os_error(libc::ENOSPC))
    }
}
#[test]
fn normal_restart_identity_and_bounded_scaling() {
    for n in [1, 10, 50, 75, 100, 1000] {
        let b = base(n, if n == 75 || n == 100 { 300000 } else { 0 });
        let s = ready(&b);
        let ticket = s.ticket.clone();
        let before = s.allocation().unwrap();
        let base_before = s.read(0, s.layout.base_end as usize).unwrap();
        s.publish(&b, &undo(n), &mut Real).unwrap();
        assert!(s.observe(&b).unwrap().rollback_recorded);
        for _ in 0..3 {
            s.publish(&b, &undo(n), &mut Real).unwrap();
        }
        assert_eq!(s.allocation().unwrap(), before);
        assert_eq!(s.read(0, s.layout.base_end as usize).unwrap(), base_before);
        let file_bytes = s.file.metadata().unwrap().len();
        let dir_blocks = s.directory.metadata().unwrap().blocks() * 512;
        drop(s);
        let s = Store::reopen(&ticket, &b, CAP).unwrap();
        assert!(s.observe(&b).unwrap().rollback_recorded);
        assert_eq!(
            decoded(&s.read(0, base_payload(&b, &s.layout).len()).unwrap()).unwrap()[HEADER..],
            *b.original_bytes()
        );
        println!(
            "STORAGE n={n} base={} logical={file_bytes} file_blocks_bytes={before} directory_blocks_bytes={dir_blocks} path={}",
            b.original.len(),
            ticket.root.display()
        );
    }
}
#[test]
fn base_partial_write_exact_retry_and_enospc() {
    let b = base(1, 600);
    for cut in [0, 1, 63, 127, 300] {
        let s = Store::reserve(&root(), &b, CAP, &mut Real).unwrap();
        let t = s.ticket.clone();
        let blocks = s.allocation().unwrap();
        assert!(s.publish_base(&b, &mut Short(cut)).is_err());
        assert!(s.observe(&b).is_err());
        drop(s);
        let s = Store::reopen(&t, &b, CAP).unwrap();
        s.publish_base(&b, &mut Real).unwrap();
        assert!(!s.observe(&b).unwrap().rollback_recorded);
        assert_eq!(blocks, s.allocation().unwrap());
    }
}
#[test]
fn every_record_prefix_interruption_retries_without_growth() {
    let b = base(1, 0);
    for cut in 0..=FRAME_BYTES * 2 {
        let s = ready(&b);
        let t = s.ticket.clone();
        let blocks = s.allocation().unwrap();
        assert!(
            s.publish(&b, &[(0, Fact::UndoIntent)], &mut Short(cut))
                .is_err()
        );
        if cut > 0 {
            assert!(s.observe(&b).is_err());
        }
        drop(s);
        let s = Store::reopen(&t, &b, CAP).unwrap();
        // A zero-length failing retry neither allocates nor loses the prefix.
        for _ in 0..3 {
            assert!(
                s.publish(&b, &[(0, Fact::UndoIntent)], &mut Short(0))
                    .is_err()
            );
        }
        s.publish(&b, &undo(1), &mut Real).unwrap();
        assert!(s.observe(&b).unwrap().rollback_recorded);
        assert_eq!(blocks, s.allocation().unwrap());
    }
}
#[test]
fn sync_error_boundaries_preserve_evidence_and_retry() {
    let b = base(1, 0);
    for event in [
        Event::BaseWrite,
        Event::BaseSync,
        Event::BaseCommit,
        Event::BaseCommitSync,
    ] {
        let s = Store::reserve(&root(), &b, CAP, &mut Real).unwrap();
        let t = s.ticket.clone();
        assert!(s.publish_base(&b, &mut Stop(event)).is_err());
        drop(s);
        let s = Store::reopen(&t, &b, CAP).unwrap();
        s.publish_base(&b, &mut Real).unwrap();
        assert!(!s.observe(&b).unwrap().rollback_recorded);
    }
    for event in [
        Event::RecordWrite,
        Event::RecordSync,
        Event::RecordCommit,
        Event::RecordCommitSync,
    ] {
        let s = ready(&b);
        let t = s.ticket.clone();
        assert!(
            s.publish(&b, &[(0, Fact::UndoIntent)], &mut Stop(event))
                .is_err()
        );
        drop(s);
        let s = Store::reopen(&t, &b, CAP).unwrap();
        s.publish(&b, &undo(1), &mut Real).unwrap();
        assert!(s.observe(&b).unwrap().rollback_recorded);
    }
}
#[test]
fn initialization_failure_preserves_orphan_and_refuses_adoption() {
    let b = base(1, 0);
    for event in [
        Event::Created,
        Event::Allocated,
        Event::Initialized,
        Event::ReserveSync,
        Event::DirectorySync,
        Event::ParentSync,
    ] {
        let r = root();
        assert!(Store::reserve(&r, &b, CAP, &mut Stop(event)).is_err());
        let file = r.join(NAMESPACE).join(LEAF);
        let before = fs::read(&file).unwrap();
        assert!(Store::reserve(&r, &b, CAP, &mut Real).is_err());
        assert_eq!(fs::read(file).unwrap(), before);
    }
}
#[test]
fn corruption_foreign_records_and_missing_predecessor_refused() {
    let b = base(2, 0);
    for case in 0..4 {
        let s = ready(&b);
        s.publish(
            &b,
            &[(0, Fact::UndoIntent), (0, Fact::UndoComplete)],
            &mut Real,
        )
        .unwrap();
        let offset = s.layout.base_end + slot(&b, 0, Fact::UndoIntent).unwrap() * SLOT;
        match case {
            0 => s.file.write_all_at(&[255], offset + 80).unwrap(),
            1 => s.file.write_all_at(&[0; 223], offset).unwrap(),
            2 => {
                let foreign = base(2, 1);
                let f = encoded(&frame(&foreign, 1, Fact::UndoIntent, [0; 32]));
                s.file.write_all_at(&f, offset).unwrap();
            }
            _ => {
                let f = encoded(&frame(&b, 1, Fact::UndoIntent, [0; 32]));
                s.file.write_all_at(&f, offset).unwrap();
            }
        }
        let before = fs::read(at(&s.directory, LEAF)).unwrap();
        assert!(s.observe(&b).is_err());
        assert!(s.publish(&b, &undo(2), &mut Real).is_err());
        assert_eq!(fs::read(at(&s.directory, LEAF)).unwrap(), before);
    }
}
#[test]
fn conflicting_pending_retry_and_budget_refuse_before_writes() {
    let b = base(2, 0);
    let s = ready(&b);
    assert!(
        s.publish(&b, &[(0, Fact::UndoIntent)], &mut Short(120))
            .is_err()
    );
    let before = fs::read(at(&s.directory, LEAF)).unwrap();
    assert!(s.publish(&b, &[(1, Fact::UndoIntent)], &mut Real).is_err());
    assert_eq!(fs::read(at(&s.directory, LEAF)).unwrap(), before);
    let r = root();
    assert!(Store::reserve(&r, &b, 1, &mut Real).is_err());
    assert!(!r.join(NAMESPACE).exists());
    assert!(layout(&b, 0).is_err());
    assert!(add(u64::MAX, 1).is_err());
    assert!(mul(u64::MAX, 2).is_err());
}
#[test]
fn slot_partition_preserves_undo_reservation() {
    let mut b = base(1, 0);
    let raw = String::from_utf8(b.original.clone())
        .unwrap()
        .replace("\"state\":\"applied\"", "\"state\":\"planned\"");
    b = Authority::decode_legacy(raw.as_bytes(), 100000).unwrap();
    let s = ready(&b);
    s.publish(
        &b,
        &[
            (0, Fact::ApplyIntent),
            (0, Fact::ApplyFailure),
            (0, Fact::ApplyComplete),
        ],
        &mut Real,
    )
    .unwrap();
    let blocks = s.allocation().unwrap();
    for _ in 0..100 {
        s.publish(
            &b,
            &[(0, Fact::ApplyIntent), (0, Fact::ApplyFailure)],
            &mut Real,
        )
        .unwrap();
    }
    for fact in [Fact::UndoIntent, Fact::UndoComplete, Fact::UndoFailure] {
        let off = s.layout.base_end + slot(&b, 0, fact).unwrap() * SLOT;
        assert!(s.read(off, SLOT as usize).unwrap().iter().all(|b| *b == 0));
    }
    s.publish(&b, &undo(1), &mut Real).unwrap();
    assert!(s.observe(&b).unwrap().rollback_recorded);
    assert_eq!(blocks, s.allocation().unwrap());
}
#[test]
fn symlink_swapped_parent_leaf_and_hardlink_refused() {
    use std::os::unix::fs::symlink;
    let b = base(1, 0);
    let r = root();
    let alias = r.join("alias");
    symlink(&r, &alias).unwrap();
    assert!(Store::reserve(&alias, &b, CAP, &mut Real).is_err());
    for case in 0..3 {
        let s = ready(&b);
        let path = s.ticket.root.join(NAMESPACE);
        let bytes = fs::read(path.join(LEAF)).unwrap();
        match case {
            0 => {
                fs::rename(&path, s.ticket.root.join("retained")).unwrap();
                fs::create_dir(&path).unwrap();
            }
            1 => {
                fs::rename(path.join(LEAF), path.join("retained")).unwrap();
                symlink(path.join("retained"), path.join(LEAF)).unwrap();
            }
            _ => fs::hard_link(path.join(LEAF), path.join("foreign-link")).unwrap(),
        }
        assert!(s.publish(&b, &undo(1), &mut Real).is_err());
        assert_eq!(s.read(0, bytes.len()).unwrap(), bytes);
    }
}
fn handoff(s: &Store, b: &Authority) {
    fs::write(
        s.ticket.root.join("ticket.json"),
        serde_json::to_vec(&s.ticket).unwrap(),
    )
    .unwrap();
    fs::write(s.ticket.root.join("input.json"), b.original_bytes()).unwrap();
}
fn command(root: &Path, mode: &str, event: &str) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args([
        "--exact",
        "dat::rename_apply::compact_recovery::storage::tests::child_driver",
        "--nocapture",
        "--test-threads=1",
    ])
    .env("EMUWIZ_V2_CHILD_ROOT", root)
    .env("EMUWIZ_V2_CHILD_MODE", mode)
    .env("EMUWIZ_V2_CHILD_EVENT", event)
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    c
}
struct Crash(String);
impl Io for Crash {
    fn event(&mut self, e: Event) -> io::Result<()> {
        if format!("{e:?}") == self.0 {
            unsafe { libc::_exit(77) }
        }
        Ok(())
    }
}
#[test]
fn child_driver() {
    let Ok(root) = std::env::var("EMUWIZ_V2_CHILD_ROOT") else {
        return;
    };
    let root = PathBuf::from(root);
    let b = Authority::decode_legacy(
        &fs::read(root.join("input.json")).unwrap(),
        16 * 1024 * 1024,
    )
    .unwrap();
    let mode = std::env::var("EMUWIZ_V2_CHILD_MODE").unwrap();
    if mode == "reserve" {
        let _ = Store::reserve(
            &root,
            &b,
            CAP,
            &mut Crash(std::env::var("EMUWIZ_V2_CHILD_EVENT").unwrap()),
        );
        panic!("crash event not reached")
    }
    let ticket: Ticket =
        serde_json::from_slice(&fs::read(root.join("ticket.json")).unwrap()).unwrap();
    if mode == "busy" {
        assert!(Store::reopen(&ticket, &b, CAP).is_err());
        return;
    }
    let s = Store::reopen(&ticket, &b, CAP).unwrap();
    let mut crash = Crash(std::env::var("EMUWIZ_V2_CHILD_EVENT").unwrap());
    if mode == "base" {
        s.publish_base(&b, &mut crash).unwrap();
    } else {
        s.publish(&b, &undo(1), &mut crash).unwrap();
    }
    panic!("crash event not reached")
}
#[test]
fn process_death_at_all_publication_boundaries() {
    let b = base(1, 0);
    for event in [
        Event::Created,
        Event::Allocated,
        Event::Initialized,
        Event::ReserveSync,
        Event::DirectorySync,
        Event::ParentSync,
    ] {
        let r = root();
        fs::write(r.join("input.json"), b.original_bytes()).unwrap();
        assert_eq!(
            command(&r, "reserve", &format!("{event:?}"))
                .status()
                .unwrap()
                .code(),
            Some(77)
        );
        let before = fs::read(r.join(NAMESPACE).join(LEAF)).unwrap();
        assert!(Store::reserve(&r, &b, CAP, &mut Real).is_err());
        assert_eq!(before, fs::read(r.join(NAMESPACE).join(LEAF)).unwrap());
    }
    for event in [
        Event::BaseWrite,
        Event::BaseSync,
        Event::BaseCommit,
        Event::BaseCommitSync,
        Event::RecordWrite,
        Event::RecordSync,
        Event::RecordCommit,
        Event::RecordCommitSync,
    ] {
        let s = Store::reserve(&root(), &b, CAP, &mut Real).unwrap();
        let base_event = format!("{event:?}").starts_with("Base");
        if !base_event {
            s.publish_base(&b, &mut Real).unwrap();
        }
        handoff(&s, &b);
        let t = s.ticket.clone();
        drop(s);
        assert_eq!(
            command(
                &t.root,
                if base_event { "base" } else { "record" },
                &format!("{event:?}")
            )
            .status()
            .unwrap()
            .code(),
            Some(77)
        );
        let s = Store::reopen(&t, &b, CAP).unwrap();
        s.publish_base(&b, &mut Real).unwrap();
        s.publish(&b, &undo(1), &mut Real).unwrap();
        assert!(s.observe(&b).unwrap().rollback_recorded);
    }
}
#[test]
fn concurrent_process_and_fork_ownership() {
    let b = base(1, 0);
    let s = ready(&b);
    handoff(&s, &b);
    assert!(
        command(&s.ticket.root, "busy", "")
            .status()
            .unwrap()
            .success()
    );
    let owner = s.process;
    let directory = s.directory.as_raw_fd();
    // Child does only async-signal-safe libc calls, no Rust allocations/destructors.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0);
    if pid == 0 {
        unsafe {
            if libc::getpid() as u32 == owner {
                libc::_exit(10)
            }
            let name = c".";
            let fd = libc::openat(directory, name.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY);
            if fd < 0 {
                libc::_exit(11)
            }
            let got = libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB);
            libc::close(fd);
            libc::_exit(if got == 0 { 12 } else { 0 })
        }
    }
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 0);
    let mut inherited = Store {
        ticket: s.ticket.clone(),
        root: s.root.try_clone().unwrap(),
        directory: s.directory.try_clone().unwrap(),
        file: s.file.try_clone().unwrap(),
        process: s.process.wrapping_add(1),
        layout: layout(&b, CAP).unwrap(),
    };
    assert!(inherited.publish(&b, &undo(1), &mut Real).is_err());
    inherited.process = s.process.wrapping_add(1);
    drop(inherited);
    assert!(
        command(&s.ticket.root, "busy", "")
            .status()
            .unwrap()
            .success()
    );
    s.publish(&b, &undo(1), &mut Real).unwrap();
}
#[test]
#[ignore = "requires preserved pre-R2 publisher; run explicitly with EMUWIZ_V2_OLD_PUBLISHER"]
fn preserved_old_publisher_cannot_target_container() {
    let executable =
        std::env::var("EMUWIZ_V2_OLD_PUBLISHER").expect("preserved publisher required");
    let b = base(1, 0);
    let s = ready(&b);
    s.publish(&b, &undo(1), &mut Real).unwrap();
    let bytes = fs::read(at(&s.directory, LEAF)).unwrap();
    for root in [&s.ticket.root, &s.ticket.root.join(NAMESPACE)] {
        fs::write(
            root.join("original-legacy-evidence.json"),
            b.original_bytes(),
        )
        .unwrap();
        fs::write(root.join("synthetic.json"), b.original_bytes()).unwrap();
        assert!(
            Command::new(&executable)
                .arg(root)
                .status()
                .unwrap()
                .success()
        );
        let old: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("synthetic.json")).unwrap()).unwrap();
        assert_eq!(old["state"], "rolling_back");
        assert_eq!(fs::read(at(&s.directory, LEAF)).unwrap(), bytes);
        assert!(s.observe(&b).unwrap().rollback_recorded);
    }
    println!(
        "OLD_PUBLISHER_NAMESPACE fixture={}",
        s.ticket.root.display()
    );
}

#[test]
fn lost_reservation_and_foreign_base_are_refused() {
    let b = base(1, 0);
    let s = ready(&b);
    let foreign = base(1, 1);
    assert!(s.publish_base(&foreign, &mut Real).is_err());
    assert!(s.observe(&foreign).is_err());
    s.file.set_len(s.layout.base_end).unwrap();
    let before = fs::read(at(&s.directory, LEAF)).unwrap();
    assert!(s.publish_base(&b, &mut Real).is_err());
    assert!(s.publish(&b, &undo(1), &mut Real).is_err());
    assert_eq!(fs::read(at(&s.directory, LEAF)).unwrap(), before);
}
