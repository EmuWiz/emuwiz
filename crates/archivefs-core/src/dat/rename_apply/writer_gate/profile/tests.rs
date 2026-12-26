use super::*;
use crate::dat::rename_apply::writer_gate::tests::{add_process, fake_table};
use std::os::unix::fs::symlink;

struct Fixture {
    table: tempfile::TempDir,
    ours: tempfile::TempDir,
    peer: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let f = Self {
            table: fake_table("emuwiz-gui", 4_800_002, "82"),
            ours: tempfile::tempdir().unwrap(),
            peer: tempfile::tempdir().unwrap(),
        };
        for home in [f.ours.path(), f.peer.path()] {
            std::fs::create_dir_all(home.join(".config/emuwiz")).unwrap();
            std::fs::create_dir_all(home.join(".local/share/emuwiz/rename-transactions")).unwrap();
        }
        configure_process(f.table.path(), 4_800_002, f.peer.path());
        let own = std::process::id();
        add_process(f.table.path(), "emuwiz-gui", own, "83");
        std::fs::write(
            f.table.path().join(own.to_string()).join("cmdline"),
            b"emuwiz-gui\0",
        )
        .unwrap();
        f
    }

    fn process(&self) -> PathBuf {
        self.table.path().join("4800002")
    }

    fn env(&self) -> Environment {
        vec![("HOME".into(), self.ours.path().into())]
    }

    fn isolated(&self) -> bool {
        isolated(self.table.path(), 4_800_002, &self.env(), || {}).is_some()
    }

    fn peer_env(&self, extra: &str) {
        std::fs::write(
            self.process().join("environ"),
            format!("HOME={}\0{extra}", self.peer.path().display()),
        )
        .unwrap();
    }
}

pub(crate) fn configure_process(root: &Path, pid: u32, home: &Path) {
    let process = root.join(pid.to_string());
    std::fs::write(
        process.join("environ"),
        format!("HOME={}\0", home.display()),
    )
    .unwrap();
    std::fs::write(process.join("cmdline"), b"emuwiz-gui\0").unwrap();
    std::fs::create_dir(process.join("fd")).unwrap();
    symlink(home, process.join("cwd")).unwrap();
    std::fs::create_dir(process.join("ns")).unwrap();
    symlink(
        std::fs::read_link("/proc/self/ns/mnt").unwrap(),
        process.join("ns/mnt"),
    )
    .unwrap();
    symlink("/", process.join("root")).unwrap();
}

#[test]
fn separate_profiles_have_verified_disjoint_state() {
    let f = Fixture::new();
    assert!(f.isolated());
    // Explicit overrides alone cannot hide the historical HOME profile.
    let mut ours = f.env();
    ours.push((
        "EMUWIZ_DATA_HOME".into(),
        f.peer.path().join(".local/share/emuwiz").into(),
    ));
    assert!(isolated(f.table.path(), 4_800_002, &ours, || {}).is_none());
}

#[test]
fn different_home_with_shared_data_or_config_is_not_isolated() {
    let f = Fixture::new();
    for (key, tail) in [
        ("EMUWIZ_DATA_HOME", ".local/share/emuwiz"),
        ("EMUWIZ_CONFIG_HOME", ".config/emuwiz"),
    ] {
        f.peer_env(&format!("{key}={}\0", f.ours.path().join(tail).display()));
        assert!(!f.isolated(), "{key}");
    }
    f.peer_env(&format!(
        "XDG_DATA_HOME={}\0",
        f.ours.path().join(".local/share").display()
    ));
    assert!(!f.isolated());
}

#[test]
fn unreadable_incomplete_and_ambiguous_environment_fails_closed() {
    let f = Fixture::new();
    let path = f.process().join("environ");
    std::fs::remove_file(&path).unwrap();
    // EISDIR is deterministic even when tests run as root.
    std::fs::create_dir(&path).unwrap();
    assert!(!f.isolated());
    std::fs::remove_dir(&path).unwrap();
    for bytes in [
        b"HOME=/elsewhere".as_slice(),
        b"HOME=/a\0HOME=/b\0",
        b"HOME=relative\0",
        b"XDG_DATA_HOME=/a\0",
    ] {
        std::fs::write(&path, bytes).unwrap();
        assert!(!f.isolated());
    }
}

