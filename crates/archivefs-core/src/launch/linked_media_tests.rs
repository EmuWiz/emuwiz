use super::*;
use std::os::unix::fs::symlink;

/// A scratch library: `library/<system>/` holds the links, `store/` the real
/// files (another place, as on another drive), `data/` the managed root.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in [
            "library/psx",
            "library/saturn",
            "store",
            "elsewhere",
            "data",
        ] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        Self { _dir: dir, root }
    }

    fn p(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn managed(&self) -> PathBuf {
        self.p("data/linked-launch")
    }

    /// A strict two-track PlayStation disc (data then audio) in `folder`.
    fn psx_disc(&self, folder: &str, title: &str) -> PathBuf {
        let folder = self.p(folder);
        fs::create_dir_all(&folder).unwrap();
        let one = format!("{title} (Track 1).bin");
        let two = format!("{title} (Track 2).bin");
        fs::write(folder.join(&one), vec![1_u8; 2352 * 2]).unwrap();
        fs::write(folder.join(&two), vec![2_u8; 2352 * 2]).unwrap();
        let cue = folder.join(format!("{title}.cue"));
        fs::write(
            &cue,
            format!(
                "FILE \"{one}\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n\
                 FILE \"{two}\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n"
            ),
        )
        .unwrap();
        cue
    }

    /// A one-track Saturn disc (data first) in `folder`.
    fn saturn_disc(&self, folder: &str, title: &str) -> PathBuf {
        let folder = self.p(folder);
        let bin = format!("{title}.bin");
        fs::write(folder.join(&bin), vec![3_u8; 2352 * 2]).unwrap();
        let cue = folder.join(format!("{title}.cue"));
        fs::write(
            &cue,
            format!("FILE \"{bin}\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n"),
        )
        .unwrap();
        cue
    }

    fn link(&self, relative: &str, target: &Path) -> PathBuf {
        let path = self.p(relative);
        symlink(target, &path).unwrap();
        path
    }

    fn listing(&self, relative: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.p(relative))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn a_linked_playstation_cue_launches_from_a_layout_of_links_to_its_real_tracks() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Real Game");
    let link = f.link("library/psx/Real Game (Europe).cue", &cue);
    let store_before = f.listing("store");
    let library_before = f.listing("library/psx");

    let media = resolve_linked_media(&link)
        .unwrap()
        .expect("a linked sheet");
    assert_eq!(media.kind, DescriptorKind::Cue);
    assert_eq!(media.descriptor.real, cue);
    let names: Vec<_> = media
        .members()
        .map(|(name, real)| (name.to_path_buf(), real.to_path_buf()))
        .collect();
    assert_eq!(
        names,
        vec![
            (
                PathBuf::from("Real Game (Track 1).bin"),
                f.p("store/Real Game (Track 1).bin")
            ),
            (
                PathBuf::from("Real Game (Track 2).bin"),
                f.p("store/Real Game (Track 2).bin")
            ),
        ]
    );

    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    // The launch file keeps the library link's own name (saves keep theirs).
    assert_eq!(
        staged.launch_path.file_name().unwrap(),
        "Real Game (Europe).cue"
    );
    let launch = fs::symlink_metadata(&staged.launch_path).unwrap();
    assert!(
        launch.file_type().is_file(),
        "a small managed copy, never a link"
    );
    assert_eq!(
        fs::read(&staged.launch_path).unwrap(),
        fs::read(&cue).unwrap()
    );
    for (name, real) in media.members() {
        let entry = staged.dir.join(name);
        assert!(
            fs::symlink_metadata(&entry)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&entry).unwrap(), real);
    }
    recheck_linked_media(&staged).unwrap();
    // Nothing was written beside the target or beside the link.
    assert_eq!(f.listing("store"), store_before);
    assert_eq!(f.listing("library/psx"), library_before);

    let dir = staged.dir.clone();
    let report = retire_linked_media(staged);
    assert!(report.kept.is_empty(), "{report:?}");
    assert!(!dir.exists());
    // The real files and the library link are untouched.
    assert_eq!(f.listing("store"), store_before);
    assert_eq!(fs::read_link(&link).unwrap(), cue);
}

