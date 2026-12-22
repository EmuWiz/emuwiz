use archivefs_memscan::{
    BackendError, BackendReport, Capabilities, ContentIdentity, FrameCount, ReadReply, Region,
};

use super::*;

/// A backend that is only ever held. When it has a marker, letting it go
/// (closing the "connection") writes that file, as a closed socket would
/// tell a real emulator.
struct Nothing(Capabilities, Option<PathBuf>);

impl Drop for Nothing {
    fn drop(&mut self) {
        if let Some(marker) = &self.1 {
            let _ = std::fs::write(marker, b"");
        }
    }
}

impl MemoryBackend for Nothing {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        Err(BackendError::NotRunning)
    }
    fn regions(&self) -> &[Region] {
        &[]
    }
    fn capabilities(&self) -> &Capabilities {
        &self.0
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        Err(BackendError::NotRunning)
    }
    fn read(&mut self, _: u64, _: usize) -> Result<ReadReply, BackendError> {
        Err(BackendError::NotRunning)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        Ok(None)
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        Ok(false)
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
}

/// An "emulator" that is a shell script: it writes `ready` in scratch and
/// leaves when `quit` appears there.
struct Script {
    script: &'static str,
    socket: Option<PathBuf>,
    polite: bool,
    ready_file: &'static str,
    /// The backend marks its own closing in scratch (`closed`).
    marks_closing: bool,
    /// After a "not yet", the emulator says it can never be ready.
    gives_up: bool,
    /// What the player can put right, added to a failed start.
    note: Option<&'static str>,
    /// A proof script and the answer it must give.
    preflight: Option<(&'static str, &'static str)>,
}

impl Script {
    fn new(script: &'static str) -> Self {
        Script {
            script,
            socket: None,
            polite: false,
            ready_file: "ready",
            marks_closing: false,
            gives_up: false,
            note: None,
            preflight: None,
        }
    }
}

const WAITS_FOR_QUIT: &str =
    "env > env.txt; echo $$ > pid; : > ready; while [ ! -e quit ]; do sleep 0.05; done";
/// Like PCSX2, whose shutdown waits for its memory-interface thread, which
/// waits for the connection to close: it leaves only once it is closed.
const LEAVES_WHEN_THE_CONNECTION_CLOSES: &str =
    "echo $$ > pid; : > ready; while [ ! -e closed ]; do sleep 0.05; done; exit 0";
const NEVER_LEAVES: &str = "echo $$ > pid; : > ready; exec sleep 600";

impl StandaloneEmulator for Script {
    type Backend = Nothing;

    fn prepare(
        &mut self,
        scratch: &Path,
        _content: &Path,
        _saves: SaveChoice,
    ) -> Result<LaunchPlan, String> {
        Ok(LaunchPlan {
            program: "/bin/sh".into(),
            arguments: vec!["-c".into(), self.script.into()],
            environment: vec![("EMULATOR_OWN".into(), "1".into())],
            sockets: vec![
                self.socket
                    .clone()
                    .unwrap_or_else(|| scratch.join("run/emulator.sock")),
            ],
            preflight: self.preflight.map(|(script, expect)| Preflight {
                arguments: vec!["-c".into(), script.into()],
                expect: expect.into(),
            }),
        })
    }

    fn connect(&mut self, scratch: &Path, _deadline: Instant) -> Result<Nothing, String> {
        if scratch.join(self.ready_file).exists() {
            Ok(Nothing(
                Capabilities::untested(),
                self.marks_closing.then(|| scratch.join("closed")),
            ))
        } else {
            Err("no ready file yet".into())
        }
    }

    fn gave_up(&self) -> Option<String> {
        self.gives_up
            .then(|| "it gave an answer out of step".to_string())
    }

    fn failure_note(&self) -> Option<String> {
        self.note.map(str::to_string)
    }

    fn progress(&mut self, scratch: &Path) -> Vec<Progress> {
        vec![Progress {
            session_file: scratch.join("card.ps2"),
            original: "/the/players/card.ps2".into(),
            label: "Memory card 1".into(),
            left_by_itself: false,
        }]
    }

    fn after_exit(&mut self, _scratch: &Path, ended: bool) -> Vec<String> {
        vec![format!("ended={ended}")]
    }

