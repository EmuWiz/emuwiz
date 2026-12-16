//! Checks a RetroArch and core EmuWiz has not met before, by itself.
//!
//! An update must not switch cheats off, and must not be trusted blindly
//! either (owner 2026-12-13). Reading is proved live in every session
//! (`RetroArchStdinBackend::verify_ram`), whatever the version. Changing
//! values is allowed when one of these holds:
//!
//! 1. the programs are the ones a binding was measured on (known good);
//! 2. this check passed here for exactly these programs; the answer is kept
//!    by their hashes ([`VerifiedBuilds`]), so an update asks again;
//! 3. it passes now.
//!
//! The check comes in two forms:
//!
//! - [`before_start`]: an isolated session of its own with a program EmuWiz
//!   makes itself ([`test_program`]): no game, no save, no window, no sound,
//!   no input. The program writes a pattern, counts, and answers when a byte
//!   is changed from outside, so it proves where each address is and that
//!   the running machine sees a change.
//! - [`known`]: for a machine without such a program, or one that needs a
//!   picture, the finder's own session, which already runs on a disposable
//!   copy of the game with saves of its own. Paused, the first, middle and
//!   last bytes are changed, read back and put back.
//!
//! Neither is ever run in the player's own game ([`crate::launch`]).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::MemoryBackend;

use super::session::{
    CoreOption, FinderEnvironment, FinderLaunch, FinderSession, StartCode, seed_fingerprint,
};
use crate::cheat_finder::core_ram::{self, Binding};
use crate::cheat_finder::finder;
use crate::cheat_finder::profiles::{self, Profile};
use crate::cheat_finder::scratch_cleanup::ScratchFolder;
use crate::cheat_finder::verified_builds::{Ability, Verdict, VerifiedBuilds};
use crate::cheat_finder::write::{Order, SessionState, WriteKind, WriteRequest};
use crate::cheat_finder::write_op::WriteOutcome;

/// Raised when the check changes, so every answer is asked for again.
pub const CHECK: u32 = 1;
/// Spectrum trainers (`.pok` files), as codes Fuse applies itself.
pub const POKE: Ability<'static> = Ability::LoadPatch("poke");
/// A trainer for the test program, at memory it leaves alone.
const POKE_CODE: StartCode = StartCode {
    core_name: "Fuse",
    code: "M 8 50000 90 0\\nZ 8 50000 90 0",
};
const POKE_MACHINE: &str = "spectrum-48k-fuse";
const POKED: (u64, u8) = (50000, 90);
/// How long the test program may take to start (a home computer loads it
/// from its disk first), and then to show a sign of life.
const START: Duration = Duration::from_secs(10);
const ANSWER: Duration = Duration::from_secs(3);
const PATTERN: [u8; 8] = [0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4];
/// From the pattern: a 16-bit count, the byte to change, and its answer.
const COUNT: u64 = 0x10;
const ASK: u32 = 0x20;
const REPLY: u64 = 0x21;

/// Which programs a session may change values with.
#[derive(Debug, Clone, Default)]
pub enum Trust {
    /// Only the measured ones.
    #[default]
    Measured,
    /// Those, the ones checked here, and any that pass the check now.
    Checked(VerifiedBuilds),
    /// The session IS the check.
    Checking,
}

/// Why a check did not pass.
#[derive(Debug, PartialEq, Eq)]
pub struct NotPassed {
    /// It was tried and does not work; `false`: it could not be tried, so
    /// nothing is remembered.
    pub found: bool,
    pub why: String,
}

fn not_tried(why: impl ToString) -> NotPassed {
    NotPassed {
        found: false,
        why: why.to_string(),
    }
}

fn does_not(why: impl ToString) -> NotPassed {
    NotPassed {
        found: true,
        why: why.to_string(),
    }
}

/// A machine the check knows: its plain memory, and the programs it was
/// measured with.
#[derive(Debug, Clone, Copy)]
struct Machine {
    base: u32,
    len: u32,
    exe: &'static str,
    core: &'static str,
}

/// The Spectrum and Game Boy sessions use RetroArch's own machine addresses
/// and have no [`Binding`]; measured 2026-12-13 with [`test_program`].
fn machine(profile_id: &str) -> Option<Machine> {
    const FUSE: &str = "5d07fc75358a76be48ecf62e6c90a81efa285aa72aee164921be27b2552c4c15";
    const GAMBATTE: &str = "5427caf053dc4e4fb2b3da004d45e738bd36e011442f38c87b2a8fe8d653fd13";
    let by_address = |base, len, core| {
        Some(Machine {
            base,
            len,
            exe: core_ram::EXE,
            core,
        })
    };
    match profile_id {
        "spectrum-48k-fuse" | "spectrum-128k-fuse" => by_address(0x4000, 0xC000, FUSE),
        "game-boy-gambatte" => by_address(0xC000, 0x2000, GAMBATTE),
        _ => core_ram::binding(profile_id).map(Machine::from),
    }
}

impl From<&Binding> for Machine {
    fn from(b: &Binding) -> Self {
        Machine {
            base: b.base,
            len: b.proved_len,
            exe: b.exe_sha256,
            core: b.core_sha256,
        }
    }
}