#[test]
fn a_linked_saturn_cue_is_read_with_the_library_folders_system_rules() {
    let f = Fixture::new();
    let cue = f.saturn_disc("store", "Saturn Game");
    let link = f.link("library/saturn/Saturn Game.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    assert_eq!(media.members.len(), 1);
    assert_eq!(media.members[0].real, f.p("store/Saturn Game.bin"));
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    recheck_linked_media(&staged).unwrap();
    retire_linked_media(staged);
}

#[test]
fn a_linked_multi_disc_list_resolves_each_disc_and_a_disc_that_is_itself_a_link() {
    let f = Fixture::new();
    let one = f.psx_disc("store/Big Game", "Big Game (Disc 1)");
    // Disc 2 lives elsewhere and is reached through a link beside the list.
    let two = f.psx_disc("elsewhere", "Big Game (Disc 2)");
    symlink(&two, f.p("store/Big Game/Big Game (Disc 2).cue")).unwrap();
    let list = f.p("store/Big Game/Big Game.m3u");
    fs::write(&list, "Big Game (Disc 1).cue\nBig Game (Disc 2).cue\n").unwrap();
    let link = f.link("library/psx/Big Game.m3u", &list);

    let media = resolve_linked_media(&link).unwrap().unwrap();
    assert_eq!(media.kind, DescriptorKind::M3u);
    let reals: Vec<_> = media.members.iter().map(|m| m.real.clone()).collect();
    assert_eq!(
        reals,
        vec![
            one.clone(),
            f.p("store/Big Game/Big Game (Disc 1) (Track 1).bin"),
            f.p("store/Big Game/Big Game (Disc 1) (Track 2).bin"),
            two.clone(),
            f.p("elsewhere/Big Game (Disc 2) (Track 1).bin"),
            f.p("elsewhere/Big Game (Disc 2) (Track 2).bin"),
        ]
    );
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    assert_eq!(
        fs::read_to_string(&staged.launch_path).unwrap(),
        "Big Game (Disc 1).cue\nBig Game (Disc 2).cue\n"
    );
    // Disc 2's tracks sit beside disc 2's sheet in the layout, so the
    // emulator finds them however it reads the sheet.
    assert_eq!(
        fs::read_link(staged.dir.join("Big Game (Disc 2) (Track 1).bin")).unwrap(),
        f.p("elsewhere/Big Game (Disc 2) (Track 1).bin")
    );
    recheck_linked_media(&staged).unwrap();
    retire_linked_media(staged);
}

#[test]
fn a_missing_track_is_refused_by_name_and_the_game_plays_again_once_it_returns() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Gone Track");
    let link = f.link("library/psx/Gone Track.cue", &cue);
    let track = f.p("store/Gone Track (Track 2).bin");
    let kept = f.p("store-aside.bin");
    fs::rename(&track, &kept).unwrap();
    let refusal = resolve_linked_media(&link).unwrap_err();
    assert!(refusal.contains("Gone Track (Track 2).bin"), "{refusal}");

    // The source comes back: nothing to reset, the next launch works.
    fs::rename(&kept, &track).unwrap();
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    recheck_linked_media(&staged).unwrap();
    retire_linked_media(staged);
}

#[test]
fn a_broken_or_missing_descriptor_link_is_refused_with_its_cause() {
    let f = Fixture::new();
    let link = f.link("library/psx/Nowhere.cue", &f.p("store/missing/Nowhere.cue"));
    let refusal = resolve_linked_media(&link).unwrap_err();
    assert!(refusal.contains("Nowhere.cue"), "{refusal}");
    // A plain (non-link) sheet is not this module's: launched as before.
    let plain = f.psx_disc("library/psx", "Plain");
    assert_eq!(resolve_linked_media(&plain).unwrap(), None);
}

#[test]
fn a_list_naming_a_disc_outside_its_folder_is_refused() {
    let f = Fixture::new();
    f.psx_disc("elsewhere", "Escape");
    fs::create_dir_all(f.p("store/List")).unwrap();
    let list = f.p("store/List/Escape.m3u");
    fs::write(&list, "../../elsewhere/Escape.cue\n").unwrap();
    let link = f.link("library/psx/Escape.m3u", &list);
    let refusal = resolve_linked_media(&link).unwrap_err();
    assert!(refusal.contains("outside its own folder"), "{refusal}");
}

#[test]
fn a_save_written_into_the_layout_survives_retirement_and_the_next_launch() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Saver");
    let link = f.link("library/psx/Saver.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    // An emulator that saves beside its content.
    fs::write(dir.join("Saver.mcd"), b"memory card").unwrap();
    let report = retire_linked_media(staged);
    assert!(dir.join("Saver.mcd").exists(), "{report:?}");
    assert!(!dir.join("Saver.cue").exists());

    // Same folder next time (stable path), the save still beside the game.
    let again = stage_linked_media(&f.managed(), &media).unwrap();
    assert_eq!(again.dir, dir);
    assert_eq!(fs::read(dir.join("Saver.mcd")).unwrap(), b"memory card");
    retire_linked_media(again);
    assert_eq!(fs::read(dir.join("Saver.mcd")).unwrap(), b"memory card");
}

#[test]
fn a_file_emuwiz_did_not_make_is_never_replaced() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Foreign");
    let link = f.link("library/psx/Foreign.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let dir = f.managed().join(layout_key(&link));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("Foreign (Track 1).bin"), b"not ours").unwrap();
    let refusal = stage_linked_media(&f.managed(), &media).unwrap_err();
    assert!(refusal.contains("did not put there"), "{refusal}");
    assert_eq!(
        fs::read(dir.join("Foreign (Track 1).bin")).unwrap(),
        b"not ours"
    );
}

#[test]
fn one_game_cannot_be_staged_twice_at_once_and_a_change_is_caught_before_start() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Twice");
    let link = f.link("library/psx/Twice.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let busy = stage_linked_media(&f.managed(), &media).unwrap_err();
    assert!(busy.contains("already starting or running"), "{busy}");

    fs::write(f.p("store/Twice (Track 2).bin"), vec![9_u8; 2352 * 3]).unwrap();
    let changed = recheck_linked_media(&staged).unwrap_err();
    assert!(changed.contains("Twice (Track 2).bin"), "{changed}");
    retire_linked_media(staged);
}

