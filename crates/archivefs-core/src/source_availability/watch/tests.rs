use super::super::tests::{real, stalling};
use super::super::{FileKind, MAX_PER_MOUNT};
use super::*;
use std::fs;
use std::os::unix::fs::OpenOptionsExt;

/// Everything under `first` is on one remote mount, everything else on
/// another.
fn watch(first: &Path, overdue: Duration) -> StorageWatch {
    let first = first.to_path_buf();
    StorageWatch::with_timing(
        real(),
        Arc::new(move |path: &Path| Place {
            storage: Storage::Remote,
            mount_id: Some(if path.starts_with(&first) { 1 } else { 2 }),
            absent: false,
            through_link: false,
        }),
        Duration::from_millis(50),
        overdue,
    )
}

fn settle<T>(mut ask: impl FnMut() -> Held<T>) -> T {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        match ask() {
            Held::Known(answer) => return answer,
            Held::Pending => {
                assert!(Instant::now() < until, "no answer");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn size_of(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

fn read(path: &Path) -> usize {
    fs::read(path).map(|bytes| bytes.len()).unwrap_or(0)
}

/// Lets go of every reader held by the pipe, as storage that answers again.
fn release(watch: &StorageWatch, pipe: &Path) {
    let until = Instant::now() + Duration::from_secs(20);
    while watch.readers() > 0 {
        if let Ok(writer) = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(pipe)
        {
            drop(writer);
        }
        assert!(Instant::now() < until, "held readers never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn facts_and_content_come_off_the_calling_thread_and_an_unchanged_file_is_read_once() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("disk.adf");
    fs::write(&file, b"first").unwrap();
    let watch = watch(Path::new("/nowhere"), Duration::from_secs(30));
    let woken = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&woken);
    watch.set_waker(move || {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    // The first look hands nothing over: it is asked off this thread.
    assert_eq!(watch.stat(&file, true), Held::Pending);
    let facts = settle(|| watch.stat(&file, true)).answered().unwrap();
    assert_eq!((facts.kind, facts.size), (FileKind::File, 5));
    assert!(woken.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        settle(|| watch.stat(&dir.path().join("gone"), true)),
        Bounded::Absent
    );

    let found = settle(|| watch.found("size", &file, 0, size_of));
    assert_eq!(found.answered().as_deref(), Some(&5));
    assert_eq!(watch.jobs_run(), 1);
    // Selected again and again, the unchanged file is never read again.
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(
            watch.found("size", &file, 0, size_of),
            Held::Known(Bounded::Answered(Arc::new(5)))
        );
    }
    assert_eq!(watch.jobs_run(), 1);
    // A changed file is, though its length is the same: the answer is
    // counted by reads here, since the length cannot show it.
    std::thread::sleep(Duration::from_millis(50));
    fs::write(&file, b"again").unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    while watch.jobs_run() < 2 {
        let _ = watch.found("size", &file, 0, size_of);
        assert!(
            Instant::now() < until,
            "the changed file was not read again"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(watch.jobs_run(), 2);
    // And so is one whose other evidence changed.
    assert_eq!(
        settle(|| watch.found("size", &file, 1, size_of))
            .answered()
            .as_deref(),
        Some(&5)
    );
    assert_eq!(watch.jobs_run(), 3);
    // The reader's count falls just after its answer is handed over; on a
    // busy machine that is a moment later, not at the same instant.
    let until = Instant::now() + Duration::from_secs(20);
    while watch.readers() > 0 {
        assert!(Instant::now() < until, "a reader was never released");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(watch.readers(), 0);
}

fn first_byte(path: &Path) -> u8 {
    fs::read(path).unwrap()[0]
}

/// Waits until the watch hands over `want` as the file's first byte.
fn until_first_byte(watch: &StorageWatch, file: &Path, want: u8, why: &str) {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Held::Known(Bounded::Answered(byte)) = watch.found("first", file, 0, first_byte)
            && *byte == want
        {
            return;
        }
        assert!(Instant::now() < until, "{why}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The length never changes here, so a remembered answer held against the
/// length alone would be handed over for the rewritten file each time.
#[test]
fn a_same_length_rewrite_is_read_again_even_with_its_modification_time_put_back() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("disk.adf");
    fs::write(&file, b"first").unwrap();
    let written = fs::metadata(&file).unwrap().modified().unwrap();
    let watch = watch(Path::new("/nowhere"), Duration::from_secs(30));
    until_first_byte(&watch, &file, b'f', "the file was not read");
    assert_eq!(watch.jobs_run(), 1);

    // Rewritten in place to the same length: a new modification time.
    std::thread::sleep(Duration::from_millis(50));
    fs::write(&file, b"other").unwrap();
    until_first_byte(
        &watch,
        &file,
        b'o',
        "a same-length rewrite was not read again",
    );
    assert_eq!(watch.jobs_run(), 2);

    // Rewritten again and its modification time put back, as a patcher or a
    // copy that keeps timestamps does. Only the change time tells.
    std::thread::sleep(Duration::from_millis(50));
    let before = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, b"third").unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(before)
        .unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);
    assert_ne!(before, written);
    until_first_byte(
        &watch,
        &file,
        b't',
        "a rewrite with its modification time put back was not read again",
    );
    assert_eq!(watch.jobs_run(), 3);
    assert_eq!(watch.readers(), 0);
}

/// On storage that cannot show a replaced file, an answer a checksum is
/// shown from stands for a limited time only: found again after it, with
/// the held answer handed over meanwhile. With no limit it is held.
#[test]
fn an_aged_answer_is_found_again_and_handed_over_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("disk.adf");
    fs::write(&file, b"first").unwrap();
    let watch = watch(Path::new("/nowhere"), Duration::from_secs(30));
    let age = Some(Duration::from_millis(200));
    assert_eq!(
        settle(|| watch.found_within("first", &file, 0, age, first_byte)),
        Bounded::Answered(Arc::new(b'f'))
    );
    assert_eq!(watch.jobs_run(), 1);
    // Young: held. No limit: held however old.
    assert!(matches!(
        watch.found_within("first", &file, 0, age, first_byte),
        Held::Known(Bounded::Answered(_))
    ));
    std::thread::sleep(Duration::from_millis(300));
    assert!(matches!(
        watch.found("first", &file, 0, first_byte),
        Held::Known(Bounded::Answered(_))
    ));
    assert_eq!(watch.jobs_run(), 1);
    // Aged: handed over at once, and read again off this thread.
    assert_eq!(
        watch.found_within("first", &file, 0, age, first_byte),
        Held::Known(Bounded::Answered(Arc::new(b'f')))
    );
    let until = Instant::now() + Duration::from_secs(20);
    while watch.jobs_run() < 2 {
        assert!(
            Instant::now() < until,
            "the aged answer was not found again"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A change that affects every held answer of one kind (a prepared copy was
/// made) drops them all at once, so the next look is computed afresh instead
/// of handing over the stale answer; other kinds stay held.
#[test]
fn forgetting_a_kind_drops_its_held_answers_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("disk.adf");
    fs::write(&file, b"first").unwrap();
    let watch = watch(Path::new("/nowhere"), Duration::from_secs(30));
    for kind in ["first", "other"] {
        assert_eq!(
            settle(|| watch.found(kind, &file, 0, first_byte)),
            Bounded::Answered(Arc::new(b'f'))
        );
    }
    watch.forget_kind("first");
    assert!(matches!(
        watch.found("other", &file, 0, first_byte),
        Held::Known(Bounded::Answered(_))
    ));
    assert!(
        !matches!(
            watch.found("first", &file, 0, first_byte),
            Held::Known(Bounded::Answered(_))
        ),
        "the forgotten answer was handed over again"
    );
}

#[test]
fn storage_that_stalls_after_a_good_answer_is_said_within_the_deadline_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let stalled = dir.path().join("stalled");
    fs::create_dir(&stalled).unwrap();
    // Listed at once; a read of it never comes back until a writer opens it.
    let pipe = stalling(&stalled);
    let healthy = dir.path().join("healthy.bin");
    fs::write(&healthy, b"fine").unwrap();
    let watch = watch(&stalled, Duration::from_millis(300));

    // The check answers: the storage lists the file.
    assert!(settle(|| watch.stat(&pipe, true)).answered().is_some());
    assert!(matches!(
        watch.mount_state(&pipe),
        MountState::Answering { .. }
    ));
    // The read after it does not come back. The caller is never held.
    let asked = Instant::now();
    assert_eq!(watch.found("read", &pipe, 0, read), Held::Pending);
    assert!(asked.elapsed() < Duration::from_millis(100));
    let said = settle(|| match watch.unavailable(&pipe) {
        Some(detail) => Held::Known(detail),
        None => Held::Pending,
    });
    assert!(asked.elapsed() < Duration::from_secs(3));
    assert_eq!(said, "A background read of this storage has not finished.");
    // Nothing more is started on it, and what is asked is answered at once.
    assert_eq!(watch.stat(&pipe, true), Held::Known(Bounded::Stalled));
    assert_eq!(
        watch.found("other", &pipe, 0, read),
        Held::Known(Bounded::Stalled)
    );
    assert!(matches!(watch.permit(&pipe, 0), Err(Refused::Stalled(_))));
    assert_eq!(watch.readers(), 1);

    // Other storage is asked and read as usual meanwhile.
    assert_eq!(
        settle(|| watch.found("read", &healthy, 0, read))
            .answered()
            .as_deref(),
        Some(&4)
    );
    assert!(watch.permit(&healthy, 0).is_ok());

    // The storage answers again: the held reader ends, and a Recheck is
    // all it takes.
    release(&watch, &pipe);
    watch.forget(&pipe);
    assert_eq!(watch.mount_state(&pipe), MountState::Unknown);
    assert!(settle(|| watch.stat(&pipe, true)).answered().is_some());
    assert!(!watch.mount_state(&pipe).stalled());
}

#[test]
fn repeated_attempts_on_stalled_storage_never_pass_the_shared_budget() {
    let dir = tempfile::tempdir().unwrap();
    let stalled = dir.path().join("stalled");
    fs::create_dir(&stalled).unwrap();
    let pipe = stalling(&stalled);
    let healthy = dir.path().join("healthy.bin");
    fs::write(&healthy, b"fine").unwrap();
    let watch = watch(&stalled, Duration::from_secs(60));
    assert!(settle(|| watch.stat(&pipe, true)).answered().is_some());
    // Selection, Recheck and Play again and again: each a reader of its own.
    const KINDS: [&str; 8] = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut started = 0;
    let mut last = None;
    for _ in 0..3 {
        for kind in KINDS {
            match watch.found(kind, &pipe, 0, read) {
                Held::Pending => {
                    started += usize::from(watch.state().working.contains(&(kind, pipe.clone())));
                }
                Held::Known(answer) => last = Some(answer),
            }
            assert!(watch.readers() <= MAX_PER_MOUNT, "{}", watch.readers());
        }
    }
    assert_eq!(watch.readers(), MAX_PER_MOUNT);
    assert_eq!(started, 3 * MAX_PER_MOUNT, "the same three, asked again");
    // Past the budget it says so, in words for a card.
    let refused = last.unwrap();
    assert_eq!(refused, Bounded::BudgetSpent);
    assert!(refused.refusal().unwrap().contains("have not ended"));
    assert!(matches!(watch.permit(&pipe, 0), Err(Refused::BudgetSpent)));
    // Storage that answers is not held back by it.
    assert_eq!(
        settle(|| watch.found("read", &healthy, 0, read))
            .answered()
            .as_deref(),
        Some(&4)
    );
    // When the storage answers, every held reader ends and the room is back.
    release(&watch, &pipe);
    assert!(matches!(
        watch.permit(&pipe, 0),
        Ok(_) | Err(Refused::Checking)
    ));
}

/// What every launch worker asks before it starts anything: storage that
/// stopped after a good answer refuses the launch within the reader's
/// deadline, and a second launch is refused at once with no new reader.
#[test]
fn a_launch_on_storage_that_stalled_after_a_good_answer_is_refused_within_the_bound() {
    let dir = tempfile::tempdir().unwrap();
    let stalled = dir.path().join("stalled");
    fs::create_dir(&stalled).unwrap();
    let pipe = stalling(&stalled);
    let watch = watch(&stalled, Duration::from_millis(300));
    // The card's good answer, from a while ago.
    let good = ProbeResult {
        availability: Availability::Available,
        storage: Storage::Remote,
        elapsed: Duration::from_millis(1),
        bytes_read: 4096,
        reader_ended: true,
        detail: "delivered".into(),
    };
    watch.note_probe(&pipe, &good);
    // Fresh enough: a launch right after it starts on it, with no reader.
    assert!(
        watch
            .probe_waiting(&pipe, Duration::from_secs(60))
            .availability
            .playable()
    );
    assert_eq!(watch.readers(), 0);
    // Too old for a launch: asked now, and the storage does not deliver.
    let asked = Instant::now();
    let refused = watch.probe_waiting(&pipe, Duration::ZERO);
    assert!(!refused.availability.playable(), "{refused:?}");
    assert!(
        asked.elapsed() < Duration::from_secs(8),
        "{:?}",
        asked.elapsed()
    );
    // Pressed again: refused at once, and nothing more is started.
    let readers = watch.readers();
    let again = Instant::now();
    assert!(
        !watch
            .probe_waiting(&pipe, Duration::ZERO)
            .availability
            .playable()
    );
    assert!(again.elapsed() < Duration::from_millis(500));
    assert_eq!(watch.readers(), readers);
    release(&watch, &pipe);
}

/// A list looks at its files in every frame: a changed file is seen at once,
/// but its drive is not worked out again each time.
#[test]
fn a_shown_local_file_is_looked_at_each_time_and_its_drive_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("list.dat");
    fs::write(&file, b"one").unwrap();
    let asked = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&asked);
    let watch = StorageWatch::new(
        SourceProber::live(),
        Arc::new(move |_: &Path| {
            counted.fetch_add(1, Ordering::SeqCst);
            LOCAL
        }),
    );
    let size = || {
        let look = watch.stat_shown(&file, true).known().unwrap();
        look.answered().map(|facts| facts.size)
    };
    assert_eq!(size(), Some(3));
    fs::write(&file, b"longer").unwrap();
    std::thread::sleep(PLACE_LASTS + Duration::from_millis(200));
    assert_eq!(size(), Some(6));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    fs::remove_file(&file).unwrap();
    assert_eq!(size(), None);
    // Everything else still asks for the drive after a moment.
    watch.stat(&file, true);
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// A place is worked out without the table locked: the same answer as the
/// direct walk, from many threads at once, and the lock is free afterwards.
#[test]
fn a_place_is_worked_out_without_holding_the_table_and_agrees_with_the_direct_walk() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    let file = real.join("g.bin");
    fs::write(&file, b"x").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let through_link = link.join("g.bin");
    let missing = dir.path().join("missing");
    let paths = [file, through_link, missing];
    let table: Mutex<Option<LiveTable>> = Mutex::new(None);
    let live = Mounts::live();
    for path in &paths {
        assert_eq!(
            classify_with(&table, Mounts::live, Some(dir.path()), path),
            live.place(path),
            "{path:?}"
        );
    }
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for path in &paths {
                    assert_eq!(
                        classify_with(&table, Mounts::live, Some(dir.path()), path),
                        live.place(path)
                    );
                }
            });
        }
    });
    assert!(table.try_lock().is_ok(), "the table is not left locked");
}

fn table_with_a_second_disk_at(folder: &Path) -> Mounts {
    Mounts::parse(
        format!(
            "1 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 1 8:17 / {} rw - ext4 /dev/sdb1 rw\n",
            folder.display()
        )
        .as_bytes(),
    )
}

/// A second disk is not looked at by the window: its place is worked out from
/// the mount table alone (a name that is not there is not called missing), and
/// it is not read in place.
#[test]
fn a_second_disk_is_placed_without_looking_at_anything_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let mounts = table_with_a_second_disk_at(dir.path());
    let own = mounts.own_disks(Some(Path::new("/home/someone")));
    let memo = Mutex::new(FolderMemo::default());
    let game = dir.path().join("not-looked-at").join("game.bin");
    let place = mounts.place_remembering_shared(&game, &memo, Some(&own));
    assert_eq!(place.storage, Storage::Local);
    assert!(place.mount_id.is_some(), "{place:?}");
    assert!(!place.reads_in_place());
    assert!(!place.absent, "nothing on that disk was looked at");
    assert!(!in_place(&place));
    // The system disk is still read in place, as before.
    let system = mounts.place_remembering_shared(Path::new("/usr/lib"), &memo, Some(&own));
    assert!(system.reads_in_place(), "{system:?}");
    // Without a rule for second disks, the walk is as it always was.
    let fresh = Mutex::new(FolderMemo::default());
    let before = mounts.place_remembering_shared(&dir.path().join("x"), &fresh, None);
    assert!(before.reads_in_place() || before.absent, "{before:?}");
}

/// The home folder's disk is never a second disk, wherever it is mounted.
#[test]
fn the_disk_of_the_home_folder_is_not_a_second_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mounts = table_with_a_second_disk_at(dir.path());
    let own = mounts.own_disks(Some(dir.path()));
    let memo = Mutex::new(FolderMemo::default());
    let place = mounts.place_remembering_shared(&dir.path().join("game.bin"), &memo, Some(&own));
    assert!(place.reads_in_place() || place.absent, "{place:?}");
    assert_eq!(place.mount_id, None);
}