#[test]
fn aliases_overlaps_and_shared_database_inodes_fail_closed() {
    let f = Fixture::new();
    let ours = f.ours.path().join(".local/share/emuwiz");
    let alias = f.peer.path().join("alias");
    symlink(&ours, &alias).unwrap();
    f.peer_env(&format!("EMUWIZ_DATA_HOME={}\0", alias.display()));
    assert!(!f.isolated());
    for path in [
        ours.clone(),
        ours.join("nested"),
        f.ours.path().to_path_buf(),
    ] {
        f.peer_env(&format!("EMUWIZ_DATA_HOME={}\0", path.display()));
        assert!(!f.isolated());
    }
    f.peer_env("");
    let peer_data = f.peer.path().join(".local/share/emuwiz");
    symlink(&ours, peer_data.join("shared-journals")).unwrap();
    assert!(!f.isolated());
    std::fs::remove_file(peer_data.join("shared-journals")).unwrap();
    std::fs::write(ours.join("library.sqlite3"), b"synthetic database").unwrap();
    std::fs::hard_link(
        ours.join("library.sqlite3"),
        peer_data.join("library.sqlite3"),
    )
    .unwrap();
    assert!(!f.isolated());
}

#[test]
fn shared_open_journal_and_unknown_command_line_fail_closed() {
    let f = Fixture::new();
    let journal = f.ours.path().join(".local/share/emuwiz/journal");
    std::fs::write(&journal, b"synthetic journal").unwrap();
    symlink(&journal, f.process().join("fd/3")).unwrap();
    assert!(!f.isolated());
    std::fs::remove_file(f.process().join("fd/3")).unwrap();
    assert!(f.isolated());
    for bytes in [
        b"emuwiz-gui\0--data-home=/shared\0".as_slice(),
        b"emuwiz-cli\0undo\0/shared/journal\0",
    ] {
        std::fs::write(f.process().join("cmdline"), bytes).unwrap();
        assert!(!f.isolated());
    }
    std::fs::remove_file(f.process().join("cmdline")).unwrap();
    assert!(!f.isolated());
}

#[test]
fn exit_pid_reuse_and_exec_during_inspection_invalidate_isolation() {
    for condition in ["exit", "reuse", "exec"] {
        let f = Fixture::new();
        assert!(f.isolated());
        let result = isolated(f.table.path(), 4_800_002, &f.env(), || match condition {
            "exit" => std::fs::remove_dir_all(f.process()).unwrap(),
            "reuse" => std::fs::write(
                f.process().join("stat"),
                "4800002 (emuwiz-gui) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 999 0 0",
            )
            .unwrap(),
            "exec" => {
                let exe = f.table.path().join("replacement");
                std::fs::write(&exe, b"replacement").unwrap();
                std::fs::remove_file(f.process().join("exe")).unwrap();
                symlink(exe, f.process().join("exe")).unwrap();
            }
            _ => unreachable!(),
        });
        assert!(result.is_none(), "{condition}");
    }
}

#[test]
fn changed_tree_and_unreadable_fd_table_invalidate_isolation() {
    let f = Fixture::new();
    assert!(
        isolated(f.table.path(), 4_800_002, &f.env(), || {
            symlink(
                f.ours.path(),
                f.peer.path().join(".local/share/emuwiz/shared"),
            )
            .unwrap();
        })
        .is_none()
    );
    std::fs::remove_file(f.peer.path().join(".local/share/emuwiz/shared")).unwrap();
    std::fs::remove_dir(f.process().join("fd")).unwrap();
    std::fs::write(f.process().join("fd"), b"unreadable as a directory").unwrap();
    assert!(!f.isolated());
}

#[test]
fn replacement_process_with_same_pid_start_tick_and_executable_is_not_isolated() {
    let f = Fixture::new();
    assert!(
        isolated(f.table.path(), 4_800_002, &f.env(), || {
            let old = f.table.path().join("exited-process");
            std::fs::rename(f.process(), &old).unwrap();
            std::fs::create_dir(f.process()).unwrap();
            std::fs::copy(old.join("stat"), f.process().join("stat")).unwrap();
            symlink(
                std::fs::read_link(old.join("exe")).unwrap(),
                f.process().join("exe"),
            )
            .unwrap();
            configure_process(f.table.path(), 4_800_002, f.peer.path());
        })
        .is_none()
    );
}

#[test]
fn namespace_chroot_and_command_changes_invalidate_evidence() {
    for condition in ["namespace", "chroot", "command"] {
        let f = Fixture::new();
        assert!(
            isolated(f.table.path(), 4_800_002, &f.env(), || {
                match condition {
                    "namespace" => {
                        std::fs::remove_file(f.process().join("ns/mnt")).unwrap();
                        symlink("mnt:[different]", f.process().join("ns/mnt")).unwrap();
                    }
                    "chroot" => {
                        std::fs::remove_file(f.process().join("root")).unwrap();
                        symlink(f.peer.path(), f.process().join("root")).unwrap();
                    }
                    "command" => {
                        std::fs::write(f.process().join("cmdline"), b"emuwiz-gui\0/shared\0")
                            .unwrap()
                    }
                    _ => unreachable!(),
                }
            })
            .is_none(),
            "{condition}"
        );
    }
}