fn measured(machine: Machine, exe: &str, core: &str) -> bool {
    exe == machine.exe && core == machine.core
}

/// Reading was proved by the session that got this far.
fn remember(
    builds: &VerifiedBuilds,
    profile_id: &str,
    parts: [&str; 2],
    write: Verdict,
    addresses: Verdict,
    code: Option<Verdict>,
) {
    let mut found = vec![
        (Ability::ReadMemory, Verdict::Works),
        (Ability::WriteMemory, write),
        (Ability::SameAddresses, addresses),
    ];
    if let Some(code) = code {
        found.push((POKE, code));
    }
    if let Err(why) = builds.record_answers(profile_id, &parts, CHECK, &found) {
        log::warn!("cheat finder: the build check could not be remembered: {why}");
    }
}

/// What is known of `ability` for this RetroArch and core (SHA-256s), for
/// anyone who asks; starts nothing. Only what was measured or checked here
/// is called working.
pub fn can(
    profile_id: &str,
    exe: &str,
    core: &str,
    ability: Ability<'_>,
    builds: &VerifiedBuilds,
) -> Verdict {
    let Some(machine) = machine(profile_id) else {
        return Verdict::NotChecked("EmuWiz has no check for this machine yet".into());
    };
    let known_good = matches!(
        ability,
        Ability::ReadMemory | Ability::WriteMemory | Ability::SameAddresses
    ) || (ability == POKE && profile_id == POKE_MACHINE);
    if known_good && measured(machine, exe, core) {
        return Verdict::Works;
    }
    builds
        .answer(profile_id, &[exe, core], ability, CHECK)
        .unwrap_or_else(|| {
            Verdict::NotChecked(
                "this has not been checked with this version of RetroArch and of the core".into(),
            )
        })
}

fn refusal(why: &str) -> String {
    format!(
        "this version of RetroArch or of the core was checked, and changing values does not \
         work with it: {why}. Searching still works, and so does playing"
    )
}

/// Whether the session may change values with the programs it runs, checking
/// them now when nobody has. The session is bound and paused.
pub(super) fn known(
    session: &mut FinderSession,
    name: &str,
    binding: &'static Binding,
) -> Result<(), String> {
    let (exe, core) = session.programs()?;
    if measured(binding.into(), &exe, &core) {
        return Ok(());
    }
    let builds = match session.trust() {
        Trust::Checking => return Ok(()),
        Trust::Checked(builds) => builds.clone(),
        Trust::Measured => {
            return Err(
                "this version of RetroArch or of the core has not been checked, so nothing is \
                 changed"
                    .into(),
            );
        }
    };
    let parts = [exe.as_str(), core.as_str()];
    match builds.answer(binding.profile_id, &parts, Ability::WriteMemory, CHECK) {
        Some(Verdict::Works) => return Ok(()),
        Some(Verdict::Fails(why)) => return Err(refusal(&why)),
        Some(Verdict::NotChecked(_)) | None => {}
    }
    let result = change_and_restore(session, name, binding.into());
    let (write, reply) = match result {
        Ok(()) => (Verdict::Works, Ok(())),
        Err(n) if n.found => (Verdict::Fails(n.why.clone()), Err(refusal(&n.why))),
        Err(n) => {
            return Err(format!(
                "this version of RetroArch or of the core is new here and could not be checked \
                 ({}), so nothing is changed; start again to try once more",
                n.why
            ));
        }
    };
    let layout = Verdict::NotChecked("there is no test program for this machine yet".into());
    remember(&builds, binding.profile_id, parts, write, layout, None);
    reply
}

/// Changes the first, middle and last bytes of the paused game's work
/// memory, reads each back (the write operation does) and puts each back.
fn change_and_restore(
    session: &mut FinderSession,
    name: &str,
    machine: Machine,
) -> Result<(), NotPassed> {
    session.backend().pause().map_err(not_tried)?;
    let len = machine.len;
    for offset in [0, 1, len / 2 - 1, len / 2, len - 2, len - 1] {
        let at = machine.base + offset;
        let before = session
            .backend()
            .read(at.into(), 1)
            .map_err(not_tried)?
            .bytes[0];
        put(session, name, at, before ^ 0xA5, WriteKind::SetOnce)?;
        put(session, name, at, before, WriteKind::Restore)?;
    }
    Ok(())
}

fn put(
    session: &mut FinderSession,
    name: &str,
    address: u32,
    byte: u8,
    kind: WriteKind,
) -> Result<(), NotPassed> {
    let request = WriteRequest {
        session: name.to_string(),
        address,
        value: crate::cheat_finder::write::Value::U8(byte),
        kind,
    };
    match session.write_once(
        &request,
        SessionState::Active,
        // One byte has no order; the gate wants one named.
        Some(Order::Little),
        &[],
        true,
        super::link::BATCH_TIMEOUT,
    ) {
        WriteOutcome::Written(_) => Ok(()),
        WriteOutcome::Refused(why) => Err(not_tried(why.0)),
        WriteOutcome::NotVerified { reason, .. } => Err(not_tried(reason)),
        WriteOutcome::Failed { .. } => Err(does_not(format!(
            "a change at {address:#x} did not arrive as sent"
        ))),
    }
}