/// EmuWiz's own folders on the same second disk as the games: only those
/// folders are read in place; a game on that disk is still a second disk's.
#[test]
fn only_its_own_folders_are_exempt_not_games_on_the_same_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mounts = table_with_a_second_disk_at(dir.path());
    let own = mounts.own_disks(Some(Path::new("/home/someone")));
    let memo = Mutex::new(FolderMemo::default());
    let data = dir.path().join("emuwiz-data");
    let exempt = vec![data.clone()];
    let game = dir.path().join("games").join("game.bin");
    let there = place_with_own_folders(&mounts, &memo, &own, &exempt, &game);
    assert!(!there.reads_in_place(), "a game on that disk: {there:?}");
    let ours = place_with_own_folders(&mounts, &memo, &own, &exempt, &data.join("library.db"));
    assert!(
        ours.reads_in_place() || ours.absent,
        "its own folder: {ours:?}"
    );
    // Asked again in the other order, nothing is remembered from the other.
    let again = place_with_own_folders(&mounts, &memo, &own, &exempt, &game);
    assert!(!again.reads_in_place(), "{again:?}");
}

/// A watch whose files are on a second disk: local, but on a mount of its own.
fn second_disk_watch(first: &Path, overdue: Duration) -> StorageWatch {
    let first = first.to_path_buf();
    StorageWatch::with_timing(
        real(),
        Arc::new(move |path: &Path| Place {
            storage: Storage::Local,
            mount_id: Some(if path.starts_with(&first) { 11 } else { 12 }),
            absent: false,
            through_link: false,
        }),
        Duration::from_millis(50),
        overdue,
    )
}