    fn ask_to_quit(&mut self, _backend: &mut Nothing) -> Result<(), String> {
        if self.polite {
            Ok(())
        } else {
            Err("this emulator has no quit command".into())
        }
    }
}

fn waits() -> Waits {
    Waits {
        connect: Duration::from_secs(5),
        quit: Duration::from_secs(3),
        term: Duration::from_secs(3),
    }
}

fn start(tmp: &Path, emulator: Script) -> Result<StandaloneSession<Script>, String> {
    // A session folder's parent must be the owner's alone; a temporary
    // folder follows the umask.
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    let environment = Environment {
        display: Some(":77".into()),
        xauthority: Some("relative/cookie".into()),
        path: "/usr/bin:/bin".into(),
        ..Environment::default()
    };
    StandaloneSession::start(
        emulator,
        tmp,
        Path::new("/game.iso"),
        SaveChoice::Fresh,
        &environment,
        waits(),
    )
}

fn alive(pid: i32) -> bool {
    // A stopped child of ours has been reaped, so its pid is gone.
    Path::new(&format!("/proc/{pid}")).exists()
}

fn pid_of(session: &StandaloneSession<Script>) -> i32 {
    std::fs::read_to_string(session.scratch_root().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().next().is_none()
}

#[test]
fn a_session_starts_in_scratch_with_nothing_inherited_and_closes_politely() {
    let tmp = tempfile::tempdir().unwrap();
    let mut emulator = Script::new(WAITS_FOR_QUIT);
    emulator.polite = true;
    let mut session = start(tmp.path(), emulator).unwrap();
    let root = session.scratch_root();
    assert!(root.starts_with(tmp.path()) && session.folder().starts_with(tmp.path()));
    assert!(!session.child_exited());
    let pid = pid_of(&session);

    let env = std::fs::read_to_string(root.join("env.txt")).unwrap();
    let mut names: Vec<&str> = env.lines().filter_map(|l| l.split('=').next()).collect();
    names.retain(|n| !["PWD", "SHLVL", "_", "OLDPWD"].contains(n));
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "DISPLAY",
            "EMULATOR_OWN",
            "HOME",
            "PATH",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME"
        ],
        "a relative XAUTHORITY is dropped; nothing of ours leaks in"
    );
    assert!(env.contains(&format!("HOME={}", root.join("home").display())));

    // The polite quit: the script leaves when asked.
    std::fs::write(root.join("quit"), b"").unwrap();
    let closed = session.close();
    assert!(closed.quit_cleanly && !closed.forced);
    assert!(matches!(closed.scratch, Discard::Removed { .. }));
    assert!(!alive(pid));
    assert!(empty(tmp.path()));
}

#[test]
fn an_emulator_that_will_not_quit_is_stopped_and_only_it() {
    let tmp = tempfile::tempdir().unwrap();
    let session = start(tmp.path(), Script::new(NEVER_LEAVES)).unwrap();
    let pid = pid_of(&session);
    assert!(alive(pid));
    let closed = session.close();
    assert!(closed.forced && !closed.quit_cleanly);
    assert!(!alive(pid));
    assert!(empty(tmp.path()));
}

#[test]
fn a_session_let_go_of_without_closing_still_stops_its_child() {
    let tmp = tempfile::tempdir().unwrap();
    let session = start(tmp.path(), Script::new(NEVER_LEAVES)).unwrap();
    let pid = pid_of(&session);
    drop(session);
    assert!(!alive(pid));
}

#[test]
fn a_socket_outside_the_session_folder_starts_nothing() {
    for socket in ["/tmp/emulator.sock", "relative.sock"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut emulator = Script::new(": > started; sleep 600");
        emulator.socket = Some(socket.into());
        let why = start(tmp.path(), emulator).err().unwrap();
        assert!(why.contains("outside the session's own folder"), "{why}");
        assert!(empty(tmp.path()), "nothing ran and nothing is left");
    }
    // Stepping out with `..` is outside too.
    let tmp = tempfile::tempdir().unwrap();
    assert!(!inside(tmp.path(), &tmp.path().join("a/../../b.sock")));
    assert!(!inside(tmp.path(), tmp.path()));
    assert!(inside(tmp.path(), &tmp.path().join("run/a.sock")));
}