/// A program EmuWiz made itself for this check.
pub struct TestProgram {
    pub name: &'static str,
    pub bytes: Vec<u8>,
    /// The machine address of its pattern.
    pub at: u32,
    /// Core settings it needs beside the profile's, because it has no
    /// window.
    pub options: &'static [(&'static str, &'static str)],
}

/// Checks the programs `retroarch` and `core` before the player's session
/// starts, when they are new here and a test program exists. Never stops the
/// session: without an answer, [`known`] checks in the session itself.
/// Returns a line for people when a check was made. `system`: the machine's
/// own system files, for one that cannot start without them.
pub fn before_start(
    profile: &Profile,
    retroarch: &Path,
    core: &Path,
    system: &[PathBuf],
    scratch_parent: &Path,
    environment: &FinderEnvironment,
    builds: &VerifiedBuilds,
) -> Option<String> {
    let machine = machine(profile.id)?;
    let program = test_program(profile.id)?;
    let hash = |p: &Path| {
        seed_fingerprint(&std::fs::canonicalize(p).ok()?)
            .ok()?
            .map(|h| h.iter().map(|b| format!("{b:02x}")).collect::<String>())
    };
    let (exe, core_hash) = (hash(retroarch)?, hash(core)?);
    if measured(machine, &exe, &core_hash)
        || builds
            .answer(
                profile.id,
                &[&exe, &core_hash],
                Ability::SameAddresses,
                CHECK,
            )
            .is_some()
    {
        return None;
    }
    log::info!(
        "cheat finder: checking a new RetroArch or core for {}",
        profile.id
    );
    let started = Instant::now();
    let result = run(
        profile,
        machine,
        &program,
        retroarch,
        core,
        system,
        scratch_parent,
        environment,
    );
    log::info!(
        "cheat finder: build check took {:?}: {result:?}",
        started.elapsed()
    );
    match result {
        // What ran is what is remembered, never what was expected to run.
        Ok(((exe, core), code)) => {
            let works = Verdict::Works;
            remember(
                builds,
                profile.id,
                [&exe, &core],
                works.clone(),
                works,
                code,
            );
            Some(
                "This version of RetroArch or of the core was new here. EmuWiz checked it with a \
                 test program of its own: searching and changing values both work."
                    .to_string(),
            )
        }
        Err((Some((exe, core)), n)) if n.found => {
            let no = Verdict::Fails(n.why.clone());
            remember(builds, profile.id, [&exe, &core], no.clone(), no, None);
            Some(refusal(&n.why))
        }
        Err(_) => None,
    }
}

/// [`can`] for trainers, checking these programs now when nobody has. Starts
/// the check's own session only; blocks for a few seconds then.
pub fn trainers_work(
    retroarch: &Path,
    core: &Path,
    exe_sha256: &str,
    core_sha256: &str,
    builds: &VerifiedBuilds,
) -> Verdict {
    let ask = || can(POKE_MACHINE, exe_sha256, core_sha256, POKE, builds);
    let known = ask();
    if !matches!(known, Verdict::NotChecked(_)) {
        return known;
    }
    if let (Some(profile), Ok(parent)) = (
        profiles::by_id(POKE_MACHINE),
        finder::scratch_parent(None, finder::default_scratch_parent),
    ) {
        before_start(
            profile,
            retroarch,
            core,
            &[],
            &parent,
            &FinderEnvironment::from_process(),
            builds,
        );
    }
    ask()
}

/// Whether every address of `core` (a SHA-256) is known to mean what the
/// profile says: the measured core, or one a test program proved here.
fn addresses_known(profile_id: &str, core: &str, builds: &VerifiedBuilds) -> bool {
    machine(profile_id).is_some_and(|m| {
        m.core.eq_ignore_ascii_case(core)
            || builds.part_can(profile_id, core, Ability::SameAddresses, CHECK)
    })
}

/// A cheat saved with one core may be used with another when the addresses
/// of both are known, since they are then the same.
pub fn carries_over(profile_id: &str, saved: &str, running: &str, builds: &VerifiedBuilds) -> bool {
    addresses_known(profile_id, saved, builds) && addresses_known(profile_id, running, builds)
}

/// For normal Play, before the game starts: checks `core` when a cheat it
/// starts with was saved with another one and nobody has checked this one. It runs
/// in a session of its own; the game, its saves and settings are not used.
/// Nothing to do, or no answer: the cheat is left out, and Play says why.
pub fn before_play(
    cheats: &[crate::cheat_finder::cheat_store::SavedCheat],
    retroarch: &Path,
    core: &Path,
    config: Option<&Path>,
    builds: &VerifiedBuilds,
) {
    let Some(running) = seed_fingerprint(core).ok().flatten() else {
        return;
    };
    let running: String = running.iter().map(|b| format!("{b:02x}")).collect();
    let mut done: Vec<&str> = Vec::new();
    // With none on, all of them start ready to be switched on.
    let any_on = cheats.iter().any(|c| c.enabled);
    for c in cheats.iter().filter(|c| c.enabled || !any_on) {
        if done.contains(&c.profile.as_str())
            || c.verified_for(Some(&running))
            || addresses_known(&c.profile, &running, builds)
        {
            continue;
        }
        done.push(&c.profile);
        let (Some(profile), Ok(parent)) = (
            profiles::by_id(&c.profile),
            finder::scratch_parent(None, finder::default_scratch_parent),
        ) else {
            continue;
        };
        let environment = FinderEnvironment::from_process();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // Without them the check cannot be made, and says nothing.
        let Ok(system) = finder::own_system_files(profile, config, home.as_deref(), &[]) else {
            continue;
        };
        before_start(
            profile,
            retroarch,
            core,
            &system,
            &parent,
            &environment,
            builds,
        );
    }
}

