use super::*;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

fn parent() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let real = fs::canonicalize(dir.path()).unwrap();
    (dir, real)
}

/// Sets every modification time in the tree (links not followed) an hour back.
fn age(root: &Path) {
    let set = |p: &Path| {
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let t = libc::timespec {
            tv_sec: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64
                - 3600,
            tv_nsec: 0,
        };
        let times = [t, t];
        // SAFETY: valid path and a two-element timespec array.
        let rc = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                c.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        assert_eq!(rc, 0, "{}", p.display());
    };
    let mut pending = vec![root.to_path_buf()];
    let mut all = Vec::new();
    while let Some(d) = pending.pop() {
        for e in fs::read_dir(&d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                pending.push(e.path());
            }
            all.push(e.path());
        }
        all.push(d);
    }
    // Deepest first, so a folder's own time is set after its contents.
    all.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for p in all {
        set(&p);
    }
}

/// A session folder whose finder ended without its close step.
fn left_behind(parent: &Path) -> (String, String) {
    let s = ScratchFolder::create(parent).unwrap();
    fs::write(s.scratch().join("retroarch.log"), "log").unwrap();
    let folder = s.folder().to_path_buf();
    drop(s); // no discard: kept, and the lock goes with the descriptor
    age(&folder);
    let token = fs::read_to_string(folder.join(MARKER))
        .unwrap()
        .trim()
        .to_string();
    (
        folder.file_name().unwrap().to_str().unwrap().to_string(),
        token,
    )
}

/// No other process: what the rest of the computer runs must not decide a
/// test (a desktop always has processes that cannot be checked).
fn none(_: u32) -> bool {
    false
}

fn kept_reason<'a>(l: &'a Listing, name: &str) -> &'a str {
    &l.kept.iter().find(|k| k.name == name).unwrap().reason
}

#[test]
fn a_left_behind_folder_is_listed_and_listing_changes_nothing() {
    let (_t, p) = parent();
    let (name, token) = left_behind(&p);
    let l = list_among(&p, &none).unwrap();
    assert_eq!(l.leftovers.len(), 1, "{l:?}");
    assert_eq!(l.leftovers[0].name, name);
    assert_eq!(l.leftovers[0].token, token);
    assert!(l.leftovers[0].age >= LEFTOVER_MIN_AGE);
    assert_eq!(l.leftovers[0].counts.files, 2); // marker + log
    assert!(p.join(&name).join("scratch/retroarch.log").exists());
    // Listing twice gives the same answer (apart from the age, which moves
    // on with the clock): nothing was taken or changed.
    let again = list_among(&p, &none).unwrap();
    let without_age = |l: &Listing| {
        let mut l = l.clone();
        for x in &mut l.leftovers {
            x.age = Duration::ZERO;
        }
        l
    };
    assert_eq!(without_age(&again), without_age(&l));
}

#[test]
fn a_running_session_is_never_offered() {
    let (_t, p) = parent();
    let live = ScratchFolder::create(&p).unwrap();
    age(live.folder());
    let name = live
        .folder()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let l = list_among(&p, &none).unwrap();
    assert!(l.leftovers.is_empty());
    assert!(kept_reason(&l, &name).contains("running Cheat Finder session"));
    assert_eq!(l.kept[0].status, Status::Active);
    assert!(l.kept[0].counts.is_some() && l.kept[0].age.is_some() && !l.kept[0].uncheckable);
    let token = fs::read_to_string(live.folder().join(MARKER)).unwrap();
    assert!(remove_among(&p, &name, token.trim(), &none).is_err());
    assert!(live.folder().exists());
}

#[test]
fn a_recently_changed_folder_is_kept() {
    let (_t, p) = parent();
    let s = ScratchFolder::create(&p).unwrap();
    let name = s
        .folder()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    drop(s);
    let l = list_among(&p, &none).unwrap();
    assert!(l.leftovers.is_empty());
    assert!(kept_reason(&l, &name).contains("may still be in use"));
    assert_eq!(l.kept[0].status, Status::NotEstablished);
}

#[test]
fn a_folder_another_process_works_in_is_kept() {
    let (_t, p) = parent();
    let (name, token) = left_behind(&p);
    let child = Sleeper::start(|c| {
        c.current_dir(p.join(&name).join("scratch"));
    });
    let pid = child.pid();
    let only = |p: u32| p == pid;
    let l = list_among(&p, &only).unwrap();
    let removed = remove_among(&p, &name, &token, &only);
    drop(child);
    assert!(kept_reason(&l, &name).contains(&format!("process {pid}")));
    assert_eq!(l.kept[0].status, Status::Active);
    assert!(removed.is_err());
    assert!(p.join(&name).exists());
}