/// A file on a second disk is asked for off the calling thread: the first
/// look is "checking", never an answer made by the caller, and a file that is
/// there is never said to be missing while it is being asked for.
#[test]
fn a_file_on_a_second_disk_is_checking_first_and_never_missing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("game.bin");
    fs::write(&file, b"fine").unwrap();
    // No time at all to wait for the answer: the first look is "checking"
    // however quickly the disk would have answered.
    let watch =
        second_disk_watch(dir.path(), Duration::from_millis(300)).with_wait_budget(Duration::ZERO);
    assert!(!watch.is_local(&file), "not read in place");
    let first = watch.stat(&file, true);
    assert_eq!(first, Held::Pending, "asked off this thread");
    assert!(matches!(
        settle(|| watch.stat(&file, true)),
        Bounded::Answered(_)
    ));
}

/// A second disk that stops answering is said so within the deadline, nothing
/// waits for it, and nothing is said to be missing.
#[test]
fn a_second_disk_that_stops_answering_is_stalled_and_nothing_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let stalled = dir.path().join("stalled");
    fs::create_dir(&stalled).unwrap();
    let pipe = stalling(&stalled);
    let watch = second_disk_watch(&stalled, Duration::from_millis(300));
    assert!(settle(|| watch.stat(&pipe, true)).answered().is_some());
    let asked = Instant::now();
    assert_eq!(watch.found("read", &pipe, 0, read), Held::Pending);
    assert!(asked.elapsed() < Duration::from_millis(100));
    settle(|| match watch.unavailable(&pipe) {
        Some(detail) => Held::Known(detail),
        None => Held::Pending,
    });
    assert_eq!(watch.stat(&pipe, true), Held::Known(Bounded::Stalled));
    release(&watch, &pipe);
}