type Parts = (String, String);

/// Nothing is shown, heard or taken from a controller: RetroArch's own
/// "null" drivers (measured with 1.21.0 and 1.22.2).
const UNSEEN: &str = "video_driver = \"null\"\naudio_driver = \"null\"\n\
                      input_driver = \"null\"\ninput_joypad_driver = \"null\"\n";

#[allow(clippy::too_many_arguments)] // one caller
fn run(
    profile: &Profile,
    machine: Machine,
    program: &TestProgram,
    retroarch: &Path,
    core: &Path,
    system: &[PathBuf],
    scratch_parent: &Path,
    environment: &FinderEnvironment,
) -> Result<(Parts, Option<Verdict>), (Option<Parts>, NotPassed)> {
    let early = |why: String| (None, not_tried(why));
    let files = ScratchFolder::create(scratch_parent).map_err(early)?;
    let home = match ScratchFolder::create(scratch_parent) {
        Ok(home) => home,
        Err(why) => {
            files.discard();
            return Err(early(why));
        }
    };
    let result = (|| {
        let content = files.scratch().join(program.name);
        let seed: PathBuf = files.scratch().join("unseen.cfg");
        std::fs::write(&content, &program.bytes).map_err(|e| early(e.to_string()))?;
        std::fs::write(&seed, UNSEEN).map_err(|e| early(e.to_string()))?;
        let mut core_options = finder::core_options(profile).map_err(early)?;
        for (name, value) in program.options {
            core_options.push(CoreOption::from_pair(name, value).map_err(early)?);
        }
        let mut session = FinderSession::start(FinderLaunch {
            program: retroarch.to_path_buf(),
            program_args: Vec::new(),
            core: core.to_path_buf(),
            content,
            seed_config: Some(seed),
            firmware: system.to_vec(),
            scratch: home.scratch(),
            environment: environment.clone(),
            options: finder::stdin_options(profile, true),
            quit_wait: FinderLaunch::DEFAULT_QUIT_WAIT,
            term_wait: FinderLaunch::DEFAULT_TERM_WAIT,
            dbus_daemon: PathBuf::from(super::bus::DBUS_DAEMON),
            core_options,
            progress: None,
            start_code: (profile.id == POKE_MACHINE).then_some(POKE_CODE),
        })
        .map_err(|e| early(format!("{e:?}")))?;
        session.set_trust(Trust::Checking);
        let result = match session.write_binding("build-check", profile.id) {
            Err(why) => Err(early(why)),
            Ok(()) => {
                let parts = session.programs().map_err(early);
                parts.and_then(|parts| {
                    match with_program(&mut session, "build-check", machine, program) {
                        Ok(()) => {
                            let code = (profile.id == POKE_MACHINE).then(|| poked(&mut session));
                            Ok((parts, code))
                        }
                        Err(n) => Err((Some(parts), n)),
                    }
                })
            }
        };
        session.stop();
        result
    })();
    for folder in [files, home] {
        let left = folder.discard();
        log::debug!("cheat finder: build check folder: {left:?}");
    }
    result
}

/// Whether the core applied [`POKE_CODE`] as the program started.
fn poked(session: &mut FinderSession) -> Verdict {
    match read(session, POKED.0, 1) {
        Ok(b) if b == [POKED.1] => Verdict::Works,
        Ok(_) => Verdict::Fails("the emulator did not apply a trainer".into()),
        Err(n) => Verdict::NotChecked(n.why),
    }
}

fn with_program(
    session: &mut FinderSession,
    name: &str,
    machine: Machine,
    program: &TestProgram,
) -> Result<(), NotPassed> {
    let at = u64::from(program.at);
    until(
        session,
        START,
        "its test pattern is not where this machine keeps it",
        |s| read(s, at, PATTERN.len()).map(|b| b == PATTERN),
    )?;
    runs_on(session, at)?;
    change_and_restore(session, name, machine)?;
    session.backend().pause().map_err(not_tried)?;
    if read(session, at + REPLY, 1)? != [0] {
        return Err(does_not("the test program answered before it was asked"));
    }
    put(session, name, program.at + ASK, 0x5A, WriteKind::SetOnce)?;
    let why = "the running machine did not see a change";
    until(session, ANSWER, why, |s| {
        read(s, at + REPLY, 1).map(|b| b == [1])
    })?;
    runs_on(session, at)
}

fn read(session: &mut FinderSession, at: u64, len: usize) -> Result<Vec<u8>, NotPassed> {
    session
        .backend()
        .read(at, len)
        .map(|r| r.bytes)
        .map_err(not_tried)
}