#[test]
fn a_process_with_its_home_in_the_folder_and_nothing_open_is_kept() {
    // A RetroArch left running after the finder was killed: HOME in the
    // session folder, working folder elsewhere, no file open there.
    let (_t, p) = parent();
    let (name, _) = left_behind(&p);
    let home = p.join(&name).join("scratch/home");
    let child = Sleeper::start(|c| {
        c.current_dir("/").env("HOME", &home);
    });
    let pid = child.pid();
    let only = |p: u32| p == pid;
    let l = list_among(&p, &only).unwrap();
    drop(child);
    assert!(
        kept_reason(&l, &name).contains(&format!("process {pid}")),
        "{l:?}"
    );
}

#[test]
fn a_program_that_is_only_just_starting_is_not_taken_for_unused() {
    // What /proc shows between the start of a program and the moment its
    // environment is in place: everything readable, the environment empty
    // and its end at 0.
    let (_t, p) = parent();
    let folder = p.join("session-00000000000000aa");
    fs::create_dir(&folder).unwrap();
    let base = p.join("proc");
    fs::create_dir_all(base.join("ns")).unwrap();
    fs::create_dir(base.join("fd")).unwrap();
    let ours = fs::read_link("/proc/self/ns/mnt").unwrap();
    std::os::unix::fs::symlink(&ours, base.join("ns/mnt")).unwrap();
    for link in ["cwd", "root", "exe"] {
        std::os::unix::fs::symlink("/", base.join(link)).unwrap();
    }
    fs::write(base.join("maps"), "").unwrap();
    fs::write(base.join("environ"), "").unwrap();
    let stat = |end: &str| {
        let mut fields = vec!["1"; 50];
        fields[51 - 3] = end;
        fs::write(base.join("stat"), format!("7 (a ) b) {}", fields.join(" "))).unwrap();
    };
    let place = Place::of(&folder).unwrap();
    stat("0");
    assert!(uses(&base, &folder, &place, &ours).is_err());
    // A program that really has no environment is simply not a user of it.
    stat("140737488351200");
    assert!(!uses(&base, &folder, &place, &ours).unwrap());
    let home = format!("HOME={}/scratch/home", folder.display());
    fs::write(base.join("environ"), home).unwrap();
    assert!(uses(&base, &folder, &place, &ours).unwrap());
}

/// A `sleep 30` child of this test, sent one SIGTERM and reaped on drop
/// (also when an assertion fails first).
struct Sleeper(std::process::Child);

impl Sleeper {
    fn start(set: impl FnOnce(&mut std::process::Command)) -> Self {
        let mut c = std::process::Command::new("sleep");
        c.arg("30");
        set(&mut c);
        Self(c.spawn().unwrap())
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        // SAFETY: kill on the pid of our own child, not yet reaped.
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        let _ = self.0.wait();
    }
}

#[test]
fn removal_needs_the_listed_token_and_then_removes_only_that_folder() {
    let (_t, p) = parent();
    let (name, token) = left_behind(&p);
    let (other, _) = left_behind(&p);
    fs::write(p.join("unrelated.txt"), "keep").unwrap();
    let wrong = "0".repeat(32);
    assert!(
        remove_among(&p, &name, &wrong, &none)
            .unwrap_err()
            .contains("token")
    );
    assert!(remove_among(&p, &name, "short", &none).is_err());
    assert!(p.join(&name).exists());
    match remove_among(&p, &name, &token, &none).unwrap() {
        Discard::Removed { files, .. } => assert_eq!(files, 2),
        other => panic!("{other:?}"),
    }
    assert!(!p.join(&name).exists());
    assert!(p.join(&other).exists() && p.join("unrelated.txt").exists());
    let l = list_among(&p, &none).unwrap();
    assert_eq!(l.leftovers.len(), 1);
    assert_eq!(l.leftovers[0].name, other);
}