#[test]
fn layouts_left_by_a_crash_are_retired_from_their_own_record() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Crashed");
    let link = f.link("library/psx/Crashed.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    // The launch ended without retiring (the lock goes with the process).
    drop(staged);
    let report = retire_idle_linked_layouts(&f.managed());
    assert!(!dir.exists(), "{report:?}");
    // The real files are untouched.
    assert!(f.p("store/Crashed (Track 1).bin").is_file());
}

#[test]
fn an_arcade_sets_real_folder_is_offered_as_a_read_only_rom_path() {
    let f = Fixture::new();
    fs::write(f.p("store/game.zip"), b"PK\x05\x06set").unwrap();
    fs::write(f.p("store/parent.zip"), b"PK\x05\x06parent").unwrap();
    let link = f.link("library/psx/game.zip", &f.p("store/game.zip"));
    assert_eq!(linked_rompath(&link), Some(f.p("store")));
    assert_eq!(linked_rompath(&f.p("store/game.zip")), None);
}

#[test]
fn a_sheet_whose_tracks_sit_in_a_subfolder_is_refused_as_it_is_without_a_link() {
    // The strict sheet rule (tracks beside the sheet) is the same as for a
    // disc that is not linked; the refusal says which file and why.
    let f = Fixture::new();
    fs::create_dir_all(f.p("store/Tracks")).unwrap();
    fs::write(f.p("store/Tracks/Sub.bin"), vec![1_u8; 2352 * 2]).unwrap();
    let cue = f.p("store/Sub.cue");
    fs::write(
        &cue,
        "FILE \"Tracks/Sub.bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    let link = f.link("library/psx/Sub.cue", &cue);
    let refusal = resolve_linked_media(&link).unwrap_err();
    assert!(refusal.contains("Sub.cue cannot be played"), "{refusal}");
    assert!(refusal.contains("own folder"), "{refusal}");
}

#[test]
fn two_links_to_one_disc_get_separate_layouts_and_locks() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Shared");
    let a = f.link("library/psx/Shared A.cue", &cue);
    let b = f.link("library/psx/Shared B.cue", &cue);
    let first =
        stage_linked_media(&f.managed(), &resolve_linked_media(&a).unwrap().unwrap()).unwrap();
    let second =
        stage_linked_media(&f.managed(), &resolve_linked_media(&b).unwrap().unwrap()).unwrap();
    assert_ne!(first.dir, second.dir);
    assert_eq!(first.launch_path.file_name().unwrap(), "Shared A.cue");
    assert_eq!(second.launch_path.file_name().unwrap(), "Shared B.cue");
    retire_linked_media(first);
    retire_linked_media(second);
}

/// The identity a library link to a disc sheet gets, read the way the
/// scanner and the launch check read it.
fn linked_identity(
    link: &Path,
    platform: &str,
) -> crate::launch::planning::CanonicalIdentityStatus {
    let report = crate::game_identity::inspect_catalogued_game_identity_in_roots(
        link,
        Some(platform),
        &crate::scan_links::library_link_roots(link),
    );
    crate::launch::evidence_bridge::canonical_identity_from_game_report(&report).0
}

fn plain_identity(path: &Path, platform: &str) -> crate::launch::planning::CanonicalIdentityStatus {
    let report = crate::game_identity::inspect_catalogued_game_identity(path, Some(platform));
    crate::launch::evidence_bridge::canonical_identity_from_game_report(&report).0
}