/// The program's count moves while the game runs.
fn runs_on(session: &mut FinderSession, at: u64) -> Result<(), NotPassed> {
    let first = read(session, at + COUNT, 2)?;
    let why = "the test program stopped running";
    until(session, ANSWER, why, |s| {
        read(s, at + COUNT, 2).map(|now| now != first)
    })
}

/// Lets the game run until `seen`, or says what was not seen.
fn until(
    session: &mut FinderSession,
    wait: Duration,
    why: &str,
    mut seen: impl FnMut(&mut FinderSession) -> Result<bool, NotPassed>,
) -> Result<(), NotPassed> {
    session.backend().resume().map_err(not_tried)?;
    let deadline = Instant::now() + wait;
    while !seen(session)? {
        if Instant::now() >= deadline {
            return Err(does_not(why));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

// The test programs. No third-party code: built for the memory atlas
// (docs/research/universal-memory-atlas/roms/build.py) and run there on every
// core listed. Each writes PATTERN, counts at COUNT, and sets REPLY to 1 when
// it finds 0x5A at ASK.

const CODE_SNES: &str = "78d8a2ff9aa9008d2002a9008d2102a9008d1002a9008d1102a9de8d0002a9ad8d0102a9be8d0202a9ef8d0302a9018d0402a9028d0502a9038d0602a9048d0702ee1002d003ee1102ad2002c95ad005a9018d2102a00088d0fd4c4180";
const CODE_PC_ENGINE: &str = "78d8a2ff9aa9f85302a9008d2022a9008d2122a9008d1022a9008d1122a9de8d0022a9ad8d0122a9be8d0222a9ef8d0322a9018d0422a9028d0522a9038d0622a9048d0722ee1022d003ee1122ad2022c95ad005a9018d2122a00088d0fd4c45e0";
const CODE_SEGA_8BIT: &str = "f331f0dfaf3220c13221c13210c13211c12100c136de2336ad2336be2336ef233601233602233603233604232110c134200223343a20c1fe5a20053e013221c1060010fe18e6";
const CODE_MEGA_DRIVE: &str = "46fc270023fc5345474100a1400023fcdeadbeef00ff010023fc0102030400ff010442b900ff012042b900ff0110527900ff01100c39005a00ff0120660813fc000100ff0121303c010051c8fffe60de";

fn put_code(image: &mut [u8], at: usize, code: &str) {
    for (i, pair) in code.as_bytes().chunks_exact(2).enumerate() {
        let digit = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
        image[at + i] = digit(pair[0]) << 4 | digit(pair[1]);
    }
}

const CODE_GAME_BOY: &str = "f331fedfafea20c1ea21c1ea10c1ea11c12100c13ede223ead223ebe223eef223e01223e02223e03223e04222110c13420022334fa20c1fe5a20053e01ea21c106000520fd18e5";
const CODE_N64: &str = "3c08a4403c09002035290000ad0900043c09000035290140ad0900083c09000035290002ad09000c3c0903e535292239ad0900143c0900003529020dad0900183c09000035290c15ad09001c3c090c1535290c15ad0900203c09006c352902ecad0900243c090025352901ffad0900283c09000e35290204ad09002c3c09000035290200ad0900303c09000035290400ad0900343c0900003529320ead0900003c08a0103c09dead3529beefad0901003c09010235290304ad090104ad000110ad000120950a011000000000254a0001a50a0110910b0120240c005a156c000300000000240d0001a10d0121240e010025ceffff15c0fffe000000001000fff1";

/// The Z80 test program for a page of plain memory; it runs at any address.
fn z80(page: u8, stack: u16) -> Vec<u8> {
    let [low, high] = stack.to_le_bytes();
    // di; ld sp; xor a, and the four work bytes set to 0.
    let mut code = vec![0xF3, 0x31, low, high, 0xAF];
    for at in [ASK as u8, REPLY as u8, COUNT as u8, COUNT as u8 + 1] {
        code.extend([0x32, at, page]);
    }
    code.extend([0x21, 0, page]);
    for byte in PATTERN {
        code.extend([0x36, byte, 0x23]);
    }
    let start = code.len();
    // Count; if ASK holds 0x5A, set REPLY; wait a little; again.
    code.extend([0x21, 0x10, page, 0x34, 0x20, 0x02, 0x23, 0x34]);
    code.extend([0x3A, 0x20, page, 0xFE, 0x5A, 0x20, 0x05]);
    code.extend([0x3E, 0x01, 0x32, 0x21, page, 0x06, 0x00, 0x10, 0xFE]);
    let back = code.len() + 2 - start;
    code.extend([0x18, (256 - back) as u8]);
    code
}

/// The same for a 6502, to run at `origin`.
fn mos6502(page: u8, origin: u16) -> Vec<u8> {
    let mut code = vec![0x78, 0xD8, 0xA2, 0xFF, 0x9A];
    for at in [0x20, 0x21, 0x10, 0x11] {
        code.extend([0xA9, 0, 0x8D, at, page]);
    }
    for (at, byte) in (0u8..).zip(PATTERN) {
        code.extend([0xA9, byte, 0x8D, at, page]);
    }
    let [low, high] = (origin + code.len() as u16).to_le_bytes();
    code.extend([0xEE, 0x10, page, 0xD0, 3, 0xEE, 0x11, page]);
    code.extend([0xAD, 0x20, page, 0xC9, 0x5A, 0xD0, 5, 0xA9, 1]);
    code.extend([0x8D, 0x21, page, 0xA0, 0, 0x88, 0xD0, 0xFD]);
    code.extend([0x4C, low, high]);
    code
}

fn put16(image: &mut [u8], at: usize, value: u16) {
    image[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

/// A Spectrum snapshot (`.sna`) that runs the program at 0x8000.
fn spectrum(with_banks: bool) -> Vec<u8> {
    const STACK: u16 = 0xBF00;
    let mut p = vec![0; 27 + 0xC000];
    p[0] = 0x3F;
    put16(&mut p, 23, STACK);
    p[25] = 1;
    let code = z80(0xC1, STACK);
    p[27 + 0x4000..][..code.len()].copy_from_slice(&code);
    if with_banks {
        // Where it runs, and bank 0 in view; then the five other banks.
        p.extend([0, 0x80, 0x10, 0]);
        p.resize(p.len() + 5 * 0x4000, 0);
    } else {
        put16(&mut p, 27 + usize::from(STACK) - 0x4000, 0x8000);
    }
    p
}

/// An Amstrad disk whose only program starts by itself.
fn amstrad_disk() -> Vec<u8> {
    const SECTORS: [u8; 9] = [0xC1, 0xC6, 0xC2, 0xC7, 0xC3, 0xC8, 0xC4, 0xC9, 0xC5];
    let code = z80(0x51, 0x4F00);
    let mut file = vec![0u8; 128];
    file[1..12].copy_from_slice(b"CHECK   BIN");
    file[18] = 2;
    put16(&mut file, 21, 0x4000);
    file[23] = 0xFF;
    put16(&mut file, 24, code.len() as u16);
    put16(&mut file, 26, 0x4000);
    put16(&mut file, 64, code.len() as u16);
    let sum = file[..67].iter().map(|&b| u16::from(b)).sum();
    put16(&mut file, 67, sum);
    file.extend(&code);
    file.resize(512, 0x1A);
    let mut disk = vec![0xE5u8; 40 * 9 * 512];
    disk[..32].fill(0);
    disk[1..12].copy_from_slice(b"CHECK   BIN");
    disk[15] = 4;
    disk[16] = 2;
    disk[2048..2560].copy_from_slice(&file);
    let mut p = b"MV - CPCEMU Disk-File\r\nDisk-Info\r\nEMUWIZ        ".to_vec();
    p.extend([40, 1, 0, 0x13]);
    p.resize(256, 0);
    for track in 0..40u8 {
        let mut info = b"Track-Info\r\n\0\0\0\0".to_vec();
        info.extend([track, 0, 0, 0, 2, 9, 0x4E, 0xE5]);
        for id in SECTORS {
            info.extend([track, 0, id, 2, 0, 0, 0, 0]);
        }
        info.resize(256, 0);
        p.extend(info);
        for id in SECTORS {
            let at = (usize::from(track) * 9 + usize::from(id - 0xC1)) * 512;
            p.extend(&disk[at..at + 512]);
        }
    }
    p
}

/// A Nintendo DS cartridge without the maker's logo (cores do not ask).
fn nintendo_ds() -> Vec<u8> {
    // For the ARM9, at 0x0200_0000: PATTERN at +0x10_0000, then the loop.
    const ARM9: [u32; 25] = [
        0xE3A0_0402,
        0xE280_0601,
        0xE59F_1054,
        0xE580_1000,
        0xE59F_1050,
        0xE580_1004,
        0xE1A0_0000,
        0xE1A0_0000,
        0xE1A0_0000,
        0xE1A0_0000,
        0xE3A0_2000,
        0xE580_2020,
        0xE580_2010,
        0xE1D0_11B0,
        0xE281_1001,
        0xE1C0_11B0,
        0xE5D0_1020,
        0xE351_005A,
        0x03A0_1001,
        0x05C0_1021,
        0xE3A0_3C01,
        0xE253_3001,
        0x1AFF_FFFD,
        0xEAFF_FFF4,
        0xE1A0_0000,
    ];
    let mut p = vec![0u8; 0x2_0000];
    p[..16].copy_from_slice(b"EMUWIZCALIB\0####");
    p[16..18].copy_from_slice(b"00");
    let put32 = |p: &mut [u8], at: usize, value: u32| {
        p[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    // Place in the file, start, place in memory, length: ARM9, then ARM7.
    let (nine, seven) = (0x0200_0000, 0x0238_0000);
    let parts = [0x200, nine, nine, 0x200, 0x400, seven, seven, 0x200];
    for (i, value) in parts.into_iter().enumerate() {
        put32(&mut p, 0x20 + 4 * i, value);
    }
    put32(&mut p, 0x80, 0x600);
    put32(&mut p, 0x84, 0x200);
    put16(&mut p, 0x15C, 0xCF56);
    let mut crc = 0xFFFFu16;
    for &byte in &p[..0x15E] {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
        }
    }
    put16(&mut p, 0x15E, crc);
    for (i, word) in ARM9.into_iter().enumerate() {
        put32(&mut p, 0x200 + 4 * i, word);
    }
    p[0x200 + 4 * ARM9.len()..][..8].copy_from_slice(&PATTERN);
    put32(&mut p, 0x400, 0xEAFF_FFFE);
    p
}

/// A Game Boy cartridge without the maker's logo.
fn game_boy() -> Vec<u8> {
    let mut p = vec![0u8; 0x8000];
    p[0x100..0x104].copy_from_slice(&[0, 0xC3, 0x50, 0x01]);
    p[0x134..0x13C].copy_from_slice(b"EMUWZCAL");
    put_code(&mut p, 0x150, CODE_GAME_BOY);
    p[0x14D] = p[0x134..0x14D]
        .iter()
        .fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    let sum = p.iter().fold(0u16, |s, &b| s.wrapping_add(b.into()));
    p[0x14E..0x150].copy_from_slice(&sum.to_be_bytes());
    p
}

/// The test program for a profile, if there is one.
pub fn test_program(profile_id: &str) -> Option<TestProgram> {
    let program = |name, bytes, at| {
        Some(TestProgram {
            name,
            bytes,
            at,
            options: &[],
        })
    };
    match profile_id {
        "mega-drive-genesis-plus-gx" | "mega-drive-picodrive" => {
            let mut p = vec![0; 0x2_0000];
            p[..8].copy_from_slice(&[0, 0xFF, 0xE0, 0, 0, 0, 2, 0]);
            for vector in 2..64 {
                p[vector * 4 + 2] = 2;
            }
            p[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
            p[0x120..0x180].fill(b' ');
            p[0x120..0x132].copy_from_slice(b"EMUWIZ CALIBRATION");
            p[0x150..0x162].copy_from_slice(b"EMUWIZ CALIBRATION");
            p[0x180..0x18E].copy_from_slice(b"GM 00000000-00");
            p[0x1A0..0x1B0]
                .copy_from_slice(&[0, 0, 0, 0, 0, 1, 255, 255, 0, 255, 0, 0, 0, 255, 255, 255]);
            p[0x1F0..0x1F3].copy_from_slice(b"JUE");
            put_code(&mut p, 0x200, CODE_MEGA_DRIVE);
            program("emuwiz-check.md", p, 0xFF_0100)
        }
        "snes-snes9x" => {
            let mut p = vec![0xFF; 0x8000];
            put_code(&mut p, 0, CODE_SNES);
            p[0x7FC0..0x7FD5].copy_from_slice(b"EMUWIZ CALIBRATION   ");
            p[0x7FD5..0x7FE0].copy_from_slice(&[0x20, 0, 5, 0, 1, 0, 0, 0xFF, 0xFF, 0, 0]);
            p[0x7FFA..0x7FFE].copy_from_slice(&[0, 0x80, 0, 0x80]);
            let sum = p.iter().fold(0u16, |s, &b| s.wrapping_add(b.into()));
            p[0x7FDC..0x7FDE].copy_from_slice(&(!sum).to_le_bytes());
            p[0x7FDE..0x7FE0].copy_from_slice(&sum.to_le_bytes());
            program("emuwiz-check.sfc", p, 0x7E_0200)
        }
        "pc-engine-mednafen-pce" | "pc-engine-mednafen-pce-fast" => {
            // The smallest HuCard the content rule accepts; a smaller
            // program is refused before the check can run.
            let mut p = vec![0xFF; 0x2_0000];
            put_code(&mut p, 0, CODE_PC_ENGINE);
            for vector in p[0x1FF6..0x2000].chunks_exact_mut(2) {
                vector.copy_from_slice(&[0, 0xE0]);
            }
            program("emuwiz-check.pce", p, 0x1F_0200)
        }
        "master-system-genesis-plus-gx" | "game-gear-genesis-plus-gx" => {
            let game_gear = profile_id.starts_with("game");
            let mut p = vec![0; 0x8000];
            put_code(&mut p, 0, CODE_SEGA_8BIT);
            p[0x7FF0..0x7FF8].copy_from_slice(b"TMR SEGA");
            p[0x7FFF] = if game_gear { 0x6C } else { 0x4C };
            let name = if game_gear {
                "emuwiz-check.gg"
            } else {
                "emuwiz-check.sms"
            };
            program(name, p, 0xC100)
        }
        "game-boy-gambatte" => program("emuwiz-check.gb", game_boy(), 0xC100),
        "spectrum-48k-fuse" => program("emuwiz-check.sna", spectrum(false), 0xC100),
        "spectrum-128k-fuse" => program("emuwiz-check-128.sna", spectrum(true), 0xC100),
        "msx-fmsx" => {
            let mut p = vec![0; 0x4000];
            p[..4].copy_from_slice(&[b'A', b'B', 0x10, 0x40]);
            let code = z80(0xC1, 0xF000);
            p[0x10..0x10 + code.len()].copy_from_slice(&code);
            // The processor's 0xC000 is the start of the memory mapper.
            program("emuwiz-check.rom", p, 0x100)
        }
        "amstrad-cpc-cap32" => program("emuwiz-check.dsk", amstrad_disk(), 0x5100),
        "commodore-64-vice-x64sc" => {
            // 10 SYS2061
            let mut p = vec![1, 8, 0x0B, 8, 0x0A, 0, 0x9E];
            p.extend(b"2061\0\0\0");
            p.extend(mos6502(0x21, 0x080D));
            program("emuwiz-check.prg", p, 0x2100)
        }
        "atari-8bit-atari800" => {
            let code = mos6502(0x31, 0x2000);
            let mut p = vec![0xFF, 0xFF];
            for word in [0x2000, 0x2000 + code.len() as u16 - 1] {
                p.extend(word.to_le_bytes());
            }
            p.extend(code);
            p.extend([0xE0, 0x02, 0xE1, 0x02, 0x00, 0x20]);
            program("emuwiz-check.xex", p, 0x3100)
        }
        "nintendo-ds-melonds" | "nintendo-ds-noods" | "nintendo-ds-desmume2015" => {
            program("emuwiz-check.nds", nintendo_ds(), 0x10_0000)
        }
        "nintendo-64-parallel-n64" => {
            let mut p = vec![0; 0x10_0000];
            put_code(&mut p, 0, "803712400000000f8000100000001444");
            p[0x20..0x34].copy_from_slice(b"EMUWIZ CALIBRATION  ");
            p[0x3B..0x3F].copy_from_slice(b"NEWE");
            put_code(&mut p, 0x40, CODE_N64);
            Some(TestProgram {
                name: "emuwiz-check.z64",
                bytes: p,
                at: 0x10_0100,
                // Its usual picture needs a window (measured: it crashes).
                options: &[
                    ("parallel-n64-gfxplugin", "angrylion"),
                    ("parallel-n64-rspplugin", "cxd4"),
                    ("parallel-n64-cpucore", "cached_interpreter"),
                ],
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// The programs are byte for byte the ones that ran on every core of
    /// the atlas, and each is a plain game of its machine to the write gate.
    #[test]
    fn the_test_programs_are_the_measured_ones() {
        let mut seen = 0;
        for profile in profiles::PROFILES {
            let Some(p) = test_program(profile.id) else {
                assert!(core_ram::binding(profile.id).is_none(), "{}", profile.id);
                continue;
            };
            let expected = match p.name {
                "emuwiz-check.md" => {
                    "22b26caae87e348177f28f32272b75b26131786e12b73c6dda4e4260726fadb9"
                }
                "emuwiz-check.sfc" => {
                    "ae720f09173fc37d8cca43dde7d10b787c678a80d83219cca329584c14452427"
                }
                "emuwiz-check.pce" => {
                    "400d30edb0eb3b6edbdb5f7cd45f9fc3e946fb72136e004d9eff2c8c6b645bcf"
                }
                "emuwiz-check.sms" => {
                    "2244dc628d56c171b1537d5e1484c6069287ca2bf8f1d2e5ef0cff8cc494d6aa"
                }
                "emuwiz-check.gg" => {
                    "1b31254d0777f89f48d91561e4ad8119d2db4baabaf88be4607ea06bc8bad733"
                }
                "emuwiz-check.gb" => {
                    "6c6981688f680f04c789c0677401cbb9bb7b63cb64f22c2b5131ab70f5a707bc"
                }
                "emuwiz-check.sna" => {
                    "187bed7f8da990561760cdc31fc5eb042504644338c8c533c0a14a70de21ae7f"
                }
                "emuwiz-check-128.sna" => {
                    "ee5e5fefd041410aff1f088b8642811c78ea50b60f61f7acd419ee65bfc523b4"
                }
                "emuwiz-check.rom" => {
                    "b5684f889afa69c33382d14750f3dcc9e643c6d956a004e36009168ae79987e8"
                }
                "emuwiz-check.dsk" => {
                    "959a1a209a7dcd99df1f1fd01eea410d8dacffe24e6a35f61d27a9a1972d80ca"
                }
                "emuwiz-check.prg" => {
                    "59fa6d28313c5ca1e8a7127c5e26e1ae467d70aba1233ce8366261372f7549c0"
                }
                "emuwiz-check.xex" => {
                    "8df122de547182e92edd9405593bb69f74a7b0c1f11af3f2b674e58569006bc3"
                }
                "emuwiz-check.nds" => {
                    "873ed0e8e9c7003836e11e06693c8a84aa19f67e7d5a4b7c6ba8a2209922045b"
                }
                "emuwiz-check.z64" => {
                    "67360b25fae1292b3f592a036dd06b02a9ab822025fd85452e418ae4194ea705"
                }
                other => panic!("{other}"),
            };
            let hash: String = Sha256::digest(&p.bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(hash, expected, "{}", profile.id);
            if let Some(binding) = core_ram::binding(profile.id) {
                assert!(
                    binding.content.allows(Path::new(p.name), &p.bytes),
                    "{}",
                    profile.id
                );
            }
            for (name, value) in p.options {
                CoreOption::from_pair(name, value).unwrap();
            }
            let machine = machine(profile.id).unwrap();
            assert!(p.at >= machine.base && p.at + ASK + 1 < machine.base + machine.len);
            seen += 1;
        }
        assert_eq!(seen, 18, "every machine the check covers");
    }
}