#[test]
fn links_foreign_folders_and_bad_markers_are_kept() {
    let (_t, p) = parent();
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("precious"), "x").unwrap();
    // A link named like a session folder, pointing elsewhere.
    std::os::unix::fs::symlink(outside.path(), p.join("session-00000000000000aa")).unwrap();
    // A folder with no marker.
    fs::create_dir(p.join("session-00000000000000bb")).unwrap();
    // A folder whose marker is a link to a real token file.
    let (linked, token) = left_behind(&p);
    fs::write(outside.path().join("token"), format!("{token}\n")).unwrap();
    fs::remove_file(p.join(&linked).join(MARKER)).unwrap();
    std::os::unix::fs::symlink(outside.path().join("token"), p.join(&linked).join(MARKER)).unwrap();
    // A folder whose marker is not a token.
    let (bad, _) = left_behind(&p);
    fs::write(p.join(&bad).join(MARKER), "not a token\n").unwrap();
    // A name that only starts like one.
    fs::create_dir(p.join("session-xyz")).unwrap();
    age(&p);
    let l = list_among(&p, &none).unwrap();
    assert!(l.leftovers.is_empty(), "{l:?}");
    assert!(kept_reason(&l, "session-00000000000000aa").contains("link"));
    assert!(kept_reason(&l, "session-00000000000000bb").contains("marker"));
    assert!(kept_reason(&l, &linked).contains("marker"));
    assert!(kept_reason(&l, &bad).contains("marker"));
    assert!(kept_reason(&l, "session-xyz").contains("name"));
    assert!(l.kept.iter().all(|k| k.status == Status::NotASession));
    assert!(remove_among(&p, "session-00000000000000aa", &token, &none).is_err());
    assert!(remove_among(&p, &linked, &token, &none).is_err());
    assert!(remove_among(&p, "../x", &token, &none).is_err());
    assert!(outside.path().join("precious").exists());
}

#[test]
fn a_missing_parent_lists_nothing_and_a_shared_parent_is_refused() {
    let (_t, p) = parent();
    assert_eq!(
        list_among(&p.join("none"), &none).unwrap(),
        Listing::default()
    );
    fs::set_permissions(&p, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(list_among(&p, &none).is_err());
    fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
}

/// A `sleep` this user may run but not read: Linux then forbids looking into
/// the process, as it does for ssh-agent.
fn unreadable_sleep(dir: &Path) -> PathBuf {
    let path = dir.join("sleep");
    fs::copy("/bin/sleep", &path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o111)).unwrap();
    path
}