#[test]
fn nothing_starts_unless_the_proof_before_it_succeeds() {
    // Proven: the emulator starts, and the proof ran first with the
    // launch's own environment.
    let tmp = tempfile::tempdir().unwrap();
    let mut emulator = Script::new(WAITS_FOR_QUIT);
    emulator.polite = true;
    emulator.preflight = Some((
        "test \"$EMULATOR_OWN\" = 1 && test ! -e ready && : > proved && printf proven",
        "proven",
    ));
    let session = start(tmp.path(), emulator).unwrap();
    assert!(session.scratch_root().join("proved").exists());
    session.close();

    // Not proven, three ways: the wrong answer, a failure, or more than
    // the answer. The emulator never runs and nothing is left.
    for script in [
        "printf writable; exit 1",
        "printf proven; exit 3",
        "echo proven; echo more",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut emulator = Script::new(": > ../started; sleep 600");
        emulator.preflight = Some((script, "proven"));
        let why = start(tmp.path(), emulator).err().unwrap();
        assert!(why.contains("was not started"), "{why}");
        assert!(empty(tmp.path()), "nothing ran and nothing is left");
    }
}

#[test]
fn an_emulator_that_never_becomes_ready_is_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let mut emulator = Script::new("echo $$ > ../pid-outside; exec sleep 600");
    emulator.ready_file = "never";
    let mut waits = waits();
    waits.connect = Duration::from_millis(600);
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let why = StandaloneSession::start(
        emulator,
        tmp.path(),
        Path::new("/game.iso"),
        SaveChoice::Fresh,
        // The script runs `sleep`: it needs a search path to find it.
        &Environment {
            path: "/usr/bin:/bin".into(),
            ..Environment::default()
        },
        waits,
    )
    .err()
    .unwrap();
    assert!(why.contains("did not become ready"), "{why}");
    assert!(empty(tmp.path()));
}

#[test]
fn an_emulator_that_closes_by_itself_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let mut emulator = Script::new("exit 3");
    emulator.ready_file = "never";
    let why = start(tmp.path(), emulator).err().unwrap();
    assert!(why.contains("closed by itself"), "{why}");
    assert!(!why.contains("last output"), "{why}");
    assert!(empty(tmp.path()));
}

#[test]
fn an_emulator_that_closes_by_itself_says_why_in_its_own_words() {
    let tmp = tempfile::tempdir().unwrap();
    // Built-ins only: the script gets no search path.
    let mut emulator = Script::new(
        "i=0; while [ $i -lt 30 ]; do echo noise $i; i=$((i+1)); done; \
         echo 'password=hunter2'; echo 'Path must be less than 108 bytes' >&2; exit 1",
    );
    emulator.ready_file = "never";
    let why = start(tmp.path(), emulator).err().unwrap();
    assert!(why.contains("closed by itself"), "{why}");
    assert!(why.contains("Path must be less than 108 bytes"), "{why}");
    // Only the end of the output, and never a credential.
    assert!(!why.contains("noise 5\n"), "{why}");
    assert!(why.contains("noise 29"), "{why}");
    assert!(!why.contains("hunter2"), "{why}");
    assert!(empty(tmp.path()), "the session folder still goes");
}

#[test]
fn a_save_is_brought_in_as_a_copy_and_the_original_is_untouched() {
    use std::os::unix::fs::MetadataExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let (theirs, ours) = (tmp.path().join("theirs"), tmp.path().join("ours"));
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::create_dir_all(&ours).unwrap();
    let card = theirs.join("Mcd001.ps2");
    std::fs::write(&card, b"the player's card").unwrap();
    let before = std::fs::metadata(&card).unwrap();

    let copy = bring_copy(&card, &ours, "Mcd001.ps2").unwrap();
    assert_eq!(copy, ours.join("Mcd001.ps2"));
    assert_eq!(std::fs::read(&copy).unwrap(), b"the player's card");
    assert_eq!(std::fs::metadata(&copy).unwrap().mode() & 0o777, 0o600);
    // The session plays on the copy; the original does not move.
    std::fs::write(&copy, b"changed in the session").unwrap();
    let after = std::fs::metadata(&card).unwrap();
    assert_eq!(std::fs::read(&card).unwrap(), b"the player's card");
    assert_eq!(
        (after.mtime(), after.mtime_nsec(), after.ino()),
        (before.mtime(), before.mtime_nsec(), before.ino())
    );

    // Never over an existing file, never through a link, never out of the folder.
    assert!(bring_copy(&card, &ours, "Mcd001.ps2").is_err());
    assert_eq!(std::fs::read(&copy).unwrap(), b"changed in the session");
    let link = theirs.join("link.ps2");
    std::os::unix::fs::symlink(&card, &link).unwrap();
    assert!(bring_copy(&link, &ours, "link.ps2").is_err());
    assert!(!ours.join("link.ps2").exists());
    for name in ["../out.ps2", "a/b.ps2", "", ".hidden"] {
        assert!(bring_copy(&card, &ours, name).is_err(), "{name:?}");
    }
    assert!(bring_copy(&theirs, &ours, "folder").is_err());
    assert!(bring_copy(&theirs.join("missing"), &ours, "missing").is_err());
}