#[test]
fn a_linked_disc_sheet_is_identified_exactly_as_its_real_sheet_is() {
    let f = Fixture::new();
    // PlayStation: a sheet and one cooked data track.
    fs::write(
        f.p("store/Synthetic.bin"),
        crate::synthetic_media::psx_iso(),
    )
    .unwrap();
    let psx = f.p("store/Synthetic.cue");
    fs::write(
        &psx,
        "FILE \"Synthetic.bin\" BINARY\n  TRACK 01 MODE1/2048\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    let psx_link = f.link("library/psx/Synthetic (Europe).cue", &psx);
    // Saturn: a sheet, a raw data track and an audio track.
    let mut saturn = PathBuf::new();
    for (name, bytes) in crate::synthetic_media::saturn_disc_set("Synthetic Saturn") {
        let path = f.p("store").join(&name);
        fs::write(&path, bytes).unwrap();
        if name.ends_with(".cue") {
            saturn = path;
        }
    }
    let saturn_link = f.link("library/saturn/Synthetic Saturn.cue", &saturn);

    for (real, link, platform) in [(&psx, &psx_link, "PSX"), (&saturn, &saturn_link, "Saturn")] {
        // What the real sheet's identity reading finds, the link's finds too
        // (the data track is found beside the REAL sheet).
        let values = |path: &Path, linked: bool| {
            let report = if linked {
                crate::game_identity::inspect_library_game_identity(path, Some(platform))
            } else {
                crate::game_identity::inspect_catalogued_game_identity(path, Some(platform))
            };
            report
                .evidence
                .iter()
                .map(|item| (item.kind, item.status, item.value.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(values(link, true), values(real, false), "{platform}");
        assert_eq!(
            linked_identity(link, platform),
            plain_identity(real, platform)
        );
    }
    // The PlayStation fixture is a disc EmuWiz fully identifies.
    assert!(
        matches!(
            linked_identity(&psx_link, "PSX"),
            crate::launch::planning::CanonicalIdentityStatus::Resolved(_)
        ),
        "the linked PlayStation disc is not identified"
    );
}

/// A child that was forked while the lock was held keeps its copy of the
/// descriptor until it ends (here made deliberate: close-on-exec is cleared).
fn child_holding_the_lock(lock: &fs::File, seconds: &str) -> std::process::Child {
    use std::os::unix::io::AsRawFd;
    use std::os::unix::process::CommandExt;
    let fd = lock.as_raw_fd();
    let mut command = std::process::Command::new("sleep");
    command.arg(seconds);
    // SAFETY: only async-signal-safe fcntl calls between fork and exec.
    unsafe {
        command.pre_exec(move || {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            Ok(())
        });
    }
    command.spawn().unwrap()
}

#[test]
fn a_lock_a_child_still_holds_a_copy_of_is_waited_for_not_mistaken_for_a_running_game() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Held");
    let link = f.link("library/psx/Held.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    let mut child = child_holding_the_lock(&staged._lock, "0.3");
    // The launch let go, but the child still holds a copy for a moment.
    drop(staged);
    let report = retire_idle_linked_layouts(&f.managed());
    let _ = child.wait();
    assert!(!dir.exists(), "{report:?}");
    assert!(report.busy.is_empty(), "{report:?}");
}

#[test]
fn a_lock_another_launch_really_holds_is_never_taken_and_is_reported_busy() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Running");
    let link = f.link("library/psx/Running.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    // Still held: the clean-up leaves it, and says so.
    let report = retire_idle_linked_layouts(&f.managed());
    assert!(staged.dir.exists());
    assert_eq!(report.busy, vec![staged.dir.clone()], "{report:?}");
    // A second launch of the same game is refused, after the short wait.
    let error = stage_linked_media(&f.managed(), &media).err().unwrap();
    assert!(error.contains("already starting or running"), "{error}");
}

/// EmuWiz died while the emulator went on: nothing holds the lock any more,
/// but the game is still running from its layout.
#[test]
fn a_layout_a_program_is_still_using_is_not_taken_after_emuwiz_died() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "StillRunning");
    let link = f.link("library/psx/StillRunning.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    // The emulator was given the layout's launch file on its command line.
    // This one looks at the machine's real processes.
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = Some(PathBuf::from("/proc")));
    let mut emulator = std::process::Command::new("sh")
        .args(["-c", "sleep 2; :"])
        .arg(&staged.launch_path)
        .spawn()
        .unwrap();
    // EmuWiz is gone: its lock with it, the layout not retired.
    drop(staged);
    let report = retire_idle_linked_layouts(&f.managed());
    assert!(dir.exists(), "{report:?}");
    assert_eq!(report.busy, vec![dir.clone()], "{report:?}");
    assert!(report.removed.is_empty(), "{report:?}");
    let _ = emulator.kill();
    let _ = emulator.wait();
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = None);
}

/// A made-up process folder: `processes` as (pid, command line, working
/// folder or None, start time in seconds since the epoch).
fn fake_proc(root: &Path, euid: u32, boot: u64, processes: &[(u32, &[u8], Option<&Path>, u64)]) {
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("stat"), format!("cpu 1 2 3\nbtime {boot}\n")).unwrap();
    // SAFETY: a plain system call with a constant argument.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).unwrap();
    for (pid, command, cwd, started) in processes {
        let base = root.join(pid.to_string());
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("fd")).unwrap();
        fs::write(
            base.join("status"),
            format!("Name:\tx\nUid:\t{euid}\t{euid}\t{euid}\t{euid}\n"),
        )
        .unwrap();
        // "pid (a b) S" then the fields up to 21, then field 22: the start
        // time in ticks since boot.
        let mut fields: Vec<String> = vec!["S".into()];
        fields.extend((4..=21).map(|n| n.to_string()));
        fields.push((started * ticks).to_string());
        fs::write(
            base.join("stat"),
            format!("{pid} (a b) {}\n", fields.join(" ")),
        )
        .unwrap();
        fs::write(base.join("cmdline"), command).unwrap();
        if let Some(cwd) = cwd {
            symlink(cwd, base.join("cwd")).unwrap();
        }
    }
}