/// Waits until `pid` has exec'd (its name is `sleep`).
fn wait_for_sleep(pid: u32) {
    for _ in 0..100 {
        if fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|n| n.trim() == "sleep") {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("sleep did not start");
}

#[test]
fn a_process_that_cannot_be_checked_keeps_the_folder_whenever_it_started() {
    let (_t, p) = parent();
    let bin = tempfile::tempdir().unwrap();
    let sleep = unreadable_sleep(bin.path());
    let start = |dir: &Path| {
        let mut c = std::process::Command::new(&sleep);
        c.arg("30").current_dir(dir);
        // A process another test forks at this moment holds the copy open for
        // writing until it execs ("text file busy").
        let mut spawned = c.spawn();
        for _ in 0..50 {
            match &spawned {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {}
                _ => break,
            }
            std::thread::sleep(Duration::from_millis(20));
            spawned = c.spawn();
        }
        let child = Sleeper(spawned.unwrap());
        wait_for_sleep(child.pid());
        // The condition under test, not a guess about it.
        let e = fs::read_link(format!("/proc/{}/cwd", child.pid())).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        child
    };
    // Started before the folder exists, and not in it: still no proof.
    let older = start(Path::new("/"));
    let (name, token) = left_behind(&p);
    // Really works in the folder, and cannot be seen to.
    let inside = start(&p.join(&name).join("scratch"));
    for child in [&older, &inside] {
        let pid = child.pid();
        let only = |q: u32| q == pid;
        let l = list_among(&p, &only).unwrap();
        assert!(l.leftovers.is_empty(), "{l:?}");
        assert!(
            kept_reason(&l, &name).contains(&format!("process {pid} (sleep) cannot be checked")),
            "{l:?}"
        );
        assert_eq!(l.kept[0].status, Status::NotEstablished);
        assert!(l.kept[0].uncheckable && l.kept[0].counts.unwrap().files == 2);
        let refused = remove_among(&p, &name, &token, &only).unwrap_err();
        assert!(refused.contains("cannot be checked"), "{refused}");
    }
    // The entry points people use look at every process.
    assert!(list_leftovers(&p).unwrap().leftovers.is_empty());
    assert!(remove_leftover(&p, &name, &token).is_err());
    assert!(p.join(&name).join("scratch/retroarch.log").exists());
    // Once they have ended, they no longer keep it.
    let gone = [older.pid(), inside.pid()];
    drop((older, inside));
    let l = list_among(&p, &|q| gone.contains(&q)).unwrap();
    assert_eq!(l.leftovers.len(), 1, "{l:?}");
}

#[test]
fn a_process_that_can_be_checked_and_does_not_use_the_folder_does_not_keep_it() {
    let (_t, p) = parent();
    let (name, _) = left_behind(&p);
    let child = Sleeper::start(|c| {
        c.current_dir("/");
    });
    let pid = child.pid();
    wait_for_sleep(pid);
    let l = list_among(&p, &|q| q == pid).unwrap();
    assert_eq!(l.leftovers.len(), 1, "{l:?}");
    assert_eq!(l.leftovers[0].name, name);
}

#[test]
fn an_ended_process_that_is_not_reaped_does_not_keep_the_folder() {
    let (_t, p) = parent();
    let (_, _) = left_behind(&p);
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    let zombie = || {
        fs::read_to_string(format!("/proc/{pid}/status"))
            .unwrap()
            .contains("State:\tZ")
    };
    while !zombie() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let l = list_among(&p, &|q| q == pid);
    child.wait().unwrap();
    assert_eq!(l.unwrap().leftovers.len(), 1);
}

#[test]
fn another_mount_namespace_is_judged_by_where_its_mounts_show_the_folder() {
    let place = Place {
        device: "8:1".into(),
        on_device: "/home/u/cf/session-1".into(),
    };
    let mount = |device: &str, root: &str, point: &str| Mount {
        device: device.into(),
        root: root.into(),
        point: point.into(),
    };
    // Not shown: another part of the disk, another disk, a longer name.
    for m in [
        mount("8:1", "/opt/app", "/config"),
        mount("8:2", "/", "/"),
        mount("8:1", "/home/u/cf/session-10", "/x"),
    ] {
        assert!(place.seen_at(&[m]).is_empty());
    }
    // Shown whole, at another path, and only a part of it.
    for (m, at) in [
        (mount("8:1", "/", "/"), "/home/u/cf/session-1"),
        (mount("8:1", "/home", "/data"), "/data/u/cf/session-1"),
        (mount("8:1", "/home/u/cf/session-1/scratch", "/s"), "/s"),
    ] {
        assert_eq!(place.seen_at(&[m]), [PathBuf::from(at)]);
    }
}

#[test]
fn a_folder_is_found_in_this_process_own_mounts() {
    let (_t, p) = parent();
    let place = Place::of(&p).unwrap();
    let ours = mounts(Path::new("/proc/self")).unwrap();
    assert!(place.seen_at(&ours).contains(&p));
}

#[test]
fn a_sweep_counts_only_folders_that_are_really_gone() {
    let (_t, p) = parent();
    let (name, _) = left_behind(&p);
    let all = |_: &Path| true;
    // Reading only: nothing is removed, nothing offered is reported.
    let looked = sweep_among(&p, &none, &all, false).unwrap();
    assert_eq!((looked.cleared, looked.still_here.len()), (0, 0));
    assert!(p.join(&name).exists());
    // Removing: gone, and counted.
    let swept = sweep_among(&p, &none, &all, true).unwrap();
    assert_eq!((swept.cleared, swept.still_here.len()), (1, 0));
    assert!(!p.join(&name).exists());
    // A folder the picker does not want is never touched.
    let (other, _) = left_behind(&p);
    let swept = sweep_among(&p, &none, &|_: &Path| false, true).unwrap();
    assert_eq!((swept.cleared, swept.still_here.len()), (0, 0));
    assert!(p.join(&other).exists());
}

#[test]
fn a_sweep_reports_a_locked_session_a_recent_folder_and_an_uncheckable_process() {
    let (_t, p) = parent();
    let all = |_: &Path| true;
    // A running session holds its lock.
    let live = ScratchFolder::create(&p).unwrap();
    age(live.folder());
    let swept = sweep_among(&p, &none, &all, true).unwrap();
    assert_eq!(swept.cleared, 0);
    assert!(
        swept.still_here[0]
            .reason
            .contains("running Cheat Finder session")
    );
    // Once its finder is gone, the same (old) folder is cleared.
    drop(live);
    assert_eq!(sweep_among(&p, &none, &all, true).unwrap().cleared, 1);
    // Recently changed: kept, with the reason.
    let fresh = ScratchFolder::create(&p).unwrap();
    drop(fresh);
    let recent = sweep_among(&p, &none, &all, true).unwrap();
    assert_eq!(recent.cleared, 0);
    assert!(recent.still_here[0].reason.contains("may still be in use"));
    // A process that cannot be checked keeps an old folder, and says so.
    let (name, _) = left_behind(&p);
    let bin = tempfile::tempdir().unwrap();
    let sleep = unreadable_sleep(bin.path());
    let mut child = None;
    for _ in 0..50 {
        match std::process::Command::new(&sleep).arg("30").spawn() {
            Ok(c) => {
                child = Some(Sleeper(c));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e}"),
        }
    }
    let child = child.unwrap();
    wait_for_sleep(child.pid());
    let pid = child.pid();
    let swept = sweep_among(&p, &|q| q == pid, &all, true).unwrap();
    let here = swept.still_here.iter().find(|h| h.name == name).unwrap();
    assert!(
        here.uncheckable && here.reason.contains("cannot be checked"),
        "{here:?}"
    );
    assert_eq!(swept.cleared, 0);
    assert!(p.join(&name).exists());
}