#[test]
fn home_alone_without_verified_profile_directories_is_insufficient() {
    let f = Fixture::new();
    std::fs::remove_dir_all(f.peer.path().join(".config")).unwrap();
    assert!(!f.isolated());
    std::fs::create_dir_all(f.peer.path().join(".config/emuwiz")).unwrap();
    std::fs::remove_dir_all(f.peer.path().join(".local/share")).unwrap();
    assert!(!f.isolated());
}

#[test]
fn duplicate_canonical_roots_from_xdg_and_home_remain_isolated() {
    let f = Fixture::new();
    f.peer_env(&format!(
        "XDG_CONFIG_HOME={}\0XDG_DATA_HOME={}\0",
        f.peer.path().join(".config").display(),
        f.peer.path().join(".local/share").display()
    ));
    assert!(f.isolated());
}

#[test]
fn equal_root_inodes_with_different_mount_contexts_are_not_isolated() {
    for changed_during_inspection in [false, true] {
        let f = Fixture::new();
        assert!(f.isolated());
        let mut peer_observations = 0;
        let result = isolated_in_context(
            f.table.path(),
            4_800_002,
            &f.env(),
            || {},
            |path| {
                let mut observed = root_context(path)?;
                if path == f.process().join("root") {
                    peer_observations += 1;
                    if !changed_during_inspection || peer_observations == 2 {
                        // Simulate a different mount object exposing the same
                        // device/inode. No privileged mount or real data is used.
                        observed.identity.2 += 1;
                    }
                }
                Some(observed)
            },
        );
        assert!(
            result.is_none(),
            "changed during inspection: {changed_during_inspection}"
        );
    }
}

/// A real library's data folder holds far more files than the peer walk's
/// cap. Before this, that made every development copy of EmuWiz a possible
/// second writer that closed the journal gate of the real instance.
#[test]
fn a_very_large_own_profile_does_not_stop_a_separate_profile_being_proven() {
    let f = Fixture::new();
    let cache = f.ours.path().join(".local/share/emuwiz/cheat-sources");
    std::fs::create_dir_all(&cache).unwrap();
    for n in 0..(16_384 + 200) {
        std::fs::write(cache.join(format!("{n}.jpg")), b"x").unwrap();
    }
    assert!(f.isolated(), "own profile size must not matter");
}

/// What the bounded own-profile view still refuses: a root or a top-level
/// entry that is itself an alias.
#[test]
fn an_aliased_own_profile_entry_still_fails_closed() {
    let f = Fixture::new();
    let data = f.ours.path().join(".local/share/emuwiz");
    symlink(f.peer.path(), data.join("peer-link")).unwrap();
    assert!(!f.isolated());
}

/// An XDG variable set to its own default location names the same folder
/// twice; that is one folder, not an alias, so a separate profile is still
/// recognised (a distinct path to the same inode is refused, as above).
#[test]
fn the_same_own_root_named_twice_is_one_root_not_an_alias() {
    let f = Fixture::new();
    let home = f.ours.path();
    let env: Environment = vec![
        ("HOME".into(), home.into()),
        ("XDG_CONFIG_HOME".into(), home.join(".config").into()),
        ("XDG_DATA_HOME".into(), home.join(".local/share").into()),
    ];
    assert!(isolated(f.table.path(), 4_800_002, &env, || {}).is_some());
}

/// The folders that hold journals and Undo records stay fully inspected even
/// though the rest of the own profile is not walked.
#[test]
fn an_alias_inside_the_own_journal_folder_still_fails_closed() {
    let f = Fixture::new();
    let journals = f
        .ours
        .path()
        .join(".local/share/emuwiz/rename-transactions");
    std::fs::create_dir_all(journals.join("2026")).unwrap();
    assert!(f.isolated());
    symlink(
        f.peer.path().join(".local/share/emuwiz"),
        journals.join("2026/shared"),
    )
    .unwrap();
    assert!(!f.isolated());
}

/// A folder that is not on the explicit bulky list is walked in full, whatever
/// it is called, so a new or oddly named folder cannot hide an alias.
#[test]
fn an_alias_in_an_unknown_named_own_folder_fails_closed() {
    let f = Fixture::new();
    let odd = f.ours.path().join(".local/share/emuwiz/misc-state/deep");
    std::fs::create_dir_all(&odd).unwrap();
    assert!(f.isolated());
    symlink(
        f.peer.path().join(".local/share/emuwiz"),
        odd.join("shared"),
    )
    .unwrap();
    assert!(!f.isolated());
}