/// A gate that bounds `folder` as a mount of its own, given up on after
/// `wait_ms` (a real local disk's first look gets 15 s to spin up; the stand-in
/// is not one, so the test does not wait that long), so a stand-in look is
/// given up on like a real one (and the memory of it is under that folder's
/// own name, not shared with another test).
fn gate_for(folder: &Path, wait_ms: u64) -> impl Fn() -> PathGate + Send + Sync + 'static {
    let table = format!(
        "1 1 8:1 / / rw - ext4 /dev/a rw\n30 1 0:50 / {} rw - nfs4 server:/x rw\n",
        folder.display()
    );
    move || {
        PathGate::with(
            crate::repair::duplicate_storage::StorageMap::from_mountinfo(&table),
            Duration::from_millis(wait_ms),
            Duration::from_secs(5),
        )
        .bounding_local_except(None)
    }
}

/// A disk that answers at once is answered within the few milliseconds the
/// caller may wait: no "checking" is ever drawn for it.
#[test]
fn a_second_disk_that_answers_at_once_never_shows_checking() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("game.bin");
    fs::write(&file, b"fine").unwrap();
    let watch = second_disk_watch(dir.path(), Duration::from_secs(5))
        .with_second_disk_stat(gate_for(dir.path(), 500), SourceProber::stat_here)
        .with_wait_budget(Duration::from_secs(5));
    // An awake disk shows at once: the first question is already answered.
    let first = watch.stat(&file, true);
    assert!(
        matches!(first, Held::Known(Bounded::Answered(_))),
        "{first:?}"
    );
}