const WRITES_A_CARD: &str = "echo $$ > pid; echo progress > card.ps2; : > ready; exec sleep 600";

#[test]
fn kept_progress_is_handed_over_after_the_emulator_stops_and_before_the_discard() {
    let tmp = tempfile::tempdir().unwrap();
    let session = start(tmp.path(), Script::new(WRITES_A_CARD)).unwrap();
    let pid = pid_of(&session);
    let mut seen = Vec::new();
    let closed = session.close_keeping(&mut |progress: &Progress| {
        // It had to be stopped: the keeper is told, so nothing is merged
        // without the player.
        assert!(!progress.left_by_itself);
        // The emulator no longer writes the card, and the card is still there.
        seen.push((
            alive(pid),
            std::fs::read_to_string(&progress.session_file).unwrap(),
            progress.original.clone(),
        ));
        Ok(())
    });
    assert_eq!(
        seen,
        [(
            false,
            "progress\n".to_string(),
            PathBuf::from("/the/players/card.ps2")
        )]
    );
    assert!(matches!(closed.scratch, Discard::Removed { .. }));
    assert!(empty(tmp.path()));
}

#[test]
fn progress_that_could_not_be_kept_is_never_thrown_away() {
    let tmp = tempfile::tempdir().unwrap();
    let session = start(tmp.path(), Script::new(WRITES_A_CARD)).unwrap();
    let card = session.scratch_root().join("card.ps2");
    let closed = session.close_keeping(&mut |_: &Progress| Err("the backup failed".into()));
    let Discard::Kept { reason, .. } = closed.scratch else {
        panic!("the session folder must be kept");
    };
    assert!(
        reason.contains("Memory card 1: the backup failed"),
        "{reason}"
    );
    assert_eq!(std::fs::read_to_string(card).unwrap(), "progress\n");
}

#[test]
fn a_plain_close_keeps_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let session = start(tmp.path(), Script::new(WRITES_A_CARD)).unwrap();
    assert!(matches!(session.close().scratch, Discard::Removed { .. }));
    assert!(empty(tmp.path()));
}