/// What the process scan cannot determine counts as "in use", never as free;
/// a program that started before the layout was changed does not count for
/// the doubtful cases; one using the layout always does.
#[test]
fn what_the_process_scan_cannot_determine_counts_as_in_use() {
    use std::time::{Duration, UNIX_EPOCH};
    let f = Fixture::new();
    let dir = f.p("managed/0123456789abcdef");
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let boot = 1_000_000_u64;
    // The layout was last changed 500 s after boot; "started" below is
    // seconds after boot.
    let changed = Some(UNIX_EPOCH + Duration::from_secs(boot + 500));
    let probe = LayoutProbe {
        names: vec![dir.clone()],
        created: changed,
    };
    let scan =
        |proc_root: &Path| layouts_in_use_in(proc_root, std::slice::from_ref(&probe), 1, euid)[0];
    let root = Path::new("/");

    // No process folder at all: unknown.
    assert!(scan(&f.p("no-such-proc")));

    // An ordinary readable program that does not touch the layout: free.
    let proc_root = f.p("proc");
    fake_proc(
        &proc_root,
        euid,
        boot,
        &[(200, b"sleep\x00100\x00", Some(root), 10)],
    );
    assert!(!scan(&proc_root));

    // A program whose command line cannot be read, started AFTER the layout
    // was changed: unknown, so in use.
    fake_proc(&proc_root, euid, boot, &[(201, b"x", Some(root), 900)]);
    let unreadable = proc_root.join("201");
    fs::remove_file(unreadable.join("cmdline")).unwrap();
    fs::create_dir(unreadable.join("cmdline")).unwrap();
    assert!(scan(&proc_root));
    // The same program started BEFORE the change cannot have been launched
    // with the layout: not counted.
    fake_proc(&proc_root, euid, boot, &[(201, b"x", Some(root), 100)]);
    fs::remove_file(unreadable.join("cmdline")).unwrap();
    fs::create_dir(unreadable.join("cmdline")).unwrap();
    assert!(!scan(&proc_root));
    // Its start time cannot be told: doubtful, in use.
    fs::remove_file(unreadable.join("stat")).unwrap();
    assert!(scan(&proc_root));
    fs::remove_dir_all(&unreadable).unwrap();

    // A working folder that cannot be read (not a link), started after: in use.
    fake_proc(&proc_root, euid, boot, &[(202, b"agent", None, 900)]);
    fs::write(proc_root.join("202/cwd"), b"x").unwrap();
    assert!(scan(&proc_root));
    fs::remove_dir_all(proc_root.join("202")).unwrap();
    assert!(!scan(&proc_root));

    // A Flatpak sandbox started after the change is kept while it runs; one
    // that started before it is not.
    let sandbox = |started: u64| {
        fake_proc(
            &proc_root,
            euid,
            boot,
            &[(203, b"bwrap\x00--args\x003\x00", Some(root), started)],
        );
        // A real Flatpak's command line does not say so; its root does.
        fs::create_dir_all(proc_root.join("203/root")).unwrap();
        fs::write(proc_root.join("203/root/.flatpak-info"), b"[Application]").unwrap();
    };
    sandbox(900);
    assert!(scan(&proc_root));
    sandbox(100);
    assert!(!scan(&proc_root));
    fs::remove_dir_all(proc_root.join("203")).unwrap();

    // Using the layout always counts, even for a program that started long
    // before the change; once it is gone the layout is free.
    fake_proc(&proc_root, euid, boot, &[(204, b"emulator", Some(&dir), 5)]);
    assert!(scan(&proc_root));
    fs::remove_dir_all(proc_root.join("204")).unwrap();
    let mut command = b"emulator\x00".to_vec();
    command.extend_from_slice(dir.join("game.cue").as_os_str().as_bytes());
    fake_proc(&proc_root, euid, boot, &[(205, &command, Some(root), 5)]);
    assert!(scan(&proc_root));
    fs::remove_dir_all(proc_root.join("205")).unwrap();
    assert!(!scan(&proc_root));

    // A program of another user is skipped: its status names another user.
    fake_proc(
        &proc_root,
        euid.wrapping_add(1),
        boot,
        &[(206, b"x", None, 900)],
    );
    assert!(!scan(&proc_root));
}

/// The layout's creation time is the one in its own record: it is written at
/// the first staging, kept by a later one, and never moves with the folder.
#[test]
fn a_layouts_creation_time_never_moves_so_a_running_emulator_is_never_ruled_out() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Created");
    let link = f.link("library/psx/Created.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    let first = layout_created(&dir).expect("the record holds a creation time");
    // A later change to the folder and to the record keeps the first time.
    write_manifest(&dir, &media.link, &staged.entries).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(layout_created(&dir), Some(first));

    // Made up: the layout was created at second 1_000_500; an emulator that
    // cannot be looked into started at 1_000_900 (after it). The folder then
    // changes (its change time is "now", far after the start): still in use.
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join(MANIFEST)).unwrap()).unwrap();
    record["created"] = serde_json::json!(1_000_500_u64);
    fs::write(dir.join(MANIFEST), serde_json::to_vec(&record).unwrap()).unwrap();
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let proc_root = f.p("proc-created");
    fake_proc(&proc_root, euid, 1_000_000, &[(300, b"agent", None, 900)]);
    fs::write(proc_root.join("300/cwd"), b"x").unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = Some(proc_root.clone()));
    assert!(
        layout_in_use(&dir),
        "a program started after creation counts"
    );
    // The same program started before the creation does not count.
    fake_proc(&proc_root, euid, 1_000_000, &[(300, b"agent", None, 100)]);
    fs::write(proc_root.join("300/cwd"), b"x").unwrap();
    assert!(!layout_in_use(&dir));
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = None);
}