/// What the real caller may wait is a few milliseconds, no more.
#[test]
fn the_wait_for_a_second_disk_is_a_few_milliseconds_per_burst() {
    assert!(WAIT_BUDGET <= Duration::from_millis(10));
    assert!(WAIT_BURST >= WAIT_BUDGET * 5);
}

/// A disk that never answers: nothing waits for it. Thousands of paths asked
/// together cost the caller one short budget, none is ever said to be missing,
/// exactly one look is left hanging however many are asked, and once the look
/// returns the disk is asked again.
#[test]
fn a_second_disk_that_never_answers_leaves_one_look_and_costs_one_short_wait() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Arc::new(Mutex::new(hold));
    let entered = Arc::new(AtomicUsize::new(0));
    let release_gate = Arc::new(AtomicUsize::new(0));
    let (looking, count, open) = (hold.clone(), entered.clone(), release_gate.clone());
    let watch = second_disk_watch(dir.path(), Duration::from_millis(300)).with_second_disk_stat(
        gate_for(dir.path(), 100),
        move |path, follow| {
            count.fetch_add(1, Ordering::SeqCst);
            if open.load(Ordering::SeqCst) == 0 {
                // Does not come back until the test lets go.
                let _ = looking.lock().unwrap().recv();
            }
            SourceProber::stat_here(path, follow)
        },
    );
    let paths: Vec<PathBuf> = (0..2000)
        .map(|n| dir.path().join(format!("game-{n}.bin")))
        .collect();
    let asked = Instant::now();
    for path in &paths {
        let held = watch.stat(path, true);
        assert!(
            matches!(held, Held::Pending | Held::Known(Bounded::Stalled)),
            "checking or silent, never missing: {path:?} {held:?}"
        );
    }
    assert!(
        asked.elapsed() < Duration::from_millis(400),
        "2000 paths took {:?}",
        asked.elapsed()
    );
    let until = Instant::now() + Duration::from_secs(5);
    while watch.stat(&paths[0], true) != Held::Known(Bounded::Stalled) {
        assert!(Instant::now() < until, "never said to be silent");
        std::thread::sleep(Duration::from_millis(20));
    }
    for path in &paths {
        let _ = watch.stat(path, true);
    }
    std::thread::sleep(Duration::from_millis(300));
    for path in &paths {
        let _ = watch.stat(path, true);
    }
    assert_eq!(
        entered.load(Ordering::SeqCst),
        1,
        "one look hangs on a silent disk, however many are asked"
    );
    // The look returns: the disk is asked again, and answers.
    release_gate.store(1, Ordering::SeqCst);
    drop(release);
    let file = dir.path().join("back.bin");
    fs::write(&file, b"x").unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Held::Known(Bounded::Answered(_)) = watch.stat(&file, true) {
            break;
        }
        assert!(Instant::now() < until, "never asked again");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A busy disk that is slow, not silent: one look takes longer than the gate