#[test]
fn only_an_emulator_that_left_by_itself_and_reported_success_counts_as_a_clean_exit() {
    for (script, clean) in [
        ("echo progress > card.ps2; : > ready; sleep 1; exit 0", true),
        // A crash is never clean, although the emulator "left by itself".
        (
            "echo progress > card.ps2; : > ready; sleep 1; exit 3",
            false,
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let session = start(tmp.path(), Script::new(script)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut told = Vec::new();
        let closed = session.close_keeping(&mut |progress: &Progress| {
            told.push(progress.left_by_itself);
            Ok(())
        });
        assert_eq!(told, [clean], "{script}");
        assert_eq!(closed.quit_cleanly, clean, "{script}");
    }
}

#[test]
fn the_emulator_below_the_sessions_child_is_found_by_name_and_nothing_else_is() {
    let mut child = std::process::Command::new("sh")
        .args(["-c", "sleep 30 & wait"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let found = descendants_named(child.id(), "sleep");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(descendants_named(child.id(), "no-such-program").is_empty());
    assert!(descendants_named(std::process::id(), "sh").contains(&child.id()));
    // Asked to terminate: that one process, and the shell then leaves.
    ask_descendant_to_terminate(&child, "sleep").unwrap();
    assert!(wait_for(&mut child, Duration::from_secs(5)));
    assert!(ask_descendant_to_terminate(&child, "sleep").is_err());
}

#[test]
fn the_sessions_own_connection_is_closed_before_waiting_for_the_emulator_to_leave() {
    // Real PCSX2, asked to quit, finishes only after the session's memory
    // connection closes; waiting with it still open made every close by
    // EmuWiz look forced, so Keep Progress never merged.
    let tmp = tempfile::tempdir().unwrap();
    let mut emulator = Script::new(LEAVES_WHEN_THE_CONNECTION_CLOSES);
    emulator.polite = true;
    emulator.marks_closing = true;
    let session = start(tmp.path(), emulator).unwrap();
    let pid = pid_of(&session);
    let closed = session.close();
    assert!(
        closed.quit_cleanly && !closed.forced,
        "it left by itself, with success, once the connection closed"
    );
    assert!(!alive(pid));
}

#[test]
fn the_after_exit_step_learns_whether_the_program_ended_by_itself_whatever_its_exit_code() {
    for (script, ended, clean) in [
        // Asked to leave, it ends with the code a terminated program gives.
        ("echo $$ > pid; : > ready; sleep 1; exit 143", true, false),
        ("echo $$ > pid; : > ready; sleep 1; exit 0", true, true),
        // Never leaves: EmuWiz has to stop it.
        (NEVER_LEAVES, false, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut script_emulator = Script::new(script);
        script_emulator.polite = true;
        let session = start(tmp.path(), script_emulator).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let closed = session.close();
        assert_eq!(closed.notes, [format!("ended={ended}")], "{script}");
        assert_eq!(closed.quit_cleanly, clean, "{script}");
    }
}

fn controlled(
    tmp: &Path,
    emulator: Script,
    cancel: &std::sync::atomic::AtomicBool,
    status: &std::sync::Mutex<Option<StartStatus>>,
    connect: Duration,
) -> Result<StandaloneSession<Script>, String> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    let environment = Environment {
        path: "/usr/bin:/bin".into(),
        ..Environment::default()
    };
    StandaloneSession::start_controlled(
        emulator,
        tmp,
        Path::new("/game.iso"),
        SaveChoice::Fresh,
        &environment,
        Waits { connect, ..waits() },
        &StartControl { cancel, status },
    )
}

#[test]
fn stop_during_a_start_that_never_becomes_ready_ends_it_at_once_and_clears_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let status = std::sync::Mutex::new(None);
    let mut never = Script::new(NEVER_LEAVES);
    never.ready_file = "never";
    let began = Instant::now();
    let said = std::thread::scope(|scope| {
        let stopper = scope.spawn(|| {
            // The hint reaches the page's slot during the wait.
            let waited = Instant::now();
            while status.lock().unwrap().is_none() && waited.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(20));
            }
            let seen = status.lock().unwrap().clone();
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            seen
        });
        // A deadline of 5 minutes: only Stop can end it in time.
        let result = controlled(
            tmp.path(),
            never,
            &cancel,
            &status,
            Duration::from_secs(300),
        );
        (result.err(), stopper.join().unwrap())
    });
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(said.0.as_deref(), Some("The start was stopped."));
    assert_eq!(said.1.unwrap().text, "no ready file yet");
    assert!(empty(tmp.path()), "the session's folder is cleared");
    assert!(status.lock().unwrap().is_none(), "nothing is left waiting");
}

#[test]
fn an_emulator_that_gave_up_ends_the_start_at_once_with_its_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let status = std::sync::Mutex::new(None);
    let mut broken = Script::new(NEVER_LEAVES);
    broken.ready_file = "never";
    broken.gives_up = true;
    let began = Instant::now();
    let said = controlled(
        tmp.path(),
        broken,
        &cancel,
        &status,
        Duration::from_secs(300),
    )
    .err()
    .unwrap();
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(said.contains("gave an answer out of step"), "{said}");
    assert!(empty(tmp.path()));
}

#[test]
fn a_failed_start_carries_what_the_player_can_put_right() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let status = std::sync::Mutex::new(None);
    let mut closing = Script::new("exit 1");
    closing.ready_file = "never";
    closing.note = Some("No licence file was found.");
    let said = controlled(
        tmp.path(),
        closing,
        &cancel,
        &status,
        Duration::from_secs(60),
    )
    .err()
    .unwrap();
    assert!(
        said.contains("closed by itself") && said.contains("No licence file was found."),
        "{said}"
    );
    assert!(empty(tmp.path()));
}