/// A listed bulky folder is skipped, which is what keeps a real library's
/// data folder provable.
#[test]
fn a_listed_bulky_folder_is_not_walked() {
    let f = Fixture::new();
    let covers = f.ours.path().join(".local/share/emuwiz/cheat-sources/pack");
    std::fs::create_dir_all(&covers).unwrap();
    symlink(f.peer.path(), covers.join("link")).unwrap();
    assert!(f.isolated());
}

/// An anonymous memory file kept open by a software graphics driver (kernel
/// name "/memfd:... (deleted)", link count 0) has no path to compare: it is not
/// a shared file, so it does not make a separate profile look shared.
#[test]
fn an_open_deleted_memory_file_does_not_stop_a_separate_profile_being_proven() {
    use std::os::fd::{FromRawFd, OwnedFd};
    let f = Fixture::new();
    // SAFETY: a plain syscall; the result is a descriptor owned here.
    let raw = unsafe { libc::memfd_create(c"allocation fd".as_ptr(), 0) };
    assert!(raw >= 0, "memfd_create");
    // SAFETY: `raw` is a fresh descriptor that nothing else owns.
    let _memory = unsafe { OwnedFd::from_raw_fd(raw) };
    symlink(format!("/proc/self/fd/{raw}"), f.process().join("fd/4")).unwrap();
    assert!(std::fs::canonicalize(f.process().join("fd/4")).is_err());
    assert!(f.isolated(), "a nameless memory file is not a shared file");
    // If this process cannot prove what a memory file's device is, nothing
    // is excused.
    MEMFD_PROBE_FAILS.with(|fails| fails.set(true));
    assert!(!f.isolated(), "without the probe the handle is unknown");
    MEMFD_PROBE_FAILS.with(|fails| fails.set(false));
}

/// A file that was opened and then deleted keeps its inode: if it was one of
/// ours before a rename replaced it, the peer can still write it. Only a
/// memory file is excused, never a deleted file on a real filesystem.
#[test]
fn an_open_deleted_regular_file_is_never_excused_as_a_memory_file() {
    let f = Fixture::new();
    let folder = tempfile::tempdir().unwrap();
    let doomed = folder.path().join("journal-old");
    std::fs::write(&doomed, b"synthetic journal").unwrap();
    let open = std::fs::File::open(&doomed).unwrap();
    std::fs::remove_file(&doomed).unwrap();
    symlink(
        format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&open)),
        f.process().join("fd/6"),
    )
    .unwrap();
    assert!(std::fs::canonicalize(f.process().join("fd/6")).is_err());
    assert!(!f.isolated(), "a deleted regular file stays unknown");
}

/// A dangling name with nothing open behind it is unknown too.
#[test]
fn an_unresolvable_name_with_no_open_file_is_unknown() {
    let f = Fixture::new();
    symlink("/definitely/not/here (deleted)", f.process().join("fd/5")).unwrap();
    assert!(!f.isolated());
}

/// Both programs are at work: files come and go in both profiles, and in the
/// peer's open files, between the readings. Nothing of that is shared.
#[test]
fn separate_profiles_whose_files_change_while_they_are_read_stay_separate() {
    let f = Fixture::new();
    let theirs = f.peer.path().join(".local/share/emuwiz");
    let ours = f.ours.path().join(".local/share/emuwiz");
    std::fs::write(theirs.join("library.sqlite3-journal"), b"theirs").unwrap();
    symlink(
        theirs.join("library.sqlite3-journal"),
        f.process().join("fd/7"),
    )
    .unwrap();
    let result = isolated(f.table.path(), 4_800_002, &f.env(), || {
        std::fs::remove_file(f.process().join("fd/7")).unwrap();
        std::fs::remove_file(theirs.join("library.sqlite3-journal")).unwrap();
        std::fs::write(theirs.join("scan"), b"new").unwrap();
        symlink(theirs.join("scan"), f.process().join("fd/8")).unwrap();
        std::fs::write(ours.join("rename-transactions/1.json"), b"ours").unwrap();
    });
    assert!(result.is_some());
}

#[test]
fn a_file_of_ours_opened_between_the_readings_is_a_conflict() {
    let f = Fixture::new();
    let journal = f.ours.path().join(".local/share/emuwiz/journal");
    std::fs::write(&journal, b"synthetic journal").unwrap();
    let result = examine(
        f.table.path(),
        4_800_002,
        &f.env(),
        || symlink(&journal, f.process().join("fd/9")).unwrap(),
        root_context,
    );
    assert!(matches!(result, Err(Conflict(_))), "{result:?}");
}