/// waits. While it runs the disk may be said to be checking or not answering,
/// never missing; when the look comes back the disk is answering at once, with
/// no wait for the time a silent disk is left alone, and its file's real facts
/// are held.
#[test]
fn a_slow_second_disk_that_answers_late_is_not_silent_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("slow.bin");
    fs::write(&file, b"fine").unwrap();
    let slow = Duration::from_millis(600);
    let watch = second_disk_watch(dir.path(), Duration::from_millis(300)).with_second_disk_stat(
        gate_for(dir.path(), 100),
        move |path, follow| {
            std::thread::sleep(slow);
            SourceProber::stat_here(path, follow)
        },
    );
    let began = Instant::now();
    let mut said_silent = false;
    let until = Instant::now() + Duration::from_secs(10);
    let answered = loop {
        match watch.stat(&file, true) {
            Held::Known(Bounded::Answered(facts)) => break facts,
            Held::Known(Bounded::Stalled) => said_silent = true,
            Held::Pending => {}
            other => panic!("checking, silent or answered, never missing: {other:?}"),
        }
        assert!(Instant::now() < until, "never answered");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(answered.size, 4);
    // Slower than the gate waits, so it was given up on: that is the case
    // this test is about. It answered long before a silent disk is asked
    // again (15 s).
    assert!(said_silent, "the look was never given up on");
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    // And it stays answering.
    assert!(matches!(
        watch.stat(&file, true),
        Held::Known(Bounded::Answered(_))
    ));
}