/// EmuWiz died during a game and was restarted: the same game is started
/// again, finds the folder, and that second start ends first. It must not
/// take the layout from under the first, which is still running.
#[test]
fn a_second_launch_ending_does_not_take_the_layout_from_a_game_still_running() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Twice");
    let link = f.link("library/psx/Twice.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let first = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = first.dir.clone();
    let mut emulator = std::process::Command::new("sh")
        .args(["-c", "sleep 5; :"])
        .arg(&first.launch_path)
        .spawn()
        .unwrap();
    // EmuWiz died with the first game: its lock is gone, the layout is not.
    drop(first);
    let second = stage_linked_media(&f.managed(), &media).unwrap();
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = Some(PathBuf::from("/proc")));
    let report = retire_linked_media(second);
    let still_there = fs::read_dir(&dir).map(|folder| folder.count()).unwrap_or(0);
    let _ = emulator.kill();
    let _ = emulator.wait();
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = None);
    assert_eq!(report.busy, vec![dir.clone()], "{report:?}");
    assert!(
        still_there > 0,
        "the running game's layout was taken: {report:?}"
    );
}

/// A creation time in the future is unknown, and a record that never had one
/// stays without when it is written again.
#[test]
fn a_future_creation_time_is_unknown_and_an_old_record_stays_without_one() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Future");
    let link = f.link("library/psx/Future.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join(MANIFEST)).unwrap()).unwrap();
    record["created"] = serde_json::json!(u32::MAX as u64 * 4);
    fs::write(dir.join(MANIFEST), serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(
        layout_creation(&dir).is_none(),
        "a time in the future counts as unknown"
    );
    // A record from before the creation time existed: written again, it stays empty.
    record.as_object_mut().unwrap().remove("created");
    fs::write(dir.join(MANIFEST), serde_json::to_vec(&record).unwrap()).unwrap();
    write_manifest(&dir, &media.link, &staged.entries).unwrap();
    assert_eq!(layout_created(&dir), None);
}

/// Two games really running: the clean-up waits once for both, not once each.
#[test]
fn the_cleanup_waits_once_however_many_games_are_running() {
    let f = Fixture::new();
    let mut held = Vec::new();
    for title in ["RunningA", "RunningB", "RunningC", "RunningD"] {
        let cue = f.psx_disc("store", title);
        let link = f.link(&format!("library/psx/{title}.cue"), &cue);
        let media = resolve_linked_media(&link).unwrap().unwrap();
        held.push(stage_linked_media(&f.managed(), &media).unwrap());
    }
    // Each lock really is held, so each is refused after the waiting it was
    // given. What is counted is the waiting handed out, not the time it took.
    let mut given = Vec::new();
    let report = retire_idle_linked_layouts_locking(&f.managed(), &mut |key, patience| {
        given.push(patience);
        let refused = lock_layout_within(&f.managed(), key, std::time::Duration::ZERO);
        // As if it had waited out everything it was given.
        (refused, patience)
    });
    assert_eq!(report.busy.len(), 4, "{report:?}");
    assert_eq!(given.len(), 4, "every layout was asked about");
    assert_eq!(given[0], LOCK_PATIENCE, "the first gets the whole wait");
    assert!(
        given[1..].iter().all(|left| left.is_zero()),
        "the rest get none: {given:?}"
    );
    assert_eq!(
        given.iter().sum::<std::time::Duration>(),
        LOCK_PATIENCE,
        "one shared wait however many games are running"
    );
    drop(held);
}

#[test]
fn a_launch_that_stopped_partway_does_not_block_the_game_for_good() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Partway");
    let link = f.link("library/psx/Partway.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    assert!(media.members.len() >= 2, "the fixture has several tracks");
    let dir = f.managed().join(layout_key(&link));
    fs::create_dir_all(&dir).unwrap();
    // Something else sits where the last member must go: staging makes the
    // earlier links, then refuses, before it could write its final record.
    let last = &media.members.last().unwrap().name;
    fs::write(dir.join(last), b"not ours").unwrap();
    let refusal = stage_linked_media(&f.managed(), &media).unwrap_err();
    assert!(refusal.contains("did not put there"), "{refusal}");
    let first = &media.members[0].name;
    assert!(
        fs::symlink_metadata(dir.join(first))
            .unwrap()
            .file_type()
            .is_symlink(),
        "the earlier link was made before the refusal"
    );
    // The person (or another program) removes what was in the way: the game
    // starts again, and the links from the stopped launch are its own.
    fs::remove_file(dir.join(last)).unwrap();
    let staged = stage_linked_media(&f.managed(), &media)
        .unwrap_or_else(|error| panic!("blocked for good: {error}"));
    retire_linked_media(staged);
    assert!(!dir.join(first).exists());
    // The real file is untouched.
    assert!(f.p("store/Partway (Track 1).bin").is_file());
}

/// One process entry that never answers (a file whose read blocks) must not
/// hold the clean-up: after the limit the layout counts as in use, which is
/// the safe side.
#[test]
fn a_process_entry_that_never_answers_ends_the_scan_at_the_limit_as_in_use() {
    use std::os::unix::ffi::OsStrExt;
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let dir = f.p("managed/0123456789abcdef");
    fs::create_dir_all(&dir).unwrap();
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let proc_root = f.p("proc-stuck");
    fake_proc(&proc_root, euid, 1_000_000, &[(400, b"x", None, 2_000_000)]);
    // The command line is a pipe nobody writes to: reading it blocks.
    let cmdline = proc_root.join("400/cmdline");
    fs::remove_file(&cmdline).unwrap();
    let c_path = std::ffi::CString::new(cmdline.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path and a plain mode.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let probes = vec![LayoutProbe::of(&dir)];
    let started = Instant::now();
    let used = layouts_in_use_within(
        proc_root,
        probes,
        std::process::id(),
        euid,
        Duration::from_millis(300),
    );
    assert_eq!(used, vec![true]);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // The given-up scan is still out: the next look does not start another
    // thread on the same stuck entry, it answers "in use" at once.
    let again_started = Instant::now();
    let again = layouts_in_use_within(
        f.p("proc-stuck"),
        vec![LayoutProbe::of(&dir)],
        std::process::id(),
        euid,
        Duration::from_secs(30),
    );
    assert_eq!(again, vec![true]);
    assert!(
        again_started.elapsed() < Duration::from_secs(1),
        "{:?}",
        again_started.elapsed()
    );
    // Let the abandoned reader go.
    drop(fs::OpenOptions::new().write(true).open(&cmdline));
}

/// A rebuild whose link target changed writes its record before it makes
/// anything. If EmuWiz stops between, the old link may still be on disk: it
/// must still be recognised as EmuWiz's own, or the game is refused for good.
#[test]
fn a_rebuild_with_a_changed_link_target_still_proves_the_old_link_after_a_stop() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Moved");
    let link = f.link("library/psx/Moved.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    let old = staged.entries.clone();
    drop(staged);
    // The same names, made another way (a member's link now points elsewhere).
    let moved: Vec<ManagedEntry> = old
        .iter()
        .map(|entry| match entry {
            ManagedEntry::Link { name, .. } => ManagedEntry::Link {
                name: name.clone(),
                target: PathBuf::from("/somewhere/else").join(name),
            },
            other => other.clone(),
        })
        .collect();
    let written = intended_entries(&old, moved.clone());
    for entry in old.iter().chain(moved.iter()) {
        assert!(written.contains(entry), "{entry:?} must stay recorded");
    }
    // Stopped after the record, before the links: the disk holds the old
    // links, the record both.
    write_manifest(&dir, &media.link, &written).unwrap();
    let again = stage_linked_media(&f.managed(), &media)
        .expect("the old links are EmuWiz's own and are replaced, not refused");
    drop(again);
    // A record holding both names the same path twice: the clean-up judges
    // each by what is on disk and retires the layout without complaint.
    write_manifest(&dir, &media.link, &written).unwrap();
    let report = retire_idle_linked_layouts(&f.managed());
    assert!(!dir.exists(), "{report:?}");
}

/// EmuWiz restarted and the same game is started while the crash clean-up is
/// still looking at the processes: the start is turned away at the layout's
/// lock (it never builds under the scan), and the layout is still there,
/// whole, when the scan ends (a scan that cannot finish counts as in use).
#[test]
fn a_start_during_the_process_scan_is_turned_away_and_the_layout_survives() {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new();
    let cue = f.psx_disc("store", "Restarted");
    let link = f.link("library/psx/Restarted.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    // The first EmuWiz is gone: its lock with it, the layout stays.
    drop(staged);
    // The scan meets a process entry that does not answer.
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let proc_root = f.p("proc-slow");
    fake_proc(&proc_root, euid, 1_000_000, &[(500, b"x", None, 2_000_000)]);
    let cmdline = proc_root.join("500/cmdline");
    fs::remove_file(&cmdline).unwrap();
    let c_path = std::ffi::CString::new(cmdline.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path and a plain mode.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let managed = f.managed();
    let scan = {
        let managed = managed.clone();
        let proc_root = proc_root.clone();
        std::thread::spawn(move || {
            TEST_PROC_ROOT.with(|root| *root.borrow_mut() = Some(proc_root));
            retire_idle_linked_layouts(&managed)
        })
    };
    // The scan itself says when it has begun: it takes the layout's lock
    // before it looks at any process, and this open is refused (ENXIO) until
    // it is at the entry. Asking for the lock instead would not tell the scan
    // from a program another test started, which can hold a copy of a lock for
    // a moment. While this handle is open and silent, the entry does not
    // answer: it is kept to the end.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let silent = loop {
        let opened = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&cmdline);
        match opened {
            Ok(writer) => break writer,
            Err(error) => assert_eq!(error.raw_os_error(), Some(libc::ENXIO), "{error}"),
        }
        assert!(std::time::Instant::now() < until, "the scan never began");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let refused = stage_linked_media(&managed, &media).err();
    assert!(
        refused
            .as_deref()
            .is_some_and(|text| text.contains("already starting or running")),
        "{refused:?}"
    );
    let report = scan.join().unwrap();
    assert!(dir.exists(), "{report:?}");
    assert_eq!(report.busy, vec![dir.clone()], "{report:?}");
    assert!(report.removed.is_empty(), "{report:?}");
    // The layout is usable again afterwards.
    let again = stage_linked_media(&managed, &media).expect("the start goes on once the scan ends");
    assert!(again.launch_path.exists());
    // Lets the abandoned reader go.
    drop(silent);
}

/// EmuWiz restarted while the game kept running from its layout, and the
/// disc's files have changed since: starting it again must not replace the
/// links the running program reads. The same layout is used again as before.
#[test]
fn a_changed_layout_is_not_built_over_one_a_program_is_still_using() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "StillPlaying");
    let link = f.link("library/psx/StillPlaying.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    let staged = stage_linked_media(&f.managed(), &media).unwrap();
    let dir = staged.dir.clone();
    let launch_path = staged.launch_path.clone();
    let links_before: Vec<_> = media
        .members
        .iter()
        .map(|member| fs::read_link(dir.join(&member.name)).unwrap())
        .collect();
    drop(staged);
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let proc_root = f.p("proc-in-use");
    let boot = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // A made-up process folder (never the real one, so a busy machine cannot
    // change the answer): the emulator was given the layout's launch file.
    let command = launch_path.as_os_str().as_bytes().to_vec();
    fake_proc(
        &proc_root,
        euid,
        boot,
        &[(400, &command, Some(Path::new("/")), 5000)],
    );
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = Some(proc_root.clone()));
    // The same files: the layout is used again.
    let again = stage_linked_media(&f.managed(), &media).expect("unchanged is reused");
    drop(again);
    // A member now points elsewhere: refused with the plain statement that a
    // program uses it, and nothing was replaced.
    let mut changed = media.clone();
    changed.members[0].real = f.p("store/elsewhere.bin");
    let refusal = stage_linked_media(&f.managed(), &changed).unwrap_err();
    assert!(
        refusal.contains("is still in use by a program"),
        "{refusal}"
    );
    let links_after: Vec<_> = media
        .members
        .iter()
        .map(|member| fs::read_link(dir.join(&member.name)).unwrap())
        .collect();
    assert_eq!(links_before, links_after, "no link was replaced");
    // Once the program is gone the changed layout can be built.
    fake_proc(&proc_root, euid, boot, &[]);
    fs::remove_dir_all(proc_root.join("400")).unwrap();
    stage_linked_media(&f.managed(), &changed).expect("nothing uses it any more");

    // A layout that only gets smaller (a sheet edited to name fewer files)
    // is refused too while a program uses it: the links it drops are read.
    let mut bigger = media.clone();
    let mut extra = bigger.members[0].clone();
    extra.name = PathBuf::from("extra-track.bin");
    bigger.members.push(extra);
    let staged = stage_linked_media(&f.managed(), &bigger).unwrap();
    let launch_path = staged.launch_path.clone();
    drop(staged);
    let command = launch_path.as_os_str().as_bytes().to_vec();
    fake_proc(
        &proc_root,
        euid,
        boot,
        &[(401, &command, Some(Path::new("/")), 5000)],
    );
    let refusal = stage_linked_media(&f.managed(), &media).unwrap_err();
    assert!(
        refusal.contains("is still in use by a program"),
        "{refusal}"
    );
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = None);
}

