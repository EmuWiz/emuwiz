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

use super::session::{FinderEnvironment, FinderLaunch, FinderSession, seed_fingerprint};
use crate::cheat_finder::core_ram::{self, Binding};
use crate::cheat_finder::finder;
use crate::cheat_finder::profiles::{self, Profile};
use crate::cheat_finder::scratch_cleanup::ScratchFolder;
use crate::cheat_finder::verified_builds::{Ability, Verdict, VerifiedBuilds};
use crate::cheat_finder::write::{Order, SessionState, WriteKind, WriteRequest};
use crate::cheat_finder::write_op::WriteOutcome;

/// Raised when the check changes, so every answer is asked for again.
pub const CHECK: u32 = 1;
/// How long the test program may take to show a sign of life.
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

fn measured(binding: &Binding, exe: &str, core: &str) -> bool {
    exe == binding.exe_sha256 && core == binding.core_sha256
}

/// Reading was proved by the session that got this far.
fn remember(
    builds: &VerifiedBuilds,
    binding: &Binding,
    parts: [&str; 2],
    write: Verdict,
    addresses: Verdict,
) {
    let found = [
        (Ability::ReadMemory, Verdict::Works),
        (Ability::WriteMemory, write),
        (Ability::SameAddresses, addresses),
    ];
    if let Err(why) = builds.record_answers(binding.profile_id, &parts, CHECK, &found) {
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
    let Some(binding) = core_ram::binding(profile_id) else {
        return Verdict::NotChecked("EmuWiz has no check for this machine yet".into());
    };
    let memory = matches!(
        ability,
        Ability::ReadMemory | Ability::WriteMemory | Ability::SameAddresses
    );
    if memory && measured(binding, exe, core) {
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
    if measured(binding, &exe, &core) {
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
    let result = change_and_restore(session, name, binding);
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
    remember(&builds, binding, parts, write, layout);
    reply
}

/// Changes the first, middle and last bytes of the paused game's work
/// memory, reads each back (the write operation does) and puts each back.
fn change_and_restore(
    session: &mut FinderSession,
    name: &str,
    binding: &Binding,
) -> Result<(), NotPassed> {
    session.backend().pause().map_err(not_tried)?;
    let len = binding.proved_len;
    for offset in [0, 1, len / 2 - 1, len / 2, len - 2, len - 1] {
        let at = binding.base + offset;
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
}

/// Checks the programs `retroarch` and `core` before the player's session
/// starts, when they are new here and a test program exists. Never stops the
/// session: without an answer, [`known`] checks in the session itself.
/// Returns a line for people when a check was made.
pub fn before_start(
    profile: &Profile,
    retroarch: &Path,
    core: &Path,
    scratch_parent: &Path,
    environment: &FinderEnvironment,
    builds: &VerifiedBuilds,
) -> Option<String> {
    let binding = core_ram::binding(profile.id)?;
    let program = test_program(profile.id)?;
    let hash = |p: &Path| {
        seed_fingerprint(&std::fs::canonicalize(p).ok()?)
            .ok()?
            .map(|h| h.iter().map(|b| format!("{b:02x}")).collect::<String>())
    };
    let (exe, core_hash) = (hash(retroarch)?, hash(core)?);
    if measured(binding, &exe, &core_hash)
        || builds
            .answer(
                binding.profile_id,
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
        binding,
        &program,
        retroarch,
        core,
        scratch_parent,
        environment,
    );
    log::info!(
        "cheat finder: build check took {:?}: {result:?}",
        started.elapsed()
    );
    match result {
        // What ran is what is remembered, never what was expected to run.
        Ok((exe, core)) => {
            let works = Verdict::Works;
            remember(builds, binding, [&exe, &core], works.clone(), works);
            Some(
                "This version of RetroArch or of the core was new here. EmuWiz checked it with a \
                 test program of its own: searching and changing values both work."
                    .to_string(),
            )
        }
        Err((Some((exe, core)), n)) if n.found => {
            let no = Verdict::Fails(n.why.clone());
            remember(builds, binding, [&exe, &core], no.clone(), no);
            Some(refusal(&n.why))
        }
        Err(_) => None,
    }
}

/// Whether every address of `core` (a SHA-256) is known to mean what the
/// profile says: the measured core, or one a test program proved here.
fn addresses_known(profile_id: &str, core: &str, builds: &VerifiedBuilds) -> bool {
    core_ram::binding(profile_id).is_some_and(|b| {
        b.core_sha256.eq_ignore_ascii_case(core)
            || builds.part_can(profile_id, core, Ability::SameAddresses, CHECK)
    })
}

/// A cheat saved with one core may be used with another when the addresses
/// of both are known, since they are then the same.
pub fn carries_over(profile_id: &str, saved: &str, running: &str, builds: &VerifiedBuilds) -> bool {
    addresses_known(profile_id, saved, builds) && addresses_known(profile_id, running, builds)
}

/// For normal Play, before the game starts: checks `core` when a cheat that
/// is on was saved with another one and nobody has checked this one. It runs
/// in a session of its own; the game, its saves and settings are not used.
/// Nothing to do, or no answer: the cheat is left out, and Play says why.
pub fn before_play(
    cheats: &[crate::cheat_finder::cheat_store::SavedCheat],
    retroarch: &Path,
    core: &Path,
    builds: &VerifiedBuilds,
) {
    let Some(running) = seed_fingerprint(core).ok().flatten() else {
        return;
    };
    let running: String = running.iter().map(|b| format!("{b:02x}")).collect();
    let mut done: Vec<&str> = Vec::new();
    for c in cheats.iter().filter(|c| c.enabled) {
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
        before_start(profile, retroarch, core, &parent, &environment, builds);
    }
}

type Parts = (String, String);

/// Nothing is shown, heard or taken from a controller: RetroArch's own
/// "null" drivers (measured with 1.21.0 and 1.22.2).
const UNSEEN: &str = "video_driver = \"null\"\naudio_driver = \"null\"\n\
                      input_driver = \"null\"\ninput_joypad_driver = \"null\"\n";

fn run(
    profile: &Profile,
    binding: &'static Binding,
    program: &TestProgram,
    retroarch: &Path,
    core: &Path,
    scratch_parent: &Path,
    environment: &FinderEnvironment,
) -> Result<Parts, (Option<Parts>, NotPassed)> {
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
        let mut session = FinderSession::start(FinderLaunch {
            program: retroarch.to_path_buf(),
            program_args: Vec::new(),
            core: core.to_path_buf(),
            content,
            seed_config: Some(seed),
            firmware: Vec::new(),
            scratch: home.scratch(),
            environment: environment.clone(),
            options: finder::stdin_options(profile, true),
            quit_wait: FinderLaunch::DEFAULT_QUIT_WAIT,
            term_wait: FinderLaunch::DEFAULT_TERM_WAIT,
            dbus_daemon: PathBuf::from(super::bus::DBUS_DAEMON),
            core_options: finder::core_options(profile).map_err(early)?,
            progress: None,
        })
        .map_err(|e| early(format!("{e:?}")))?;
        session.set_trust(Trust::Checking);
        let result = match session.write_binding("build-check", profile.id) {
            Err(why) => Err(early(why)),
            Ok(()) => {
                let parts = session.programs().map_err(early);
                parts.and_then(|parts| {
                    match with_program(&mut session, "build-check", binding, program) {
                        Ok(()) => Ok(parts),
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

fn with_program(
    session: &mut FinderSession,
    name: &str,
    binding: &Binding,
    program: &TestProgram,
) -> Result<(), NotPassed> {
    let at = u64::from(program.at);
    until(
        session,
        "its test pattern is not where this machine keeps it",
        |s| read(s, at, PATTERN.len()).map(|b| b == PATTERN),
    )?;
    runs_on(session, at)?;
    change_and_restore(session, name, binding)?;
    session.backend().pause().map_err(not_tried)?;
    if read(session, at + REPLY, 1)? != [0] {
        return Err(does_not("the test program answered before it was asked"));
    }
    put(session, name, program.at + ASK, 0x5A, WriteKind::SetOnce)?;
    until(session, "the running machine did not see a change", |s| {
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
    until(session, "the test program stopped running", |s| {
        read(s, at + COUNT, 2).map(|now| now != first)
    })
}

/// Lets the game run until `seen`, or says what was not seen.
fn until(
    session: &mut FinderSession,
    why: &str,
    mut seen: impl FnMut(&mut FinderSession) -> Result<bool, NotPassed>,
) -> Result<(), NotPassed> {
    session.backend().resume().map_err(not_tried)?;
    let deadline = Instant::now() + ANSWER;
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

/// The test program for a profile, if there is one.
pub fn test_program(profile_id: &str) -> Option<TestProgram> {
    let program = |name, bytes, at| Some(TestProgram { name, bytes, at });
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
            let mut p = vec![0xFF; 0x8000];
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
        for binding in core_ram::BINDINGS {
            let Some(p) = test_program(binding.profile_id) else {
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
                    "7b635b9fd235a2810d15b497e2ae130c31e7d86bdd5a2d99d867b51c62d4b588"
                }
                "emuwiz-check.sms" => {
                    "2244dc628d56c171b1537d5e1484c6069287ca2bf8f1d2e5ef0cff8cc494d6aa"
                }
                "emuwiz-check.gg" => {
                    "1b31254d0777f89f48d91561e4ad8119d2db4baabaf88be4607ea06bc8bad733"
                }
                other => panic!("{other}"),
            };
            let hash: String = Sha256::digest(&p.bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            assert_eq!(hash, expected, "{}", binding.profile_id);
            assert!(
                binding.content.allows(Path::new(p.name), &p.bytes),
                "{}",
                binding.profile_id
            );
            let end = binding.base + binding.proved_len;
            assert!(p.at >= binding.base && p.at + ASK + 1 < end);
            seen += 1;
        }
        assert_eq!(seen, 7, "every cartridge machine with a program");
    }
}