/// Closing never waits for a second disk: with its look hanging, dropping the
/// watch (as closing the window does) returns at once and the hung look is
/// left to end on its own.
#[test]
fn closing_with_a_hung_second_disk_look_is_quick() {
    let dir = tempfile::tempdir().unwrap();
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let hold = Mutex::new(hold);
    let watch = second_disk_watch(dir.path(), Duration::from_millis(300)).with_second_disk_stat(
        gate_for(dir.path(), 100),
        move |_, _| {
            let _ = hold.lock().unwrap().recv();
            Bounded::Absent
        },
    );
    let _ = watch.stat(&dir.path().join("a.bin"), true);
    std::thread::sleep(Duration::from_millis(50));
    let closing = Instant::now();
    drop(watch);
    assert!(closing.elapsed() < Duration::from_secs(1));
    drop(release);
}

/// A big library on a healthy second disk (more questions than the disk's
/// line holds) is never shown as "not answering": the surplus is "checking"
/// and is asked again, until everything is known.
#[test]
fn many_paths_on_a_healthy_second_disk_are_never_said_to_be_silent() {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = (0..600)
        .map(|n| {
            let file = dir.path().join(format!("game-{n}.bin"));
            fs::write(&file, b"x").unwrap();
            file
        })
        .collect();
    let watch = second_disk_watch(dir.path(), Duration::from_secs(5))
        .with_second_disk_stat(gate_for(dir.path(), 5000), SourceProber::stat_here);
    let until = Instant::now() + Duration::from_secs(20);
    let mut known = vec![false; paths.len()];
    while known.iter().any(|done| !done) {
        assert!(Instant::now() < until, "not all known in the end");
        for (index, path) in paths.iter().enumerate() {
            match watch.stat(path, true) {
                Held::Known(Bounded::Answered(_)) => known[index] = true,
                Held::Pending => {}
                other => panic!("a healthy disk was shown as {other:?}"),
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Another game of the same mounted ZIP is being read: a page is told to ask
/// again, and Play gets its permit all the same after a short wait.
#[test]
fn play_gets_its_permit_while_another_game_of_the_archive_is_read() {
    use crate::identity_source::mounted_reads::{for_tests::another_game_is_read, look_up};
    let dir = tempfile::tempdir().unwrap();
    let point = dir.path().join("view");
    std::fs::create_dir(&point).unwrap();
    let game = point.join("B.bin");
    std::fs::write(&game, b"b").unwrap();
    let watch = StorageWatch::new(
        SourceProber::new("/nonexistent/emuwiz-reader".into(), Vec::new()).with_own_ledger(),
        Arc::new(|_: &Path| Place {
            storage: Storage::Remote,
            mount_id: None,
            absent: false,
            through_link: false,
        }),
    );
    let _reading = another_game_is_read(
        &point,
        &dir.path().join("games.zip"),
        &[("A.bin", &[7; 9000]), ("B.bin", b"b")],
        "A.bin",
    );
    look_up(&game);
    let place = watch.place(&game);
    assert!(matches!(watch.turn(&game, &place), Err(Refused::Checking)));
    let asked = Instant::now();
    let turn = watch.turn_to_play(&game, &place);
    assert!(turn.is_none(), "it reads without its turn");
    assert!(asked.elapsed() < Duration::from_secs(20));
}