/// A program that could not be looked into is not named as the one using the
/// disc: the player is told EmuWiz cannot be sure, and what to close.
#[test]
fn a_program_that_cannot_be_looked_into_is_not_blamed_as_the_one_using_the_disc() {
    let f = Fixture::new();
    let cue = f.psx_disc("store", "ChatOpen");
    let link = f.link("library/psx/ChatOpen.cue", &cue);
    let media = resolve_linked_media(&link).unwrap().unwrap();
    drop(stage_linked_media(&f.managed(), &media).unwrap());
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let boot = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let proc_root = f.p("proc-unsure");
    // Started after the layout was made, command line unreadable: cannot be ruled out.
    fake_proc(
        &proc_root,
        euid,
        boot,
        &[(500, b"x", Some(Path::new("/")), 5000)],
    );
    let program = proc_root.join("500");
    fs::remove_file(program.join("cmdline")).unwrap();
    fs::create_dir(program.join("cmdline")).unwrap();
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = Some(proc_root));
    let mut changed = media.clone();
    changed.members[0].real = f.p("store/elsewhere.bin");
    let refusal = stage_linked_media(&f.managed(), &changed).unwrap_err();
    TEST_PROC_ROOT.with(|root| *root.borrow_mut() = None);
    assert!(refusal.contains("can't be sure"), "{refusal}");
    assert!(refusal.contains("Nothing was changed"), "{refusal}");
    assert!(
        !refusal.contains("is still in use by a program"),
        "{refusal}"
    );
}
